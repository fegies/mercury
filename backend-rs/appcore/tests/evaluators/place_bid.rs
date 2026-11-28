use uuid::Uuid;

use wellspring::DecisionResult;

use appcore::config::AuctionConfig;
use appcore::evaluators::{AuctionDecision, PlaceBid};
use appcore::{AuctionCloseReason, BidPlaced};

use super::row;
use crate::infrastructure::{auction_created, dec, fold_rows, test_now};

fn increment() -> AuctionConfig {
    AuctionConfig::default()
}

fn bid(auction_id: Uuid, bidder_id: Uuid, maximum: rust_decimal::Decimal) -> BidPlaced {
    BidPlaced {
        auction_id,
        bidder_id,
        maximum_amount: maximum,
        timestamp: test_now(),
    }
}

fn created(auction_id: Uuid) -> appcore::AuctionCreated {
    appcore::AuctionCreated {
        is_published: Some(true),
        ..auction_created(auction_id)
    }
}

fn first_bid_input(auction_id: Uuid, bidder_id: Uuid, maximum: rust_decimal::Decimal) -> BidPlaced {
    BidPlaced {
        auction_id,
        bidder_id,
        maximum_amount: maximum,
        timestamp: test_now(),
    }
}

#[test]
fn step_first_bid_appends_and_floors_at_minimum_price() {
    let auction_id = Uuid::new_v4();
    let bidder = Uuid::new_v4();
    let input = first_bid_input(auction_id, bidder, dec(2500));
    let evaluator = PlaceBid::new(input.clone(), increment());

    let DecisionResult::Accept { output, .. } =
        evaluator.decide(fold_rows(&[row(&created(auction_id), 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    assert_eq!(output.current_bid, dec(1000));
    assert_eq!(output.my_highest, Some(dec(2500)));
    assert!(output.is_highest_bidder);
}

#[test]
fn step_bid_at_or_below_current_price_throws() {
    let auction_id = Uuid::new_v4();
    let bidder = Uuid::new_v4();
    let evaluator = PlaceBid::new(first_bid_input(auction_id, bidder, dec(1000)), increment());

    let context = fold_rows(&[
        row(&created(auction_id), 1),
        row(&bid(auction_id, Uuid::new_v4(), dec(10000)), 2),
    ])
    .unwrap();

    let DecisionResult::Reject(reason) = evaluator.decide(context, &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Bid must exceed the current price.");
}

#[test]
fn step_outbid_existing_higher_max_raises_price_to_leader_plus_increment() {
    let auction_id = Uuid::new_v4();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let c = Uuid::new_v4();
    let evaluator = PlaceBid::new(first_bid_input(auction_id, c, dec(12000)), increment());

    let DecisionResult::Accept { output, .. } = evaluator.decide(
        fold_rows(&[
            row(&created(auction_id), 1),
            row(&bid(auction_id, a, dec(10000)), 2),
            row(&bid(auction_id, b, dec(5000)), 3),
        ])
        .unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };

    assert_eq!(output.current_bid, dec(10050));
    assert!(output.is_highest_bidder);
    assert_eq!(output.my_highest, Some(dec(12000)));
}

#[test]
fn step_raise_own_max_behind_leader_raises_price_but_not_leader() {
    let auction_id = Uuid::new_v4();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let evaluator = PlaceBid::new(first_bid_input(auction_id, b, dec(9000)), increment());

    let DecisionResult::Accept { output, .. } = evaluator.decide(
        fold_rows(&[
            row(&created(auction_id), 1),
            row(&bid(auction_id, a, dec(10000)), 2),
            row(&bid(auction_id, b, dec(5000)), 3),
        ])
        .unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };

    assert_eq!(output.current_bid, dec(9050));
    assert!(!output.is_highest_bidder);
    assert_eq!(output.my_highest, Some(dec(9000)));
}

#[test]
fn step_equal_max_preserves_earlier_bidder_as_highest() {
    let auction_id = Uuid::new_v4();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let evaluator = PlaceBid::new(first_bid_input(auction_id, b, dec(10000)), increment());

    let DecisionResult::Accept { output, .. } = evaluator.decide(
        fold_rows(&[
            row(&created(auction_id), 1),
            row(&bid(auction_id, a, dec(10000)), 2),
        ])
        .unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };

    assert_eq!(output.current_bid, dec(10050));
    assert!(!output.is_highest_bidder);
}

#[test]
fn step_closed_auction_throws() {
    let auction_id = Uuid::new_v4();
    let closed_event = appcore::AuctionClosed {
        auction_id,
        reason: AuctionCloseReason::Manual,
        winner_user_id: Some(Uuid::new_v4()),
        winning_price: Some(dec(1000)),
    };
    let evaluator = PlaceBid::new(
        first_bid_input(auction_id, Uuid::new_v4(), dec(2500)),
        increment(),
    );

    let context = fold_rows(&[row(&created(auction_id), 1), row(&closed_event, 2)]).unwrap();

    let DecisionResult::Reject(reason) = evaluator.decide(context, &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Cannot bid on a closed auction.");
}

#[test]
fn step_unpublished_auction_throws() {
    let auction_id = Uuid::new_v4();
    let created_event = appcore::AuctionCreated {
        is_published: Some(false),
        ..auction_created(auction_id)
    };
    let evaluator = PlaceBid::new(
        first_bid_input(auction_id, Uuid::new_v4(), dec(2500)),
        increment(),
    );

    let DecisionResult::Reject(reason) =
        evaluator.decide(fold_rows(&[row(&created_event, 1)]).unwrap(), &[])
    else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Cannot bid on an unpublished auction.");
}

#[test]
fn step_nonexistent_auction_throws() {
    let evaluator = PlaceBid::new(
        first_bid_input(Uuid::new_v4(), Uuid::new_v4(), dec(2500)),
        increment(),
    );

    let DecisionResult::Reject(reason) = evaluator.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction does not exist.");
}

#[test]
fn step_third_bidder_raises_into_top_two_raises_price() {
    let auction_id = Uuid::new_v4();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let c = Uuid::new_v4();
    let evaluator = PlaceBid::new(first_bid_input(auction_id, c, dec(9500)), increment());

    let DecisionResult::Accept { output, .. } = evaluator.decide(
        fold_rows(&[
            row(&created(auction_id), 1),
            row(&bid(auction_id, a, dec(10000)), 2),
            row(&bid(auction_id, b, dec(9000)), 3),
            row(&bid(auction_id, c, dec(8000)), 4),
        ])
        .unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };

    assert_eq!(output.current_bid, dec(9550));
    assert!(!output.is_highest_bidder);
    assert_eq!(output.my_highest, Some(dec(9500)));
}

#[test]
fn step_leader_raises_own_max_price_unchanged() {
    let auction_id = Uuid::new_v4();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let evaluator = PlaceBid::new(first_bid_input(auction_id, a, dec(12000)), increment());

    let DecisionResult::Accept { output, .. } = evaluator.decide(
        fold_rows(&[
            row(&created(auction_id), 1),
            row(&bid(auction_id, a, dec(10000)), 2),
            row(&bid(auction_id, b, dec(9000)), 3),
        ])
        .unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };

    assert_eq!(output.current_bid, dec(9050));
    assert!(output.is_highest_bidder);
    assert_eq!(output.my_highest, Some(dec(12000)));
}
