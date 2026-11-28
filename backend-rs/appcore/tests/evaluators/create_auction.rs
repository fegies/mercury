use uuid::Uuid;

use wellspring::DecisionResult;

use appcore::AuctionCreated;
use appcore::evaluators::{AuctionDecision, CreateAuction};

use super::row;
use crate::infrastructure::{auction_created, days_from_now, dec, fold_rows, test_now};

fn valid_input(auction_id: Uuid) -> AuctionCreated {
    auction_created(auction_id)
}

#[test]
fn create_valid_auction_returns_auction_id() {
    let auction_id = Uuid::new_v4();
    let input = valid_input(auction_id);
    let decision = CreateAuction::new(input.clone(), test_now());

    let DecisionResult::Accept { output, .. } = decision.decide(fold_rows(&[]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    assert_eq!(auction_id, output);
}

#[test]
fn create_empty_title_throws_invariant_violation() {
    let input = AuctionCreated {
        title: String::new(),
        ..auction_created(Uuid::new_v4())
    };
    let decision = CreateAuction::new(input, test_now());

    let DecisionResult::Reject(reason) = decision.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Title must be non-empty.");
}

#[test]
fn create_negative_price_throws_invariant_violation() {
    let input = AuctionCreated {
        minimum_price: dec(-500),
        ..auction_created(Uuid::new_v4())
    };
    let decision = CreateAuction::new(input, test_now());

    let DecisionResult::Reject(reason) = decision.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Minimum price must be non-negative.");
}

#[test]
fn create_past_closure_time_throws_invariant_violation() {
    let input = AuctionCreated {
        closure_time: days_from_now(-1),
        ..auction_created(Uuid::new_v4())
    };
    let decision = CreateAuction::new(input, test_now());

    let DecisionResult::Reject(reason) = decision.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Closure time must be in the future.");
}

#[test]
fn create_duplicate_auction_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let existing = auction_created(auction_id);
    let duplicate = auction_created(auction_id);
    let decision = CreateAuction::new(duplicate, test_now());

    let DecisionResult::Reject(reason) =
        decision.decide(fold_rows(&[row(&existing, 1)]).unwrap(), &[])
    else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "An auction with this ID already exists.");
}

#[test]
fn create_emits_correct_event() {
    let input = auction_created(Uuid::new_v4());
    let decision = CreateAuction::new(input.clone(), test_now());

    let DecisionResult::Accept { events, .. } = decision.decide(fold_rows(&[]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    let events: Vec<_> = events.into_iter().collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0], input);
}
