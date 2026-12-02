//! axum router composition for the public API and the internal metrics server.
//!
//! Split into small public building blocks so both `bin/api.rs` and the HTTP
//! integration tests assemble the *same* middleware stack. The public read
//! rate-limit tier is applied to its route group before the global
//! CORS/compression/metrics layers, so a 429 from the limiter still flows out
//! through CORS (carrying the CORS headers).

use std::sync::Arc;
use std::time::Duration;

use axum::extract::Request;
use axum::http::{header, HeaderName, Method, StatusCode};
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use tokio::sync::Semaphore;
use tower_governor::governor::GovernorConfigBuilder;
use tower_governor::GovernorLayer;
use tower_http::compression::CompressionLayer;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::normalize_path::NormalizePath;
use tower_http::timeout::TimeoutLayer;

use crate::api_docs::ApiDoc;
use crate::context::WrappedContext;
use crate::handlers::{
    bonds, collected_stake, direct_staking_allocation, docs, protected_events,
    protected_validators, verified_validators,
};
use crate::metrics::{healthz, metrics_handler, readyz, track_metrics};
use crate::rate_limit::CfConnectingIpKeyExtractor;

/// Public read tier: 30 rps per IP.
const PUBLIC_RATE_PER_SEC: u32 = 30;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_IN_FLIGHT_REQUESTS: usize = 128;

/// How often the background task evicts fully-replenished per-IP buckets from
/// the limiter's keyed store. tower_governor's `DashMapStateStore` never evicts
/// on its own, so without this sweep the map grows with every unique observed
/// IP until process restart.
const LIMITER_GC_INTERVAL: Duration = Duration::from_secs(60);

/// Routes that need no DB `Context` (also the testable middleware surface).
pub fn meta_routes() -> Router {
    Router::new()
        .route("/", get(|| async { "API for Validator Bonds 2.0" }))
        .route(
            "/docs.json",
            get(|| async { axum::Json(<ApiDoc as utoipa::OpenApi>::openapi()) }),
        )
        .route("/docs", get(docs::handler))
}

/// Public read routes backed by the DB/cache.
pub fn public_data_routes(context: WrappedContext) -> Router {
    #[allow(deprecated)] // /bonds is intentionally kept as a deprecated alias
    Router::new()
        .route("/bonds", get(bonds::handler))
        .route("/bonds/bidding", get(bonds::handler_bidding))
        .route(
            "/bonds/bidding/auction",
            get(bonds::handler_bidding_auction),
        )
        .route("/bonds/institutional", get(bonds::handler_institutional))
        .route("/protected-events", get(protected_events::handler))
        .route("/v1/protected-events", get(protected_events::handler_v1))
        .route(
            "/v1/protected-events/allocation",
            get(direct_staking_allocation::handler),
        )
        // The /validators family is versioned; the unversioned paths were removed, not aliased.
        .route("/v1/validators/verified", get(verified_validators::handler))
        .route(
            "/v1/validators/protected",
            get(protected_validators::handler),
        )
        .route("/v1/validators/stake", get(collected_stake::handler))
        .with_state(context)
}

/// Per-IP (`cf-connecting-ip`) rate limit, burst = rps. Built inline so
/// tower_governor's multi-parameter layer type stays fully inferred against
/// the axum router. `period` is the refill interval (rate⁻¹), not the rate.
pub fn with_public_rate_limit(router: Router) -> Router {
    let config = GovernorConfigBuilder::default()
        .key_extractor(CfConnectingIpKeyExtractor)
        .period(Duration::from_nanos(
            1_000_000_000 / PUBLIC_RATE_PER_SEC as u64,
        ))
        .burst_size(PUBLIC_RATE_PER_SEC)
        .finish()
        .expect("valid public rate-limit config");

    // tower_governor keeps no internal cleanup task; sweep replenished buckets
    // ourselves so the keyed store doesn't grow unbounded per unique IP.
    let limiter = config.limiter().clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(LIMITER_GC_INTERVAL);
        ticker.tick().await; // first tick is immediate; skip the empty-map sweep at boot
        loop {
            ticker.tick().await;
            limiter.retain_recent();
        }
    });

    router.layer(GovernorLayer::new(config))
}

/// A request past `timeout` answers 408; one arriving while `max_in_flight` run answers 503 at once.
pub fn with_request_limits(router: Router, timeout: Duration, max_in_flight: usize) -> Router {
    let in_flight = Arc::new(Semaphore::new(max_in_flight));
    router
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            timeout,
        ))
        .layer(axum::middleware::from_fn(
            move |request: Request, next: Next| {
                let in_flight = in_flight.clone();
                async move {
                    match in_flight.try_acquire_owned() {
                        Ok(_permit) => next.run(request).await,
                        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    }
                }
            },
        ))
}

/// Global outermost middleware: request limits and metrics (innermost), gzip, CORS (outermost so
/// rate-limit 429s still carry CORS headers).
pub fn with_global_middleware(router: Router) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::any())
        .allow_methods([Method::GET])
        .allow_headers([
            header::USER_AGENT,
            HeaderName::from_static("sec-fetch-mode"),
            header::REFERER,
            header::CONTENT_TYPE,
            header::ORIGIN,
            header::ACCESS_CONTROL_REQUEST_METHOD,
            header::ACCESS_CONTROL_REQUEST_HEADERS,
        ]);

    with_request_limits(router, REQUEST_TIMEOUT, MAX_IN_FLIGHT_REQUESTS)
        .layer(axum::middleware::from_fn(track_metrics))
        .layer(CompressionLayer::new())
        .layer(cors)
}

/// Full public app: meta + data routes (public tier) wrapped in the global
/// middleware.
pub fn build_app(context: WrappedContext) -> NormalizePath<Router> {
    let public = with_public_rate_limit(meta_routes().merge(public_data_routes(context)));
    with_trailing_slash_tolerance(with_global_middleware(public))
}

/// Outermost, so it rewrites the path before routing: warp matched `/bonds/`
/// as `/bonds`, axum does not, and clients rely on the old tolerance.
pub fn with_trailing_slash_tolerance(router: Router) -> NormalizePath<Router> {
    NormalizePath::trim_trailing_slash(router)
}

/// Internal `:9000` server: Prometheus metrics + liveness/readiness.
/// `readyz` checks DB connectivity, hence the shared `Context` state.
pub fn internal_router(context: WrappedContext) -> Router {
    Router::new()
        .route("/metrics", get(metrics_handler))
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(context)
}
