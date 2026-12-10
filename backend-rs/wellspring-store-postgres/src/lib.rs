mod query;
mod scalar_extraction;
pub mod schema;
pub use schema::{TABLE_NAME, create_schema};

use std::{error::Error, fmt::Display, pin::pin};

use erased_serde::Serialize;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio_postgres::{
    Client,
    binary_copy::BinaryCopyInWriter,
    types::{Json, ToSql, Type},
};
use wellspring::{CommitLease, CommitResult, EventStore};

use crate::query::CompiledCondition;

pub struct PostgresStore<C> {
    client: C,
}

impl<C> PostgresStore<C> {
    pub fn new(client: C) -> Self {
        Self { client }
    }
}

pub struct StoredEvent {
    pub sequence_id: i64,
    pub insertion_time: time::OffsetDateTime,
    pub event_type: String,
    pub payload: String,
}

#[derive(Debug)]
pub enum PostgresStoreErr {
    PostgresError(tokio_postgres::Error),
    SerializationError(Box<dyn Error + Send + Sync>),
    ResponseNotOneRow,
    InvalidPayload(String),
    MaxSelectorDepthExceeded,
}

impl Error for PostgresStoreErr {}
impl Display for PostgresStoreErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PostgresStoreErr::PostgresError(error) => write!(f, "DB error: {error}"),
            PostgresStoreErr::SerializationError(error) => {
                write!(f, "Serialization error: {error}")
            }
            PostgresStoreErr::ResponseNotOneRow => {
                write!(f, "Check result was not exactly one row")
            }
            PostgresStoreErr::InvalidPayload(message) => {
                write!(f, "{message}")
            }
            PostgresStoreErr::MaxSelectorDepthExceeded => {
                write!(f, "The selectors are nested too deeply")
            }
        }
    }
}
impl From<tokio_postgres::Error> for PostgresStoreErr {
    fn from(value: tokio_postgres::Error) -> Self {
        Self::PostgresError(value)
    }
}

/// Set-identity fingerprint of the read snapshot. Accumulated from the rows
/// as they stream out of the read statement inside `query_context`, so it
/// always describes exactly the snapshot that seeded the aggregate.
///
/// The fingerprint is a SHA-256 over the sequence ids of the read rows as
/// decimal strings joined by commas in read order (`ORDER BY sequence_id`),
/// plus the row count. The commit re-check recomputes the digest server-side
/// (`string_agg(sequence_id::text, ',' ORDER BY sequence_id)` over the live
/// match set), so the two sides must consume identically encoded input.
/// Anything that changes the match set between read and commit — new rows,
/// but also rows flipping out of a `NotIn` condition when its inner set
/// grows — produces a different fingerprint.
///
/// Digesting the outer match set alone is complete: a flip necessarily
/// removes one of the read rows from the match set, while inner-set growth
/// that flips nothing cannot change the context the decision was made from.
///
/// A plain XOR or sum over the ids would silently cancel against one another
/// (e.g. `{1,2} -> {3}`), hence a digest over the joined id list together
/// with the count.
struct WatchDigest {
    hasher: Sha256,
    count: u64,
}

impl WatchDigest {
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
            count: 0,
        }
    }

    fn absorb(&mut self, sequence_id: i64) {
        if self.count != 0 {
            self.hasher.update(b",");
        }
        self.hasher.update(sequence_id.to_string().as_bytes());
        self.count += 1;
    }

    /// Must match the SQL in `commit_events`: canonical decimal ids, joined
    /// by single commas, no trailing separator.
    fn matches(&self, live_digest: &[u8], live_count: u64) -> bool {
        self.hasher.clone().finalize().as_slice() == live_digest && self.count == live_count
    }
}

pub struct PostgresCommitLease<'s> {
    sequence_id: i64,
    condition: CompiledCondition<'s>,
    watch: Option<WatchDigest>,
    client: &'s mut Client,
}

impl core::fmt::Debug for PostgresCommitLease<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PostgresCommitLease")
            .field("sequence_id", &self.sequence_id)
            // .field(
            //     "event_types",
            //     &self
            //         .selectors
            //         .iter()
            //         .map(|s| s.event_types())
            //         .collect::<Vec<_>>(),
            // )
            .finish()
    }
}

