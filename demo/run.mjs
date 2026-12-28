#!/usr/bin/env node
// booking-kit demo: one command that builds nothing, starts a temporary SQLite database, seeds a
// tiny salon (two stylists), spawns `bookingd`, and serves a static booking UI through a
// same-origin proxy so the browser does not need CORS.
//
// Usage:
//   cargo build -p booking-http --locked
//   node demo/run.mjs            # UI on http://127.0.0.1:5173
//   node demo/run.mjs --smoke    # headless API/UI smoke test (used in CI), exits 0/1
//
// Environment: DEMO_PORT (default 5173), DEMO_BACKEND_PORT (default 18080),
// BOOKINGD_BIN (override the bookingd binary path).

import { execFile, spawn } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);

const DEMO_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(DEMO_DIR, '..');
const PUBLIC_DIR = path.join(DEMO_DIR, 'public');
const HOST = '127.0.0.1';
const FRONTEND_PORT = Number(process.env.DEMO_PORT || 5173);
const BACKEND_PORT = Number(process.env.DEMO_BACKEND_PORT || 18080);
const TENANT = '00000000-0000-4000-8000-0000000000de';
const TIMEZONE = 'Europe/Andorra';
const SMOKE = process.argv.includes('--smoke');
let activeState = null;

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
  '.ico': 'image/x-icon',
};

function findBookingd() {
  const exe = process.platform === 'win32' ? 'bookingd.exe' : 'bookingd';
  const candidates = [
    process.env.BOOKINGD_BIN,
    path.join(REPO_ROOT, 'target', 'debug', exe),
    path.join(REPO_ROOT, 'target', 'release', exe),
  ].filter(Boolean);
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) return candidate;
  }
  console.error(
    'bookingd binary not found.\n' +
      'Build it first with:  cargo build -p booking-http --locked\n' +
      'or set BOOKINGD_BIN to an existing binary.',
  );
  process.exit(1);
}

function zonedToUtc(dateStr, timeStr, timeZone) {
  const [year, month, day] = dateStr.split('-').map(Number);
  const [hour, minute] = timeStr.split(':').map(Number);
  const target = Date.UTC(year, month - 1, day, hour, minute, 0, 0);
  const dtf = new Intl.DateTimeFormat('en-US', {
    timeZone,
    hour12: false,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });
  let guess = target;
  for (let i = 0; i < 3; i += 1) {
    const parts = Object.fromEntries(dtf.formatToParts(new Date(guess)).map((p) => [p.type, p.value]));
    const asIfUtc = Date.UTC(
      Number(parts.year),
      Number(parts.month) - 1,
      Number(parts.day),
      Number(parts.hour) % 24,
      Number(parts.minute),
      Number(parts.second),
    );
    const diff = target - asIfUtc;
    if (diff === 0) break;
    guess += diff;
  }
  return new Date(guess).toISOString().replace('.000Z', 'Z');
}

/** Next weekday (Mon-Fri) at least one day after "now" in the demo time zone. */
function nextWeekdayDate() {
  const fmt = new Intl.DateTimeFormat('en-CA', {
    timeZone: TIMEZONE,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  });
  const today = fmt.format(new Date());
  const [year, month, day] = today.split('-').map(Number);
  for (let offset = 1; offset <= 8; offset += 1) {
    const candidate = new Date(Date.UTC(year, month - 1, day + offset, 12));
    const weekday = candidate.getUTCDay();
    if (weekday >= 1 && weekday <= 5) {
      const y = candidate.getUTCFullYear();
      const m = String(candidate.getUTCMonth() + 1).padStart(2, '0');
      const d = String(candidate.getUTCDate()).padStart(2, '0');
      return `${y}-${m}-${d}`;
    }
  }
  return today;
}

function cleanupSync(state) {
  if (state.closed) return;
  state.closed = true;
  if (state.server) {
    try {
      state.server.close();
    } catch {
      // ignore
    }
  }
  if (state.backend && !state.backend.killed) {
    try {
      state.backend.kill();
    } catch {
      // ignore
    }
  }
  if (state.dataDir) {
    try {
      fs.rmSync(state.dataDir, { recursive: true, force: true });
    } catch {
      // ignore
    }
  }
}

