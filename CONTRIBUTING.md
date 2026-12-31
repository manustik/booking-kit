# Contributing to booking-kit

Thanks for taking the time to contribute. This project is a small, correctness-first Rust kernel,
so the bar for changes is high but the rules are short and mechanical.

By participating you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md). To report a
security issue, follow [SECURITY.md](SECURITY.md) — **never open a public issue for it**.

## Ground rules (non-negotiable)

1. **No `unsafe`.** `#![forbid(unsafe_code)]` is enforced across the workspace.
2. **No silent fixing.** Invalid input returns an error; never clamp, guess or auto-correct a
   request (TTLs, durations, capacities, units, timestamps).
3. **Business rules live in `booking-core`.** Stores implement transactional primitives only:
   no validation, no pricing, no policy decisions.
4. **Tenant isolation.** Every store method and query is scoped by `tenant_id`. Cross-tenant ids
   must behave exactly like unknown ids (`NotFound`).
5. **Time rules are fixed.** Intervals are half-open instants `[start, end)`; rules are authored in
   civil time in an IANA zone; stored allocations are UTC instants; never introduce floating local
   times. DST behaviour is documented in `docs/02-domain-model.md` and covered by tests.
6. **Vertical-neutral core.** Pricing, taxes, payments, deposits, notifications, OTAs, room/table
   assignment and UI are explicitly out of scope (`docs/01-scope.md`). Propose vertical features as
   issues first; they need a "generic for at least two verticals" argument to be considered.
7. **Every behaviour change has tests.** Store implementations must pass
   `booking-conformance`; new invariants need conformance coverage. Bug fixes need a regression
   test.
