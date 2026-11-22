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
use uuid::Uuid;
use wellspring::{CommitLease, CommitResult, ErasedEvent, EventStore};

use std::fmt::Write;

use crate::{PostgresStoreErr::SerializationError, scalar_extraction::extract_lock_keys};

pub struct PostgresStore<C> {
    client: C,
}

impl<C> PostgresStore<C> {
    pub fn new(client: C) -> Self {
        Self { client }
    }
}

impl<C> PostgresStore<C>
where
    C: std::ops::DerefMut<Target = Client>,
{
    pub async fn auction_ids(&self, limit: i64) -> Result<Vec<Uuid>, PostgresStoreErr> {
        let client = &*self.client;

        let rows = client
            .query_typed_raw(
                "SELECT payload->>'auctionId' FROM app_events
                    WHERE event_type = $1
                    ORDER BY sequence_id ASC
                    LIMIT $2",
                [
                    (&"AuctionCreated" as &dyn ToSql, Type::TEXT),
                    (&limit as &dyn ToSql, Type::INT8),
                ],
            )
            .await?;

        let mut rows = pin!(rows);
        let mut payload_texts = Vec::new();
        while let Some(row) = rows.next().await {
            let row = row?;
            payload_texts.push(row.get::<_, Option<String>>(0));
        }

        Ok(auction_ids_from_payload_texts(
            payload_texts.iter().map(Option::as_deref),
        ))
    }
}

#[derive(Debug)]
pub enum PostgresStoreErr {
    PostgresError(tokio_postgres::Error),
    SerializationError(Box<dyn Error + Send + Sync>),
    ResponseNotOneRow,
    InvalidPayload(String),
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
    selectors: &'s [&'s dyn wellspring::EventSelector],
    client: &'s mut Client,
}

impl core::fmt::Debug for PostgresCommitLease<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PostgresCommitLease")
            .field("sequence_id", &self.sequence_id)
            .field(
                "event_types",
                &self
                    .selectors
                    .iter()
                    .map(|s| s.event_types())
                    .collect::<Vec<_>>(),
            )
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
        state: &mut dyn wellspring::Aggregate,
    ) -> Result<Self::CommitLease<'s>, Self::Err> {
        if selectors.is_empty() {
            return Ok(PostgresCommitLease {
                sequence_id: 0,
                selectors,
                client: &mut self.client,
            });
        }

        let client = &mut *self.client;

        let rows = with_boundary_predicate(selectors, async |predicate, predicate_params| {
            let statement = format!(
                "SELECT sequence_id, insertion_time, event_type, payload::text
			        FROM app_events WHERE {} ORDER BY sequence_id ASC",
                predicate
            );

            client
                .query_typed_raw(&statement, predicate_params.iter().cloned())
                .await
        })
        .await?;

        let mut rows = pin!(rows);

        let mut max_seq_id = 0;

        while let Some(row) = rows.next().await {
            let row = row?;
            let sequence_id: i64 = row.get(0);
            let insertion_time: time::OffsetDateTime = row.get(1);
            let event_type: &str = row.get(2);
            let payload: &str = row.get(3);

            max_seq_id = sequence_id;
            state
                .include_event(insertion_time, event_type, payload)
                // `Aggregate::include_event` reports a non-Send error box; the
                // store error must stay Send, so only the message survives.
                .map_err(|error| SerializationError(error.to_string().into()))?;
        }

        Ok(PostgresCommitLease {
            sequence_id: max_seq_id,
            selectors,
            client: &mut self.client,
        })
    }
}

impl<'a> CommitLease for PostgresCommitLease<'a>
{
    type Err = PostgresStoreErr;

    async fn commit_events(
        self,
        events: &[&dyn wellspring::ErasedEvent],
    ) -> Result<wellspring::CommitResult, Self::Err> {
        if events.is_empty() {
            return Ok(CommitResult::Committed);
        }

        for event in events {
            let payload = payload_value(*event)?;
            validate_payload(event.event_type(), &payload)?;
        }

        let lock_keys = extract_lock_keys(
            self.selectors
                .iter()
                .map(|s| s.dimensions())
                .chain(events.iter().map(|e| {
                    let erased_payload: &dyn Serialize = *e;
                    erased_payload
                })),
        );

        let transaction = self.client.transaction().await?;

        transaction
            .execute_typed(
                "SELECT COUNT(pg_advisory_xact_lock(l)) FROM unnest($1) l",
                &[(&lock_keys, Type::INT8_ARRAY)],
            )
            .await?;

        let check_result =
            with_boundary_predicate(self.selectors, async |predicate, mut params| {
                let placeholder = params.len() + 1;
                params.push((&self.sequence_id, Type::INT8));

                let statement = format!(
                    "SELECT NOT EXISTS (
         			SELECT 1 FROM app_events
         			WHERE ({}) AND sequence_id > ${}
         		)",
                    predicate,
                    placeholder,
                );

                let mut rows = pin!(transaction.query_typed_raw(&statement, params).await?);

                let ok = rows
                    .as_mut()
                    .next()
                    .await
                    .ok_or_else(|| PostgresStoreErr::ResponseNotOneRow)??;

                let ok: bool = ok.get(0);

                match rows.next().await {
                    Some(Ok(_)) => return Err(PostgresStoreErr::ResponseNotOneRow),
                    Some(Err(e)) => return Err(PostgresStoreErr::PostgresError(e)),
                    _ => {}
                }

                Ok(ok)
            })
            .await?;

