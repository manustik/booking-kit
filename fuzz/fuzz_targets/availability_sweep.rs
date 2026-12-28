//! Fuzzes availability arithmetic: `TimeRange` construction, `merge_ranges` and `peak_usage`
//! over arbitrary bounded interval/unit inputs (sorting, overlap merging and capacity sweeps).

#![no_main]

use booking_core::{AllocationRow, ResourceId, TimeRange, Timestamp, merge_ranges, peak_usage};
use libfuzzer_sys::fuzz_target;
use serde::Deserialize;
use std::num::NonZeroU32;

const MAX_INPUT_BYTES: usize = 32 * 1024;
const MAX_RANGES: usize = 128;

#[derive(Deserialize)]
struct Input {
    #[serde(default)]
    capacity: u32,
    #[serde(default)]
    ranges: Vec<[i64; 2]>,
}

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let Ok(input) = serde_json::from_slice::<Input>(data) else {
        return;
    };
    let resource_id = ResourceId::new();
    let capacity = input.capacity.max(1);
    let mut ranges = Vec::new();
    let mut rows = Vec::new();
    let mut total_units: u64 = 0;
    for (index, pair) in input.ranges.iter().take(MAX_RANGES).enumerate() {
        let (Some(start), Some(end)) = (
            Timestamp::from_millisecond(pair[0]),
            Timestamp::from_millisecond(pair[1]),
        ) else {
            continue;
        };
        let Ok(range) = TimeRange::new(start, end) else {
            continue;
        };
        let units = u32::try_from(index).unwrap_or(0) % capacity.min(16) + 1;
        let Some(units) = NonZeroU32::new(units) else {
            continue;
        };
        total_units += u64::from(units.get());
        ranges.push(range);
        rows.push(AllocationRow {
            resource_id,
            blocked: range,
            units,
        });
    }

    let merged = merge_ranges(&mut ranges);
    for pair in merged.windows(2) {
        assert!(pair[0].start < pair[0].end);
        assert!(
            pair[0].end < pair[1].start,
            "merged ranges must be disjoint"
        );
    }
    if let (Some(first), Some(last)) = (merged.first(), merged.last()) {
        if let Ok(window) = TimeRange::new(first.start, last.end) {
            let peak = peak_usage(&rows, window);
            assert!(u64::from(peak) <= total_units);
        }
    }
});
