use time::OffsetDateTime;
use time::macros::date;
use uuid::Uuid;

use wellspring::{Aggregate, CommitLease, CommitResult, Event, EventStore, EventSelector};

mod store_tests;

pub fn test_now() -> OffsetDateTime {
	date!(2026 - 11 - 19).midnight().assume_utc()
}

pub fn days_from_now(days: i64) -> OffsetDateTime {
	test_now() + time::Duration::days(days)
}

#[derive(Clone, Debug)]
pub struct StoredRow {
	pub sequence_id: i64,
	pub event_type: String,
	pub payload: String,
}

impl StoredRow {
	pub fn new(event: &impl Event, sequence_id: i64) -> Self {
		Self {
			sequence_id,
			event_type: event.event_type().to_string(),
			payload: serde_json::to_string(event).expect("event serialization cannot fail"),
		}
	}
}

#[derive(Debug)]
pub struct InMemoryStoreErr {
	message: String,
}

impl InMemoryStoreErr {
	fn new(message: impl Into<String>) -> Self {
		Self {
			message: message.into(),
		}
	}
}

impl core::fmt::Display for InMemoryStoreErr {
	fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
		f.write_str(&self.message)
	}
}

impl core::error::Error for InMemoryStoreErr {}

pub struct InMemoryEventStore {
	events: Vec<StoredRow>,
	inject_once: Vec<StoredRow>,
}

impl InMemoryEventStore {
	pub fn new() -> Self {
		Self {
			events: Vec::new(),
			inject_once: Vec::new(),
		}
	}

	pub fn seed(&mut self, rows: impl IntoIterator<Item = StoredRow>) {
		self.events.extend(rows);
	}

	/// Simulates a concurrent writer: the event is seeded just before the next append,
	/// which then observes a stale boundary and reports a conflict.
	pub fn inject_once(&mut self, event: &impl Event) {
		let sequence_id = self.max_sequence_id() + 1;
		self.inject_once.push(StoredRow::new(event, sequence_id));
	}

	pub fn events(&self) -> &[StoredRow] {
		&self.events
	}

	fn max_sequence_id(&self) -> i64 {
		self.events
			.iter()
			.map(|row| row.sequence_id)
			.max()
			.unwrap_or(0)
	}
}

impl Default for InMemoryEventStore {
	fn default() -> Self {
		Self::new()
	}
}

impl EventStore for InMemoryEventStore {
	type Err = InMemoryStoreErr;

	type CommitLease<'s, TS>
		= InMemoryLease<'s, TS>
	where
		TS: EventSelector + 's,
		Self: 's;

	async fn query_context<'s, TA, TS>(
		&'s mut self,
		selectors: &'s [TS],
	) -> Result<(TA, Self::CommitLease<'s, TS>), Self::Err>
	where
		TA: Aggregate,
		TS: EventSelector,
	{
		let mut matching: Vec<StoredRow> = self
			.events
			.iter()
			.filter(|row| matches(row, selectors))
			.cloned()
			.collect();
		matching.sort_by_key(|row| row.sequence_id);

		let head = matching.last().map(|row| row.sequence_id).unwrap_or(0);

		let mut state = TA::seed();
		for row in &matching {
			state
				.include_event(test_now(), &row.event_type, &row.payload)
				.map_err(|error| InMemoryStoreErr::new(error.to_string()))?;
		}

		Ok((
			state,
			InMemoryLease {
				head,
				selectors,
				store: self,
			},
		))
	}
}

pub struct InMemoryLease<'s, TS> {
	head: i64,
	selectors: &'s [TS],
	store: &'s mut InMemoryEventStore,
}