        if !check_result {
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
					&Json(Wrapper { inner: erased_payload }),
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

fn payload_value(event: &dyn ErasedEvent) -> Result<serde_json::Value, PostgresStoreErr> {
	let mut json = serde_json::Serializer::new(Vec::new());
	{
		let mut erased = <dyn erased_serde::Serializer>::erase(&mut json);
		event
			.erased_serialize(&mut erased)
			.map_err(|error| SerializationError(Box::new(error)))?;
	}
	serde_json::from_slice(&json.into_inner()).map_err(|error| SerializationError(Box::new(error)))
}

fn validate_payload(
	event_type: &str,
	payload: &serde_json::Value,
) -> Result<(), PostgresStoreErr> {
	let Some(properties) = payload.as_object() else {
		return Err(PostgresStoreErr::InvalidPayload(format!(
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
		return Err(PostgresStoreErr::InvalidPayload(format!(
			"Event {event_type} must carry at least one top-level scalar property."
		)));
	}

	Ok(())
}

fn auction_ids_from_payload_texts<'a, I>(payload_texts: I) -> Vec<Uuid>
where
	I: IntoIterator<Item = Option<&'a str>>,
{
	let mut ids = Vec::new();
	let mut seen = std::collections::HashSet::new();
	for id in payload_texts.into_iter().flatten() {
		let Ok(id) = Uuid::parse_str(id) else {
			continue;
		};
		if seen.insert(id) {
			ids.push(id);
		}
	}
	ids
}

async fn with_boundary_predicate<'a, T, TF>(selectors: &[&'a dyn wellspring::EventSelector], cb: TF) -> T
where
    TF: for<'i> AsyncFnOnce(String, Vec<(&'i dyn ToSql, Type)>) -> T,
{
    let params: Vec<_> = selectors
        .iter()
        .map(|s| {
            (
                s.event_types(),
                Json(Wrapper {
                    inner: s.dimensions(),
                }),
            )
        })
        .collect();

    let n = params.len();

	let params: Vec<_> = params
		.iter()
		.flat_map(|(t, c)| {
			[
				(t as &dyn ToSql, Type::TEXT_ARRAY),
				(c as &dyn ToSql, Type::JSONB),
			]
		})
		.collect();

	if selectors.is_empty() {
		return cb("FALSE".to_owned(), params).await;
	}

	let mut predicate = String::new();
    for i in 1..=n {
        if i > 1 {
            predicate.push_str(" OR ");
        }

        write!(
            &mut predicate,
            "(event_type = ANY(${}) AND payload @> ${})",
            2 * i - 1,
            2 * i,
        )
        .unwrap();
    }

    cb(predicate, params).await
}

#[cfg(test)]
mod tests {
	use super::auction_ids_from_payload_texts;
	use uuid::Uuid;

	#[test]
	fn dedups_first_occurrence_in_scan_order() {
		let a = "00000000-0000-0000-0000-00000000000a";
		let b = "00000000-0000-0000-0000-00000000000b";
		let ids = auction_ids_from_payload_texts([Some(a), Some(b), Some(a), Some(b)]);
		assert_eq!(ids, [Uuid::parse_str(a).unwrap(), Uuid::parse_str(b).unwrap()]);
	}

	#[test]
	fn skips_missing_and_malformed_values() {
		let a = "00000000-0000-0000-0000-00000000000a";
		let ids = auction_ids_from_payload_texts([None, Some("garbage"), Some(a), None]);
		assert_eq!(ids, [Uuid::parse_str(a).unwrap()]);
	}

	#[test]
	fn empty_input_yields_no_ids() {
		assert!(auction_ids_from_payload_texts(Vec::<Option<&str>>::new()).is_empty());
	}
}
