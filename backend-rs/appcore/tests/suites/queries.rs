use uuid::Uuid;

use wellspring::evaluate_event_async;

use appcore::config::AuctionConfig;
use appcore::evaluators::{ProvisionUser, ProvisionUserInput};
use appcore::queries;
use appcore::{
    AuctionCloseExtended, AuctionCloseReason, AuctionClosed, AuctionImagesAdded, AuctionUpdated,
    USER_UPDATED,
};

use crate::infrastructure::{InMemoryEventStore, StoredRow, dec, test_now, user_created};
use appcore::AuctionImageRef;

fn created_event(auction_id: Uuid, is_published: Option<bool>) -> appcore::AuctionCreated {
    appcore::AuctionCreated {
        title: "Test Auction".into(),
        description: "A description".into(),
        minimum_price: dec(2500),
        closure_time: test_now() + time::Duration::days(14),
        is_published,
        auction_id,
    }
}

fn bid_row(
    auction_id: Uuid,
    bidder_id: Uuid,
    maximum: rust_decimal::Decimal,
    sequence_id: i64,
) -> StoredRow {
    StoredRow::new(
        &appcore::BidPlaced {
            auction_id,
            bidder_id,
            maximum_amount: maximum,
            timestamp: test_now(),
        },
        sequence_id,
    )
}

#[tokio::test]
async fn get_auction_state_returns_empty_for_unknown_id() {
    let mut store = InMemoryEventStore::new();

    let state = queries::auction_state(&mut store, Uuid::new_v4())
        .await
        .unwrap();

    assert_eq!(state.auction_id, Uuid::nil());
}

#[tokio::test]
async fn get_auction_state_reconstructs_from_created_event() {
    let auction_id = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created_event(auction_id, None), 1)]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert_eq!(state.auction_id, auction_id);
    assert_eq!(state.title, "Test Auction");
    assert_eq!(state.description, "A description");
    assert_eq!(state.minimum_price, dec(2500));
    assert!(!state.is_closed);
    assert!(state.images.is_empty());
    assert!(state.is_published);
}

#[tokio::test]
async fn get_auction_state_honours_explicit_unpublished_flag() {
    let auction_id = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created_event(auction_id, Some(false)), 1)]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert!(!state.is_published);
}

#[tokio::test]
async fn get_auction_state_published_flag_incorporates_update() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, Some(false));
    let updated = AuctionUpdated {
        auction_id,
        is_published: Some(true),
        ..Default::default()
    };
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1), StoredRow::new(&updated, 2)]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert!(state.is_published);
}

#[tokio::test]
async fn get_auction_state_incorporates_update() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let updated = AuctionUpdated {
        auction_id,
        title: Some("Updated Title".into()),
        minimum_price: Some(dec(5000)),
        ..Default::default()
    };
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1), StoredRow::new(&updated, 2)]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert_eq!(state.title, "Updated Title");
    assert_eq!(state.description, "A description");
    assert_eq!(state.minimum_price, dec(5000));
}

#[tokio::test]
async fn get_auction_state_incorporates_images_added_and_removed() {
    let auction_id = Uuid::new_v4();
    let image1_id = Uuid::new_v4();
    let image2_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let images_added = AuctionImagesAdded {
        auction_id,
        images: vec![
            AuctionImageRef {
                id: image1_id,
                file_path: "/a.jpg".into(),
                hash: "h1".into(),
            },
            AuctionImageRef {
                id: image2_id,
                file_path: "/b.jpg".into(),
                hash: "h2".into(),
            },
        ],
    };
    let images_removed = appcore::AuctionImagesRemoved {
        auction_id,
        image_ids: vec![image1_id],
    };
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created, 1),
        StoredRow::new(&images_added, 2),
        StoredRow::new(&images_removed, 3),
    ]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert_eq!(state.images.len(), 1);
    assert_eq!(state.images[0].id, image2_id);
}

#[tokio::test]
async fn get_auction_state_incorporates_close_extension() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let extended = AuctionCloseExtended {
        auction_id,
        new_closure_time: test_now() + time::Duration::days(21),
    };
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1), StoredRow::new(&extended, 2)]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert_eq!(state.closure_time, extended.new_closure_time);
}

#[tokio::test]
async fn get_auction_state_incorporates_closed() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let closed = AuctionClosed {
        auction_id,
        reason: AuctionCloseReason::Manual,
        winner_user_id: None,
        winning_price: None,
    };
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1), StoredRow::new(&closed, 2)]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert!(state.is_closed);
    assert!(!state.is_cancelled);
}

