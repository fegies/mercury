use std::sync::Arc;

use deadpool_postgres::{Config as PoolConfig, Runtime};
use tokio_postgres::NoTls;
use webshell::config::ProviderType;
use webshell::image_storage::FsImageStorage;
use webshell::oidc;
use webshell::provisioning::{
    EntraUserProvisioner, GenericUserProvisioner, UserProvisioner, ZitadelUserProvisioner,
};
use webshell::{AppConfig, AppState, build_router};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let config = match AppConfig::from_env() {
        Ok(config) => config,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    };

    let pool = match build_pool(&config) {
        Ok(pool) => pool,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    };
    if let Err(message) = create_schema(&pool).await {
        eprintln!("{message}");
        std::process::exit(1);
    }

    let image_storage = Arc::new(FsImageStorage::new(config.image_storage_base_path.clone()));
    let http = reqwest::Client::builder()
        // The OIDC traffic must not silently follow cross-origin redirects.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_else(|error| {
            eprintln!("failed to build the HTTP client: {error}");
            std::process::exit(1);
        });

    let (oidc, end_session) = match oidc::discover(&config.oidc, &http).await {
        Ok(discovered) => discovered,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    };

    let provisioner: Arc<dyn UserProvisioner> = match config.oidc.provider_type {
        ProviderType::Generic => Arc::new(GenericUserProvisioner),
        ProviderType::Zitadel => Arc::new(ZitadelUserProvisioner),
        ProviderType::Entra => Arc::new(EntraUserProvisioner::new(
            GenericUserProvisioner,
            image_storage.clone(),
            http.clone(),
        )),
    };

    let auction_config = config.auction_config;
    let store = webshell::store::StoreHandle::start(pool, auction_config);

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(());
    let state = AppState {
        config,
        store,
        bus: webshell::bus::BusHandle::new(),
        hub: webshell::live::LiveEventHub::new(),
        shutdown: shutdown_rx,
        oidc: Arc::new(oidc),
        end_session,
        http,
        provisioner,
        image_storage,
        auction_config,
    };

    // The store handle and the bus exist by now; the workers subscribe and
    // reconcile before the server accepts traffic.
    webshell::expiry::spawn(&state);
    webshell::live::spawn(&state);

    let listener = match tokio::net::TcpListener::bind(state.config.bind_addr).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("failed to bind {}: {error}", state.config.bind_addr);
            std::process::exit(1);
        }
    };

    tracing::info!("listening on {}", state.config.bind_addr);

    // The watch says what the .NET linked `ApplicationStopping` token said:
    // open stream bodies must end on shutdown, or axum's graceful shutdown
    // would wait on them forever (hyper only completes a connection when
    // its in-flight body does).
    let stop = async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(());
    };

    axum::serve(
        listener,
        build_router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(stop)
    .await
    .unwrap_or_else(|error| {
        eprintln!("server error: {error}");
        std::process::exit(1);
    });
}

fn build_pool(config: &AppConfig) -> Result<deadpool_postgres::Pool, String> {
    let mut pool_config = PoolConfig::new();
    pool_config.url = Some(config.database_url.clone());
    pool_config
        .create_pool(Some(Runtime::Tokio1), NoTls)
        .map_err(|error| format!("failed to create the database pool: {error}"))
}

async fn create_schema(pool: &deadpool_postgres::Pool) -> Result<(), String> {
    let client = pool
        .get()
        .await
        .map_err(|error| format!("failed to connect to the database: {error}"))?;
    wellspring_store_postgres::create_schema(&client)
        .await
        .map_err(|error| format!("failed to create the event store schema: {error}"))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("install SIGINT handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