async function stop(state) {
  if (!state || state.closed) return;
  state.closed = true;
  if (state.server) {
    await new Promise((resolve) => state.server.close(() => resolve()));
  }
  if (state.backend && state.backend.exitCode === null) {
    const exited = once(state.backend, 'exit');
    try {
      state.backend.kill();
    } catch {
      // ignore
    }
    await Promise.race([exited, new Promise((resolve) => setTimeout(resolve, 2000))]);
  }
  // On Windows the SQLite file handles are released shortly after the child exits.
  for (let attempt = 0; attempt < 15 && state.dataDir; attempt += 1) {
    try {
      fs.rmSync(state.dataDir, { recursive: true, force: true });
      return;
    } catch {
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
  }
}

async function waitForReady(url, timeoutMs = 15_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url);
      if (response.ok) return;
    } catch {
      // not up yet
    }
    await new Promise((resolve) => setTimeout(resolve, 150));
  }
  throw new Error(`timed out waiting for ${url}`);
}

async function main() {
  const bookingd = findBookingd();
  const state = { closed: false, backend: null, server: null, dataDir: null };
  activeState = state;
  state.dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'booking-kit-demo-'));
  const dbPath = path.join(state.dataDir, 'demo.sqlite');

  const onSignal = () => {
    stop(state).finally(() => process.exit(0));
  };
  process.on('SIGINT', onSignal);
  process.on('SIGTERM', onSignal);
  process.on('exit', () => cleanupSync(state));

  // 1. Create a demo API key (printed once by the CLI; kept in memory, never logged).
  const { stdout: keyOutput } = await execFileAsync(bookingd, [
    '--database',
    dbPath,
    'api-key',
    'create',
    '--tenant',
    TENANT,
    '--label',
    'demo',
  ]);
  const tokenMatch = /token \(shown once, store it securely\): (\S+)/.exec(keyOutput);
  if (!tokenMatch) throw new Error('could not parse the API key from bookingd output');
  const token = tokenMatch[1];

  // 2. Start bookingd against the temporary SQLite database.
  let backendLog = '';
  state.backend = spawn(
    bookingd,
    ['--database', dbPath, 'serve', '--bind', `${HOST}:${BACKEND_PORT}`],
    { stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, RUST_LOG: 'warn' } },
  );
  state.backend.stderr.on('data', (chunk) => {
    backendLog = (backendLog + chunk.toString()).slice(-4000);
  });
  state.backend.stdout.on('data', (chunk) => {
    backendLog = (backendLog + chunk.toString()).slice(-4000);
  });
  state.backend.on('exit', (code) => {
    if (!state.closed && code !== 0 && code !== null) {
      console.error(`bookingd exited unexpectedly (code ${code}).\n${backendLog}`);
    }
  });

  const backendBase = `http://${HOST}:${BACKEND_PORT}`;
  try {
    await waitForReady(`${backendBase}/readyz`);
  } catch (error) {
    throw new Error(`${error.message}\nIs port ${BACKEND_PORT} already in use? Set DEMO_BACKEND_PORT.\n${backendLog}`);
  }

  async function backendApi(pathname, { method = 'GET', body, headers = {} } = {}) {
    const response = await fetch(`${backendBase}${pathname}`, {
      method,
      headers: {
        Authorization: `Bearer ${token}`,
        ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}),
        ...headers,
      },
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    const text = await response.text();
    let parsed = null;
    try {
      parsed = text ? JSON.parse(text) : null;
    } catch {
      parsed = text;
    }
    return { status: response.status, body: parsed };
  }

  async function must(pathname, options) {
    const result = await backendApi(pathname, options);
    if (result.status < 200 || result.status >= 300) {
      throw new Error(`${options?.method ?? 'GET'} ${pathname} -> ${result.status}: ${JSON.stringify(result.body)}`);
    }
    return result.body;
  }

  // 3. Seed two stylists with a Mon-Fri 09:00-17:00 schedule in Europe/Andorra.
  const windows = ['monday', 'tuesday', 'wednesday', 'thursday', 'friday'].map((weekday) => ({
    weekday,
    start: '09:00:00',
    end: '17:00:00',
  }));
  for (const [index, name] of ['Ana', 'Luis'].entries()) {
    const resource = await must('/v1/resources', {
      method: 'POST',
      body: {
        kind: 'staff',
        name,
        policy: {
          capacity: 1,
          buffer_after_ms: 10 * 60 * 1000,
          min_duration_ms: 30 * 60 * 1000,
          max_duration_ms: 120 * 60 * 1000,
          min_advance_ms: 60 * 60 * 1000,
        },
        metadata: { role: 'Stylist', chair: index + 1 },
      },
    });
    await must(`/v1/resources/${resource.id}/schedule`, {
      method: 'PUT',
      body: { timezone: TIMEZONE, windows, exceptions: [] },
    });
  }

  // 4. Frontend server: static files, /demo-config.js and same-origin proxy to bookingd.
  state.server = http.createServer((req, res) => {
    const url = new URL(req.url, `http://${HOST}:${FRONTEND_PORT}`);
    if (url.pathname === '/demo-config.js') {
      res.writeHead(200, {
        'Content-Type': 'text/javascript; charset=utf-8',
        'Cache-Control': 'no-store',
      });
      res.end(
        `window.DEMO_CONFIG = ${JSON.stringify({ apiKey: token, timezone: TIMEZONE, demo: true })};\n`,
      );
      return;
    }
    if (url.pathname === '/healthz' || url.pathname === '/readyz' || url.pathname.startsWith('/v1/')) {
      const headers = { ...req.headers, host: `${HOST}:${BACKEND_PORT}` };
      const proxyReq = http.request(
        { host: HOST, port: BACKEND_PORT, path: req.url, method: req.method, headers },
        (proxyRes) => {
          res.writeHead(proxyRes.statusCode || 502, proxyRes.headers);
          proxyRes.pipe(res);
        },
      );
      proxyReq.on('error', (error) => {
        if (!res.headersSent) res.writeHead(502, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ error: 'backend unavailable', detail: error.message }));
      });
      req.pipe(proxyReq);
      return;
    }
    const relative = url.pathname === '/' ? 'index.html' : decodeURIComponent(url.pathname.slice(1));
    const filePath = path.resolve(PUBLIC_DIR, relative);
    if (!filePath.startsWith(PUBLIC_DIR + path.sep) && filePath !== PUBLIC_DIR) {
      res.writeHead(403, { 'Content-Type': 'text/plain' });
      res.end('forbidden');
      return;
    }
    fs.readFile(filePath, (error, data) => {
      if (error) {
        res.writeHead(404, { 'Content-Type': 'text/plain' });
        res.end('not found');
        return;
      }
      res.writeHead(200, {
        'Content-Type': MIME[path.extname(filePath)] || 'application/octet-stream',
        'Cache-Control': 'no-store',
      });
      res.end(data);
    });
  });

  await new Promise((resolve, reject) => {
    state.server.once('error', reject);
    state.server.listen(FRONTEND_PORT, HOST, resolve);
  }).catch((error) => {
    throw new Error(`cannot listen on ${HOST}:${FRONTEND_PORT}: ${error.message} (set DEMO_PORT)`);
  });

  const frontendBase = `http://${HOST}:${FRONTEND_PORT}`;

  if (SMOKE) {
    try {
      await runSmoke(frontendBase, token, backendLog);
    } finally {
      await stop(state);
      activeState = null;
    }
    console.log('demo smoke OK');
    return;
  }

  console.log(`
booking-kit demo is running

  UI   ${frontendBase}
  API  ${frontendBase}/v1  (proxied to bookingd on ${backendBase})
  Data temporary SQLite database, deleted on exit

Open the UI in your browser. Press Ctrl+C to stop.
`);
}

