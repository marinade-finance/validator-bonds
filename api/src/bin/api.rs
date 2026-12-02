use anyhow::Context as _;
use api::context::{
    build_pool, Context, ProtectedEvents, WrappedContext, POOL_MAX_SIZE, READINESS_POOL_SIZE,
    READINESS_STATEMENT_TIMEOUT, STATEMENT_TIMEOUT,
};
use api::dto::ProtectedEventRecord;
use api::repositories::common::postgres_tls_config;
use api::repositories::protected_events::spawn_protected_events_cache;
use api::repositories::verified_validators as verified_validators_repo;
use api::routes::{build_app, internal_router};
use axum::extract::Request;
use axum::ServiceExt;
use clap::Parser;
use env_logger::Env;
use log::{error, info, warn};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::RwLock;

/// Internal port for Prometheus metrics + health, scraped via a dedicated
/// metrics `Service` annotated `prometheus.io/port: "9000"`. Kept off the
/// public port.
const INTERNAL_PORT: u16 = 9000;

#[derive(Debug, Parser)]
pub struct Params {
    #[arg(long = "postgres-url")]
    pub postgres_url: String,

    #[arg(long = "postgres-ssl-root-cert", env = "PG_SSLROOTCERT")]
    pub postgres_ssl_root_cert: String,

    #[arg(long = "gcp-project-id")]
    pub gcp_project_id: Option<String>,

    #[arg(long = "gcp-sa-key")]
    pub gcp_sa_key: Option<String>,

    /// Serve /protected-events from this JSON file (an array of protected event records) instead of
    /// BigQuery. For offline testing; cannot be combined with the GCP parameters.
    #[arg(long = "protected-events-file")]
    pub protected_events_file: Option<String>,

    #[arg(long = "port", default_value = "8000")]
    pub port: u16,

    #[arg(long = "verified-validators-config")]
    pub verified_validators_config: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(Env::default().default_filter_or("info")).init();
    info!("Launching API");

    let params = Params::parse();

    let (config, connector) =
        postgres_tls_config(&params.postgres_url, &params.postgres_ssl_root_cert)?;
    let psql_pool = build_pool(
        config.clone(),
        connector.clone(),
        POOL_MAX_SIZE,
        STATEMENT_TIMEOUT,
    )?;
    let readiness_pool = build_pool(
        config,
        connector,
        READINESS_POOL_SIZE,
        READINESS_STATEMENT_TIMEOUT,
    )?;
    drop(
        psql_pool
            .get()
            .await
            .context("Failed to connect to Postgres")?,
    );

    let verified_validators = match &params.verified_validators_config {
        Some(path) => verified_validators_repo::load_verified_validators(path)
            .with_context(|| format!("Failed to load verified validators config from {path}"))?,
        None => {
            warn!("Verified validators config not provided, will serve an empty list.");
            vec![]
        }
    };

    let protected_event_records = Arc::new(RwLock::new(None));
    let context: WrappedContext = Arc::new(RwLock::new(Context::new(
        psql_pool,
        readiness_pool,
        protected_event_records.clone(),
        verified_validators,
    )?));

    match (
        params.gcp_project_id,
        params.gcp_sa_key,
        params.protected_events_file,
    ) {
        (None, None, Some(path)) => {
            info!("Loading protected events from {path}.");
            let records: Vec<ProtectedEventRecord> = serde_json::from_reader(
                std::fs::File::open(&path).with_context(|| format!("Failed to open {path}"))?,
            )
            .with_context(|| format!("Failed to parse protected events from {path}"))?;
            *protected_event_records.write().await = Some(ProtectedEvents::new(records)?);
        }
        (_, _, Some(_)) => anyhow::bail!("--protected-events-file excludes the GCP parameters."),
        (Some(gcp_project_id), Some(gcp_sa_key), None) => {
            info!("Spawning protected events cache.");
            spawn_protected_events_cache(gcp_sa_key, gcp_project_id, protected_event_records).await;
        }
        (None, None, None) => {
            error!("GCP parameters not provided, /protected-events will answer 500.")
        }
        (_, _, None) => anyhow::bail!("All GCP parameters must be used together."),
    };

    if params.port == INTERNAL_PORT {
        anyhow::bail!("Public port must differ from internal port {INTERNAL_PORT}");
    }

    let public_addr = SocketAddr::from(([0, 0, 0, 0], params.port));
    let internal_addr = SocketAddr::from(([0, 0, 0, 0], INTERNAL_PORT));

    let public_listener = TcpListener::bind(public_addr).await?;
    let internal_listener = TcpListener::bind(internal_addr).await?;

    let app = build_app(context.clone());
    let internal = internal_router(context);

    info!("Serving public API on {public_addr}, metrics/health on {internal_addr}");

    // ConnectInfo is required so the rate limiter can fall back to the peer IP
    // when `cf-connecting-ip` is absent.
    let public_server = tokio::spawn(async move {
        axum::serve(
            public_listener,
            ServiceExt::<Request>::into_make_service_with_connect_info::<SocketAddr>(app),
        )
        .await
    });
    let internal_server =
        tokio::spawn(
            async move { axum::serve(internal_listener, internal.into_make_service()).await },
        );

    // If either server exits (always an error in practice), surface it and exit non-zero.
    tokio::select! {
        res = public_server => anyhow::bail!("Public API server stopped: {res:?}"),
        res = internal_server => anyhow::bail!("Internal server stopped: {res:?}"),
    }
}
