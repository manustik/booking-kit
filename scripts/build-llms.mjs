#!/usr/bin/env node
// Generates the documentation bundles for LLMs and agent tools:
//   - llms.txt (curated index, https://llmstxt.org style) at the repo root and docs-site/src/
//   - llms-full.txt (single-file concatenation of README, AGENTS.md and docs/01-10) in both places
//   - docs-site/src/openapi.json (copy of the committed OpenAPI contract so the docs site serves it)
//
// Usage:
//   node scripts/build-llms.mjs          # write/refresh the generated files
//   node scripts/build-llms.mjs --check  # fail if any generated file is missing or stale (CI)

import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const SITE = 'https://manustik.github.io/booking-kit';
const REPO = 'https://github.com/manustik/booking-kit';

const INDEX = `# booking-kit

> Headless, storage-agnostic booking kernel in Rust: resources with capacity policies, IANA-timezone schedules, availability search, TTL holds, bookings with atomic reschedule, anti-overbooking stores (SQLite/PostgreSQL) and an OpenAPI 3.1 HTTP server (\`bookingd\`). An optional Go companion adds reminders, signed webhooks and an iCal feed.

Key facts for agents: the tenant comes only from the bearer API key; timestamps are RFC 3339 instants; durations and TTLs are integer milliseconds; schedules carry an IANA timezone and lowercase weekday names; write endpoints accept an \`Idempotency-Key\`; errors are \`application/problem+json\` with a \`code\` field. Pricing, payments, notifications and UI are intentionally out of scope.

## For LLMs and agents

- [LLM and agent guide](${SITE}/09-llm-guide.html): Copy-paste system prompt, verified HTTP recipes, tool/function-calling guidance, error-handling policy and guardrails.
- [Full documentation bundle](${SITE}/llms-full.txt): Single-file concatenation of README, AGENTS.md and docs/01-10 for large-context models.
- [AGENTS.md](${REPO}/blob/main/AGENTS.md): Repository conventions, commands and rules for coding agents editing this repository.
- [OpenAPI 3.1 contract](${SITE}/openapi.json): Complete HTTP paths, schemas, status codes and \`429\` responses (source of truth for HTTP clients and tool schemas).

## Core documentation

- [Introduction](${SITE}/index.html): What booking-kit is, architecture, use cases and links.
- [Scope and non-goals](${SITE}/01-scope.html): Goals, explicit non-goals and boundaries of the kernel.
- [Domain model](${SITE}/02-domain-model.html): Resources, schedules, half-open intervals, holds, bookings, state machine, buffers and outbox events.
- [Public API (Rust + HTTP)](${SITE}/03-public-api.html): Crate graph, core types, commands/queries, store port, HTTP conventions, endpoints, status mapping and examples.
- [PostgreSQL schema](${SITE}/04-postgres-schema.html): Tables, constraints (\`EXCLUDE USING gist\`, row locks), migrations and SQLite notes.
- [Roadmap and governance](${SITE}/05-roadmap.html): Versioning policy, release process and planned work.
- [Operations guide](${SITE}/06-operations.html): Backends, maintenance/sweep, observability (metrics, logs, OTLP traces), runtime controls, rate limiting, companion, backups, limits and security checklist.
- [Vertical examples and adoption patterns](${SITE}/07-verticals.html): The same kernel applied to hotels, salons, restaurants, courts and rentals.
- [Migration guide: 0.x to 1.0](${SITE}/08-migration.html): Breaking changes and upgrade steps for the 1.0 API.
- [Embedding and custom stores](${SITE}/10-embedding.html): Minimal Rust embedding, \`Store\`/\`StoreTx\` contract, conformance suite and porting checklist.

## Crates and reference code

- [booking-core on docs.rs](https://docs.rs/booking-core): Domain types, validation, availability engine, \`BookingService\` and \`Store\` port.
- [booking-http on docs.rs](https://docs.rs/booking-http): \`bookingd\` binary, router builders, \`RateLimiter\`, \`Metrics\`, OpenAPI document.
- [booking-store-sqlite on docs.rs](https://docs.rs/booking-store-sqlite): SQLite store for single-node deployments.
- [booking-store-postgres on docs.rs](https://docs.rs/booking-store-postgres): PostgreSQL 15+ store with database-enforced anti-overbooking.
- [booking-store-memory on docs.rs](https://docs.rs/booking-store-memory): In-memory reference store for tests and docs.
- [booking-examples](${REPO}/tree/main/crates/booking-examples): Deterministic vertical examples and runnable scenarios.
- [Salon demo](${REPO}/tree/main/demo): Zero-dependency Node UI + API demo over \`bookingd\`.
- [OpenAPI contract (raw JSON)](${REPO}/blob/main/openapi.json): Repository copy of \`openapi.json\`.

## Automation companion

- [booking-kit-companion](https://github.com/manustik/booking-kit-companion): Optional Go service consuming \`GET /v1/events\`: reminders, HMAC-signed webhooks with retries/DLQ, iCal feed, operator dashboard, optional SQLite state backend.
- [Companion README](https://github.com/manustik/booking-kit-companion/blob/main/README.md): Configuration, deployment (Docker/GHCR), security and limitations.
- [Companion releases](https://github.com/manustik/booking-kit-companion/releases): Signed/attested binaries and changelog per version.

## Optional

- [Changelog](${REPO}/blob/main/CHANGELOG.md): Notable changes per version.
- [Security policy](${REPO}/blob/main/SECURITY.md): Private vulnerability reporting.
- [Contributing](${REPO}/blob/main/CONTRIBUTING.md): Ground rules, DCO sign-off and development workflow.
- [Releases](${REPO}/releases): Tags and release notes for booking-kit.
`;

