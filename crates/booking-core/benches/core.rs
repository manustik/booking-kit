//! Criterion benchmarks for the pure hot paths of `booking-core` (no I/O, no runtime).
//!
//! Run all benchmarks with `cargo bench -p booking-core --bench core`, or a single group with
//! `cargo bench -p booking-core --bench core -- peak_usage`.

use std::hint::black_box;
use std::num::NonZeroU32;

use booking_core::{
    AllocationRow, ResourceId, Schedule, TimeRange, Timestamp, Weekday, WeeklyWindow, merge_ranges,
    peak_usage, resolve_schedule_windows,
};
use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use jiff::civil;

const BASE_MS: i64 = 1_700_000_000_000;

fn ts(offset_ms: i64) -> Timestamp {
    Timestamp::from_millisecond(BASE_MS + offset_ms).expect("timestamp in range")
}

fn range(start_ms: i64, end_ms: i64) -> TimeRange {
    TimeRange::new(ts(start_ms), ts(end_ms)).expect("valid range")
}

fn rows(count: usize) -> Vec<AllocationRow> {
    let resource_id = ResourceId::new();
    (0..count)
        .map(|index| {
            let start = (index as i64 * 137) % 600_000;
            let length = 30_000 + (index as i64 * 911) % 90_000;
            AllocationRow {
                resource_id,
                blocked: range(start, start + length),
                units: NonZeroU32::new((index % 4 + 1) as u32).expect("non-zero units"),
            }
        })
        .collect()
}

fn ranges(count: usize) -> Vec<TimeRange> {
    (0..count)
        .map(|index| {
            let start = (index as i64 * 7919) % 50_000;
            let length = 1 + (index as i64 * 104_729) % 5_000;
            range(start, start + length)
        })
        .collect()
}

fn office_schedule() -> Schedule {
    Schedule {
        resource_id: ResourceId::new(),
        timezone: "Europe/Andorra".into(),
        windows: Weekday::ALL[..5]
            .iter()
            .map(|weekday| WeeklyWindow {
                weekday: *weekday,
                start: civil::time(9, 0, 0, 0),
                end: civil::time(17, 0, 0, 0),
            })
            .collect(),
        exceptions: Vec::new(),
    }
}

fn peak_usage_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("peak_usage");
    let window = range(0, 1_000_000);
    for count in [100usize, 1_000, 10_000] {
        let input = rows(count);
        group.throughput(Throughput::Elements(count as u64));
        group.bench_with_input(BenchmarkId::from_parameter(count), &input, |b, input| {
            b.iter(|| peak_usage(black_box(input), black_box(window)));
        });
    }
    group.finish();
}

fn merge_ranges_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("merge_ranges");
    for count in [100usize, 1_000, 10_000] {
        let input = ranges(count);
        group.throughput(Throughput::Elements(count as u64));
        group.bench_with_input(BenchmarkId::from_parameter(count), &input, |b, input| {
            b.iter_batched(
                || input.clone(),
                |mut ranges| merge_ranges(black_box(&mut ranges)),
                BatchSize::SmallInput,
            );
        });
    }
    group.finish();
}

fn resolve_schedule_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("resolve_schedule_windows");
    let schedule = office_schedule();
    let from: Timestamp = "2026-01-01T00:00:00Z".parse().expect("timestamp");
    for (label, to) in [
        ("1_month", "2026-02-01T00:00:00Z"),
        ("12_months", "2027-01-01T00:00:00Z"),
    ] {
        let to: Timestamp = to.parse().expect("timestamp");
        group.bench_function(label, |b| {
            b.iter(|| {
                let windows =
                    resolve_schedule_windows(black_box(&schedule), from, to).expect("resolve");
                black_box(windows)
            });
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    peak_usage_bench,
    merge_ranges_bench,
    resolve_schedule_bench
);
criterion_main!(benches);
