use uuid::Uuid;

use wellspring::DecisionResult;

use appcore::evaluators::{AuctionDecision, ExtendAuctionClose};
use appcore::{AuctionCloseExtended, AuctionCloseReason};

use super::row;
use crate::infrastructure::{auction_created, closed, days_from_now, fold_rows, test_now};

#[test]
fn extend_open_auction_returns_true() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = ExtendAuctionClose::new(
        AuctionCloseExtended {
            auction_id,
            new_closure_time: days_from_now(14),
        },
        test_now(),
    );

    let DecisionResult::Accept { .. } =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };
}

#[test]
fn extend_emits_event_with_new_closure_time() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let new_closure_time = days_from_now(14);
    let evaluator = ExtendAuctionClose::new(
        AuctionCloseExtended {
            auction_id,
            new_closure_time,
        },
        test_now(),
    );

    let DecisionResult::Accept { events, .. } =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    let events: Vec<_> = events.into_iter().collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].new_closure_time, new_closure_time);
}

#[test]
fn extend_after_previous_extension_allows_further_extension() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let first_extension = AuctionCloseExtended {
        auction_id,
        new_closure_time: days_from_now(14),
    };
    let evaluator = ExtendAuctionClose::new(
        AuctionCloseExtended {
            auction_id,
            new_closure_time: days_from_now(21),
        },
        test_now(),
    );

    let DecisionResult::Accept { .. } = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&first_extension, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };
}

#[test]
fn extend_closer_in_time_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = ExtendAuctionClose::new(
        AuctionCloseExtended {
            auction_id,
            new_closure_time: days_from_now(3),
        },
        test_now(),
    );

    let DecisionResult::Reject(reason) =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Closure time can only be extended.");
}

#[test]
fn extend_unchanged_closure_time_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let closure_time = days_from_now(7);
    let base_event = appcore::AuctionCreated {
        closure_time,
        ..auction_created(auction_id)
    };
    let evaluator = ExtendAuctionClose::new(
        AuctionCloseExtended {
            auction_id,
            new_closure_time: closure_time,
        },
        test_now(),
    );

    let DecisionResult::Reject(reason) =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Closure time can only be extended.");
}

#[test]
fn extend_past_closure_time_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = ExtendAuctionClose::new(
        AuctionCloseExtended {
            auction_id,
            new_closure_time: days_from_now(-1),
        },
        test_now(),
    );

    let DecisionResult::Reject(reason) =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Closure time must be in the future.");
}

#[test]
fn extend_closed_auction_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let closed_event = closed(auction_id, AuctionCloseReason::Manual);
    let evaluator = ExtendAuctionClose::new(
        AuctionCloseExtended {
            auction_id,
            new_closure_time: days_from_now(14),
        },
        test_now(),
    );

    let DecisionResult::Reject(reason) = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&closed_event, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Cannot extend a closed auction.");
}

#[test]
fn extend_nonexistent_auction_throws_invariant_violation() {
    let evaluator = ExtendAuctionClose::new(
        AuctionCloseExtended {
            auction_id: Uuid::new_v4(),
            new_closure_time: days_from_now(14),
        },
        test_now(),
    );

    let DecisionResult::Reject(reason) = evaluator.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction does not exist.");
}
