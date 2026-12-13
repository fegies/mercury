use std::sync::Arc;

use appcore::config::AuctionConfig;
use appcore::evaluators::{AuctionDecision, CloseAuction};
use appcore::events::{AuctionCloseReason, AuctionClosed, DecodedEvent};
use appcore::queries::OpenAuction;
use appcore::scheduler::{DeadlineScheduler, Due, WAKE_CAP};
use time::{Duration, OffsetDateTime};
use tokio::sync::broadcast::{self, error::RecvError};

use crate::bus::BusHandle;
use crate::state::AppState;
use crate::store::{EvalOutcome, StoreHandle};

// A failed close costs one `EvalError` round trip — re-arming 10s later
// bounds the retry chatter without stranding the auction open.
const RETRY_DELAY: Duration = Duration::seconds(10);

/// What the expiry worker does with one close evaluation: exactly the three
/// outcomes .NET's worker maps.
#[derive(Debug, Clone, PartialEq)]
enum ExpiryOutcome {
    /// The store committed the close; the event to emit is inside.
    Committed(AuctionClosed),
    /// The close raced a manual close or cancel and lost; nothing to do.
    Benign,
    /// The store faulted; the deadline lost its entry and must re-arm.
    Retry,
}

fn interpret(outcome: EvalOutcome<AuctionClosed>) -> ExpiryOutcome {
    match outcome {
        Ok(Ok(committed)) => ExpiryOutcome::Committed(committed),
        // A benign rejection: the auction was closed or cancelled before the
        // expiry eval won the race. Dropping the entry is correct.
        Ok(Err(_)) => ExpiryOutcome::Benign,
        Err(_) => ExpiryOutcome::Retry,
    }
}

/// Re-arms every auction the reconcile fold reports as open. `schedule` is
/// latest-wins, so overlapping with live bus events is harmless.
fn reconcile_open(scheduler: &mut DeadlineScheduler, open: Vec<OpenAuction>) {
    for OpenAuction {
        auction_id,
        closure_time,
    } in open
    {
        scheduler.schedule(auction_id, closure_time);
    }
}

/// Applies one bus event to the deadline state; pure.
fn handle_event(scheduler: &mut DeadlineScheduler, event: &DecodedEvent) {
    match event {
        DecodedEvent::AuctionCreated(created) => {
            scheduler.schedule(created.auction_id, created.closure_time);
        }
        DecodedEvent::AuctionCloseExtended(extended) => {
            scheduler.schedule(extended.auction_id, extended.new_closure_time);
        }
        DecodedEvent::AuctionClosed(closed) => scheduler.remove(closed.auction_id),
        DecodedEvent::AuctionCancelled(cancelled) => scheduler.remove(cancelled.auction_id),
        // The bus carries other payloads; the scheduler ignores them.
        _ => {}
    }
}

/// Closes one matured auction and routes the outcome: commit → emit,
/// race-lost → dismiss, fault → re-arm. Without the re-arm a lost scheduler
/// entry would strand the auction open (still accepting bids) until the next
/// restart.
async fn handle_due(
    store: &StoreHandle,
    bus: &BusHandle,
    config: AuctionConfig,
    scheduler: &mut DeadlineScheduler,
    due: Due,
) {
    let auction_id = due.auction_id;
    let outcome = interpret(
        store
            .evaluate_event(
                CloseAuction::new(
                    AuctionClosed {
                        auction_id,
                        reason: AuctionCloseReason::Expired,
                        winner_user_id: None,
                        winning_price: None,
                    },
                    config,
                )
                .as_decision(),
            )
            .await,
    );
    match outcome {
        ExpiryOutcome::Committed(committed) => {
            tracing::info!(%auction_id, "auto-closed an expired auction");
            bus.notify(DecodedEvent::AuctionClosed(committed));
        }
        ExpiryOutcome::Benign => {
            tracing::debug!(%auction_id, "the expired close lost to a manual close or cancel");
        }
        ExpiryOutcome::Retry => {
            tracing::warn!(%auction_id, "closing the expired auction failed; re-arming");
            scheduler.schedule(auction_id, OffsetDateTime::now_utc() + RETRY_DELAY);
        }
    }
}

async fn reconcile(store: &StoreHandle, scheduler: &mut DeadlineScheduler) {
    match store.open_auctions().await {
        Ok(open) => reconcile_open(scheduler, open),
        // Best effort, like .NET: the failed reconciliation retries at the
        // next restart.
        Err(error) => tracing::warn!("reconciling the expiry scheduler failed: {error:?}"),
    }
}

