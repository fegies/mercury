use uuid::Uuid;

use wellspring::DecisionResult;

use appcore::evaluators::{AuctionDecision, RemoveImages};
use appcore::{AuctionCloseReason, AuctionImageRef, AuctionImagesAdded, AuctionImagesRemoved};

use super::row;
use crate::infrastructure::{auction_created, closed, fold_rows};

fn added_images(auction_id: Uuid, image_ids: &[Uuid]) -> AuctionImagesAdded {
    AuctionImagesAdded {
        auction_id,
        images: image_ids
            .iter()
            .map(|id| AuctionImageRef {
                id: *id,
                file_path: "/img/1.jpg".into(),
                hash: "abc".into(),
            })
            .collect(),
    }
}

#[test]
fn remove_images_open_auction_returns_true() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let image_ids: Vec<_> = (0..2).map(|_| Uuid::new_v4()).collect();
    let added_event = added_images(auction_id, &image_ids);
    let evaluator = RemoveImages::new(AuctionImagesRemoved {
        auction_id,
        image_ids: vec![image_ids[0]],
    });

    let DecisionResult::Accept { .. } = evaluator.decide(
        fold_rows(&[row(&base_event, 1), row(&added_event, 2)]).unwrap(),
        &[],
    ) else {
        panic!("expected accept");
    };
}

#[test]
fn remove_images_closed_auction_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let image_id = Uuid::new_v4();
    let added_event = added_images(auction_id, &[image_id]);
    let closed_event = closed(auction_id, AuctionCloseReason::Manual);
    let evaluator = RemoveImages::new(AuctionImagesRemoved {
        auction_id,
        image_ids: vec![image_id],
    });

    let DecisionResult::Reject(reason) = evaluator.decide(
        fold_rows(&[
            row(&base_event, 1),
            row(&added_event, 2),
            row(&closed_event, 3),
        ])
        .unwrap(),
        &[],
    ) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Cannot remove images from a closed auction.");
}

#[test]
fn remove_images_nonexistent_image_throws_invariant_violation() {
    let auction_id = Uuid::new_v4();
    let base_event = auction_created(auction_id);
    let evaluator = RemoveImages::new(AuctionImagesRemoved {
        auction_id,
        image_ids: vec![Uuid::new_v4()],
    });

    let DecisionResult::Reject(reason) =
        evaluator.decide(fold_rows(&[row(&base_event, 1)]).unwrap(), &[])
    else {
        panic!("expected reject");
    };

    assert!(reason.0.contains("does not exist"));
}

#[test]
fn remove_images_nonexistent_auction_throws_invariant_violation() {
    let evaluator = RemoveImages::new(AuctionImagesRemoved {
        auction_id: Uuid::new_v4(),
        image_ids: vec![Uuid::new_v4()],
    });

    let DecisionResult::Reject(reason) = evaluator.decide(fold_rows(&[]).unwrap(), &[]) else {
        panic!("expected reject");
    };

    assert_eq!(reason.0, "Auction does not exist.");
}
