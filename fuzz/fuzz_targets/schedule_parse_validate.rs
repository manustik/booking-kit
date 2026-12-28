//! Fuzzes `Schedule` JSON deserialization, validation and bounded window resolution.
//!
//! Run with: `cargo +nightly fuzz run schedule_parse_validate`

#![no_main]

use booking_core::{Schedule, Timestamp, resolve_schedule_windows};
use libfuzzer_sys::fuzz_target;

const MAX_INPUT_BYTES: usize = 64 * 1024;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let Ok(schedule) = serde_json::from_slice::<Schedule>(data) else {
        return;
    };
    if schedule.validate().is_err() {
        return;
    }
    // Resolution walks the calendar day by day, so fuzz a bounded one-month window (the public
    // entry point also enforces its own hard day cap).
    let from: Timestamp = "2026-01-01T00:00:00Z".parse().expect("valid timestamp");
    let to: Timestamp = "2026-02-01T00:00:00Z".parse().expect("valid timestamp");
    let _ = resolve_schedule_windows(&schedule, from, to);
});
