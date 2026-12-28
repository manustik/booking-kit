//! Fuzzes `AllocationRequest` JSON deserialization plus allocation construction (buffer
//! arithmetic and blocked-interval overflow checks).
//!
//! Run with: `cargo +nightly fuzz run allocation_request_parse`

#![no_main]

use booking_core::{Allocation, AllocationRequest, ResourcePolicy, TimeRange};
use libfuzzer_sys::fuzz_target;

const MAX_INPUT_BYTES: usize = 8 * 1024;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let Ok(request) = serde_json::from_slice::<AllocationRequest>(data) else {
        return;
    };
    if TimeRange::new(request.during.start, request.during.end).is_err() {
        return;
    }
    let policy = ResourcePolicy::default();
    let _ = Allocation::from_request(&request, &policy);
    let policy = ResourcePolicy {
        buffer_before: std::time::Duration::from_secs(15 * 60),
        buffer_after: std::time::Duration::from_secs(30 * 60),
        ..ResourcePolicy::default()
    };
    let _ = Allocation::from_request(&request, &policy);
});
