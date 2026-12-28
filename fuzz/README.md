# Fuzz targets

`fuzz/` is a [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) workspace, excluded from the
main Cargo workspace so normal builds and tests do not need a nightly toolchain. The targets fuzz
the input boundaries of `booking-core`: JSON deserialization, semantic validation and bounded
schedule / allocation arithmetic.

## Requirements

- A nightly Rust toolchain (`rustup toolchain install nightly`) and `cargo-fuzz`
  (`cargo install cargo-fuzz`).
- Linux, macOS or WSL (libFuzzer's sanitizer runtimes are not supported natively on Windows).

## Targets

| Target | What it exercises |
|---|---|
| `schedule_parse_validate` | `Schedule` JSON parsing, `Schedule::validate()` (time zones, weekly windows, exceptions, limits) and `resolve_schedule_windows` over a bounded one-month window. |
| `policy_parse_validate` | `ResourcePolicy` JSON parsing and validation (capacity, buffers, duration/advance limits, millisecond conversions). |
| `allocation_request_parse` | `AllocationRequest` JSON parsing, `TimeRange` construction and `Allocation::from_request` with zero and non-zero buffers (overflow checks). |
| `resource_parse_validate` | `Resource` JSON parsing (kind slug, ids, timestamps, policy, opaque metadata), `ResourcePolicy::validate`, metadata serialization and `ResourceKind::new`. |
| `availability_sweep` | `merge_ranges` and `peak_usage` over arbitrary bounded interval/unit lists (merge ordering, disjointness, peak <= total units). |

Inputs are size-capped (8–64 KiB) and every target returns early on parse or validation errors, so
crashes represent real bugs in accepted inputs; time and memory are bounded by libFuzzer flags in
addition to the explicit schedule-resolution day cap.

## Running

```sh
cargo +nightly fuzz run schedule_parse_validate
cargo +nightly fuzz run policy_parse_validate
cargo +nightly fuzz run allocation_request_parse
cargo +nightly fuzz run resource_parse_validate
cargo +nightly fuzz run availability_sweep

# short smoke runs (CI runs each of the 5 targets for -runs=2000):
cargo +nightly fuzz run schedule_parse_validate -- -runs=2000 -max_len=4096
# list / minimize a crashing input:
cargo +nightly fuzz list
cargo +nightly fuzz tmin schedule_parse_validate artifacts/schedule_parse_validate/crash-...
```

Findings are written to `artifacts/<target>/` and corpora to `corpus/<target>/` (ignored by Git).
If you find a crash, please follow [`SECURITY.md`](../SECURITY.md) for private reporting and
include the minimized input.

## Scope

Fuzzing covers pure `booking-core` logic. Stores, the HTTP server and the CLI are covered by
`booking-conformance` and the integration tests in `crates/booking-http/tests/`.