#[tokio::test]
async fn get_auction_state_incorporates_cancelled() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let cancelled = appcore::AuctionCancelled { auction_id };
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1), StoredRow::new(&cancelled, 2)]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert!(state.is_closed);
    assert!(state.is_cancelled);
}

#[tokio::test]
async fn get_auction_state_later_close_does_not_reset_cancellation() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let cancelled = appcore::AuctionCancelled { auction_id };
    let closed = AuctionClosed {
        auction_id,
        reason: AuctionCloseReason::Expired,
        winner_user_id: None,
        winning_price: None,
    };
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created, 1),
        StoredRow::new(&cancelled, 2),
        StoredRow::new(&closed, 3),
    ]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert!(state.is_closed);
    assert!(state.is_cancelled);
}

#[tokio::test]
async fn get_auction_state_orders_by_sequence_id() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let update1 = AuctionUpdated {
        auction_id,
        title: Some("First update".into()),
        ..Default::default()
    };
    let update2 = AuctionUpdated {
        auction_id,
        title: Some("Second update".into()),
        ..Default::default()
    };
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created, 1),
        StoredRow::new(&update1, 2),
        StoredRow::new(&update2, 3),
    ]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert_eq!(state.title, "Second update");
}

#[tokio::test]
async fn get_auction_state_reverse_sequence_id_produces_different_result() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let update1 = AuctionUpdated {
        auction_id,
        title: Some("First update".into()),
        ..Default::default()
    };
    let update2 = AuctionUpdated {
        auction_id,
        title: Some("Second update".into()),
        ..Default::default()
    };
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created, 1),
        StoredRow::new(&update2, 2),
        StoredRow::new(&update1, 3),
    ]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert_eq!(state.title, "First update");
}

#[tokio::test]
async fn get_auction_state_ignores_events_for_other_auctions() {
    let auction_id = Uuid::new_v4();
    let other_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let other_created = created_event(other_id, None);
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created, 1),
        StoredRow::new(&other_created, 2),
    ]);

    let state = queries::auction_state(&mut store, auction_id)
        .await
        .unwrap();

    assert_eq!(state.auction_id, auction_id);
    assert_eq!(state.title, "Test Auction");
}

#[tokio::test]
async fn get_auction_summary_returns_null_for_unknown_id() {
    let mut store = InMemoryEventStore::new();

    let summary =
        queries::auction_summary(&mut store, AuctionConfig::default(), Uuid::new_v4(), None)
            .await
            .unwrap();

    assert!(summary.is_none());
}

#[tokio::test]
async fn get_auction_summary_cancelled_auction_is_cancelled_true() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let cancelled = appcore::AuctionCancelled { auction_id };
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1), StoredRow::new(&cancelled, 2)]);

    let summary = queries::auction_summary(&mut store, AuctionConfig::default(), auction_id, None)
        .await
        .unwrap()
        .unwrap();

    assert!(summary.is_closed);
    assert!(summary.is_cancelled);
}

#[tokio::test]
async fn get_auction_summary_normally_closed_auction_is_not_cancelled() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let closed = AuctionClosed {
        auction_id,
        reason: AuctionCloseReason::Manual,
        winner_user_id: None,
        winning_price: None,
    };
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1), StoredRow::new(&closed, 2)]);

    let summary = queries::auction_summary(&mut store, AuctionConfig::default(), auction_id, None)
        .await
        .unwrap()
        .unwrap();

    assert!(summary.is_closed);
    assert!(!summary.is_cancelled);
}

#[tokio::test]
async fn get_auction_summary_returns_correct_summary() {
    let auction_id = Uuid::new_v4();
    let image_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let images_added = AuctionImagesAdded {
        auction_id,
        images: vec![AuctionImageRef {
            id: image_id,
            file_path: "/img.jpg".into(),
            hash: "abc".into(),
        }],
    };
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created, 1),
        StoredRow::new(&images_added, 2),
    ]);

    let summary = queries::auction_summary(&mut store, AuctionConfig::default(), auction_id, None)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(summary.id, auction_id);
    assert_eq!(summary.title, "Test Auction");
    assert_eq!(summary.image_urls.len(), 1);
    assert_eq!(
        summary.image_urls[0],
        format!("/api/auctions/{auction_id}/images/{image_id}")
    );
    assert!(!summary.is_closed);
    assert_eq!(summary.current_bid, None);
}

