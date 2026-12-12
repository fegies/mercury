use rust_decimal::Decimal;
use uuid::Uuid;

use appcore::AuctionCreated;
use appcore::config::AuctionConfig;
use appcore::evaluators::bid_pricing;
use appcore::events::BidPlaced;
use appcore::queries;

use crate::infrastructure::{InMemoryEventStore, StoredRow, dec, test_now};

// The .NET OutbidDetectionTests fixture: one auction (title "Test",
// description "d", minimum 10) holding the given bids in sequence order.
fn created_row(auction_id: Uuid, sequence_id: i64) -> StoredRow {
    StoredRow::new(
        &AuctionCreated {
            auction_id,
            title: "Test".into(),
            description: "d".into(),
            minimum_price: dec(10),
            closure_time: test_now() + time::Duration::days(1),
            is_published: None,
        },
        sequence_id,
    )
}

fn bid(auction_id: Uuid, bidder_id: Uuid, maximum: i64) -> BidPlaced {
    BidPlaced {
        auction_id,
        bidder_id,
        maximum_amount: Decimal::from(maximum),
        timestamp: test_now(),
    }
}

fn rows(auction_id: Uuid, bids: &[BidPlaced]) -> Vec<StoredRow> {
    let mut rows = vec![created_row(auction_id, 1)];
    for (offset, bid) in bids.iter().enumerate() {
        rows.push(StoredRow::new(bid, (offset + 2) as i64));
    }
    rows
}

async fn reconstruct(
    store: &mut InMemoryEventStore,
    auction_id: Uuid,
    incoming: &BidPlaced,
) -> appcore::OutbidReconstruction {
    queries::outbid_reconstruction(
        store,
        auction_id,
        (incoming.bidder_id, incoming.maximum_amount),
    )
    .await
    .unwrap()
    .expect("the incoming bid should be part of the read snapshot")
}

#[tokio::test]
async fn first_bid_outbids_nobody() {
    let auction_id = Uuid::new_v4();
    let bidder_id = Uuid::new_v4();
    let incoming = bid(auction_id, bidder_id, 50);
    let mut store = InMemoryEventStore::new();
    store.seed(rows(auction_id, &[incoming.clone()]));

    let reconstruction = reconstruct(&mut store, auction_id, &incoming).await;

    assert_eq!(reconstruction.outbid_user(bidder_id), None);
}

#[tokio::test]
async fn overtake_reports_the_prior_leader() {
    let auction_id = Uuid::new_v4();
    let leader_id = Uuid::new_v4();
    let challenger_id = Uuid::new_v4();
    let incoming = bid(auction_id, challenger_id, 150);
    let mut store = InMemoryEventStore::new();
    store.seed(rows(
        auction_id,
        &[bid(auction_id, leader_id, 100), incoming.clone()],
    ));

    let reconstruction = reconstruct(&mut store, auction_id, &incoming).await;

    assert_eq!(reconstruction.outbid_user(challenger_id), Some(leader_id));

    // The bridge's outbid notification price is the NEW current price —
    // second maximum plus increment with the .NET fixture's 100/150 bids,
    // never the incoming maximum (the .NET bridge test pins 100.5).
    let config = AuctionConfig::default();
    assert_eq!(
        bid_pricing(reconstruction.current(), config.min_bid_increment).1,
        Decimal::new(1005, 1)
    );
}

#[tokio::test]
async fn self_raise_reports_nobody() {
    let auction_id = Uuid::new_v4();
    let leader_id = Uuid::new_v4();
    let incoming = bid(auction_id, leader_id, 150);
    let mut store = InMemoryEventStore::new();
    store.seed(rows(
        auction_id,
        &[bid(auction_id, leader_id, 100), incoming.clone()],
    ));

    let reconstruction = reconstruct(&mut store, auction_id, &incoming).await;

    assert_eq!(reconstruction.outbid_user(leader_id), None);
}

#[tokio::test]
async fn identical_rebid_by_the_leader_matches_the_latest_bid_and_outbids_nobody() {
    // The leader re-enters an unchanged maximum, producing two rows with
    // the same (bidder, amount). Matching the latest row resolves the
    // prior state to the leader already being in front, so nobody is
    // notified twice.
    let auction_id = Uuid::new_v4();
    let bob = Uuid::new_v4();
    let alice = Uuid::new_v4();
    let rebid = bid(auction_id, alice, 100);
    let mut store = InMemoryEventStore::new();
    store.seed(rows(
        auction_id,
        &[
            bid(auction_id, bob, 50),
            bid(auction_id, alice, 100),
            rebid.clone(),
        ],
    ));

    let reconstruction = reconstruct(&mut store, auction_id, &rebid).await;

    assert_eq!(reconstruction.current().highest_bidder_id, Some(alice));
    assert_eq!(reconstruction.outbid_user(alice), None);
}