async function runSmoke(frontendBase, token, backendLog) {
  const assert = (condition, message) => {
    if (!condition) throw new Error(`smoke assertion failed: ${message}`);
  };
  const headers = { Authorization: `Bearer ${token}` };

  const html = await fetch(`${frontendBase}/`).then((r) => r.text());
  assert(html.includes('booking-kit'), 'index.html includes the title');
  const configSource = await fetch(`${frontendBase}/demo-config.js`).then((r) => r.text());
  assert(configSource.includes('window.DEMO_CONFIG'), 'demo-config.js is served');

  const resources = await fetch(`${frontendBase}/v1/resources`, { headers }).then((r) => r.json());
  assert(resources.items.length === 2, 'two seeded stylists');
  const resourceId = resources.items[0].id;

  const date = nextWeekdayDate();
  const from = zonedToUtc(date, '09:00', TIMEZONE);
  const to = zonedToUtc(date, '11:00', TIMEZONE);
  const slotsResponse = await fetch(`${frontendBase}/v1/availability/slots`, {
    method: 'POST',
    headers: { ...headers, 'Content-Type': 'application/json' },
    body: JSON.stringify({
      resource_ids: [resourceId],
      from,
      to,
      duration_ms: 45 * 60 * 1000,
      step_ms: 15 * 60 * 1000,
      units: 1,
      limit: 10,
    }),
  });
  assert(slotsResponse.status === 200, `slots status (got ${slotsResponse.status})\n${backendLog}`);
  const slots = (await slotsResponse.json()).slots;
  assert(slots.length >= 4, 'slots returned');

  const holdRes = await fetch(`${frontendBase}/v1/holds`, {
    method: 'POST',
    headers: {
      ...headers,
      'Content-Type': 'application/json',
      'Idempotency-Key': 'demo-smoke-hold',
    },
    body: JSON.stringify({
      allocations: [{ resource_id: resourceId, during: { start: slots[0].start, end: slots[0].end }, units: 1 }],
      ttl_ms: 10 * 60 * 1000,
      metadata: { service: 'Haircut', customer: 'Smoke Test' },
    }),
  });
  assert(holdRes.status === 201, `hold created (got ${holdRes.status})`);
  const hold = await holdRes.json();

  const blocked = await fetch(`${frontendBase}/v1/availability/check`, {
    method: 'POST',
    headers: { ...headers, 'Content-Type': 'application/json' },
    body: JSON.stringify({
      items: [{ resource_id: resourceId, during: { start: slots[0].start, end: slots[0].end }, units: 1 }],
    }),
  }).then((r) => r.json());
  assert(blocked.results[0].available === false, 'held slot is unavailable');

  const confirmRes = await fetch(`${frontendBase}/v1/holds/${hold.id}/confirm`, {
    method: 'POST',
    headers: { ...headers, 'Content-Type': 'application/json', 'Idempotency-Key': 'demo-smoke-confirm' },
    body: JSON.stringify({ metadata: { channel: 'web-demo' } }),
  });
  assert(confirmRes.status === 201, `hold confirmed (got ${confirmRes.status})`);
  const booking = await confirmRes.json();
  assert(booking.status === 'confirmed', 'booking is confirmed');

  const cancelRes = await fetch(`${frontendBase}/v1/bookings/${booking.id}/cancel`, {
    method: 'POST',
    headers: { ...headers, 'Content-Type': 'application/json' },
    body: JSON.stringify({ reason: 'smoke test' }),
  });
  assert(cancelRes.status === 200, `booking cancelled (got ${cancelRes.status})`);
  const cancelled = await cancelRes.json();
  assert(cancelled.status === 'cancelled', 'booking status is cancelled');

  const events = await fetch(`${frontendBase}/v1/events?limit=50`, { headers }).then((r) => r.json());
  const kinds = events.events.map((event) => event.kind);
  for (const kind of ['hold.created', 'hold.confirmed', 'booking.created', 'booking.cancelled']) {
    assert(kinds.includes(kind), `outbox contains ${kind}`);
  }

  // Without an API key the proxy still forwards the 401 problem response.
  const unauthorized = await fetch(`${frontendBase}/v1/resources`);
  assert(unauthorized.status === 401, 'unauthenticated request returns 401');
  assert((await unauthorized.json()).code === 'unauthorized', 'problem+json code');
}

main().catch(async (error) => {
  console.error(error.message || error);
  if (activeState) {
    try {
      await stop(activeState);
    } catch {
      // best effort
    }
  }
  process.exit(1);
});
