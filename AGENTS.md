# AGENTS.md — working in the booking-kit repository

Guidance for AI coding agents and new contributors. For using booking-kit **from** an LLM or agent
(HTTP recipes, tool calling, system prompts), read [`docs/09-llm-guide.md`](docs/09-llm-guide.md),
[`llms.txt`](llms.txt) and [`llms-full.txt`](llms-full.txt).

## Repository in one minute

Rust workspace (edition 2024, MSRV **1.94**, canonical toolchain **1.100.1**) implementing a
generalist, vertical-neutral booking kernel:

| Path | What it is |
|---|---|
| `crates/booking-core` | Pure domain: types, validation, availability engine, `BookingService`, `Store`/`StoreTx` ports. No I/O. |
| `crates/booking-store-memory` | In-memory reference store. |
| `crates/booking-store-sqlite` | SQLite store (WAL, `BEGIN IMMEDIATE`, embedded migrations). |
| `crates/booking-store-postgres` | PostgreSQL 15+ store (row locks, `EXCLUDE USING gist`, embedded migrations). |
| `crates/booking-conformance` | Shared conformance suite every store must pass (not published). |
| `crates/booking-http` | `bookingd` binary + reusable axum router, OpenAPI 3.1, API keys, idempotency, metrics, rate limiting, OTLP tracing. |
| `crates/booking-examples` | Deterministic vertical examples (hotel, salon, restaurant, court, rental); not published. |
| `demo/` | Zero-dependency Node salon demo over `bookingd` (`node demo/run.mjs --smoke`). |
| `examples/padel-club/` | Reference vertical product (Pista Pádel Club): static UI + zero-dependency Node product API on `bookingd` + companion, Compose stack, e2e test. |
| `fuzz/` | Separate cargo-fuzz workspace (nightly; not in the main workspace). |
| `scripts/` | `build-llms.mjs` (generates `llms*.txt`), `load-test.mjs` (read-path load smoke test). |
| `docs/`, `docs-site/` | Markdown guides (edit these) and the mdBook wrapper that publishes them. |

## Commands

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo nextest run --workspace --locked        # or: cargo test --workspace --locked
cargo test --workspace --doc --locked
cargo test -p booking-http --features store-postgres --locked   # needs TEST_DATABASE_URL
cargo run -p booking-examples -- all
node demo/run.mjs --smoke
cargo build -p booking-http --locked
node scripts/load-test.mjs --bookingd target/debug/bookingd
node scripts/restore-drill.mjs --bookingd target/debug/bookingd
node --test examples/padel-club/test/product.test.mjs   # needs bookingd built (BOOKINGD_BIN optional)
cargo bench -p booking-core --bench core --locked -- --quick
cargo bench -p booking-http --bench http --locked -- --quick    # in-process router + SQLite (needs store-sqlite)
cargo llvm-cov --workspace --locked --summary-only              # optional locally (>=60% lines)
cargo mutants -p booking-core -f crates/booking-core/src/availability.rs --timeout 30 --baseline=skip
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --locked
node scripts/build-llms.mjs --check
mdbook build docs-site          # mdBook 0.5.4
```

OpenAPI contract: `cargo test -p booking-http --test api openapi_document_matches_committed_contract`
(regenerate with `UPDATE_OPENAPI=1` in front of that command). The committed `openapi.json` must
match the utoipa annotations.

## Non-negotiable design rules

- **Stay generalist.** No vertical or product-specific logic in the kernel (`booking-core`,
  stores, `booking-http`). Resources have a caller-chosen `kind` slug; the kernel never branches
  on it. Pricing/taxes/payments belong in `QuoteProvider` snapshots or product code; notifications
  belong in the outbox consumers (see the separate `booking-kit-companion` repo).
- **Tenant isolation**: every operation is scoped by `TenantId` (HTTP: derived only from the
  bearer API key). Never trust a tenant/actor id from a request body or path.
- **No double-booking**: concurrency guarantees live in the stores (SQLite `BEGIN IMMEDIATE`,
  PostgreSQL row locks + exclusion constraint) and are proven by `booking-conformance`. Any store
  change must keep the conformance suite green, including the parallel race test.
- **Public API discipline**: published crates are semver-governed; public enums are
  `#[non_exhaustive]`. Adding a variant/field is additive; renames/removals are breaking. Update
  `CHANGELOG.md` under `[Unreleased]`, docs and the migration guide when behavior changes.