#[tokio::test]
async fn get_auction_summary_populates_current_bid_and_self_visibility() {
    let auction_id = Uuid::new_v4();
    let me = Uuid::new_v4();
    let other = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created_event(auction_id, None), 1),
        bid_row(auction_id, me, dec(10000), 2),
        bid_row(auction_id, other, dec(6000), 3),
    ]);

    let summary =
        queries::auction_summary(&mut store, AuctionConfig::default(), auction_id, Some(me))
            .await
            .unwrap()
            .unwrap();

    assert_eq!(summary.current_bid, Some(dec(6050)));
    assert_eq!(summary.my_highest, Some(dec(10000)));
    assert!(summary.is_highest_bidder);
}

#[tokio::test]
async fn get_auction_summary_viewer_behind_highest_is_not_revealed_as_highest() {
    let auction_id = Uuid::new_v4();
    let me = Uuid::new_v4();
    let leader = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created_event(auction_id, None), 1),
        bid_row(auction_id, leader, dec(10000), 2),
        bid_row(auction_id, me, dec(6000), 3),
    ]);

    let summary =
        queries::auction_summary(&mut store, AuctionConfig::default(), auction_id, Some(me))
            .await
            .unwrap()
            .unwrap();

    assert_eq!(summary.current_bid, Some(dec(6050)));
    assert_eq!(summary.my_highest, Some(dec(6000)));
    assert!(!summary.is_highest_bidder);
}

#[tokio::test]
async fn get_auction_summary_unrelated_viewer_sees_price_but_no_bidder_info() {
    let auction_id = Uuid::new_v4();
    let leader = Uuid::new_v4();
    let viewer = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created_event(auction_id, None), 1),
        bid_row(auction_id, leader, dec(10000), 2),
    ]);

    let summary = queries::auction_summary(
        &mut store,
        AuctionConfig::default(),
        auction_id,
        Some(viewer),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(summary.current_bid, Some(dec(2500)));
    assert_eq!(summary.my_highest, None);
    assert!(!summary.is_highest_bidder);
}

#[tokio::test]
async fn get_auction_summary_third_place_viewer_still_sees_own_max() {
    let auction_id = Uuid::new_v4();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let me = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created_event(auction_id, None), 1),
        bid_row(auction_id, a, dec(10000), 2),
        bid_row(auction_id, b, dec(9000), 3),
        bid_row(auction_id, me, dec(6000), 4),
    ]);

    let summary =
        queries::auction_summary(&mut store, AuctionConfig::default(), auction_id, Some(me))
            .await
            .unwrap()
            .unwrap();

    assert_eq!(summary.current_bid, Some(dec(9050)));
    assert_eq!(summary.my_highest, Some(dec(6000)));
    assert!(!summary.is_highest_bidder);
}

#[tokio::test]
async fn open_auctions_returns_created_auctions_with_their_closure_time() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1)]);

    let open = queries::open_auctions(&mut store).await.unwrap();

    assert_eq!(open.len(), 1);
    assert_eq!(open[0].auction_id, auction_id);
    assert_eq!(open[0].closure_time, created.closure_time);
}

#[tokio::test]
async fn open_auctions_reports_the_extended_closure_time() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let extended = AuctionCloseExtended {
        auction_id,
        new_closure_time: test_now() + time::Duration::days(21),
    };
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1), StoredRow::new(&extended, 2)]);

    let open = queries::open_auctions(&mut store).await.unwrap();

    assert_eq!(open.len(), 1);
    assert_eq!(open[0].auction_id, auction_id);
    assert_eq!(open[0].closure_time, extended.new_closure_time);
}

#[tokio::test]
async fn open_auctions_omits_closed_auctions() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let closed = AuctionClosed {
        auction_id,
        reason: AuctionCloseReason::Manual,
        winner_user_id: None,
        winning_price: None,
    };
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1), StoredRow::new(&closed, 2)]);

    let open = queries::open_auctions(&mut store).await.unwrap();

    assert!(open.is_empty());
}

#[tokio::test]
async fn open_auctions_omits_cancelled_auctions() {
    let auction_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let cancelled = appcore::AuctionCancelled { auction_id };
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created, 1), StoredRow::new(&cancelled, 2)]);

    let open = queries::open_auctions(&mut store).await.unwrap();

    assert!(open.is_empty());
}

