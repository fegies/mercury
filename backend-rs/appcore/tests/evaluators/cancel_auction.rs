use uuid::Uuid;

use wellspring::DecisionResult;

use appcore::evaluators::{AuctionDecision, CancelAuction};
use appcore::{AuctionCancelled, AuctionCloseExtended, AuctionCloseReason};

use super::row;
use crate::infrastructure::{auction_created, closed, days_from_now, fold_rows};

fn input(auction_id: Uuid) -> AuctionCancelled {
    AuctionCancelled { auction_id }
}

#[test]
fn cancel_open_auction_returns_true() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = CancelAuction::new(input(auction_id));

    let DecisionResult::Accept { .. } =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };
}

#[test]
fn cancel_emits_cancelled_event() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = CancelAuction::new(input(auction_id));

    let DecisionResult::Accept { events, .. } =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    let events: Vec<_> = events.into_iter().collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].auction_id, auction_id);
}

#[test]
fn cancel_already_closed_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let closed_event = closed(auction_id, AuctionCloseReason::Manual);
    let evaluator = CancelAuction::new(input(auction_id));

    let DecisionResult::Reject(reason) = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&closed_event, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction is already closed.");
}

#[test]
fn cancel_nonexistent_auction_throws_invariant_violation() {
    let evaluator = CancelAuction::new(input(Uuid::new_v4()));

    let DecisionResult::Reject(reason) = evaluator.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction does not exist.");
}

#[test]
fn cancel_pending_extension_does_not_affect_cancellation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let extended = AuctionCloseExtended {
        auction_id,
        new_closure_time: days_from_now(14),
    };
    let evaluator = CancelAuction::new(input(auction_id));

    let DecisionResult::Accept { .. } = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&extended, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };
}
