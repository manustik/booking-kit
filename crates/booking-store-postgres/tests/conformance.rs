use booking_store_postgres::PostgresStore;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

static SCHEMA_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Creates a fresh isolated schema in the test database, installs `btree_gist` in `public`
/// (once per database) and returns a store whose embedded migrations ran inside that schema.
async fn fresh_store(base_url: &str) -> PostgresStore {
    let schema = format!(
        "booking_test_{}_{}",
        std::process::id(),
        SCHEMA_COUNTER.fetch_add(1, Ordering::SeqCst)
    );
    let admin_pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(base_url)
        .await
        .expect("connect to TEST_DATABASE_URL");
    sqlx::query("create extension if not exists btree_gist with schema public")
        .execute(&admin_pool)
        .await
        .expect("install btree_gist");
    // `schema` is generated from this process id and a numeric counter, never from external input.
    sqlx::query(sqlx::AssertSqlSafe(format!("create schema {schema}")))
        .execute(&admin_pool)
        .await
        .expect("create test schema");
    admin_pool.close().await;

    let search_path = format!("{schema},public");
    let options = PgConnectOptions::from_str(base_url)
        .expect("valid TEST_DATABASE_URL")
        .options([("search_path", search_path.as_str())]);
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await
        .expect("connect to test schema");
    PostgresStore::from_pool(pool)
        .await
        .expect("migrate test schema")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_store_passes_conformance() {
    let Ok(base_url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("TEST_DATABASE_URL is not set; skipping PostgreSQL conformance test");
        return;
    };
    booking_conformance::run_all(|| {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(fresh_store(&base_url))
        })
    })
    .await;
}
