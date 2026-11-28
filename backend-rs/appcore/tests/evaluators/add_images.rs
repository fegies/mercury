use uuid::Uuid;

use wellspring::DecisionResult;

use appcore::evaluators::{AddImages, AuctionDecision};
use appcore::{AuctionCloseReason, AuctionImagesAdded};

use super::{image, row};
use crate::infrastructure::{auction_created, closed, fold_rows};

fn images_event(auction_id: Uuid) -> AuctionImagesAdded {
    AuctionImagesAdded {
        auction_id,
        images: vec![image("/img/1.jpg", "abc"), image("/img/2.jpg", "def")],
    }
}

#[test]
fn add_images_open_auction_returns_true() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = AddImages::new(images_event(auction_id));

    let DecisionResult::Accept { .. } =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected accept");
    };
}

#[test]
fn add_images_closed_auction_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let closed_event = closed(auction_id, AuctionCloseReason::Manual);
    let evaluator = AddImages::new(images_event(auction_id));

    let DecisionResult::Reject(reason) = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&closed_event, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Cannot add images to a closed auction.");
}

#[test]
fn add_images_nonexistent_auction_throws_invariant_violation() {
    let evaluator = AddImages::new(images_event(Uuid::new_v4()));

    let DecisionResult::Reject(reason) = evaluator.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction does not exist.");
}

#[test]
fn add_images_empty_list_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = AddImages::new(AuctionImagesAdded {
        auction_id,
        images: Vec::new(),
    });

    let DecisionResult::Reject(reason) =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Must provide at least one image.");
}