8. **Green checks.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D
   warnings`, `cargo test --workspace` and `cargo doc --no-deps --workspace` (with
   `RUSTDOCFLAGS="-D warnings"`) must pass locally before you open a PR.
9. **Docs and changelog travel with the code.** Public API changes update rustdoc, the relevant
   `docs/*.md` file and `CHANGELOG.md` under `Unreleased`.
10. **Semver.** No breaking change to a published crate without a major bump after 1.0 (a minor
    bump + changelog entry before 1.0). Prefer additive changes and `#[non_exhaustive]`.
11. **Dependencies are a liability.** Prefer the standard library and the existing dependency set.
    A new dependency needs a justification in the PR (what it does, why it is safe, maintenance
    status, license compatible with Apache-2.0).
12. **No secrets, no real customer data.** Never commit keys, tokens, `.env` files, production
    dumps or personal data. Tests use synthetic fixtures.
13. **License and sign-off.** Contributions are accepted under Apache-2.0 (inbound = outbound) and
    must be signed off under the [Developer Certificate of Origin](https://developercertificate.org/):
    `git commit -s` adds the required `Signed-off-by:` trailer.

## Development setup

- Rust **1.94+** (edition 2024) with the `rustfmt` and `clippy` components
  (`rustup component add rustfmt clippy`).
- The **canonical toolchain** used by CI for formatting, clippy and docs is **1.100.1**; a second CI
  job runs the test suite on the MSRV **1.94.0**. Any toolchain in between works for development: if
  local formatting or lints differ from CI, install the canonical version with
  `rustup toolchain install 1.100.1` and run e.g. `cargo +1.100.1 clippy --workspace --all-targets
  --locked -- -D warnings`. Upgrading the canonical version or the MSRV is a deliberate PR that
  updates `Cargo.toml` (`rust-version`), this file, the CI workflow and `CHANGELOG.md`.
- No `rust-toolchain.toml` is committed on purpose: it cannot express "GNU on Windows without Visual
  Studio, MSVC where installed, native elsewhere", so pinning happens in CI instead of forcing a
  host ABI on contributors.
- Works on Linux, macOS and Windows. On Windows, use whichever rustup default toolchain you already
  have (GNU needs no extra software; MSVC requires Visual Studio C++ Build Tools).
- No database, Docker or network access is needed for the default workspace.

```sh
git clone https://github.com/manustik/booking-kit.git
cd booking-kit
cargo test --workspace
```

Useful commands:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test -p booking-store-memory -p booking-store-sqlite --locked
cargo test -p booking-examples --locked
cargo run -p booking-examples -- all
cargo test -p booking-http --locked
cargo test -p booking-http --features store-postgres --no-run --locked
cargo build -p booking-http --locked && node demo/run.mjs --smoke   # demo stack smoke test
cargo doc --no-deps --workspace --locked --open
mdbook build docs-site                               # docs site (mdBook 0.5.4); output gitignored
cargo bench -p booking-core --bench core            # Criterion benchmarks (release build)
cargo bench -p booking-core --bench core -- --quick # fast smoke run
cargo bench -p booking-http --bench http -- --quick # in-process HTTP + SQLite smoke run

# Public HTTP contract: test fails when openapi.json drifts from the handlers.
cargo test -p booking-http --test api openapi_document_matches_committed_contract
UPDATE_OPENAPI=1 cargo test -p booking-http --test api openapi_document_matches_committed_contract

# PostgreSQL conformance + HTTP backend (requires a disposable database; CI provides one):
TEST_DATABASE_URL=postgres://postgres:postgres@localhost:5432/booking_test \
  cargo test -p booking-store-postgres --locked
TEST_DATABASE_URL=postgres://postgres:postgres@localhost:5432/booking_test \
  cargo test -p booking-http --features store-postgres --locked
```

For PowerShell replace `VAR=value command` with `$env:VAR = 'value'; command` (and
`$env:UPDATE_OPENAPI = '1'` then remove it afterwards).

The PostgreSQL test creates one isolated schema per store instance and never touches existing
tables. Without `TEST_DATABASE_URL` the test is skipped locally (the `postgres` CI job always runs
it). The `booking-store-postgres` crate needs PostgreSQL 15+ with the `btree_gist` extension.

### Fuzzing

`fuzz/` is a separate cargo-fuzz workspace (excluded from the main workspace, so a nightly
toolchain and `cargo-fuzz` are only needed for fuzzing). It requires a nightly toolchain and works
on Linux, macOS or WSL:

```sh
cargo install cargo-fuzz
cargo +nightly fuzz run schedule_parse_validate
cargo +nightly fuzz run policy_parse_validate
cargo +nightly fuzz run allocation_request_parse
cargo +nightly fuzz list
```

Targets cap input sizes and resolution ranges; findings are written to `fuzz/artifacts/<target>/`
and corpora to `fuzz/corpus/<target>/` (both ignored by Git). See `fuzz/README.md`.

## Workflow

1. Open an issue for anything larger than a bug fix (new store, new public type, API change,
   anything that touches invariants).
2. Create a topic branch from `main`: `feat/<short-name>`, `fix/<short-name>`, `docs/<short-name>`,
   `test/<short-name>`, `refactor/<short-name>`.
3. Make focused commits with [Conventional Commits](https://www.conventionalcommits.org/) messages
   (`feat:`, `fix:`, `docs:`, `test:`, `refactor:`, `ci:`, `chore:`) and `git commit -s`.
4. Keep the diff focused; update tests, docs and `CHANGELOG.md` in the same PR.
5. Open a Pull Request using the template and fill the checklist.

`main` is protected: direct pushes are rejected. PRs need every required check green (`ci`,
`coverage`, `msrv`, `conformance (ubuntu-latest)`, `conformance (windows-latest)`, `postgres`,
`postgres 15`, `postgres 16`, `postgres 18`, `cargo-deny`, `fuzz`, `bench`, `docker` and
`dependency-review`), a linear history (squash or rebase, no merge commits) and resolved review
threads.

CI jobs in `.github/workflows/ci.yml`:

| Job | What it runs |
|---|---|
| `ci` | rustfmt, clippy (`--all-targets -D warnings`), `cargo nextest run --workspace --locked` + doctests, demo smoke, `scripts/load-test.mjs` and `scripts/restore-drill.mjs` against `bookingd`, `scripts/build-llms.mjs --check`, docs with `RUSTDOCFLAGS="-D warnings"` on the canonical toolchain (1.100.1). |
| `coverage` | `cargo llvm-cov` workspace coverage (lcov report artifact + `--fail-under-lines 60`, summary in the job summary). |
| `msrv` | `cargo test --workspace --locked` on Rust 1.94.0. |
| `conformance` | `cargo test --workspace --locked` on Ubuntu and Windows. |
| `conformance (macos-latest)` | macOS test run, opt-in via **Run workflow** (`workflow_dispatch`) with `macos=true` (or locally on a Mac) because GitHub-hosted macOS runners can queue for a long time. |
| `postgres` | PostgreSQL 17: `booking-store-postgres` conformance + `booking-http --features store-postgres`. |
| `postgres 15`, `postgres 16`, `postgres 18` | The same PostgreSQL suites against older and newer supported majors. |
| `cargo-deny` | Licenses, advisories, bans and registry sources (`deny.toml`). |
| `fuzz` | Installs nightly + cargo-fuzz and smoke-runs each target for 2,000 inputs (`fuzz/`, see below). |
| `bench` | Compiles and smoke-runs the Criterion benchmarks (`booking-core` and `booking-http`, both with `--quick`). |
| `docker` | Validates the observability stack Compose overlay + Prometheus config/rules (`promtool`), builds the `bookingd` image, runs it against PostgreSQL and smoke-tests the API. |

Scheduled and manual workflows:

- `audit.yml` (`Security audit`, weekly): runs `cargo-deny check` so new advisories are caught even
  without dependency changes.
- `mutants.yml` (`Mutation testing`, weekly + manual dispatch with `package`/`file` inputs): runs
  `cargo-mutants` on `booking-core` (default `availability.rs`) and uploads the `mutants.out`
  report artifact.
- `release.yml` (tag push + manual dry run): builds the release binaries; `docs.yml` and the
  observability checks are described above/below.

The separate `.github/workflows/docs.yml` workflow builds the mdBook site from `docs-site/` on PRs
that touch docs and deploys it to GitHub Pages on pushes to `main`. Entries in `docs/*.md` are
included verbatim by wrapper chapters in `docs-site/src/`, so edit the files under `docs/`.
Whenever `README.md`, `AGENTS.md`, `docs/*.md` or `openapi.json` change, run
`node scripts/build-llms.mjs` to refresh the committed `llms.txt` / `llms-full.txt` and generate
the gitignored copies under `docs-site/src/` used by the docs site build (CI checks `--check`).

## Repository layout

| Path | What goes there |
|---|---|
| `crates/booking-core` | Domain types, validation, availability engine, service layer, `Store` port. No I/O. |
| `crates/booking-store-*` | Store implementations: memory (reference), SQLite, PostgreSQL. |
| `crates/booking-conformance` | Shared test suite that every store must pass (not published). |
| `crates/booking-http` | Reference HTTP server `bookingd` (axum router, OpenAPI, API-key auth, idempotency). |
| `crates/booking-examples` | Runnable deterministic vertical examples (hotel, salon, restaurant, court, rental); not published. |
| `demo/` | Reference product demo: static salon UI + zero-dependency Node launcher over `bookingd` (not published; see `demo/README.md`). |
| `fuzz/` | cargo-fuzz workspace (excluded from the main workspace; nightly only). |
| `docs/` | Design, API, operations, migration and LLM/agent docs (`09-llm-guide.md`). Proposals that change architecture start here or in an issue. |
| `docs-site/` | mdBook wrapper (`book.toml`, `src/SUMMARY.md`, landing page and `{{#include}}` chapter files) that publishes `docs/` to GitHub Pages, plus the generated `llms*.txt` / `openapi.json` copies. |
| `scripts/` | Zero-dependency Node scripts: `build-llms.mjs` (LLM docs bundles), `load-test.mjs` (read-path load test for `bookingd`) and `restore-drill.mjs` (SQLite backup/restore drill). |
| `observability/` | Local Prometheus/Grafana/Tempo/Loki stack overlay, dashboard JSON, alert rules and OTel/Prometheus/Loki/Alloy configs. |
| `examples/padel-club/` | Reference vertical product: static booking UI + zero-dependency Node product API on `bookingd` + companion, Compose stack and end-to-end test (run by the `ci` job). |
| `AGENTS.md`, `llms.txt`, `llms-full.txt` | Instructions for coding agents and generated LLM documentation bundles. |

## Adding or changing a store

1. Implement `booking_core::Store` and `booking_core::StoreTx`. Read the trait docs in
   `crates/booking-core/src/store.rs`: tenant scoping, locking (`lock_resource`, `get_hold`,
   `get_booking`), lazy expiry, unit materialization, conflict reporting and rollback-on-drop are
   part of the contract.
2. Keep every invariant out of the store: the service layer validates, the store persists and
   enforces constraints.
3. Add a test that calls `booking_conformance::run_all` against your store on a multi-threaded
   Tokio runtime. A store is not accepted until the full conformance suite passes.
4. Document the deployment model (transactions, locking, schema/migrations, supported versions)
   and update `docs/04-postgres-schema.md` (or the equivalent) if the schema is affected.

## Changing the public API

- Avoid breaking changes. Add methods/types or new optional fields instead.
- Mark public enums/structs that may grow `#[non_exhaustive]`.
- Re-export every new public item from the crate root so documentation and imports stay uniform.
- Run `cargo doc --no-deps --workspace` with `RUSTDOCFLAGS="-D warnings"` and add doc examples where
  they clarify behaviour.
- Update `docs/03-public-api.md` and `CHANGELOG.md`; note user-facing breaking changes in
  `docs/08-migration.md` when preparing a release.

## Adding a vertical-specific feature

Most product-friendly features are **not** for this kernel. Before writing code, answer in an
issue:

- Is this needed by at least two different verticals (e.g. hotels **and** salons)?
- Can it be expressed with the existing vocabulary (resources, allocations, holds, bookings,
  schedules, metadata)?
- Can a product adapter implement it instead (pricing, taxes, deposits, notifications, assignment)?

If the answers do not clearly justify a core change, the right place is an adapter in the product
or a separate companion project.

## Release process (maintainers)

1. Move `Unreleased` items in `CHANGELOG.md` to the new version; update the compare links.
   Record breaking changes in `docs/08-migration.md`.
2. Bump `version` in the workspace `Cargo.toml` (and the workspace path dependencies) and refresh
   `openapi.json` (`UPDATE_OPENAPI=1 cargo test -p booking-http --test api openapi_document_matches_committed_contract`).
3. Ensure `main` is green and open a PR for the release commit (`chore(release): vX.Y.Z`).
4. Tag `vX.Y.Z` on the merge commit (`git tag -a vX.Y.Z <sha> -m "vX.Y.Z: …"` +
   `git push origin vX.Y.Z`) and wait for the `main` CI run on that commit to be green.
5. Publish from GitHub Actions: **Actions -> Publish to crates.io -> Run workflow**, branch `main`,
   input `tag = vX.Y.Z`. The workflow checks out the tag, verifies it matches the workspace version,
   re-runs fmt/clippy/tests/docs, then authenticates with **crates.io Trusted Publishing** (GitHub
   OIDC via `rust-lang/crates-io-auth-action`; no long-lived token or repository secret is stored)
   and publishes in dependency order: `booking-core` -> `booking-store-memory` ->
   `booking-store-sqlite` -> `booking-store-postgres` -> `booking-http` (`booking-conformance` and
   `booking-examples` are not published). Each of the five publishable crates must have a Trusted
   Publisher configured on crates.io for owner `manustik`, repository `booking-kit`, workflow
   `publish.yml` (environment left empty). It skips versions already on crates.io, so a retry is
   safe. Credentials and registry settings are recorded (metadata only) in the global
   sensitive-data registry.

## Questions

Open a GitHub issue with the `question` label or start a draft PR for feedback. Small, well-tested
PRs are reviewed much faster than large speculative ones.
