use appcore::events::DecodedEvent;
use std::sync::Arc;
use tokio::sync::broadcast;

// Generous against emit bursts and slow subscribers, tiny in memory.
pub const BUS_CAPACITY: usize = 1024;

// Carrying the events as Arc keeps .NET's reference semantics: ring slots
// are pointer-sized and recv increments a refcount instead of deep-copying,
// so a generous capacity does not scale the channel's peak memory with the
// payload size.
#[derive(Clone)]
pub struct BusHandle(broadcast::Sender<Arc<DecodedEvent>>);

impl BusHandle {
    pub fn new() -> Self {
        Self(broadcast::channel(BUS_CAPACITY).0)
    }

    // Lag behavior is only observable with a capacity that fits a test.
    #[cfg(test)]
    fn with_capacity(capacity: usize) -> Self {
        Self(broadcast::channel(capacity).0)
    }

    pub fn notify(&self, event: DecodedEvent) {
        // The only send failure is "no receivers"; emitting to nobody must be
        // a silent no-op, not an error.
        let _ = self.0.send(Arc::new(event));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<DecodedEvent>> {
        self.0.subscribe()
    }
}

impl Default for BusHandle {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use appcore::events::AuctionCancelled;
    use tokio::sync::broadcast::error::RecvError;
    use uuid::Uuid;

    fn cancelled(auction_id: Uuid) -> DecodedEvent {
        DecodedEvent::AuctionCancelled(AuctionCancelled { auction_id })
    }

    fn next_auction_id(received: Result<Arc<DecodedEvent>, RecvError>) -> Uuid {
        match received.expect("event should arrive").as_ref() {
            DecodedEvent::AuctionCancelled(event) => event.auction_id,
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[tokio::test]
    async fn notify_without_subscribers_is_a_no_op() {
        let bus = BusHandle::new();
        bus.notify(cancelled(Uuid::new_v4()));
    }

    #[tokio::test]
    async fn late_subscribers_never_see_pre_subscription_events() {
        let bus = BusHandle::new();
        let before = Uuid::new_v4();
        bus.notify(cancelled(before));

        let mut receiver = bus.subscribe();
        let after = Uuid::new_v4();
        bus.notify(cancelled(after));

        assert_eq!(next_auction_id(receiver.recv().await), after);
    }

    #[tokio::test]
    async fn events_fan_out_to_all_subscribers_in_emit_order() {
        let bus = BusHandle::new();
        let mut first = bus.subscribe();
        let mut second = bus.subscribe();
        let ids = [
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        ];

        for (n, id) in ids.iter().enumerate() {
            bus.notify(cancelled(*id));
            assert_eq!(next_auction_id(first.recv().await), *id, "first {n}");
            assert_eq!(next_auction_id(second.recv().await), *id, "second {n}");
        }
    }

    #[tokio::test]
    async fn an_over_capacity_receiver_surfaces_lagged() {
        let bus = BusHandle::with_capacity(2);
        let mut receiver = bus.subscribe();
        let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];

        for id in ids {
            bus.notify(cancelled(id));
        }

        assert!(matches!(receiver.recv().await, Err(RecvError::Lagged(1))));
        assert_eq!(next_auction_id(receiver.recv().await), ids[1]);
        assert_eq!(next_auction_id(receiver.recv().await), ids[2]);
    }

    // AppState is cloned per request, so every emission flows through a
    // `BusHandle` clone; the clone must share the channel or emissions
    // would silently become no-ops.
    #[tokio::test]
    async fn a_cloned_handle_shares_the_channel() {
        let bus = BusHandle::new();
        let mut receiver = bus.subscribe();
        let clone = bus.clone();
        let via_original = Uuid::new_v4();
        let via_clone = Uuid::new_v4();

        bus.notify(cancelled(via_original));
        clone.notify(cancelled(via_clone));
        assert_eq!(next_auction_id(receiver.recv().await), via_original);
        assert_eq!(next_auction_id(receiver.recv().await), via_clone);
    }

    #[tokio::test]
    async fn a_lagged_receiver_does_not_disturb_a_current_one() {
        let bus = BusHandle::with_capacity(1);
        let mut lagging = bus.subscribe();
        let mut current = bus.subscribe();
        let ids = [
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        ];

        // The current receiver drains as it goes; the lagging one never
        // reads, so the 1-cap channel drops events from under it alone.
        bus.notify(cancelled(ids[0]));
        assert_eq!(next_auction_id(current.recv().await), ids[0]);
        bus.notify(cancelled(ids[1]));
        assert_eq!(next_auction_id(current.recv().await), ids[1]);
        bus.notify(cancelled(ids[2]));
        assert_eq!(next_auction_id(current.recv().await), ids[2]);

        assert!(matches!(lagging.recv().await, Err(RecvError::Lagged(2))));
        assert_eq!(next_auction_id(lagging.recv().await), ids[2]);

        // Recovery is per receiver: both see the next event, however far
        // the other was behind.
        bus.notify(cancelled(ids[3]));
        assert_eq!(next_auction_id(lagging.recv().await), ids[3]);
        assert_eq!(next_auction_id(current.recv().await), ids[3]);
    }

    #[tokio::test]
    async fn recv_is_closed_after_the_last_sender_drops() {
        let mut receiver = {
            let bus = BusHandle::new();
            bus.subscribe()
        };

        match receiver.recv().await {
            Err(RecvError::Closed) => {}
            other => panic!("expected closed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dropping_a_subscriber_does_not_disturb_the_others() {
        let bus = BusHandle::new();
        let mut first = bus.subscribe();
        let second = bus.subscribe();
        let dropped = Uuid::new_v4();
        let kept = Uuid::new_v4();
        bus.notify(cancelled(dropped));

        drop(second);

        bus.notify(cancelled(kept));
        assert_eq!(next_auction_id(first.recv().await), dropped);
        assert_eq!(next_auction_id(first.recv().await), kept);
    }
}