/// Spawns the expiry worker: it subscribes before the reconciliation read,
/// so events emitted while that scan is in flight schedule themselves and
/// the scan only covers what was already on disk (upserts make the overlap
/// idempotent).
pub fn spawn(state: &AppState) {
    let bus_rx = state.bus.subscribe();
    let worker = run(
        state.store.clone(),
        state.bus.clone(),
        bus_rx,
        state.auction_config,
    );
    tokio::spawn(worker);
}

async fn run(
    store: StoreHandle,
    bus: BusHandle,
    mut bus_rx: broadcast::Receiver<Arc<DecodedEvent>>,
    config: AuctionConfig,
) {
    let mut scheduler = DeadlineScheduler::default();
    reconcile(&store, &mut scheduler).await;

    loop {
        let now = OffsetDateTime::now_utc();
        tokio::select! {
            received = bus_rx.recv() => match received {
                Ok(event) => handle_event(&mut scheduler, &event),
                Err(RecvError::Lagged(missed)) => {
                    // The missed events may include an
                    // AuctionCreated/AuctionCloseExtended, whose deadline
                    // would go unscheduled; a fresh reconcile is the one
                    // operation that restores exactness.
                    tracing::warn!("the expiry worker lagged the bus by {missed}; reconciling");
                    reconcile(&store, &mut scheduler).await;
                }
                // Every sender dropped: shutting down.
                Err(RecvError::Closed) => return,
            },
            // Nothing scheduled sleeps the cap; any bus event re-derives the
            // wait meanwhile, and far-future deadlines cap at `WAKE_CAP`.
            _ = tokio::time::sleep(scheduler.next_wake(now).unwrap_or(WAKE_CAP)) => {
                let now = OffsetDateTime::now_utc();
                for due in scheduler.due(now) {
                    handle_due(&store, &bus, config, &mut scheduler, due).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use appcore::evaluators::InvariantViolation;
    use uuid::Uuid;
    use wellspring::EvalError;

    fn test_base() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("timestamp should be in range")
    }

    #[test]
    fn a_committed_close_interprets_as_committed() {
        let auction_id = Uuid::new_v4();
        let committed = AuctionClosed {
            auction_id,
            reason: AuctionCloseReason::Expired,
            winner_user_id: None,
            winning_price: None,
        };

        assert_eq!(
            interpret(Ok(Ok(committed.clone()))),
            ExpiryOutcome::Committed(committed)
        );
    }

    #[test]
    fn an_invariant_violation_is_benign() {
        let outcome = Ok(Err(InvariantViolation("Auction is already closed.".into())));

        assert_eq!(interpret(outcome), ExpiryOutcome::Benign);
    }

    #[test]
    fn a_store_fault_interprets_as_retry() {
        let outcome = Err(EvalError::StoreError("connection lost".into()));

        assert_eq!(interpret(outcome), ExpiryOutcome::Retry);
    }

    #[test]
    fn the_reconcile_fold_arms_every_open_auction() {
        let mut scheduler = DeadlineScheduler::default();
        let now = test_base();
        let open = vec![
            OpenAuction {
                auction_id: Uuid::new_v4(),
                closure_time: now + Duration::hours(1),
            },
            OpenAuction {
                auction_id: Uuid::new_v4(),
                closure_time: now + Duration::hours(2),
            },
        ];

        reconcile_open(&mut scheduler, open);

        assert_eq!(scheduler.len(), 2);
        let due = scheduler.due(now + Duration::hours(2));
        assert_eq!(due.len(), 2);
        assert_eq!(
            due.first().map(|due| due.deadline),
            Some(now + Duration::hours(1))
        );
    }

    #[test]
    fn the_reconcile_fold_replaces_an_earlier_deadline_with_the_store_derived_one() {
        let mut scheduler = DeadlineScheduler::default();
        let now = test_base();
        let auction_id = Uuid::new_v4();
        // A stale opportunity already scheduled from an earlier bus event.
        scheduler.schedule(auction_id, now + Duration::hours(1));

        reconcile_open(
            &mut scheduler,
            vec![OpenAuction {
                auction_id,
                closure_time: now + Duration::hours(2),
            }],
        );

        assert_eq!(scheduler.len(), 1);
        // The earlier deadline no longer fires; the store-derived one does.
        assert!(scheduler.due(now + Duration::hours(1)).is_empty());
        assert_eq!(
            scheduler.due(now + Duration::hours(2)),
            vec![Due {
                auction_id,
                deadline: now + Duration::hours(2)
            }]
        );
    }
}
