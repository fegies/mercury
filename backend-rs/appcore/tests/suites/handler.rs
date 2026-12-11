use uuid::Uuid;

use wellspring::{Decision, DecisionResult, evaluate_event_async};

use appcore::evaluators::{
    AuctionDecision, AuctionDecisionResult, InvariantViolation, evaluate_auction,
};
use appcore::{
    AUCTION_EVENT_TYPES, AUCTION_UPDATED, AuctionCloseReason, AuctionClosed, AuctionCreated,
    AuctionSelector, AuctionState,
};

use crate::infrastructure::{InMemoryEventStore, StoredRow, auction_created, closed};

struct EchoDecision {
    input: AuctionClosed,
}

impl AuctionDecision for EchoDecision {
    type TEvent = AuctionClosed;
    type Output = ();

    fn input_auction_id(&self) -> Uuid {
        self.input.auction_id
    }

    fn decide(
        &self,
        _state: AuctionState,
        _selectors: &[AuctionSelector],
    ) -> AuctionDecisionResult<Self> {
        DecisionResult::Accept {
            output: (),
            events: [self.input.clone()],
        }
    }
}

#[derive(Debug, Default)]
struct RowCount(usize);

impl wellspring::Aggregate for RowCount {
    fn seed() -> Self {
        Self(0)
    }

    fn include_event<'de, D: serde::Deserializer<'de>>(
        &mut self,
        _insertion_time: time::OffsetDateTime,
        _event_type: &str,
        _event_payload: D,
    ) -> Result<(), D::Error>
    where
        D::Error: core::error::Error + Send + Sync + 'static,
    {
        self.0 += 1;
        Ok(())
    }
}

struct ExpandingDecision {
    input: AuctionCreated,
}

impl Decision<RowCount> for ExpandingDecision {
    type Output = Uuid;
    type TNewEvent = AuctionCreated;
    type TErr = InvariantViolation;
    type TSelector<'s> = AuctionSelector;
    type TNewEvents<'s> = [AuctionCreated; 1];
    type TSelectors<'s> = [AuctionSelector; 1];

    fn initial_selector(&self) -> impl IntoIterator<Item = Self::TSelector<'_>> {
        [AuctionSelector::new(
            self.input.auction_id,
            &[AUCTION_UPDATED],
        )]
    }

    fn decide<'s>(
        &'s self,
        rows: RowCount,
        _selectors: &[Self::TSelector<'s>],
    ) -> DecisionResult<Self::Output, Self::TNewEvents<'s>, Self::TErr, Self::TSelectors<'s>> {
        if rows.0 == 0 {
            return DecisionResult::NeedMoreData {
                selectors: [AuctionSelector::new(
                    self.input.auction_id,
                    AUCTION_EVENT_TYPES,
                )],
            };
        }
        DecisionResult::Accept {
            output: self.input.auction_id,
            events: [self.input.clone()],
        }
    }
}

#[tokio::test]
async fn execute_retries_on_conflict_and_converges_with_fresh_context() {
    let auction_id = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.inject_once(&closed(auction_id, AuctionCloseReason::Manual));

    let decision = EchoDecision {
        input: closed(auction_id, AuctionCloseReason::Manual),
    };
    let result = evaluate_auction(decision, &mut store).await;

    assert_eq!(result.unwrap().unwrap(), ());
    assert_eq!(store.events().len(), 2);
}

#[tokio::test]
async fn execute_expands_scope_until_decision_completes() {
    let auction_id = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&auction_created(auction_id), 1)]);

    let decision = ExpandingDecision {
        input: auction_created(auction_id),
    };
    let result = evaluate_event_async(decision, &mut store).await;

    assert_eq!(result.unwrap().unwrap(), auction_id);
    assert_eq!(store.events().len(), 2);
}
