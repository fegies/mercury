use time::OffsetDateTime;
use time::macros::date;
use uuid::Uuid;

use wellspring::{
    Aggregate, CommitLease, CommitResult, ErasedEvent, Event, EventSelector, EventStore,
};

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

    pub fn auction_ids(&self, limit: i64) -> Vec<Uuid> {
        let mut created: Vec<&StoredRow> = self
            .events
            .iter()
            .filter(|row| row.event_type == appcore::AUCTION_CREATED)
            .collect();
        created.sort_by_key(|row| row.sequence_id);

        let mut ids = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for row in created {
            let Ok(payload) = serde_json::from_str::<serde_json::Value>(&row.payload) else {
                continue;
            };
            let Some(id) = payload
                .get("auctionId")
                .and_then(serde_json::Value::as_str)
                .and_then(|id| Uuid::parse_str(id).ok())
            else {
                continue;
            };
            if seen.insert(id) {
                ids.push(id);
            }
        }
        ids.truncate(usize::try_from(limit).unwrap_or(0));
        ids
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

    type CommitLease<'s>
        = InMemoryLease<'s>
    where
        Self: 's;

    async fn query_context<'s>(
        &'s mut self,
        selectors: &'s [&'s dyn EventSelector],
        state: &mut dyn Aggregate,
    ) -> Result<Self::CommitLease<'s>, Self::Err> {
        let mut matching: Vec<StoredRow> = self
            .events
            .iter()
            .filter(|row| matches(row, selectors))
            .cloned()
            .collect();
        matching.sort_by_key(|row| row.sequence_id);

        let head = matching.last().map(|row| row.sequence_id).unwrap_or(0);

        for row in &matching {
            state
                .include_event(test_now(), &row.event_type, &row.payload)
                .map_err(|error| InMemoryStoreErr::new(error.to_string()))?;
        }

        Ok(InMemoryLease {
            head,
            selectors,
            store: self,
        })
    }
}

pub struct InMemoryLease<'s> {
    head: i64,
    selectors: &'s [&'s dyn EventSelector],
    store: &'s mut InMemoryEventStore,
}

impl CommitLease for InMemoryLease<'_> {
    type Err = InMemoryStoreErr;

    async fn commit_events(self, events: &[&dyn ErasedEvent]) -> Result<CommitResult, Self::Err> {
        if events.is_empty() {
            return Ok(CommitResult::Committed);
        }

        for event in events {
            validate(event.event_type(), &payload_value(*event)?)?;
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
                payload: payload_string(*event)?,
            });
        }

        Ok(CommitResult::Committed)
    }
}

fn payload_string(event: &dyn ErasedEvent) -> Result<String, InMemoryStoreErr> {
    let mut json = serde_json::Serializer::new(Vec::new());
    {
        let mut erased = <dyn erased_serde::Serializer>::erase(&mut json);
        event
            .erased_serialize(&mut erased)
            .map_err(|error| InMemoryStoreErr::new(error.to_string()))?;
    }
    String::from_utf8(json.into_inner()).map_err(|error| InMemoryStoreErr::new(error.to_string()))
}

fn payload_value(event: &dyn ErasedEvent) -> Result<serde_json::Value, InMemoryStoreErr> {
    serde_json::from_str(&payload_string(event)?)
        .map_err(|error| InMemoryStoreErr::new(error.to_string()))
}

pub fn fold_rows<TA: Aggregate>(rows: &[StoredRow]) -> Result<TA, Box<dyn core::error::Error>> {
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
            serde_json::Value::String(_)
                | serde_json::Value::Number(_)
                | serde_json::Value::Bool(_)
        )
    });
    if !has_scalar {
        return Err(InMemoryStoreErr::new(format!(
            "Event {event_type} must carry at least one top-level scalar property."
        )));
    }

    Ok(())
}

pub fn matches(row: &StoredRow, selectors: &[&dyn EventSelector]) -> bool {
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
