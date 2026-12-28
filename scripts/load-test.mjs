#!/usr/bin/env node
// Zero-dependency read-path load smoke test for bookingd.
//
// Modes:
//   node scripts/load-test.mjs --bookingd target/debug/bookingd --requests 400 --concurrency 16
//       Starts a temporary bookingd (SQLite) on an ephemeral port, creates an API key, seeds a
//       resource + 24/7 UTC schedule, runs the load and cleans everything up.
//   node scripts/load-test.mjs --url http://127.0.0.1:8080 --api-key bk_live_... --requests 400
//       Targets an existing bookingd instance (creates a resource unless --resource-id is given).
//
// The workload is read-only: ~90% availability slot queries (POST /v1/availability/slots) and
// ~10% resource listings. It fails (exit 1) on any non-2xx response, invalid JSON shape, a missing
// latency histogram in /metrics or an empty slot result.

import { spawn, spawnSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import fs from 'node:fs';
import { mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { performance } from 'node:perf_hooks';

const args = parseArgs(process.argv.slice(2));
const requests = positiveInt(args.requests, 400, '--requests');
const concurrency = positiveInt(args.concurrency, 16, '--concurrency');
const warmup = nonNegativeInt(args.warmup, 5, '--warmup');
const tenant = typeof args.tenant === 'string' && args.tenant ? args.tenant : '00000000-0000-4000-8000-000000000001';
const bookingdBin = typeof args.bookingd === 'string' && args.bookingd ? args.bookingd : null;
let apiKey = typeof args['api-key'] === 'string' ? args['api-key'] : '';
let baseUrl = typeof args.url === 'string' && args.url ? args.url.replace(/\/+$/, '') : '';

if (!bookingdBin && (!baseUrl || !apiKey)) {
  fail('either --bookingd <path> or both --url <base> and --api-key <token> are required');
}

let child = null;
let tmpDir = null;
let serverLogs = [];

function cleanup() {
  if (child && child.exitCode === null) {
    child.kill();
  }
  if (tmpDir) {
    try {
      rmSync(tmpDir, { recursive: true, force: true });
    } catch {
      // best effort cleanup
    }
  }
}

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (!arg.startsWith('--')) {
      fail(`unexpected argument: ${arg}`);
    }
    const eq = arg.indexOf('=');
    if (eq !== -1) {
      out[arg.slice(2, eq)] = arg.slice(eq + 1);
      continue;
    }
    const key = arg.slice(2);
    const value = argv[i + 1];
    if (value === undefined || value.startsWith('--')) {
      out[key] = true;
    } else {
      out[key] = value;
      i++;
    }
  }
  return out;
}

function fail(message) {
  console.error(`load-test: ${message}`);
  process.exit(1);
}

function positiveInt(value, fallback, flag) {
  if (value === undefined) return fallback;
  const parsed = Number(value);
  if (!Number.isInteger(parsed) || parsed <= 0) fail(`${flag} must be a positive integer`);
  return parsed;
}