impl<C> EventStore for PostgresStore<C>
where
    C: std::ops::DerefMut<Target = Client>,
{
    type Err = PostgresStoreErr;

    type CommitLease<'s>
        = PostgresCommitLease<'s>
    where
        Self: 's;

    async fn query_context<'s>(
        &'s mut self,
        selectors: &'s [&'s dyn wellspring::EventSelector],
        state: &mut impl wellspring::Aggregate,
    ) -> Result<Self::CommitLease<'s>, Self::Err> {
        let condition = query::build_query(selectors)?;
        let mut watch = condition.contains_not_in.then(WatchDigest::new);

        if selectors.is_empty() {
            return Ok(PostgresCommitLease {
                sequence_id: 0,
                condition,
                watch,
                client: &mut self.client,
            });
        }

        let client = &mut *self.client;

        let rows = client
            .query_typed_raw(
                &format!(
                    "SELECT sequence_id, insertion_time, event_type, payload::text
			        FROM app_events WHERE {} ORDER BY sequence_id ASC",
                    condition.query
                ),
                condition.parameters.iter().map(|p| p.as_sql()),
            )
            .await?;
        let mut rows = pin!(rows);

        let mut max_seq_id = 0;

        while let Some(row) = rows.next().await {
            let row = row?;
            let sequence_id: i64 = row.get(0);
            let insertion_time: time::OffsetDateTime = row.get(1);
            let event_type: &str = row.get(2);
            let payload: &str = row.get(3);

            let mut payload = serde_json::Deserializer::from_str(payload);

            max_seq_id = sequence_id;
            if let Some(watch) = watch.as_mut() {
                watch.absorb(sequence_id);
            }
            state
                .include_event(insertion_time, event_type, &mut payload)
                .map_err(|e| PostgresStoreErr::SerializationError(Box::new(e)))?;
        }

        Ok(PostgresCommitLease {
            sequence_id: max_seq_id,
            condition,
            watch,
            client: &mut self.client,
        })
    }
}

impl<'a> CommitLease for PostgresCommitLease<'a> {
    type Err = PostgresStoreErr;

    async fn commit_events(
        self,
        events: &[&dyn wellspring::ErasedEvent],
    ) -> Result<wellspring::CommitResult, Self::Err> {
        if events.is_empty() {
            return Ok(CommitResult::Committed);
        }

        let mut lock_keys = self.condition.lock_keys;
        for event in events {
            lock_keys.append_dimension(*event);
        }
        let lock_keys = lock_keys.finish();

        let transaction = self.client.transaction().await?;

        transaction
            .execute_typed(
                "SELECT (SELECT COUNT(pg_advisory_xact_lock_shared(l)) FROM unnest($1) l)
                    + (SELECT COUNT(pg_advisory_xact_lock(v)) FROM unnest($2) v)",
                &[
                    (&lock_keys.key_keys, Type::INT8_ARRAY),
                    (&lock_keys.kv_keys, Type::INT8_ARRAY),
                ],
            )
            .await?;

        let row = transaction
            .query_typed_raw(
                &format!(
                    // COALESCE keeps the row decodable when the condition does
                    // not match anything: a NULL max must read as a zero head,
                    // mirroring `query_context`'s initial boundary. The digest
                    // input must consume exactly what `WatchDigest::absorb`
                    // consumes; see the struct's docs for why the head check
                    // alone does not detect snapshot changes.
                    "SELECT COALESCE(MAX(sequence_id), 0),
                            sha256(convert_to(COALESCE(string_agg(sequence_id::text, ',' ORDER BY sequence_id), ''), 'UTF8')),
                            COUNT(*)
                     FROM app_events WHERE ({})",
                    self.condition.query
                ),
                self.condition.parameters.iter().map(|p| p.as_sql()),
            )
            .await?;
        let mut row = pin!(row);
        let row = row
            .as_mut()
            .next()
            .await
            .ok_or_else(|| PostgresStoreErr::ResponseNotOneRow)??;
        let max_seq_id: i64 = row.get(0);
        let live_digest: Vec<u8> = row.get(1);
        let live_count: u64 = row.get::<_, i64>(2).max(0) as u64;

        let stale = max_seq_id > self.sequence_id
            || self
                .watch
                .as_ref()
                .is_some_and(|watch| !watch.matches(&live_digest, live_count));

        if stale {
            return Ok(wellspring::CommitResult::ConcurrencyConflict);
        }

        let writer = transaction
            .copy_in("COPY app_events (event_type, payload) FROM STDIN (FORMAT BINARY)")
            .await?;
        let mut writer = pin!(BinaryCopyInWriter::new(writer, &[Type::TEXT, Type::JSONB]));

        for event in events {
            let erased_payload: &dyn Serialize = *event;
            writer
                .as_mut()
                .write_raw([
                    &event.event_type() as &dyn ToSql,
                    &Json(Wrapper {
                        inner: erased_payload,
                    }),
                ])
                .await?;
        }

        writer.finish().await?;
        transaction.commit().await?;

        Ok(wellspring::CommitResult::Committed)
    }
}

struct Wrapper<'w> {
    inner: &'w dyn erased_serde::Serialize,
}
impl std::fmt::Debug for Wrapper<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match serde_json::to_string(self.inner) {
            Ok(json) => f.debug_tuple("Wrapper").field(&json).finish(),
            Err(e) => write!(f, "Error formatting as json: {e:?}"),
        }
    }
}
impl serde::Serialize for Wrapper<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.inner.serialize(serializer)
    }
}
