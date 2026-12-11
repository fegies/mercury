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
    pub insertion_time: OffsetDateTime,
    pub event_type: String,
    pub payload: String,
}

impl StoredRow {
    pub fn new(event: &impl Event, sequence_id: i64) -> Self {
        Self::at(event, sequence_id, test_now())
    }

    /// Same as `new`, with a custom record time — needed by the
    /// `InsertedBefore`-style time clauses.
    pub fn at(event: &impl Event, sequence_id: i64, insertion_time: OffsetDateTime) -> Self {
        Self {
            sequence_id,
            insertion_time,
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

    /// The in-memory mirror of the Postgres query builder: the first selector
    /// whose event types match and all of whose clauses hold wins.
    fn matches_selector(&self, row: &StoredRow, selectors: &[&dyn EventSelector]) -> bool {
        for selector in selectors {
            let mut matched = false;
            selector.read(&mut |types, clauses| {
                if !types.is_empty() && !types.contains(&row.event_type.as_str()) {
                    return;
                }
                let Ok(payload) = serde_json::from_str::<serde_json::Value>(&row.payload) else {
                    return;
                };
                let mut all_match = true;
                while let Some(clause) = clauses.next() {
                    let holds = clause_holds(
                        clause,
                        &payload,
                        row.insertion_time,
                        &mut |subset, linking_dimension, payload| {
                            self.not_in(subset, linking_dimension, payload)
                        },
                    );
                    all_match &= holds;
                }
                matched |= all_match;
            });
            if matched {
                return true;
            }
        }
        false
    }

    fn not_in(
        &self,
        subset: &dyn EventSelector,
        linking_dimension: &str,
        payload: &serde_json::Value,
    ) -> bool {
        // Mirrors the SQL `NOT IN` semantics: a missing linking dimension is
        // SQL NULL, so the row never matches, and a member of the inner set
        // without the linking dimension poisons the membership test entirely.
        let Some(linking_value) = payload.get(linking_dimension) else {
            return false;
        };
        let subset_selectors: [&dyn EventSelector; 1] = [subset];
        let mut contains_value = false;
        for other in &self.events {
            if !self.matches_selector(other, &subset_selectors) {
                continue;
            }
            let Ok(other_payload) = serde_json::from_str::<serde_json::Value>(&other.payload)
            else {
                return false;
            };
            let Some(member) = other_payload.get(linking_dimension) else {
                return false;
            };
            if member == linking_value {
                contains_value = true;
            }
        }
        !contains_value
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
        state: &mut impl Aggregate,
    ) -> Result<Self::CommitLease<'s>, Self::Err> {
        let mut matching: Vec<StoredRow> = self
            .events
            .iter()
            .filter(|row| self.matches_selector(row, selectors))
            .cloned()
            .collect();
        matching.sort_by_key(|row| row.sequence_id);

        let head = matching.last().map(|row| row.sequence_id).unwrap_or(0);

        for row in &matching {
            let mut deserializer = serde_json::Deserializer::from_str(&row.payload);
            state
                .include_event(row.insertion_time, &row.event_type, &mut deserializer)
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

        let conflicted = self.store.events.iter().any(|row| {
            row.sequence_id > self.head && self.store.matches_selector(row, self.selectors)
        });
        if conflicted {
            return Ok(CommitResult::ConcurrencyConflict);
        }

        for (sequence_id, event) in (self.store.max_sequence_id() + 1..).zip(events.iter()) {
            self.store.events.push(StoredRow {
                sequence_id,
                insertion_time: test_now(),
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
        let mut deserializer = serde_json::Deserializer::from_str(&row.payload);
        state.include_event(row.insertion_time, &row.event_type, &mut deserializer)?;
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

/// Row-local selector matching without table context, for direct assertions on
/// selector logic. `NotIn` needs access to the event table and therefore does
/// not match here; use `InMemoryEventStore::matches_selector` for that.
pub fn matches(row: &StoredRow, selectors: &[&dyn EventSelector]) -> bool {
    for selector in selectors {
        let mut matched = false;
        selector.read(&mut |types, clauses| {
            if !types.is_empty() && !types.contains(&row.event_type.as_str()) {
                return;
            }
            let Ok(payload) = serde_json::from_str::<serde_json::Value>(&row.payload) else {
                return;
            };
            let mut all_match = true;
            while let Some(clause) = clauses.next() {
                all_match &=
                    clause_holds(clause, &payload, row.insertion_time, &mut |_, _, _| false);
            }
            matched |= all_match;
        });
        if matched {
            return true;
        }
    }
    false
}

/// Evaluates one clause against a decoded payload. `not_in` receives the inner
/// selector, the linking dimension, and the payload; implementations mirror
/// the Postgres query builder's semantics per clause.
fn clause_holds(
    clause: wellspring::DimensionQueryClause<'_>,
    payload: &serde_json::Value,
    insertion_time: OffsetDateTime,
    not_in: &mut dyn FnMut(&dyn EventSelector, &str, &serde_json::Value) -> bool,
) -> bool {
    match clause {
        wellspring::DimensionQueryClause::ExactSubsetMatch(subset) => {
            exact_subset_match(payload, subset)
        }
        wellspring::DimensionQueryClause::LessThan { dimension, value } => {
            less_than(payload, dimension, value)
        }
        wellspring::DimensionQueryClause::InsertedBefore(boundary) => {
            // Strict comparison, mirroring `insertion_time < $n`.
            insertion_time < boundary
        }
        wellspring::DimensionQueryClause::NotIn {
            linking_dimension,
            subset,
        } => not_in(subset, linking_dimension, payload),
    }
}

fn exact_subset_match(payload: &serde_json::Value, subset: &dyn erased_serde::Serialize) -> bool {
    let dimensions = serde_json::to_value(subset)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    dimensions.iter().all(|(property, constraint)| {
        let Some(constraint) = scalar_text(constraint) else {
            return false;
        };
        payload
            .get(property)
            .and_then(scalar_text)
            .is_some_and(|text| text == constraint)
    })
}

fn less_than(
    payload: &serde_json::Value,
    dimension: &str,
    value: &dyn erased_serde::Serialize,
) -> bool {
    // Mirrors the SQL `(payload -> dim) < $value`: a missing key is SQL NULL
    // and therefore can never match.
    let Some(boundary) = serde_json::to_value(value).ok() else {
        return false;
    };
    payload
        .get(dimension)
        .is_some_and(|present| jsonb_compare(present, &boundary) == core::cmp::Ordering::Less)
}

/// Ordering following the Postgres jsonb comparison rules: rank by JSON type
/// (null, bool, number, string, array, object), then by value. This double is
/// not exact for every exotic jsonb ordering corner; numeric and string bounds
/// are covered faithfully.
fn jsonb_compare(a: &serde_json::Value, b: &serde_json::Value) -> core::cmp::Ordering {
    use core::cmp::Ordering;
    use serde_json::Value;

    fn rank(value: &Value) -> u8 {
        match value {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Number(_) => 2,
            Value::String(_) => 3,
            Value::Array(_) => 4,
            Value::Object(_) => 5,
        }
    }

    let by_rank = rank(a).cmp(&rank(b));
    if by_rank != Ordering::Equal {
        return by_rank;
    }
    match (a, b) {
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        (Value::Number(a), Value::Number(b)) => a
            .as_f64()
            .and_then(|left| b.as_f64().map(|right| left.partial_cmp(&right)))
            .flatten()
            .unwrap_or(Ordering::Equal),
        (Value::String(a), Value::String(b)) => a.cmp(b),
        (Value::Array(a), Value::Array(b)) => {
            for (left, right) in a.iter().zip(b.iter()) {
                let outcome = jsonb_compare(left, right);
                if outcome != Ordering::Equal {
                    return outcome;
                }
            }
            a.len().cmp(&b.len())
        }
        _ => Ordering::Equal,
    }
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
