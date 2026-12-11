use uuid::Uuid;

use wellspring::{Aggregate, CommitLease, CommitResult, EventSelector, EventStore};

use appcore::{AUCTION_CREATED, AUCTION_EVENT_TYPES, AuctionSelector, AuctionState};

use crate::infrastructure::{
    InMemoryEventStore, StoredRow, auction_created, test_now, user_created,
};

#[tokio::test]
async fn read_filters_by_types_and_constraints() {
    let auction_x = Uuid::new_v4();
    let auction_y = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&auction_created(auction_x), 1),
        StoredRow::new(&auction_created(auction_y), 2),
    ]);

    let selector = AuctionSelector::new(auction_x, AUCTION_EVENT_TYPES);
    let selectors: [&dyn EventSelector; 1] = [&selector];
    let mut state = AuctionState::seed();
    let _lease = store.query_context(&selectors, &mut state).await.unwrap();

    assert_eq!(state.auction_id, auction_x);
}

#[tokio::test]
async fn read_head_is_zero_when_nothing_matches() {
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&auction_created(Uuid::new_v4()), 5)]);

    let selector = AuctionSelector::new(Uuid::new_v4(), AUCTION_EVENT_TYPES);
    let selectors: [&dyn EventSelector; 1] = [&selector];
    let mut state = AuctionState::seed();
    let _lease = store.query_context(&selectors, &mut state).await.unwrap();

    assert_eq!(state.auction_id, Uuid::nil());
}

#[tokio::test]
async fn read_head_is_max_matched_sequence_id() {
    let auction_x = Uuid::new_v4();
    let auction_y = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&auction_created(auction_y), 4),
        StoredRow::new(&auction_created(auction_x), 7),
        StoredRow::new(&auction_created(auction_x), 9),
    ]);

    let selector = AuctionSelector::new(auction_x, AUCTION_EVENT_TYPES);
    let selectors: [&dyn EventSelector; 1] = [&selector];
    let mut state = AuctionState::seed();
    let _lease = store.query_context(&selectors, &mut state).await.unwrap();

    assert_eq!(state.auction_id, auction_x);
}

#[tokio::test]
async fn append_assigns_monotonic_sequence_ids() {
    let mut store = InMemoryEventStore::new();
    let input = auction_created(Uuid::new_v4());
    let selector = AuctionSelector::new(input.auction_id, AUCTION_EVENT_TYPES);
    let selectors: [&dyn EventSelector; 1] = [&selector];

    let mut state = AuctionState::seed();
    let lease = store.query_context(&selectors, &mut state).await.unwrap();

    let owned = [input];
    let events: [&dyn wellspring::ErasedEvent; 1] = [&owned[0]];
    let result = lease.commit_events(&events).await.unwrap();

    assert_eq!(result, CommitResult::Committed);
    assert_eq!(store.events().len(), 1);
    assert_eq!(store.events()[0].sequence_id, 1);
}

#[tokio::test]
async fn append_succeeds_when_boundary_is_current() {
    let auction_x = Uuid::new_v4();
    let auction_y = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&auction_created(auction_x), 1),
        StoredRow::new(&auction_created(auction_y), 2),
    ]);
    let input = auction_created(auction_x);
    let selector = AuctionSelector::new(auction_x, AUCTION_EVENT_TYPES);
    let selectors: [&dyn EventSelector; 1] = [&selector];

    let mut state = AuctionState::seed();
    let lease = store.query_context(&selectors, &mut state).await.unwrap();

    let owned = [input];
    let events: [&dyn wellspring::ErasedEvent; 1] = [&owned[0]];
    let result = lease.commit_events(&events).await.unwrap();

    assert_eq!(result, CommitResult::Committed);
    assert_eq!(store.events().len(), 3);
}

#[tokio::test]
async fn append_stale_boundary_reports_concurrency_conflict() {
    let auction_x = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&auction_created(auction_x), 1)]);
    let input = auction_created(auction_x);
    let selector = AuctionSelector::new(auction_x, AUCTION_EVENT_TYPES);
    let selectors: [&dyn EventSelector; 1] = [&selector];

    // A concurrent writer lands between the read and the commit: the lease's
    // boundary is stale by the time commit_events re-checks it.
    store.inject_once(&auction_created(auction_x));

    let mut state = AuctionState::seed();
    let lease = store.query_context(&selectors, &mut state).await.unwrap();

    let owned = [input];
    let events: [&dyn wellspring::ErasedEvent; 1] = [&owned[0]];
    let result = lease.commit_events(&events).await.unwrap();

    assert_eq!(result, CommitResult::ConcurrencyConflict);
}

