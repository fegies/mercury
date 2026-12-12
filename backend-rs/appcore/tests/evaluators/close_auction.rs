use uuid::Uuid;

use wellspring::DecisionResult;

use appcore::config::AuctionConfig;
use appcore::evaluators::{AuctionDecision, CloseAuction};
use appcore::{AuctionCloseReason, AuctionClosed};

use super::row;
use crate::infrastructure::{auction_created, closed, dec, fold_rows};

fn evaluator() -> CloseAuction {
    CloseAuction::new(
        AuctionClosed {
            auction_id: Uuid::nil(),
            reason: AuctionCloseReason::Manual,
            winner_user_id: None,
            winning_price: None,
        },
        AuctionConfig::default(),
    )
}

fn evaluator_for(auction_id: Uuid) -> CloseAuction {
    CloseAuction::new(
        AuctionClosed {
            auction_id,
            reason: AuctionCloseReason::Manual,
            winner_user_id: None,
            winning_price: None,
        },
        AuctionConfig::default(),
    )
}

#[test]
fn close_open_auction_returns_true() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = evaluator_for(auction_id);

    let DecisionResult::Accept { output, .. } =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    assert_eq!(output.winner_user_id, None);
    assert_eq!(output.winning_price, None);
    assert_eq!(output.reason, AuctionCloseReason::Manual);
    assert_eq!(output.auction_id, auction_id);
}

#[test]
fn close_already_closed_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let closed_event = closed(auction_id, AuctionCloseReason::Manual);
    let evaluator = CloseAuction::new(
        AuctionClosed {
            auction_id,
            reason: AuctionCloseReason::Expired,
            winner_user_id: None,
            winning_price: None,
        },
        AuctionConfig::default(),
    );

    let DecisionResult::Reject(reason) = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&closed_event, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction is already closed.");
}

#[test]
fn close_nonexistent_auction_throws_invariant_violation() {
    let evaluator = evaluator();

    let DecisionResult::Reject(reason) = evaluator.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction does not exist.");
}

#[test]
fn close_emits_correct_reason() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = evaluator_for(auction_id);

    let DecisionResult::Accept { events, .. } =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    let events: Vec<_> = events.into_iter().collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].reason, AuctionCloseReason::Manual);
}

fn bid(auction_id: Uuid, bidder_id: Uuid, maximum: rust_decimal::Decimal) -> appcore::BidPlaced {
    appcore::BidPlaced {
        auction_id,
        bidder_id,
        maximum_amount: maximum,
        timestamp: crate::infrastructure::test_now(),
    }
}

#[test]
fn close_with_bids_records_winner_and_winning_price() {
    let auction_id = Uuid::new_v4();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = evaluator_for(auction_id);

    let DecisionResult::Accept { output, events } = evaluator.decide(
        fold_rows(&[
            row(&base_event, 1),
            row(&bid(auction_id, a, dec(10000)), 2),
            row(&bid(auction_id, b, dec(6000)), 3),
        ])
        .unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };

    assert_eq!(
        output,
        AuctionClosed {
            auction_id,
            reason: AuctionCloseReason::Manual,
            winner_user_id: Some(a),
            winning_price: Some(dec(6050)),
        }
    );

    let events: Vec<_> = events.into_iter().collect();
    // The output the caller sees must be the event the store receives.
    assert_eq!(events[0], output);
    assert_eq!(events[0].winner_user_id, Some(a));
    assert_eq!(events[0].winning_price, Some(dec(6050)));
}

#[test]
fn close_no_bids_records_no_winner() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = evaluator_for(auction_id);

    let DecisionResult::Accept { output, events } =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    assert_eq!(
        output,
        AuctionClosed {
            auction_id,
            reason: AuctionCloseReason::Manual,
            winner_user_id: None,
            winning_price: None,
        }
    );

    let events: Vec<_> = events.into_iter().collect();
    // The output the caller sees must be the event the store receives.
    assert_eq!(events[0], output);
    assert_eq!(events[0].winner_user_id, None);
    assert_eq!(events[0].winning_price, None);
}

#[test]
fn close_expired_commits_the_same_winner_and_price_as_manual() {
    let auction_id = Uuid::new_v4();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = CloseAuction::new(
        AuctionClosed {
            auction_id,
            reason: AuctionCloseReason::Expired,
            winner_user_id: None,
            winning_price: None,
        },
        AuctionConfig::default(),
    );

    let DecisionResult::Accept { output, events } = evaluator.decide(
        fold_rows(&[
            row(&base_event, 1),
            row(&bid(auction_id, a, dec(10000)), 2),
            row(&bid(auction_id, b, dec(6000)), 3),
        ])
        .unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };

    assert_eq!(
        output,
        AuctionClosed {
            auction_id,
            reason: AuctionCloseReason::Expired,
            winner_user_id: Some(a),
            winning_price: Some(dec(6050)),
        }
    );

    let events: Vec<_> = events.into_iter().collect();
    // The output the caller sees must be the event the store receives.
    assert_eq!(events[0], output);
    assert_eq!(events[0].reason, AuctionCloseReason::Expired);
}

#[test]
fn close_expired_on_already_closed_auction_is_rejected() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let closed_event = closed(auction_id, AuctionCloseReason::Expired);
    let evaluator = CloseAuction::new(
        AuctionClosed {
            auction_id,
            reason: AuctionCloseReason::Expired,
            winner_user_id: None,
            winning_price: None,
        },
        AuctionConfig::default(),
    );

    let DecisionResult::Reject(reason) = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&closed_event, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction is already closed.");
}

#[test]
fn close_manual_on_already_expired_auction_is_rejected() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let closed_event = closed(auction_id, AuctionCloseReason::Expired);
    let evaluator = evaluator_for(auction_id);

    let DecisionResult::Reject(reason) = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&closed_event, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction is already closed.");
}