#[tokio::test]
async fn equal_maximum_keeps_the_earlier_bidder_in_front_and_reports_nobody() {
    let auction_id = Uuid::new_v4();
    let leader_id = Uuid::new_v4();
    let challenger_id = Uuid::new_v4();
    let incoming = bid(auction_id, challenger_id, 100);
    let mut store = InMemoryEventStore::new();
    store.seed(rows(
        auction_id,
        &[bid(auction_id, leader_id, 100), incoming.clone()],
    ));

    let reconstruction = reconstruct(&mut store, auction_id, &incoming).await;

    assert_eq!(reconstruction.current().highest_bidder_id, Some(leader_id));
    assert_eq!(reconstruction.outbid_user(challenger_id), None);
}

#[tokio::test]
async fn repeated_overtakes_attribute_each_loss_to_its_own_bid() {
    let auction_id = Uuid::new_v4();
    let alice = Uuid::new_v4();
    let bob = Uuid::new_v4();
    let carol = Uuid::new_v4();
    let first = bid(auction_id, bob, 150);
    let second = bid(auction_id, carol, 200);
    let mut store = InMemoryEventStore::new();
    store.seed(rows(
        auction_id,
        &[bid(auction_id, alice, 100), first.clone(), second.clone()],
    ));

    let first_reconstruction = reconstruct(&mut store, auction_id, &first).await;
    let second_reconstruction = reconstruct(&mut store, auction_id, &second).await;

    assert_eq!(first_reconstruction.outbid_user(bob), Some(alice));
    assert_eq!(second_reconstruction.outbid_user(carol), Some(bob));
}

#[tokio::test]
async fn concurrent_later_overtake_does_not_hide_who_was_outbid() {
    let auction_id = Uuid::new_v4();
    let leader_id = Uuid::new_v4();
    let challenger_id = Uuid::new_v4();
    let third_bidder_id = Uuid::new_v4();
    let incoming = bid(auction_id, challenger_id, 150);
    let later = bid(auction_id, third_bidder_id, 200);
    let mut store = InMemoryEventStore::new();
    store.seed(rows(
        auction_id,
        &[
            bid(auction_id, leader_id, 100),
            incoming.clone(),
            later.clone(),
        ],
    ));

    let reconstruction = reconstruct(&mut store, auction_id, &incoming).await;

    assert_eq!(
        reconstruction.current().highest_bidder_id,
        Some(third_bidder_id)
    );
    assert_eq!(reconstruction.outbid_user(challenger_id), Some(leader_id));
}

#[tokio::test]
async fn bid_that_only_takes_second_place_outbids_nobody() {
    let auction_id = Uuid::new_v4();
    let leader_id = Uuid::new_v4();
    let second_id = Uuid::new_v4();
    let incoming = bid(auction_id, second_id, 90);
    let mut store = InMemoryEventStore::new();
    store.seed(rows(
        auction_id,
        &[bid(auction_id, leader_id, 100), incoming.clone()],
    ));

    let reconstruction = reconstruct(&mut store, auction_id, &incoming).await;

    assert_eq!(reconstruction.outbid_user(second_id), None);
}

#[tokio::test]
async fn missing_incoming_bid_yields_null_reconstruction() {
    let auction_id = Uuid::new_v4();
    let admin_id = Uuid::new_v4();
    let incoming = bid(auction_id, admin_id, 50);
    let mut store = InMemoryEventStore::new();
    store.seed(rows(auction_id, &[bid(auction_id, Uuid::new_v4(), 100)]));

    assert!(
        queries::outbid_reconstruction(
            &mut store,
            auction_id,
            (incoming.bidder_id, incoming.maximum_amount)
        )
        .await
        .unwrap()
        .is_none()
    );
}

#[tokio::test]
async fn distinct_bidders_lists_every_bidder_once_in_first_bid_order() {
    let auction_id = Uuid::new_v4();
    let alice = Uuid::new_v4();
    let bob = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed(rows(
        auction_id,
        &[
            bid(auction_id, alice, 100),
            bid(auction_id, bob, 90),
            bid(auction_id, alice, 150),
        ],
    ));

    let bidders = queries::distinct_bidders(&mut store, auction_id)
        .await
        .unwrap();

    assert_eq!(bidders, vec![alice, bob]);
}