const SOURCES = [
  'README.md',
  'AGENTS.md',
  'docs/01-scope.md',
  'docs/02-domain-model.md',
  'docs/03-public-api.md',
  'docs/04-postgres-schema.md',
  'docs/05-roadmap.md',
  'docs/06-operations.md',
  'docs/07-verticals.md',
  'docs/08-migration.md',
  'docs/09-llm-guide.md',
  'docs/10-embedding.md',
];

function normalize(text) {
  return text.replace(/\r\n/g, '\n').replace(/[ \t]+$/gm, '').replace(/\n*$/, '\n');
}

function buildFull() {
  const header = [
    '# booking-kit — full documentation bundle',
    '',
    '> Generated by `scripts/build-llms.mjs` from README.md, AGENTS.md and docs/01-10. Do not edit by hand; run `node scripts/build-llms.mjs` after changing any source.',
    `> Repository: ${REPO} | Docs site: ${SITE}/ | OpenAPI: ${SITE}/openapi.json`,
    '',
  ].join('\n');
  const parts = SOURCES.map((source) => {
    const content = normalize(readFileSync(join(ROOT, source), 'utf8')).replace(/\n+$/, '');
    return `<!-- source: ${source} -->\n\n${content}`;
  });
  return `${header}\n${parts.join('\n\n---\n\n')}\n`;
}

function buildOpenApi() {
  return normalize(readFileSync(join(ROOT, 'openapi.json'), 'utf8'));
}

const check = process.argv.includes('--check');
if (process.argv.slice(2).some((arg) => arg !== '--check')) {
  console.error('usage: node scripts/build-llms.mjs [--check]');
  process.exit(2);
}

const full = buildFull();
// tracked files are committed; site files are build inputs for docs-site (gitignored) generated
// on demand so the docs site serves llms.txt, llms-full.txt and openapi.json at its root.
const outputs = [
  { path: 'llms.txt', content: INDEX, tracked: true },
  { path: 'llms-full.txt', content: full, tracked: true },
  { path: 'docs-site/src/llms.txt', content: INDEX, tracked: false },
  { path: 'docs-site/src/llms-full.txt', content: full, tracked: false },
  { path: 'docs-site/src/openapi.json', content: buildOpenApi(), tracked: false },
];

const stale = [];
for (const { path: relativePath, content, tracked } of outputs) {
  const target = join(ROOT, relativePath);
  let current = null;
  try {
    current = readFileSync(target, 'utf8');
  } catch {
    // missing: stale for tracked outputs, simply generated on demand for docs-site outputs
  }
  if (current === content) {
    continue;
  }
  if (check) {
    if (tracked || current !== null) {
      stale.push(relativePath);
    }
    continue;
  }
  mkdirSync(dirname(target), { recursive: true });
  writeFileSync(target, content, 'utf8');
  console.log(`wrote ${relativePath} (${Buffer.byteLength(content)} bytes)`);
}

if (check) {
  if (stale.length > 0) {
    console.error(`LLM documentation is stale: ${stale.join(', ')}`);
    console.error('Run `node scripts/build-llms.mjs` and commit the result.');
    process.exit(1);
  }
  console.log(`LLM documentation is up to date (${outputs.length} files checked).`);
} else {
  console.log('LLM documentation regenerated.');
}