impl<TS: EventSelector> CommitLease for InMemoryLease<'_, TS> {
	type Err = InMemoryStoreErr;

	async fn commit_events(
		self,
		events: impl IntoIterator<Item: Event>,
	) -> Result<CommitResult, Self::Err> {
		let events: Vec<_> = events.into_iter().collect();
		if events.is_empty() {
			return Ok(CommitResult::Committed);
		}

		for event in &events {
			validate(event.event_type(), &serde_json::to_value(event).map_err(
				|error| InMemoryStoreErr::new(error.to_string()),
			)?)?;
		}

		let injected = std::mem::take(&mut self.store.inject_once);
		self.store.events.extend(injected);

		let conflicted = self
			.store
			.events
			.iter()
			.any(|row| row.sequence_id > self.head && matches(row, self.selectors));
		if conflicted {
			return Ok(CommitResult::ConcurrencyConflict);
		}

		for (sequence_id, event) in (self.store.max_sequence_id() + 1..).zip(events.iter()) {
			self.store.events.push(StoredRow {
				sequence_id,
				event_type: event.event_type().to_string(),
				payload: serde_json::to_string(event)
					.map_err(|error| InMemoryStoreErr::new(error.to_string()))?,
			});
		}

		Ok(CommitResult::Committed)
	}
}

/// Folds rows directly into an aggregate state, the equivalent of `TestContext.From`
/// plus a fold, for synchronous evaluator tests.
pub fn fold_rows<TA: Aggregate>(rows: &[StoredRow]) -> Result<TA, TA::Error> {
	let mut state = TA::seed();
	for row in rows {
		state.include_event(test_now(), &row.event_type, &row.payload)?;
	}
	Ok(state)
}

fn validate(event_type: &str, payload: &serde_json::Value) -> Result<(), InMemoryStoreErr> {
	let Some(properties) = payload.as_object() else {
		return Err(InMemoryStoreErr::new(format!(
			"Event {event_type} must serialize to a JSON object."
		)));
	};

	let has_scalar = properties.values().any(|value| {
		matches!(
			value,
			serde_json::Value::String(_) | serde_json::Value::Number(_) | serde_json::Value::Bool(_)
		)
	});
	if !has_scalar {
		return Err(InMemoryStoreErr::new(format!(
			"Event {event_type} must carry at least one top-level scalar property."
		)));
	}

	Ok(())
}

pub fn matches(row: &StoredRow, selectors: &[impl EventSelector]) -> bool {
	for selector in selectors {
		if !selector.event_types().contains(&row.event_type.as_str()) {
			continue;
		}

		let dimensions = serde_json::to_value(selector.dimensions())
			.ok()
			.and_then(|value| value.as_object().cloned())
			.unwrap_or_default();

		let Ok(payload) = serde_json::from_str::<serde_json::Value>(&row.payload) else {
			continue;
		};

		let mut all_match = true;
		for (property, value) in &dimensions {
			let Some(constraint) = scalar_text(value) else {
				all_match = false;
				break;
			};
			let property_matches = payload
				.get(property)
				.and_then(scalar_text)
				.is_some_and(|text| text == constraint);
			if !property_matches {
				all_match = false;
				break;
			}
		}

		if all_match {
			return true;
		}
	}
	false
}

fn scalar_text(value: &serde_json::Value) -> Option<String> {
	match value {
		serde_json::Value::String(text) => Some(text.clone()),
		serde_json::Value::Number(_) | serde_json::Value::Bool(_) => Some(value.to_string()),
		_ => None,
	}
}

/// Two-decimal money literal, the stand-in for C# `10.00m` etc.
pub fn dec(cents: i64) -> rust_decimal::Decimal {
	rust_decimal::Decimal::new(cents, 2)
}

pub fn auction_created(auction_id: Uuid) -> appcore::AuctionCreated {
	appcore::AuctionCreated {
		auction_id,
		title: "Test Auction".into(),
		description: "A valid auction".into(),
		minimum_price: dec(1000),
		closure_time: days_from_now(7),
		is_published: None,
	}
}

pub fn closed(auction_id: Uuid, reason: appcore::AuctionCloseReason) -> appcore::AuctionClosed {
	appcore::AuctionClosed {
		auction_id,
		reason,
		winner_user_id: None,
		winning_price: None,
	}
}

pub fn user_created(
	user_id: Uuid,
	issuer: &str,
	subject: &str,
	name: &str,
	email: Option<&str>,
	profile_picture_url: Option<&str>,
	role: Option<&str>,
) -> appcore::UserCreated {
	appcore::UserCreated {
		user_id,
		oid_iss: issuer.into(),
		oid_sub: subject.into(),
		name: name.into(),
		email: email.map(Into::into),
		profile_picture_url: profile_picture_url.map(Into::into),
		role: role.map(Into::into),
	}
}
