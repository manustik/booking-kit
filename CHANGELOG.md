# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Before 1.0, minor releases may contain breaking changes; they are always listed under
`Changed` / `Removed`.

## [Unreleased]

## [0.1.0] - 2026-12-24

Initial public release of the pure core and the reference in-memory store.

### Added

- Workspace with `booking-core`, `booking-store-memory` and `booking-conformance`.
- `booking-core`:
  - Strongly typed UUIDv7 identifiers (`TenantId`, `ResourceId`, `HoldId`, `BookingId`, `EventId`,
    `EventSeq`).
  - `Resource`, `ResourceKind` and `ResourcePolicy` with capacity pools, `buffer_before` /
    `buffer_after`, duration bounds and advance bounds; explicit validation (no silent clamping).
  - `Schedule` with weekly local-time windows, overnight windows, per-date exceptions
    (closed/custom hours), IANA time zones and documented DST resolution (compatible start, later
    end, merged continuous windows).
  - Half-open `TimeRange` on UTC instants; civil wall-clock slot grid in `find_slots`; batch exact
    checks in `check_availability` with `UnavailableReason` diagnostics.
  - Holds with validated TTL, lazy expiry (no cron required), idempotent release and atomic
    confirmation into a booking.
  - Bookings with the `confirmed` → `cancelled` / `completed` / `no_show` state machine, idempotent
    cancellation, and capacity release on cancel.
  - Multiple allocations per request (multi-resource bookings) and capacity pools (`units`), with
    overlap rejection for repeated resources.
  - Outbox events (`hold.created`, `hold.released`, `hold.confirmed`, `booking.created`,
    `booking.cancelled`, `booking.completed`, `booking.no_show`) written in the same transaction.
  - Filtered, cursor-paginated booking listing and tenant-scoped store port (`Store`, `StoreTx`).
- `booking-store-memory`: serialized-write reference store implementing the port.
- `booking-conformance`: shared test suite covering resources/schedules, DST (Europe/Andorra,
  America/New_York, Australia/Lord_Howe), holds/expiry, booking lifecycle, capacity pools,
  multi-resource atomicity, availability/slots, events and pagination, and parallel no-overbooking
  races.
- Apache-2.0 license, design docs in `docs/`, CI workflow, contribution and security policies.

[Unreleased]: https://github.com/manustik/booking-kit/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/manustik/booking-kit/releases/tag/v0.1.0