#[tokio::test]
async fn open_auctions_isolates_auctions_from_each_others_closures() {
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let closed = AuctionClosed {
        auction_id: first,
        reason: AuctionCloseReason::Manual,
        winner_user_id: None,
        winning_price: None,
    };
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created_event(first, None), 1),
        StoredRow::new(&created_event(second, None), 2),
        StoredRow::new(&closed, 3),
    ]);

    let mut open = queries::open_auctions(&mut store).await.unwrap();

    assert_eq!(open.len(), 1);
    assert_eq!(open.pop().unwrap().auction_id, second);
}

#[tokio::test]
async fn open_auctions_skips_a_nil_id_creation() {
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&created_event(Uuid::nil(), None), 1)]);

    let open = queries::open_auctions(&mut store).await.unwrap();

    assert!(open.is_empty());
}

#[tokio::test]
async fn open_auctions_ignores_bid_events_between_the_lifecycle_events() {
    let auction_id = Uuid::new_v4();
    let bidder_id = Uuid::new_v4();
    let created = created_event(auction_id, None);
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&created, 1),
        bid_row(auction_id, bidder_id, dec(5000), 2),
        bid_row(auction_id, Uuid::new_v4(), dec(6000), 3),
    ]);

    let open = queries::open_auctions(&mut store).await.unwrap();

    assert_eq!(open.len(), 1);
    assert_eq!(open[0].auction_id, auction_id);
    // Bids do not influence the open-set fold at all.
    assert_eq!(open[0].closure_time, created.closure_time);
}

fn provision_input(
    existing_user_id: Option<Uuid>,
    subject: &str,
    name: &str,
    email: Option<&str>,
    picture: Option<&str>,
) -> ProvisionUserInput {
    ProvisionUserInput {
        existing_user_id,
        issuer: "https://idp.example.org".into(),
        subject: subject.into(),
        name: name.into(),
        email: email.map(Into::into),
        profile_picture_url: picture.map(Into::into),
        role: None,
    }
}

#[tokio::test]
async fn execute_repeated_login_converges_to_single_user_without_new_events() {
    let mut store = InMemoryEventStore::new();

    let first = evaluate_event_async(
        ProvisionUser::new(provision_input(
            None,
            "sub-1",
            "Jane Doe",
            Some("jane@example.org"),
            None,
        )),
        &mut store,
    )
    .await
    .unwrap()
    .unwrap();
    let second = evaluate_event_async(
        ProvisionUser::new(provision_input(
            None,
            "sub-1",
            "Jane Doe",
            Some("jane@example.org"),
            None,
        )),
        &mut store,
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(first.user_id, second.user_id);
    assert_eq!(store.events().len(), 1);
}

#[tokio::test]
async fn execute_changed_profile_appends_user_updated_and_replays_to_same_state() {
    let mut store = InMemoryEventStore::new();

    let first = evaluate_event_async(
        ProvisionUser::new(provision_input(
            None,
            "sub-1",
            "Jane Doe",
            Some("jane@example.org"),
            None,
        )),
        &mut store,
    )
    .await
    .unwrap()
    .unwrap();

    let hint = queries::user_id_by_oid_identity(&mut store, "https://idp.example.org", "sub-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.user_id, hint);

    let result = evaluate_event_async(
        ProvisionUser::new(provision_input(
            Some(hint),
            "sub-1",
            "Jane Smith",
            Some("jane@example.org"),
            Some("https://pic"),
        )),
        &mut store,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(first.user_id, result.user_id);

    assert_eq!(store.events().len(), 2);
    assert_eq!(store.events()[1].event_type, USER_UPDATED);

    let state = queries::user_state(&mut store, first.user_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.name, "Jane Smith");
    assert_eq!(state.profile_picture_url.as_deref(), Some("https://pic"));
}

#[tokio::test]
async fn execute_concurrent_first_login_retries_conflict_and_adopts_winner() {
    let mut store = InMemoryEventStore::new();
    let winner_id = Uuid::new_v4();
    store.inject_once(&user_created(
        winner_id,
        "https://idp.example.org",
        "sub-1",
        "Jane Doe",
        Some("jane@example.org"),
        None,
        None,
    ));

    let result = evaluate_event_async(
        ProvisionUser::new(provision_input(
            None,
            "sub-1",
            "Jane Doe",
            Some("jane@example.org"),
            None,
        )),
        &mut store,
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(winner_id, result.user_id);
    assert_eq!(store.events().len(), 1);
    assert_eq!(store.events()[0].event_type, appcore::USER_CREATED);
}
