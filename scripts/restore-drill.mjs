#!/usr/bin/env node
// SQLite backup/restore drill for bookingd.
//
// Proves the documented SQLite restore procedure end to end:
//   1. start bookingd on a temporary database and create a confirmed booking (API key, resource,
//      schedule, booking);
//   2. stop bookingd and copy booking.sqlite (plus -wal/-shm sidecars) to a backup directory;
//   3. remove the database, start bookingd on the empty path and verify the old API key/booking
//      is gone (401/404);
//   4. restore the backup files, start bookingd again and verify the booking is readable again.
//
// Usage: node scripts/restore-drill.mjs --bookingd target/debug/bookingd

import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const args = {};
for (let i = 2; i < process.argv.length; i++) {
  const arg = process.argv[i];
  if (!arg.startsWith('--')) throw new Error(`unexpected argument: ${arg}`);
  const key = arg.slice(2);
  const value = process.argv[i + 1];
  args[key] = value && !value.startsWith('--') ? (i++, value) : true;
}
const bin = args.bookingd || 'target/debug/bookingd';
const tenant = '00000000-0000-4000-8000-000000000001';
if (!existsSync(bin)) {
  console.error(`restore-drill: bookingd binary not found: ${bin}`);
  process.exit(1);
}

const tmp = mkdtempSync(path.join(os.tmpdir(), 'booking-restore-drill-'));
const dbPath = path.join(tmp, 'booking.sqlite');
const backupDir = path.join(tmp, 'backup');
const sidecars = [dbPath, `${dbPath}-wal`, `${dbPath}-shm`];
let activeChild = null;
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function cleanup() {
  if (activeChild && activeChild.exitCode === null) activeChild.kill();
  try {
    rmSync(tmp, { recursive: true, force: true });
  } catch {
    // best effort
  }
}

async function waitForExit(child) {
  if (child.exitCode !== null) return;
  await Promise.race([
    new Promise((resolve) => child.once('exit', resolve)),
    sleep(3000),
  ]);
  if (child.exitCode === null) child.kill('SIGKILL');
}

