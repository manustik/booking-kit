use booking_store_memory::MemoryStore;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn memory_store_passes_conformance() {
    booking_conformance::run_all(MemoryStore::new).await;
}
