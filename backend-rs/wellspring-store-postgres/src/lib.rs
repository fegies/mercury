mod query;
mod scalar_extraction;
pub mod schema;
pub use schema::{TABLE_NAME, create_schema};

use std::{error::Error, fmt::Display, pin::pin};

use erased_serde::Serialize;
use futures_util::StreamExt;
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

pub struct PostgresCommitLease<'s> {
    sequence_id: i64,
    condition: CompiledCondition<'s>,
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

        if selectors.is_empty() {
            return Ok(PostgresCommitLease {
                sequence_id: 0,
                condition,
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
            state
                .include_event(insertion_time, event_type, &mut payload)
                .map_err(|e| PostgresStoreErr::SerializationError(Box::new(e)))?;
        }

        Ok(PostgresCommitLease {
            sequence_id: max_seq_id,
            condition,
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
                "SELECT COUNT(pg_advisory_xact_lock_shared(l)) FROM unnest($1) l + COUNT(pg_advisory_xact_lock(v)) FROM unnest($2)",
                &[(&lock_keys.key_keys, Type::INT8_ARRAY), (&lock_keys.kv_keys, Type::INT8_ARRAY)],
            )
            .await?;

        let row = transaction
            .query_typed_raw(
                &format!(
                    "SELECT MAX(sequence_id) from app_events where ({})",
                    self.condition.query
                ),
                self.condition.parameters.iter().map(|p| p.as_sql()),
            )
            .await?;
        let mut row = pin!(row);
        let max_seq_id = row
            .as_mut()
            .next()
            .await
            .ok_or_else(|| PostgresStoreErr::ResponseNotOneRow)??
            .get::<_, i64>(0);

        if max_seq_id > self.sequence_id {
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
