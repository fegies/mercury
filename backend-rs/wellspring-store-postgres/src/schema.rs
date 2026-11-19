use tokio_postgres::Client;

use crate::PostgresStoreErr;

/// Port of `EventStoreSchema`: table shape, indexes, and identity defaults are
/// identical to the C# implementation. The `assert_true` helper is not ported —
/// the Rust store reads the boundary check's boolean directly.
pub const TABLE_NAME: &str = "app_events";

pub async fn create_schema(client: &Client) -> Result<(), PostgresStoreErr> {
	client
		.batch_execute(&format!(
			"CREATE TABLE IF NOT EXISTS {TABLE_NAME} (
				sequence_id    bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
				insertion_time timestamptz NOT NULL DEFAULT now(),
				event_type     text NOT NULL,
				payload        jsonb NOT NULL
			);
			CREATE INDEX IF NOT EXISTS {TABLE_NAME}_eventtypes ON {TABLE_NAME} (event_type);
			CREATE INDEX IF NOT EXISTS {TABLE_NAME}_payload_gin ON {TABLE_NAME} USING gin (payload jsonb_path_ops);"
		))
		.await?;

	Ok(())
}
