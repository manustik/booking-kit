//! Property-based tests for the pure interval/capacity and schedule maths.
//!
//! These complement the deterministic conformance tests by checking invariants over thousands of
//! generated cases (capacity sweeps, interval merging and civil DST windows).

use booking_core::{
    AllocationRow, ResourceId, Schedule, TimeRange, Timestamp, Weekday, WeeklyWindow, merge_ranges,
    peak_usage, resolve_schedule_windows,
};
use jiff::civil;
use jiff::tz::TimeZone;
use proptest::prelude::*;
use std::num::NonZeroU32;

const BASE_MS: i64 = 1_700_000_000_000; // fixed reference instant for generated timestamps
const HOUR_MS: i64 = 3_600_000;

fn ts(offset_ms: i64) -> Timestamp {
    Timestamp::from_millisecond(BASE_MS + offset_ms).expect("valid timestamp")
}

fn range_strategy(max_start: i64, max_len: i64) -> impl Strategy<Value = TimeRange> {
    (0i64..max_start, 1i64..=max_len).prop_map(move |(start, len)| {
        TimeRange::new(ts(start), ts(start + len)).expect("positive length")
    })
}

fn row_strategy() -> impl Strategy<Value = AllocationRow> {
    (0i64..5_000, 1i64..=1_000, 1u32..=5).prop_map(|(start, len, units)| AllocationRow {
        resource_id: ResourceId::new(),
        blocked: TimeRange::new(ts(start), ts(start + len)).expect("positive length"),
        units: NonZeroU32::new(units).expect("non-zero units"),
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// `peak_usage` must equal the brute-force maximum occupancy inside the window.
    #[test]
    fn peak_usage_matches_bruteforce(
        rows in prop::collection::vec(row_strategy(), 0..25),
        window_start in 0i64..5_000,
        window_len in 1i64..=3_000,
    ) {
        let window = TimeRange::new(ts(window_start), ts(window_start + window_len))
            .expect("positive window");
        let actual = peak_usage(&rows, window);

        // Occupancy only changes at interval starts/ends; check the window start and every
        // clipped start inside the window.
        let mut points = vec![window.start];
        for row in &rows {
            let clipped_start = row.blocked.start.max(window.start);
            let clipped_end = row.blocked.end.min(window.end);
            if clipped_start < clipped_end {
                points.push(clipped_start);
            }
        }
        let brute = points
            .iter()
            .map(|point| {
                rows.iter()
                    .filter(|row| row.blocked.start <= *point && *point < row.blocked.end)
                    .map(|row| row.units.get())
                    .sum::<u32>()
            })
            .max()
            .unwrap_or(0);

        prop_assert_eq!(actual, brute);
        prop_assert!(actual <= rows.iter().map(|row| row.units.get()).sum::<u32>());
    }

    /// Merged ranges are sorted, disjoint (and non-touching), cover every input range, and
    /// preserve coverage at every boundary/midpoint of the input.
    #[test]
    fn merge_ranges_preserves_coverage(
        input in prop::collection::vec(range_strategy(5_000, 1_500), 0..20),
    ) {
        let mut ranges = input.clone();
        let merged = merge_ranges(&mut ranges);

        for pair in merged.windows(2) {
            prop_assert!(pair[0].end < pair[1].start, "merged ranges must be separated: {merged:?}");
        }
        for original in &input {
            prop_assert!(
                merged.iter().any(|candidate| candidate.contains(original)),
                "original range {original:?} not contained in {merged:?}"
            );
        }

        let mut samples = vec![ts(0), ts(-1), ts(6_000), ts(6_400)];
        for original in &input {
            samples.push(original.start);
            samples.push(original.end);
            samples.push(ts(
                (original.start.as_millisecond() + original.end.as_millisecond()) / 2 - BASE_MS,
            ));
        }
        for sample in samples {
            let covered_by_input = input.iter().any(|range| range.start <= sample && sample < range.end);
            let covered_by_merged = merged.iter().any(|range| range.start <= sample && sample < range.end);
            prop_assert_eq!(
                covered_by_merged,
                covered_by_input,
                "coverage mismatch at {}",
                sample
            );
        }
    }

    /// Full-day windows resolve to exactly one window from local midnight to next local midnight,
    /// and DST days are 23/25 h (or 23.5/24.5 h for Lord Howe) while UTC days are always 24 h.
    #[test]
    fn full_day_windows_respect_dst(
        tz in prop_oneof![
            Just("UTC"),
            Just("Europe/Andorra"),
            Just("America/New_York"),
            Just("Australia/Lord_Howe"),
        ],
        year in 2024i16..=2027,
        month in 1i8..=12,
        day in 1i8..=28,
    ) {
        let date = civil::date(year, month, day);
        let weekday = Weekday::from_monday_zero(date.weekday().to_monday_zero_offset() as u8)
            .expect("weekday");
        let zone = TimeZone::get(tz).expect("known time zone");

        let start = date
            .at(0, 0, 0, 0)
            .in_tz(tz)
            .expect("local midnight exists in these zones")
            .timestamp();
        let tomorrow = date.tomorrow().expect("next day");
        let end = tomorrow
            .at(0, 0, 0, 0)
            .in_tz(tz)
            .expect("next local midnight exists in these zones")
            .timestamp();

        let schedule = Schedule {
            resource_id: ResourceId::new(),
            timezone: tz.to_string(),
            windows: vec![WeeklyWindow {
                weekday,
                start: civil::time(0, 0, 0, 0),
                end: civil::time(0, 0, 0, 0),
            }],
            exceptions: Vec::new(),
        };

        let windows = resolve_schedule_windows(&schedule, start, end).expect("resolve");
        prop_assert_eq!(windows.len(), 1, "one full-day window expected: {:?}", windows);
        prop_assert_eq!(windows[0].start, start);
        prop_assert_eq!(windows[0].end, end);

        let duration_ms = end.as_millisecond() - start.as_millisecond();
        prop_assert!((23 * HOUR_MS..=25 * HOUR_MS).contains(&duration_ms));
        if tz == "UTC" {
            prop_assert_eq!(duration_ms, 24 * HOUR_MS);
        }
        if tz == "Europe/Andorra" || tz == "America/New_York" {
            prop_assert!(
                [23 * HOUR_MS, 24 * HOUR_MS, 25 * HOUR_MS].contains(&duration_ms),
                "unexpected day length {duration_ms} ms in {tz}"
            );
        }
        if tz == "Australia/Lord_Howe" {
            prop_assert!(
                [
                    23 * HOUR_MS,
                    24 * HOUR_MS - HOUR_MS / 2,
                    24 * HOUR_MS,
                    24 * HOUR_MS + HOUR_MS / 2,
                    25 * HOUR_MS
                ]
                .contains(&duration_ms),
                "unexpected day length {duration_ms} ms in {tz}"
            );
        }
        prop_assert_eq!(
            zone.to_datetime(end).date(),
            tomorrow,
            "window end must land on the next local date"
        );
    }
}
