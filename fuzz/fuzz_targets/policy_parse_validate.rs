//! Fuzzes `ResourcePolicy` JSON deserialization and validation (capacity, buffers, durations,
//! advance rules and the integer-millisecond conversions).
//!
//! Run with: `cargo +nightly fuzz run policy_parse_validate`

#![no_main]

use booking_core::ResourcePolicy;
use libfuzzer_sys::fuzz_target;

const MAX_INPUT_BYTES: usize = 16 * 1024;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let Ok(policy) = serde_json::from_slice::<ResourcePolicy>(data) else {
        return;
    };
    let _ = policy.validate();
});
