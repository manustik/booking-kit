use async_trait::async_trait;
use booking_store_sqlite::SqliteStore;
use std::sync::Arc;
use tempfile::TempDir;

/// Store wrapper that keeps the temporary directory alive for the duration of the test.
#[derive(Clone)]
struct TestStore {
    inner: SqliteStore,
    _dir: Arc<TempDir>,
}

#[async_trait]
impl booking_core::Store for TestStore {
    async fn begin(&self) -> Result<Box<dyn booking_core::StoreTx>, booking_core::StoreError> {
        self.inner.begin().await
    }

    async fn snapshot(&self) -> Result<Box<dyn booking_core::StoreTx>, booking_core::StoreError> {
        self.inner.snapshot().await
    }
}

async fn fresh_store() -> TestStore {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("booking.sqlite");
    let store = SqliteStore::connect(&path).await.expect("sqlite store");
    TestStore {
        inner: store,
        _dir: Arc::new(dir),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_store_passes_conformance() {
    booking_conformance::run_all(|| {
        // `run_all` builds a fresh store per scenario through a synchronous factory; the outer
        // runtime is multi-threaded, so `block_in_place` lets us create the store asynchronously.
        tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(fresh_store()))
    })
    .await;
}
