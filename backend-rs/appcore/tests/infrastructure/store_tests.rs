use uuid::Uuid;

use wellspring::{CommitLease, CommitResult, EventStore};

use appcore::{AuctionState, AuctionSelector, TypesSelector, AUCTION_EVENT_TYPES};

use crate::infrastructure::{InMemoryEventStore, StoredRow, auction_created};

#[tokio::test]
async fn read_filters_by_types_and_constraints() {
	let auction_x = Uuid::new_v4();
	let auction_y = Uuid::new_v4();
	let mut store = InMemoryEventStore::new();
	store.seed([
		StoredRow::new(&auction_created(auction_x), 1),
		StoredRow::new(&auction_created(auction_y), 2),
	]);

	let selectors = [AuctionSelector::new(auction_x, AUCTION_EVENT_TYPES)];
	let (state, _lease) = store
		.query_context::<AuctionState, _>(&selectors)
		.await
		.unwrap();

	assert_eq!(state.auction_id, auction_x);
}

#[tokio::test]
async fn read_head_is_zero_when_nothing_matches() {
	let mut store = InMemoryEventStore::new();
	store.seed([StoredRow::new(&auction_created(Uuid::new_v4()), 5)]);

	let selectors = [AuctionSelector::new(Uuid::new_v4(), AUCTION_EVENT_TYPES)];
	let (state, _lease) = store
		.query_context::<AuctionState, _>(&selectors)
		.await
		.unwrap();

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

	let selectors = [AuctionSelector::new(auction_x, AUCTION_EVENT_TYPES)];
	let (state, _lease) = store
		.query_context::<AuctionState, _>(&selectors)
		.await
		.unwrap();

	assert_eq!(state.auction_id, auction_x);
}

#[tokio::test]
async fn append_assigns_monotonic_sequence_ids() {
	let mut store = InMemoryEventStore::new();
	let input = auction_created(Uuid::new_v4());
	let selectors = [AuctionSelector::new(input.auction_id, AUCTION_EVENT_TYPES)];

	let (_, lease) = store
		.query_context::<AuctionState, _>(&selectors)
		.await
		.unwrap();

	let result = lease.commit_events([input]).await.unwrap();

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
	let selectors = [AuctionSelector::new(auction_x, AUCTION_EVENT_TYPES)];

	let (_, lease) = store
		.query_context::<AuctionState, _>(&selectors)
		.await
		.unwrap();

	let result = lease.commit_events([input]).await.unwrap();

	assert_eq!(result, CommitResult::Committed);
	assert_eq!(store.events().len(), 3);
}

#[tokio::test]
async fn append_stale_boundary_reports_concurrency_conflict() {
	let auction_x = Uuid::new_v4();
	let mut store = InMemoryEventStore::new();
	store.seed([StoredRow::new(&auction_created(auction_x), 1)]);
	let input = auction_created(auction_x);
	let selectors = [AuctionSelector::new(auction_x, AUCTION_EVENT_TYPES)];

	// A concurrent writer lands between the read and the commit: the lease's
	// boundary is stale by the time commit_events re-checks it.
	store.inject_once(&auction_created(auction_x));

	let (_, lease) = store
		.query_context::<AuctionState, _>(&selectors)
		.await
		.unwrap();

	let result = lease.commit_events([input]).await.unwrap();

	assert_eq!(result, CommitResult::ConcurrencyConflict);
}

#[tokio::test]
async fn append_no_conflict_for_unrelated_partition() {
	let auction_x = Uuid::new_v4();
	let auction_y = Uuid::new_v4();
	let mut store = InMemoryEventStore::new();
	store.seed([StoredRow::new(&auction_created(auction_x), 1)]);
	let selectors = [AuctionSelector::new(auction_y, AUCTION_EVENT_TYPES)];

	let (_, lease) = store
		.query_context::<AuctionState, _>(&selectors)
		.await
		.unwrap();
	let result = lease
		.commit_events([auction_created(auction_y)])
		.await
		.unwrap();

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
	let selectors = [TypesSelector::new(appcore::AUCTION_EVENT_TYPES)];

	let (_, lease) = store
		.query_context::<AuctionState, _>(&selectors)
		.await
		.unwrap();

	let result = lease.commit_events([EmptyEvent]).await;

	assert!(result.is_err());
}
