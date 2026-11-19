//! End-to-end test against a real PostgreSQL. Runs only when WELLSPRING_PG_HOST
//! is set (a unix-socket directory is expected); otherwise the test is skipped.
//!
//! Local run:
//! ```sh
//! tmp=$(mktemp -d)
//! nix develop -c bash -c "initdb -D $tmp/data -A trust && \
//!   pg_ctl -D $tmp/data -o '-k $tmp -p 5433 -c listen_addresses=' -l $tmp/log start && \
//!   createdb -h $tmp -p 5433 mercury && \
//!   cd backend-rs && WELLSPRING_PG_HOST=$tmp WELLSPRING_PG_PORT=5433 \
//!   cargo test -p wellspring-store-postgres --test live && \
//!   pg_ctl -D $tmp/data stop"
//! ```

use tokio_postgres::types::Json;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

use wellspring::{CommitLease, CommitResult, EventStore, evaluate_event_async};
use wellspring_store_postgres::{PostgresStore, create_schema};

use appcore::config::AuctionConfig;
use appcore::evaluators::CreateAuction;
use appcore::services::AuctionService;
use appcore::{AuctionCreated, AuctionState, AuctionSelector};

fn connect_config() -> Option<tokio_postgres::Config> {
	let host = std::env::var("WELLSPRING_PG_HOST").ok()?;
	let mut config = tokio_postgres::Config::new();
	config
		.host(&host)
		.port(
			std::env::var("WELLSPRING_PG_PORT")
				.ok()
				.map(|port| port.parse().expect("WELLSPRING_PG_PORT must be a port number"))
				.unwrap_or(5432),
		)
		.user(
			std::env::var("WELLSPRING_PG_USER")
				.ok()
				.as_deref()
				.unwrap_or(whoami()),
		)
		.dbname(
			std::env::var("WELLSPRING_PG_DB")
				.ok()
				.as_deref()
				.unwrap_or("mercury"),
		);
	Some(config)
}

fn whoami() -> &'static str {
	std::env::var("USER").unwrap_or_else(|_| "postgres".into()).leak()
}

async fn connect() -> Option<Client> {
	let config = connect_config()?;
	let (client, connection) = config.connect(NoTls).await.expect("connect");
	tokio::spawn(connection);
	Some(client)
}

#[tokio::test]
async fn postgres_store_round_trip() {
	let Some(client) = connect().await else {
		eprintln!("skipping: WELLSPRING_PG_HOST not set");
		return;
	};
	create_schema(&client).await.unwrap();

	let mut store = PostgresStore::new(client);
	let auction_id = Uuid::new_v4();
	let input = AuctionCreated {
		auction_id,
		title: "Integration Auction".into(),
		description: "End-to-end".into(),
		minimum_price: rust_decimal::Decimal::new(2500, 2),
		closure_time: time::OffsetDateTime::now_utc() + time::Duration::days(7),
		is_published: Some(true),
	};

	// Commit through the full decision -> lease -> COPY path.
	let decision = CreateAuction::new(input, time::OffsetDateTime::now_utc());
	let created_id = evaluate_event_async(&decision, &mut store)
		.await
		.unwrap()
		.unwrap();
	assert_eq!(created_id, auction_id);

	// Read back through the predicate -> ::text cast -> aggregate fold path.
	let mut service = AuctionService::new(&mut store, AuctionConfig::default());
	let state = service.get_auction_state(auction_id).await.unwrap();
	assert_eq!(state.title, "Integration Auction");
	assert_eq!(state.minimum_price, rust_decimal::Decimal::new(2500, 2));
	assert!(state.is_published);

	// A zero-dimension selector must match rows: `payload @> '{}'`.
	let ids = service.get_all_auction_ids().await.unwrap();
	assert!(ids.contains(&auction_id));

	// A stale boundary must report a conflict: a concurrent writer lands
	// between the read and the commit.
	let selectors = [AuctionSelector::for_auction(auction_id)];
	let (_, lease) = store
		.query_context::<AuctionState, _>(&selectors)
		.await
		.unwrap();

	let payload = serde_json::json!({
		"auctionId": auction_id.to_string(),
		"bidderId": Uuid::new_v4().to_string(),
		"maximumAmount": "12.50",
	});
	let raw_client = match connect_config() {
		Some(config) => {
			let (client, connection) = config.connect(NoTls).await.unwrap();
			tokio::spawn(connection);
			client
		}
		None => unreachable!(),
	};
	raw_client
		.execute(
			"INSERT INTO app_events (event_type, payload) VALUES ($1, $2)",
			&[&"BidPlaced", &Json(&payload)],
		)
		.await
		.unwrap();

	let result = lease
		.commit_events([appcore::BidPlaced {
			auction_id,
			bidder_id: Uuid::new_v4(),
			maximum_amount: rust_decimal::Decimal::new(1500, 2),
			timestamp: time::OffsetDateTime::now_utc(),
		}])
		.await
		.unwrap();

	assert_eq!(result, CommitResult::ConcurrencyConflict);
}
