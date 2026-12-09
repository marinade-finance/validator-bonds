//! The API's Postgres pools against a real server: the statement timeout, readiness answering from
//! its own pool while requests hold every connection, and a dead connection being replaced.
//!
//! Skipped unless `TEST_POSTGRES_URL` is set:
//!
//! TEST_POSTGRES_URL="postgresql://validator-bonds:validator-bonds@localhost:5444/validator-bonds" \
//!   cargo test -p api --test database_pool

use std::sync::Arc;
use std::time::{Duration, Instant};

use api::context::{build_pool, Context, WrappedContext};
use api::routes::internal_router;
use deadpool_postgres::Pool;
use tokio::sync::RwLock;
use tokio_postgres::error::SqlState;
use tokio_postgres::NoTls;

fn pool(url: &str, size: usize, statement_timeout: Duration) -> Pool {
    build_pool(url.parse().unwrap(), NoTls, size, statement_timeout).unwrap()
}

fn test_url() -> Option<String> {
    let url = std::env::var("TEST_POSTGRES_URL").ok();
    if url.is_none() {
        eprintln!("TEST_POSTGRES_URL not set, skipping");
    }
    url
}

#[tokio::test]
async fn a_statement_over_the_timeout_is_cancelled() {
    let Some(url) = test_url() else { return };
    let client = pool(&url, 1, Duration::from_millis(200))
        .get()
        .await
        .unwrap();

    let error = client.simple_query("SELECT pg_sleep(2)").await.unwrap_err();

    assert_eq!(error.code(), Some(&SqlState::QUERY_CANCELED), "{error}");
}

#[tokio::test]
async fn readiness_answers_while_the_request_pool_is_busy() {
    let Some(url) = test_url() else { return };
    let requests = pool(&url, 1, Duration::from_secs(30));
    let context: WrappedContext = Arc::new(RwLock::new(
        Context::new(
            requests.clone(),
            pool(&url, 1, Duration::from_secs(2)),
            Arc::new(RwLock::new(None)),
            vec![],
        )
        .unwrap(),
    ));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, internal_router(context).into_make_service())
            .await
            .unwrap()
    });
    let held = requests.get().await.unwrap();
    let busy = tokio::spawn(async move { held.simple_query("SELECT pg_sleep(1)").await });

    let started = Instant::now();
    let status = reqwest::get(format!("http://{addr}/readyz"))
        .await
        .unwrap()
        .status();

    assert_eq!(status, 200);
    assert!(started.elapsed() < Duration::from_millis(900));
    busy.await.unwrap().unwrap();
}

#[tokio::test]
async fn the_pool_serves_concurrent_queries() {
    let Some(url) = test_url() else { return };
    let pool = pool(&url, 2, Duration::from_secs(30));
    let sleep = |pool: Pool| async move {
        pool.get()
            .await
            .unwrap()
            .simple_query("SELECT pg_sleep(0.3)")
            .await
            .unwrap()
    };

    let started = Instant::now();
    tokio::join!(sleep(pool.clone()), sleep(pool.clone()));

    assert!(
        started.elapsed() < Duration::from_millis(600),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_killed_connection_is_replaced() {
    let Some(url) = test_url() else { return };
    let pool = pool(&url, 1, Duration::from_secs(30));
    let pid: i32 = {
        let client = pool.get().await.unwrap();
        client
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0)
    };
    let (killer, connection) = tokio_postgres::connect(&url, NoTls).await.unwrap();
    tokio::spawn(connection);
    killer
        .execute("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap();

    // fast recycling hands out the dead connection until a query has seen it close: two misses
    let mut answered = None;
    for _ in 0..3 {
        if let Ok(client) = pool.get().await {
            if let Ok(row) = client.query_one("SELECT pg_backend_pid()", &[]).await {
                answered = Some(row.get::<_, i32>(0));
                break;
            }
        }
    }

    let new_pid = answered.expect("the pool did not recover from a terminated connection");
    assert_ne!(new_pid, pid);
}
