use time::{Duration, OffsetDateTime, macros::datetime};
use uuid::Uuid;

use appcore::{ListingSelector, ListingState};
use wellspring::{Aggregate, EventSelector, EventStore};

use crate::infrastructure::{InMemoryEventStore, StoredRow, auction_created, closed, test_now};

fn now() -> OffsetDateTime {
    datetime!(2026-12-11 12:00 UTC)
}

async fn listed_ids(store: &mut InMemoryEventStore, closed_before: OffsetDateTime) -> Vec<Uuid> {
    let selector = ListingSelector::new(closed_before);
    let selectors: [&dyn EventSelector; 1] = [&selector];
    let mut state = ListingState::seed();
    let _lease = store.query_context(&selectors, &mut state).await.unwrap();
    state.ids().to_vec()
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

#[tokio::test]
async fn listing_shows_open_auctions() {
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::at(&auction_created(id(1)), 1, now() - Duration::days(30)),
        StoredRow::at(&auction_created(id(2)), 2, now() - Duration::days(20)),
    ]);

    assert_eq!(
        listed_ids(&mut store, now() - Duration::days(3)).await,
        [id(1), id(2)]
    );
}

#[tokio::test]
async fn listing_drops_auctions_closed_before_the_boundary() {
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::at(&auction_created(id(1)), 1, now() - Duration::days(30)),
        StoredRow::at(
            &closed(id(1), appcore::AuctionCloseReason::Manual),
            2,
            now() - Duration::days(10),
        ),
    ]);

    let closed_long_ago = now() - Duration::days(3);
    assert!(listed_ids(&mut store, closed_long_ago).await.is_empty());
}

#[tokio::test]
async fn listing_keeps_auctions_closed_within_the_window() {
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::at(&auction_created(id(1)), 1, now() - Duration::days(30)),
        // Closed 1 second after the boundary: inside the recently-closed window.
        StoredRow::at(
            &closed(id(1), appcore::AuctionCloseReason::Manual),
            2,
            now() - Duration::days(3) + Duration::seconds(1),
        ),
    ]);

    assert_eq!(
        listed_ids(&mut store, now() - Duration::days(3)).await,
        [id(1)]
    );
}

#[tokio::test]
async fn listing_boundary_is_strict_and_affects_time_constraints_only() {
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::at(&auction_created(id(1)), 1, now() - Duration::days(30)),
        // Closed exactly at the boundary: not strictly before it, so it stays listed.
        StoredRow::at(
            &closed(id(1), appcore::AuctionCloseReason::Manual),
            2,
            now() - Duration::days(3),
        ),
    ]);

    assert_eq!(
        listed_ids(&mut store, now() - Duration::days(3)).await,
        [id(1)]
    );
}

#[tokio::test]
async fn listing_closures_of_other_auctions_do_not_exclude() {
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::at(&auction_created(id(1)), 1, now() - Duration::days(30)),
        StoredRow::at(
            &closed(id(2), appcore::AuctionCloseReason::Manual),
            2,
            now() - Duration::days(10),
        ),
    ]);

    assert_eq!(
        listed_ids(&mut store, now() - Duration::days(3)).await,
        [id(1)]
    );
}

#[tokio::test]
async fn listing_empty_store_yields_empty() {
    let mut store = InMemoryEventStore::new();

    assert!(
        listed_ids(&mut store, now() - Duration::days(3))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn listing_dedups_first_occurrence_in_sequence_order() {
    let a = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        // A duplication would violate the create decision invariants; the
        // aggregate dedups defensively regardless.
        StoredRow {
            sequence_id: 1,
            insertion_time: test_now(),
            event_type: appcore::AUCTION_CREATED.to_string(),
            payload: serde_json::json!({ "auctionId": a.to_string(), "title": "One" }).to_string(),
        },
        StoredRow {
            sequence_id: 2,
            insertion_time: test_now(),
            event_type: appcore::AUCTION_CREATED.to_string(),
            payload: serde_json::json!({ "auctionId": a.to_string(), "title": "Two" }).to_string(),
        },
    ]);

    assert_eq!(listed_ids(&mut store, now() - Duration::days(3)).await, [a]);
}

#[tokio::test]
async fn listing_aggregates_only_created_events() {
    let a = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::at(&auction_created(a), 1, now() - Duration::days(30)),
        StoredRow::at(
            &crate::infrastructure::user_created(
                Uuid::new_v4(),
                "iss",
                "sub",
                "n",
                None,
                None,
                None,
            ),
            2,
            now() - Duration::days(29),
        ),
    ]);

    assert_eq!(listed_ids(&mut store, now() - Duration::days(3)).await, [a]);
}