async function startServer(label) {
  const logs = [];
  const child = spawn(bin, ['--database', dbPath, '--log-format', 'json', 'serve', '--bind', '127.0.0.1:0'], {
    env: { ...process.env, RUST_LOG: 'info' },
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  activeChild = child;
  const consume = (chunk) => logs.push(...chunk.toString().split(/\r?\n/).filter(Boolean));
  child.stdout.on('data', consume);
  child.stderr.on('data', consume);

  let baseUrl = '';
  for (let attempt = 0; attempt < 150 && !baseUrl; attempt++) {
    for (const line of logs) {
      try {
        const entry = JSON.parse(line);
        if (entry?.fields?.message === 'bookingd listening' && entry.fields.address) {
          baseUrl = `http://${entry.fields.address}`;
          break;
        }
      } catch {
        // non-JSON line
      }
    }
    if (child.exitCode !== null) throw new Error(`${label}: bookingd exited early (${child.exitCode}):\n${logs.join('\n')}`);
    if (!baseUrl) await sleep(100);
  }
  if (!baseUrl) throw new Error(`${label}: no listening address:\n${logs.join('\n')}`);

  const deadline = Date.now() + 15_000;
  for (;;) {
    try {
      const response = await fetch(`${baseUrl}/readyz`);
      if (response.ok) break;
    } catch {
      // retry
    }
    if (Date.now() > deadline) throw new Error(`${label}: not ready:\n${logs.join('\n')}`);
    await sleep(100);
  }
  return { child, baseUrl, logs };
}

async function stopServer(server) {
  server.child.kill('SIGTERM');
  await waitForExit(server.child);
  if (activeChild === server.child) activeChild = null;
}

async function request(server, method, pathname, token, body) {
  const headers = {};
  if (token) headers.Authorization = `Bearer ${token}`;
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  const response = await fetch(server.baseUrl + pathname, {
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
  return { status: response.status, body: parsed };
}

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

async function run() {
  const keyResult = spawnSync(bin, ['--database', dbPath, 'api-key', 'create', '--tenant', tenant, '--label', 'restore-drill'], {
    encoding: 'utf8',
  });
  assert(keyResult.status === 0, `api-key create failed: ${keyResult.stderr || keyResult.stdout}`);
  const token = /token \(shown once, store it securely\): (\S+)/.exec(keyResult.stdout ?? '')?.[1];
  assert(token, `could not parse API key from: ${keyResult.stdout}`);

  // 1. Seed data and stop the server cleanly.
  const first = await startServer('seed');
  const resource = await request(first, 'POST', '/v1/resources', token, {
    kind: 'court',
    name: 'Court 1',
    policy: { capacity: 1, min_duration_ms: 1_800_000, max_duration_ms: 7_200_000, min_advance_ms: 3_600_000 },
    metadata: { restore_drill: true },
  });
  assert(resource.status === 201, `create resource -> ${resource.status}`);
  const schedule = await request(first, 'PUT', `/v1/resources/${resource.body.id}/schedule`, token, {
    timezone: 'UTC',
    windows: ['monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday', 'sunday'].map((weekday) => ({
      weekday,
      start: '00:00:00',
      end: '23:59:59',
    })),
    exceptions: [],
  });
  assert(schedule.status === 200, `put schedule -> ${schedule.status}`);
  const booking = await request(first, 'POST', '/v1/bookings', token, {
    allocations: [{ resource_id: resource.body.id, during: { start: '2027-07-19T08:00:00Z', end: '2027-07-19T08:45:00Z' }, units: 1 }],
    metadata: { reference: 'restore-drill-1' },
  });
  assert(booking.status === 201, `create booking -> ${booking.status}`);
  const bookingId = booking.body.id;
  await stopServer(first);
  console.log(`restore-drill: seeded booking ${bookingId} in ${dbPath}`);

  // 2. File-level SQLite backup: copy the database and any WAL/SHM sidecars while stopped.
  mkdirSync(backupDir, { recursive: true });
  const copied = [];
  for (const file of sidecars) {
    if (existsSync(file)) {
      copyFileSync(file, path.join(backupDir, path.basename(file)));
      copied.push(path.basename(file));
    }
  }
  console.log(`restore-drill: backed up files: ${copied.join(', ')}`);

  // 3. Simulate loss of the database: remove every live file and start on the empty path.
  for (const file of sidecars) rmSync(file, { force: true });
  const fresh = await startServer('empty');
  const lost = await request(fresh, 'GET', `/v1/bookings/${bookingId}`, token);
  assert(lost.status === 401 || lost.status === 404, `empty database should not know the booking/key, got ${lost.status}`);
  const freshHealth = await request(fresh, 'GET', '/readyz');
  assert(freshHealth.status === 200, 'fresh instance should be ready');
  await stopServer(fresh);
  console.log(`restore-drill: fresh database returned ${lost.status} for the old booking (expected 401/404)`);

  // 4. Restore the backup files and verify the data and API key are back. Remove any stale
  // database/sidecar files left by the fresh instance first (documented restore procedure).
  for (const file of sidecars) rmSync(file, { force: true });
  for (const name of copied) {
    copyFileSync(path.join(backupDir, name), path.join(tmp, name));
  }
  const restored = await startServer('restored');
  const fetched = await request(restored, 'GET', `/v1/bookings/${bookingId}`, token);
  assert(fetched.status === 200, `restored booking -> ${fetched.status}: ${JSON.stringify(fetched.body)}`);
  assert(fetched.body.status === 'confirmed', `restored booking status = ${fetched.body.status}`);
  assert(fetched.body.metadata?.reference === 'restore-drill-1', 'restored booking metadata mismatch');
  const listed = await request(restored, 'GET', '/v1/bookings?status=confirmed&limit=10', token);
  assert(listed.status === 200 && listed.body.items?.length === 1, `restored list -> ${listed.status} items=${listed.body?.items?.length}`);
  await stopServer(restored);
  console.log(`restore-drill: restored booking ${bookingId} (status=${fetched.body.status}, metadata preserved)`);
}

try {
  await run();
  cleanup();
  console.log('RESTORE_DRILL PASS');
} catch (error) {
  console.error(`RESTORE_DRILL FAIL: ${error.message}`);
  cleanup();
  process.exit(1);
}