function nonNegativeInt(value, fallback, flag) {
  if (value === undefined) return fallback;
  const parsed = Number(value);
  if (!Number.isInteger(parsed) || parsed < 0) fail(`${flag} must be a non-negative integer`);
  return parsed;
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function api(method, pathname, { body, token, expect = 200 } = {}) {
  const headers = {};
  if (token) headers.Authorization = `Bearer ${token}`;
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  const response = await fetch(`${baseUrl}${pathname}`, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  let parsed = null;
  try {
    parsed = text ? JSON.parse(text) : null;
  } catch {
    parsed = null;
  }
  if (!response.ok || (expect !== null && response.status !== expect)) {
    throw new Error(`${method} ${pathname} -> ${response.status} (expected ${expect ?? '2xx'}): ${text.slice(0, 400)}`);
  }
  return parsed;
}

async function startBookingd(bin) {
  if (!fs.existsSync(bin)) fail(`bookingd binary not found: ${bin}`);
  tmpDir = mkdtempSync(path.join(os.tmpdir(), 'booking-load-'));
  const db = path.join(tmpDir, 'load.sqlite');
  const keyResult = spawnSync(
    bin,
    ['--database', db, 'api-key', 'create', '--tenant', tenant, '--label', 'load-test'],
    { encoding: 'utf8' },
  );
  if (keyResult.status !== 0) {
    throw new Error(`api-key create failed: ${keyResult.stderr || keyResult.stdout}`);
  }
  const match = /token \(shown once, store it securely\): (\S+)/.exec(keyResult.stdout ?? '');
  if (!match) throw new Error(`could not parse API key from: ${keyResult.stdout}`);
  apiKey = match[1];

  child = spawn(bin, ['--database', db, '--log-format', 'json', 'serve', '--bind', '127.0.0.1:0'], {
    env: { ...process.env, RUST_LOG: 'info' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  child.stdout.on('data', (chunk) => consumeLogs(chunk));
  child.stderr.on('data', (chunk) => consumeLogs(chunk));

  const deadline = Date.now() + 15_000;
  while (Date.now() < deadline) {
    const listening = serverLogs
      .map((line) => {
        try {
          return JSON.parse(line);
        } catch {
          return null;
        }
      })
      .find((entry) => entry?.fields?.message === 'bookingd listening');
    if (listening?.fields?.address) {
      baseUrl = `http://${listening.fields.address}`;
      break;
    }
    if (child.exitCode !== null) throw new Error(`bookingd exited early (${child.exitCode})`);
    await sleep(100);
  }
  if (!baseUrl) throw new Error(`bookingd did not report a listening address:\n${serverLogs.join('\n')}`);

  const readyDeadline = Date.now() + 15_000;
  for (;;) {
    try {
      const response = await fetch(`${baseUrl}/readyz`);
      if (response.ok) break;
    } catch {
      // retry until deadline
    }
    if (Date.now() > readyDeadline) throw new Error(`bookingd did not become ready:\n${serverLogs.join('\n')}`);
    await sleep(100);
  }
}

function consumeLogs(chunk) {
  for (const line of chunk.toString().split(/\r?\n/)) {
    if (line.trim()) serverLogs.push(line);
  }
  if (serverLogs.length > 200) serverLogs = serverLogs.slice(-200);
}

function nextMondayAt10Utc() {
  const now = new Date();
  const date = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate() + 7, 10, 0, 0));
  while (date.getUTCDay() !== 1) date.setUTCDate(date.getUTCDate() + 1);
  return date;
}

function toSecondsIso(date) {
  return date.toISOString().replace(/\.\d{3}Z$/, 'Z');
}

function percentile(sorted, fraction) {
  if (sorted.length === 0) return 0;
  const index = Math.min(sorted.length - 1, Math.max(0, Math.ceil(fraction * sorted.length) - 1));
  return sorted[index];
}

async function run() {
  if (bookingdBin) await startBookingd(bookingdBin);

  // Seed one resource + a 24/7 UTC schedule unless an existing resource id is supplied.
  let resourceId = typeof args['resource-id'] === 'string' ? args['resource-id'] : '';
  if (!resourceId) {
    const resource = await api('POST', '/v1/resources', {
      token: apiKey,
      expect: 201,
      body: {
        kind: 'staff',
        name: `Load test ${randomUUID().slice(0, 8)}`,
        policy: {
          capacity: 1,
          buffer_after_ms: 600_000,
          min_duration_ms: 1_800_000,
          max_duration_ms: 7_200_000,
          min_advance_ms: 3_600_000,
        },
        metadata: { load_test: true },
      },
    });
    resourceId = resource.id;
    const weekdays = ['monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday', 'sunday'];
    await api('PUT', `/v1/resources/${resourceId}/schedule`, {
      token: apiKey,
      body: {
        timezone: 'UTC',
        windows: weekdays.map((weekday) => ({ weekday, start: '00:00:00', end: '23:59:59' })),
        exceptions: [],
      },
    });
  }

  const from = nextMondayAt10Utc();
  const to = new Date(from.getTime() + 2 * 60 * 60 * 1000);
  const slotBody = {
    resource_ids: [resourceId],
    from: toSecondsIso(from),
    to: toSecondsIso(to),
    duration_ms: 1_800_000,
    step_ms: 1_800_000,
    limit: 100,
  };

  for (let i = 0; i < warmup; i++) {
    const slots = await api('POST', '/v1/availability/slots', { token: apiKey, body: slotBody });
    if (!Array.isArray(slots?.slots) || slots.slots.length === 0) {
      throw new Error(`warmup slot query returned no slots: ${JSON.stringify(slots)}`);
    }
  }

  const latencies = [];
  const errors = [];
  let nextRequest = 0;
  const started = performance.now();

  async function worker() {
    for (;;) {
      const index = nextRequest++;
      if (index >= requests) return;
      const requestStarted = performance.now();
      try {
        if (index % 10 === 9) {
          const page = await api('GET', '/v1/resources?limit=20', { token: apiKey });
          if (!Array.isArray(page?.items)) throw new Error('resources response is missing items');
        } else {
          const slots = await api('POST', '/v1/availability/slots', { token: apiKey, body: slotBody });
          if (!Array.isArray(slots?.slots) || slots.slots.length === 0) {
            throw new Error('slot response is missing slots');
          }
        }
      } catch (error) {
        if (errors.length < 10) errors.push(`request ${index}: ${error.message}`);
      } finally {
        latencies.push(performance.now() - requestStarted);
      }
    }
  }

  await Promise.all(Array.from({ length: Math.min(concurrency, requests) }, () => worker()));
  const elapsedMs = performance.now() - started;
  latencies.sort((a, b) => a - b);
  const ok = latencies.length - errors.length;
  const rps = elapsedMs > 0 ? (latencies.length / elapsedMs) * 1000 : 0;

  const metricsResponse = await fetch(`${baseUrl}/metrics`);
  const metrics = await metricsResponse.text();
  const histogramCount = /bookingd_http_request_duration_seconds_count (\d+)/.exec(metrics);
  const requestTotal = /bookingd_http_requests_total (\d+)/.exec(metrics);

  console.log(
    `load-test: ${ok}/${latencies.length} ok in ${elapsedMs.toFixed(0)} ms (${rps.toFixed(0)} req/s, concurrency ${concurrency})`,
  );
  console.log(
    `load-test: latency ms p50=${percentile(latencies, 0.5).toFixed(1)} p95=${percentile(latencies, 0.95).toFixed(1)} p99=${percentile(latencies, 0.99).toFixed(1)} max=${percentile(latencies, 1).toFixed(1)}`,
  );
  console.log(
    `load-test: metrics requests_total=${requestTotal?.[1] ?? 'missing'} histogram_count=${histogramCount?.[1] ?? 'missing'}`,
  );

  if (errors.length > 0) {
    throw new Error(`load test had ${latencies.length - ok} failed request(s):\n${errors.join('\n')}`);
  }
  if (!metricsResponse.ok) throw new Error(`/metrics -> ${metricsResponse.status}`);
  if (!requestTotal || !histogramCount) throw new Error('Prometheus counters/histogram missing from /metrics');
  if (Number(histogramCount[1]) < latencies.length) {
    throw new Error('latency histogram did not observe every request');
  }
}

try {
  await run();
} catch (error) {
  console.error(`load-test failed: ${error.message}`);
  if (serverLogs.length > 0) {
    console.error('bookingd logs (tail):');
    for (const line of serverLogs.slice(-15)) console.error(`  ${line}`);
  }
  cleanup();
  process.exit(1);
}
cleanup();