#[tokio::test]
async fn append_no_conflict_for_unrelated_partition() {
    let auction_x = Uuid::new_v4();
    let auction_y = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([StoredRow::new(&auction_created(auction_x), 1)]);
    let selector = AuctionSelector::new(auction_y, AUCTION_EVENT_TYPES);
    let selectors: [&dyn EventSelector; 1] = [&selector];

    let mut state = AuctionState::seed();
    let lease = store.query_context(&selectors, &mut state).await.unwrap();
    let owned = [auction_created(auction_y)];
    let events: [&dyn wellspring::ErasedEvent; 1] = [&owned[0]];
    let result = lease.commit_events(&events).await.unwrap();

    assert_eq!(result, CommitResult::Committed);
    assert_eq!(store.events().len(), 2);
}

#[tokio::test]
async fn append_validates_payloads() {
    #[derive(serde::Serialize)]
    struct EmptyEvent;

    impl wellspring::Event for EmptyEvent {
        fn event_type(&self) -> &'static str {
            "EmptyEvent"
        }
    }

    let mut store = InMemoryEventStore::new();
    let selector = AuctionSelector::new(Uuid::new_v4(), AUCTION_EVENT_TYPES);
    let selectors: [&dyn EventSelector; 1] = [&selector];

    let mut state = AuctionState::seed();
    let lease = store.query_context(&selectors, &mut state).await.unwrap();

    let owned = [EmptyEvent];
    let events: [&dyn wellspring::ErasedEvent; 1] = [&owned[0]];
    let result = lease.commit_events(&events).await;

    assert!(result.is_err());
}

#[test]
fn auction_ids_dedup_first_occurrence_in_sequence_order() {
    let auction_x = Uuid::new_v4();
    let auction_y = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&auction_created(auction_y), 3),
        StoredRow::new(
            &user_created(Uuid::new_v4(), "iss", "sub", "n", None, None, None),
            4,
        ),
        StoredRow::new(&auction_created(auction_x), 1),
        StoredRow::new(&auction_created(auction_y), 2),
        StoredRow::new(&auction_created(auction_x), 5),
    ]);

    assert_eq!(store.auction_ids(10), [auction_x, auction_y]);
}

#[test]
fn auction_ids_skip_malformed_rows() {
    let auction_x = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow {
            sequence_id: 1,
            insertion_time: test_now(),
            event_type: AUCTION_CREATED.to_string(),
            payload: "not json".to_string(),
        },
        StoredRow::new(&auction_created(auction_x), 2),
        StoredRow {
            sequence_id: 3,
            insertion_time: test_now(),
            event_type: AUCTION_CREATED.to_string(),
            payload: serde_json::json!({ "auctionId": "not-a-uuid" }).to_string(),
        },
        StoredRow {
            sequence_id: 4,
            insertion_time: test_now(),
            event_type: AUCTION_CREATED.to_string(),
            payload: serde_json::json!({ "title": "no id field" }).to_string(),
        },
    ]);

    assert_eq!(store.auction_ids(10), [auction_x]);
}

#[test]
fn auction_ids_respects_limit() {
    let auction_x = Uuid::new_v4();
    let auction_y = Uuid::new_v4();
    let mut store = InMemoryEventStore::new();
    store.seed([
        StoredRow::new(&auction_created(auction_x), 1),
        StoredRow::new(&auction_created(auction_y), 2),
        StoredRow::new(&auction_created(auction_x), 3),
    ]);

    assert!(store.auction_ids(0).is_empty());
    assert_eq!(store.auction_ids(1), [auction_x]);
    assert_eq!(store.auction_ids(10), [auction_x, auction_y]);
}

#[test]
fn auction_ids_empty_store_yields_empty() {
    let store = InMemoryEventStore::new();

    assert!(store.auction_ids(10).is_empty());
}