- **All input is bounded** (body 64 KiB, metadata 16 KiB, allocations, slot limits, query range,
  page size, ...). New endpoints/fields need explicit limits and tests. Keep `deny.toml` clean
  (allowed licenses listed there; `--locked` everywhere).
- **No secrets in logs, errors, fixtures or the repository.** Bearer keys are shown once by
  `bookingd api-key create` and stored hashed; error responses must not leak stack traces or store
  internals. `#![forbid(unsafe_code)]` applies to crates that set it.

## Code and test conventions

- Deterministic tests: inject `Clock`, fixed timestamps (`Timestamp::from_millisecond`) and fixed
  IDs; never sleep for ordering. New store behavior gets a conformance test when it is part of the
  `Store` contract, plus store-specific tests.
- Every new/changed HTTP route updates utoipa annotations → regenerate `openapi.json`; add
  integration tests in `crates/booking-http/tests/api.rs`.
- Runtime knobs on `bookingd serve` use `clap` flags with matching `BOOKING_*` env vars and
  validation at startup (see `crates/booking-http/src/main.rs`).
- Fuzz-relevant parsing/arithmetic belongs in `booking-core` with a target under `fuzz/` if it is
  an untrusted input boundary.
- Zero-dependency scripts live in `scripts/` and `demo/` (Node 20+ built-ins only).

## Docs workflow

- Human docs live in `docs/*.md`; chapters are English. `docs-site/src/NN-*.md` are one-line
  `{{#include ../../docs/NN-....md}}` wrappers; add new chapters to `docs-site/src/SUMMARY.md`,
  `README.md` and `docs-site/src/index.md`.
- After changing `README.md`, `AGENTS.md` or `docs/*.md`, run `node scripts/build-llms.mjs` to
  refresh `llms.txt`, `llms-full.txt` and their copies under `docs-site/src/`. CI checks
  `--check`.
- Keep [`docs/09-llm-guide.md`](docs/09-llm-guide.md) recipes executable: if an endpoint, field,
  status code or limit changes, update the guide and verify the payloads against a local
  `bookingd`.

## Git and review workflow

- Work on a feature branch, open a PR against `main`; never push directly to `main`.
- Sign every commit (`git commit -s`, DCO); linear history (squash merge); do not rewrite shared
  branches.
- `main` requires these checks green before merge: `ci`, `coverage`, `msrv`,
  `conformance (ubuntu-latest)`, `conformance (windows-latest)`, `postgres`, `postgres 15`,
  `postgres 16`, `postgres 18`, `cargo-deny`, `fuzz`, `bench`, `docker` and `dependency-review`.
  Scheduled/manual workflows: `Security audit` (weekly cargo-deny) and `Mutation testing`
  (weekly cargo-mutants report artifact).
- Workflow actions are pinned to commit SHAs; keep `persist-credentials: false` and least-privilege
  `permissions` when editing `.github/workflows/`. Never add long-lived publish tokens: crates are
  published through crates.io Trusted Publishing (`.github/workflows/publish.yml`, OIDC).
- Releases: bump the workspace version (`Cargo.toml`), `CHANGELOG.md`, `openapi.json`, README /
  docs-site version mentions; merge the release PR; tag `vX.Y.Z`. The tag triggers `release.yml`
  (Linux/Windows binaries + `SHA256SUMS` + provenance attestations + GitHub release),
  `macos-binaries.yml` (darwin archives, attached to the same release when the runner is
  available) and `container.yml` (multi-arch SBOM/provenance image signed with cosign); then run
  `publish.yml` with `tag=vX.Y.Z` for crates.io. Both binary workflows accept a `tag` input for
  re-runs. Details in `docs/06-operations.md#release-artifacts-and-verification`.
- Follow `SECURITY.md` for vulnerabilities: report privately, never open a public issue with
  exploit details.
