# Security Policy

## Supported versions

booking-kit is pre-1.0. Security fixes land on the latest released minor line.

| Version | Supported |
|---|---|
| 0.1.x (current) | Yes |
| < 0.1 | No |

## Reporting a vulnerability

**Do not open a public issue, discussion or PR for a security problem.**

Report it privately through GitHub's private vulnerability reporting:

1. Go to the [Security tab](https://github.com/manustik/booking-kit/security) of the repository.
2. Click **Report a vulnerability** to open a private advisory.

Please include, when possible:

- affected crate(s), version/commit and store backend (memory, SQLite, PostgreSQL);
- a minimal reproduction (request payloads, concurrent sequence, schedule/time zone);
- impact and the invariant being broken (overbooking, tenant isolation, validation bypass,
  capacity/expiry handling, auth in `bookingd`, etc.);
- any suggested fix, if you have one.

Never include real customer data, production credentials, API keys or tokens in a report.
Redact identifiers and use synthetic fixtures.

## What to expect

This is a small, maintainer-led project:

- acknowledgement of the report within a few business days;
- an assessment and, for valid reports, a fix and coordinated disclosure date agreed with you;
- credit in the advisory/changelog if you want it.

Please allow reasonable time for a fix before public disclosure.

## Scope

In scope (once the corresponding crate exists):

- `booking-core`: domain logic, validation, schedule/DST resolution, holds and expiry, booking
  state machine, capacity checks, tenant isolation, outbox events.
- Stores: atomicity, concurrency guarantees (no overbooking), tenant scoping, persistence of
  invariants, SQL/query safety, migration safety.
- `booking-http` / `bookingd`: API-key generation and hashing, tenant mapping, idempotency
  handling (replay/conflict/in-progress/stale reclaim), body-size limits, error responses that leak
  no cross-tenant information, admin/CLI commands (`api-key create`).
- The crate ecosystem and CI workflows of this repository.

Out of scope:

- Misconfiguration of a product deployment (public database, weak proxy config, leaked API keys).
- Vulnerabilities in third-party services or dependencies without a practical impact path here
  (report those upstream; we still welcome a heads-up).
- Product-level layers built on top of the kernel (pricing, payments, notifications, UI, OTA
  integrations) that live in other repositories.
- Issues that require valid tenant credentials to consume unbounded resources, unless they bypass a
  documented limit of the kernel or `bookingd`.
- Denial of service against the memory store (it is a reference/test store, not for production).

## Safe harbour

We will not pursue legal action against researchers who act in good faith, follow this policy,
avoid privacy violations and data destruction, and give us reasonable time to remediate before
public disclosure.
