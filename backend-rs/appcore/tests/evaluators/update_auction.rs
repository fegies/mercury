use uuid::Uuid;

use wellspring::DecisionResult;

use appcore::AuctionUpdated;
use appcore::evaluators::{AuctionDecision, UpdateAuction};

use super::row;
use crate::infrastructure::{auction_created, dec, fold_rows};

#[test]
fn update_open_auction_returns_true() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = UpdateAuction::new(AuctionUpdated {
        auction_id,
        title: Some("Updated Title".into()),
        ..Default::default()
    });

    let DecisionResult::Accept { .. } =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };
}

#[test]
fn update_closed_auction_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let closed_event = appcore::AuctionClosed {
        auction_id,
        reason: appcore::AuctionCloseReason::Manual,
        winner_user_id: None,
        winning_price: None,
    };
    let evaluator = UpdateAuction::new(AuctionUpdated {
        auction_id,
        title: Some("Updated Title".into()),
        ..Default::default()
    });

    let DecisionResult::Reject(reason) = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&closed_event, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Cannot update a closed auction.");
}

#[test]
fn update_closed_auction_publish_only_succeeds() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let closed_event = appcore::AuctionClosed {
        auction_id,
        reason: appcore::AuctionCloseReason::Manual,
        winner_user_id: None,
        winning_price: None,
    };
    let input = AuctionUpdated {
        auction_id,
        is_published: Some(false),
        ..Default::default()
    };
    let evaluator = UpdateAuction::new(input.clone());

    let DecisionResult::Accept { events, .. } = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&closed_event, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };

    let events: Vec<_> = events.into_iter().collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].is_published, Some(false));
    assert_eq!(events[0].title, None);
    assert_eq!(events[0].description, None);
    assert_eq!(events[0].minimum_price, None);
    assert_eq!(events[0], input);
}

#[test]
fn update_closed_auction_republish_succeeds() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let closed_event = appcore::AuctionClosed {
        auction_id,
        reason: appcore::AuctionCloseReason::Expired,
        winner_user_id: None,
        winning_price: None,
    };
    let evaluator = UpdateAuction::new(AuctionUpdated {
        auction_id,
        is_published: Some(true),
        ..Default::default()
    });

    let DecisionResult::Accept { .. } = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&closed_event, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };
}

#[test]
fn update_nonexistent_auction_throws_invariant_violation() {
    let evaluator = UpdateAuction::new(AuctionUpdated {
        auction_id: Uuid::new_v4(),
        title: Some("Updated Title".into()),
        ..Default::default()
    });

    let DecisionResult::Reject(reason) = evaluator.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction does not exist.");
}

#[test]
fn update_empty_title_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = UpdateAuction::new(AuctionUpdated {
        auction_id,
        title: Some(String::new()),
        ..Default::default()
    });

    let DecisionResult::Reject(reason) =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Title must be non-empty.");
}

#[test]
fn update_negative_price_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = UpdateAuction::new(AuctionUpdated {
        auction_id,
        minimum_price: Some(dec(-500)),
        ..Default::default()
    });

    let DecisionResult::Reject(reason) =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Minimum price must be non-negative.");
}

#[test]
fn update_only_changed_fields_emits_minimal_event() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let input = AuctionUpdated {
        auction_id,
        title: Some("Only Title Changed".into()),
        ..Default::default()
    };
    let evaluator = UpdateAuction::new(input.clone());

    let DecisionResult::Accept { events, .. } =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };

    let events: Vec<_> = events.into_iter().collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0], input);
    assert_eq!(events[0].title.as_deref(), Some("Only Title Changed"));
    assert_eq!(events[0].description, None);
    assert_eq!(events[0].minimum_price, None);
}
