// End-to-end test for the Pista Pádel Club reference product.
//
// Starts a real bookingd (SQLite) and the product server on ephemeral ports, then exercises the
// catalog, availability + pricing, hold -> mock payment -> confirm, conflict handling, lookup,
// cancellation, admin day/notifications, signed companion hooks and state persistence across a
// product restart.
//
// Run from the repository root after `cargo build -p booking-http`:
//   BOOKINGD_BIN=target/debug/bookingd node --test examples/padel-club/test/product.test.mjs

import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createHmac } from 'node:crypto';
import { existsSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { after, before, test } from 'node:test';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const PRODUCT_DIR = path.resolve(HERE, '..');
const REPO_ROOT = path.resolve(PRODUCT_DIR, '..', '..');
const SERVER = path.join(PRODUCT_DIR, 'server.mjs');

function resolveBookingd() {
  const candidates = [];
  if (process.env.BOOKINGD_BIN) candidates.push(process.env.BOOKINGD_BIN);
  const names = process.platform === 'win32' ? ['bookingd.exe'] : ['bookingd'];
  for (const base of [REPO_ROOT, process.cwd()]) {
    for (const name of names) candidates.push(path.join(base, 'target', 'debug', name));
  }
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate;
  }
  throw new Error(`bookingd binary not found (set BOOKINGD_BIN or run cargo build -p booking-http). Tried: ${candidates.join(', ')}`);
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function localDate(date, addDays = 0) {
  const shifted = new Date(date.getTime() + addDays * 24 * 60 * 60 * 1000);
  const parts = new Intl.DateTimeFormat('en-CA', {
    timeZone: 'Europe/Madrid',
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).formatToParts(shifted);
  const values = Object.fromEntries(parts.map((part) => [part.type, part.value]));
  return `${values.year}-${values.month}-${values.day}`;
}

function localHourAndWeekday(iso) {
  const date = new Date(iso);
  const parts = new Intl.DateTimeFormat('en-GB', {
    timeZone: 'Europe/Madrid',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
    weekday: 'short',
  }).formatToParts(date);
  const values = Object.fromEntries(parts.map((part) => [part.type, part.value]));
  return { hour: Number(values.hour), minute: Number(values.minute), weekday: values.weekday };
}

function sign(secret, rawBody) {
  return `sha256=${createHmac('sha256', secret).update(rawBody).digest('hex')}`;
}

async function waitForExit(child, timeoutMs = 4000) {
  if (child.exitCode !== null) return;
  await Promise.race([new Promise((resolve) => child.once('exit', resolve)), sleep(timeoutMs)]);
  if (child.exitCode === null) child.kill('SIGKILL');
}

class Stack {
  constructor() {
    this.tmp = mkdtempSync(path.join(tmpdir(), 'pista-product-test-'));
    this.bookingd = null;
    this.product = null;
    this.productLogs = [];
    this.productBase = '';
    this.bookingBase = '';
    this.bookingToken = '';
    this.Product = null;
  }

  async startBookingd() {
    const bin = resolveBookingd();
    const db = path.join(this.tmp, 'booking.sqlite');
    const tenant = '00000000-0000-4000-8000-000000000001';
    const keyResult = spawnSync(bin, ['--database', db, 'api-key', 'create', '--tenant', tenant, '--label', 'pista-test'], { encoding: 'utf8' });
    assert.equal(keyResult.status, 0, `api-key create failed: ${keyResult.stderr || keyResult.stdout}`);
    const token = /token \(shown once, store it securely\): (\S+)/.exec(keyResult.stdout || '')?.[1];
    assert.ok(token, `could not parse API key from ${keyResult.stdout}`);
    this.bookingToken = token;

    const logs = [];
    const child = spawn(bin, ['--database', db, '--log-format', 'json', 'serve', '--bind', '127.0.0.1:0'], {
      env: { ...process.env, RUST_LOG: 'info' },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    this.bookingd = child;
    const consume = (chunk) => logs.push(...chunk.toString().split(/\r?\n/).filter(Boolean));
    child.stdout.on('data', consume);
    child.stderr.on('data', consume);

    for (let i = 0; i < 150 && !this.bookingBase; i++) {
      for (const line of logs) {
        try {
          const entry = JSON.parse(line);
          if (entry?.fields?.message === 'bookingd listening' && entry.fields.address) {
            this.bookingBase = `http://${entry.fields.address}`;
            break;
          }
        } catch {
          // ignore non-JSON log lines
        }
      }
      if (!this.bookingBase) await sleep(100);
    }
    assert.ok(this.bookingBase, `bookingd did not report a listening address:\n${logs.join('\n')}`);

    for (let i = 0; i < 150; i++) {
      try {
        const response = await fetch(`${this.bookingBase}/readyz`);
        if (response.ok) return;
      } catch {
        // wait
      }
      await sleep(100);
    }
    throw new Error('bookingd did not become ready');
  }

  async startProduct() {
    this.productLogs = [];
    const child = spawn(process.execPath, [SERVER], {
      cwd: PRODUCT_DIR,
      env: {
        ...process.env,
        HOST: '127.0.0.1',
        PORT: '0',
        BOOKING_URL: this.bookingBase,
        BOOKING_API_KEY: this.bookingToken,
        PRODUCT_DATA_DIR: path.join(this.tmp, 'product-data'),
        ADMIN_TOKEN: 'test-admin-token',
        WEBHOOK_SECRET: 'hook-new-secret,hook-old-secret',
        REMINDER_SECRET: 'reminder-secret',
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    this.product = child;
    const consume = (chunk) => {
      for (const line of chunk.toString().split(/\r?\n/)) {
        if (line.trim()) this.productLogs.push(line);
      }
    };
    child.stdout.on('data', consume);
    child.stderr.on('data', consume);

    let port = 0;
    for (let i = 0; i < 150 && !port; i++) {
      for (const line of this.productLogs) {
        try {
          const entry = JSON.parse(line);
          if (entry?.msg === 'product listening' && entry.port) {
            port = entry.port;
            break;
          }
        } catch {
          // ignore non-JSON output
        }
      }
      if (child.exitCode !== null) throw new Error(`product exited early:\n${this.productLogs.join('\n')}`);
      if (!port) await sleep(100);
    }
    assert.ok(port, `product did not report a listening port:\n${this.productLogs.join('\n')}`);
    this.productBase = `http://127.0.0.1:${port}`;

    let lastError = 'no response';
    for (let i = 0; i < 200; i++) {
      if (this.product.exitCode !== null) {
        throw new Error(`product exited during startup (${this.product.exitCode}):\n${this.productLogs.join('\n')}`);
      }
      try {
        const response = await fetch(`${this.productBase}/readyz`);
        if (response.ok) return;
        lastError = `HTTP ${response.status}: ${await response.text()}`;
      } catch (error) {
        lastError = error.message;
      }
      await sleep(100);
    }
    throw new Error(`product did not become ready (${lastError}):\n${this.productLogs.join('\n')}`);
  }

  async stopProduct() {
    if (this.product) {
      this.product.kill();
      await waitForExit(this.product);
      this.product = null;
    }
  }

  async restartProduct() {
    await this.stopProduct();
    await this.startProduct();
  }

  async request(method, pathname, { body, rawBody, token, headers = {}, admin = false } = {}) {
    const finalHeaders = { Accept: 'application/json', ...headers };
    if (body !== undefined) finalHeaders['Content-Type'] = 'application/json';
    if (admin) finalHeaders.Authorization = `Bearer ${token ?? 'test-admin-token'}`;
    else if (token) finalHeaders.Authorization = `Bearer ${token}`;
    const payload = rawBody !== undefined ? rawBody : body === undefined ? undefined : JSON.stringify(body);
    const response = await fetch(`${this.productBase}${pathname}`, { method, headers: finalHeaders, body: payload });
    const text = await response.text();
    let parsed = null;
    if (text) {
      try {
        parsed = JSON.parse(text);
      } catch {
        parsed = text;
      }
    }
    return { status: response.status, headers: response.headers, body: parsed, text };
  }

  async cleanup() {
    await this.stopProduct();
    if (this.bookingd) {
      this.bookingd.kill();
      await waitForExit(this.bookingd);
      this.bookingd = null;
    }
    try {
      rmSync(this.tmp, { recursive: true, force: true });
    } catch {
      // best effort
    }
  }
}

const stack = new Stack();
let date;
let slotA;
let slotB;
let orderA;
let orderB;

before(async () => {
  await stack.startBookingd();
  await stack.startProduct();
  date = localDate(new Date(), 14);
});

after(async () => {
  await stack.cleanup();
});

test('serves the product UI with a strict CSP and a catalog', async () => {
  const html = await stack.request('GET', '/');
  assert.equal(html.status, 200);
  assert.match(html.headers.get('content-type'), /text\/html/);
  assert.match(html.headers.get('content-security-policy'), /default-src 'none'/);
  assert.match(html.text, /Pista Pádel Club/);
  assert.match(html.text, /Book a court/);
  assert.doesNotMatch(html.text, /<script>|<style>/);

  const script = await stack.request('GET', '/app.js');
  assert.equal(script.status, 200);
  assert.match(script.headers.get('content-type'), /javascript/);
  const css = await stack.request('GET', '/styles.css');
  assert.equal(css.status, 200);
  assert.match(css.headers.get('content-type'), /text\/css/);

  const catalog = await stack.request('GET', '/api/catalog');
  assert.equal(catalog.status, 200);
  assert.equal(catalog.body.club.name, 'Pista Pádel Club');
  assert.equal(catalog.body.club.timezone, 'Europe/Madrid');
  assert.equal(catalog.body.courts.length, 3);
  assert.deepEqual(
    catalog.body.durations.map((duration) => [duration.minutes, duration.off_peak_cents, duration.peak_cents]),
    [
      [60, 700, 1100],
      [90, 1000, 1600],
    ],
  );
  assert.equal(catalog.body.payment.provider, 'mock');
  assert.equal(catalog.body.payment.test_card, '4242424242424242');
  assert.equal(catalog.body.hooks.events_configured, true);
  assert.equal(catalog.body.hooks.reminders_configured, true);

  const unknown = await stack.request('GET', '/api/nope');
  assert.equal(unknown.status, 404);
  assert.match(unknown.headers.get('content-type'), /application\/problem\+json/);
  assert.equal(unknown.body.code, 'not_found');
});

test('lists availability with product pricing rules and validates inputs', async () => {
  for (const duration of [60, 90]) {
    const response = await stack.request('GET', `/api/availability?date=${date}&duration=${duration}`);
    assert.equal(response.status, 200, JSON.stringify(response.body));
    const data = response.body;
    assert.equal(data.date, date);
    assert.equal(data.duration_minutes, duration);
    assert.equal(data.currency, 'EUR');
    assert.ok(data.slots.length >= 12, `expected slots, got ${data.slots.length}`);
    for (const slot of data.slots) {
      const local = localHourAndWeekday(slot.start);
      const peak = ['Sat', 'Sun'].includes(local.weekday) || local.hour >= 18;
      const expectedPrice = duration === 60 ? (peak ? 1100 : 700) : peak ? 1600 : 1000;
      assert.equal(slot.price_cents, expectedPrice, `price for ${slot.start} (${local.weekday} ${local.hour}:${local.minute})`);
      assert.equal(slot.peak, peak);
      assert.equal(slot.price_label, peak ? 'Peak' : 'Off-peak');
      assert.equal(local.minute % 30, 0);
      assert.ok(local.hour * 60 + local.minute >= 7 * 60);
      assert.ok(local.hour * 60 + local.minute + duration <= 23 * 60);
    }
    const sorted = [...data.slots].sort((a, b) => Date.parse(a.start) - Date.parse(b.start));
    assert.deepEqual(data.slots.map((slot) => slot.start), sorted.map((slot) => slot.start));
  }
  assert.equal((await stack.request('GET', '/api/availability?date=not-a-date&duration=60')).status, 422);
  assert.equal((await stack.request('GET', `/api/availability?date=${date}&duration=45`)).status, 422);

  const sixty = await stack.request('GET', `/api/availability?date=${date}&duration=60`);
  slotA = sixty.body.slots[0];
  slotB = sixty.body.slots.find((slot) => !(slot.court_key === slotA.court_key && slot.start === slotA.start));
  assert.ok(slotA && slotB);
});

test('rejects declined payments and releases the hold', async () => {
  const declined = await stack.request('POST', '/api/checkout', {
    body: {
      court_key: slotA.court_key,
      start: slotA.start,
      duration_minutes: 60,
      customer: { name: 'Alex Padel', email: 'alex@example.com' },
      payment: { card_number: '4000 0000 0000 0000', expiry: '12/34', cvc: '123' },
    },
  });
  assert.equal(declined.status, 402);
  assert.equal(declined.body.code, 'payment_declined');
  assert.match(declined.headers.get('content-type'), /problem\+json/);

  const badEmail = await stack.request('POST', '/api/checkout', {
    body: {
      court_key: slotA.court_key,
      start: slotA.start,
      duration_minutes: 60,
      customer: { name: 'Alex', email: 'not-an-email' },
      payment: { card_number: '4242 4242 4242 4242', expiry: '12/34', cvc: '123' },
    },
  });
  assert.equal(badEmail.status, 422);
  assert.equal(badEmail.body.code, 'validation_error');
  assert.ok(Array.isArray(badEmail.body.errors) && badEmail.body.errors.some((item) => item.field === 'customer.email'));

  const outside = await stack.request('POST', '/api/checkout', {
    body: {
      court_key: slotA.court_key,
      start: slotA.start,
      duration_minutes: 45,
      customer: { name: 'Alex Padel', email: 'alex@example.com' },
      payment: { card_number: '4242 4242 4242 4242', expiry: '12/34', cvc: '123' },
    },
  });
  assert.equal(outside.status, 422);

  const availability = await stack.request('GET', `/api/availability?date=${date}&duration=60`);
  assert.ok(availability.body.slots.some((slot) => slot.court_key === slotA.court_key && slot.start === slotA.start), 'slot should be free again after declined payment');
});

test('confirms a booking, blocks double-booking and reflects availability', async () => {
  const created = await stack.request('POST', '/api/checkout', {
    body: {
      court_key: slotA.court_key,
      start: slotA.start,
      duration_minutes: 60,
      customer: { name: 'Alex Padel', email: 'Alex@Example.com' },
      payment: { card_number: '4242 4242 4242 4242', expiry: '12/34', cvc: '123' },
    },
  });
  assert.equal(created.status, 201, JSON.stringify(created.body));
  orderA = created.body.order;
  assert.match(orderA.reference, /^PAD-[ABCDEFGHJKLMNPQRSTUVWXYZ23456789]{6}$/);
  assert.equal(orderA.status, 'confirmed');
  assert.equal(orderA.court.key, slotA.court_key);
  assert.equal(orderA.start, slotA.start);
  assert.equal(orderA.duration_minutes, 60);
  assert.equal(orderA.price_cents, slotA.price_cents);
  assert.equal(orderA.currency, 'EUR');
  assert.equal(orderA.customer.email, 'alex@example.com');
  assert.equal(orderA.payment.provider, 'mock');
  assert.equal(orderA.payment.card_last4, '4242');
  assert.match(orderA.booking_id, /^[0-9a-f-]{36}$/);

  const availability = await stack.request('GET', `/api/availability?date=${date}&duration=60`);
  assert.ok(!availability.body.slots.some((slot) => slot.court_key === slotA.court_key && slot.start === slotA.start), 'booked slot must disappear');

  const conflict = await stack.request('POST', '/api/checkout', {
    body: {
      court_key: slotA.court_key,
      start: slotA.start,
      duration_minutes: 60,
      customer: { name: 'Bea Padel', email: 'bea@example.com' },
      payment: { card_number: '4242 4242 4242 4242', expiry: '12/34', cvc: '123' },
    },
  });
  assert.equal(conflict.status, 409);
  assert.equal(conflict.body.code, 'slot_unavailable');
});

test('looks up bookings by reference + email and cancels idempotently', async () => {
  const found = await stack.request('GET', `/api/bookings/${orderA.reference.toLowerCase()}?email=ALEX@example.com`);
  assert.equal(found.status, 200);
  assert.equal(found.body.order.booking_id, orderA.booking_id);
  assert.equal(found.body.order.status, 'confirmed');

  const wrongEmail = await stack.request('GET', `/api/bookings/${orderA.reference}?email=someone@example.com`);
  assert.equal(wrongEmail.status, 404);
  const unknown = await stack.request('GET', '/api/bookings/PAD-NOPE00?email=alex@example.com');
  assert.equal(unknown.status, 404);

  const wrongCancel = await stack.request('POST', `/api/bookings/${orderA.reference}/cancel`, {
    body: { email: 'someone@example.com' },
  });
  assert.equal(wrongCancel.status, 404);

  const cancelled = await stack.request('POST', `/api/bookings/${orderA.reference}/cancel`, {
    body: { email: 'alex@example.com', reason: 'plans changed' },
  });
  assert.equal(cancelled.status, 200, JSON.stringify(cancelled.body));
  assert.equal(cancelled.body.order.status, 'cancelled');
  assert.ok(cancelled.body.order.cancelled_at);
  assert.equal(cancelled.body.order.cancel_reason, 'plans changed');

  const again = await stack.request('POST', `/api/bookings/${orderA.reference}/cancel`, {
    body: { email: 'alex@example.com' },
  });
  assert.equal(again.status, 200);
  assert.equal(again.body.order.status, 'cancelled');

  const availability = await stack.request('GET', `/api/availability?date=${date}&duration=60`);
  assert.ok(availability.body.slots.some((slot) => slot.court_key === slotA.court_key && slot.start === slotA.start), 'cancelled slot must become available again');

  const lookup = await stack.request('GET', `/api/bookings/${orderA.reference}?email=alex@example.com`);
  assert.equal(lookup.body.order.status, 'cancelled');
});

test('enforces admin auth and renders the day schedule with a confirmed booking', async () => {
  assert.equal((await stack.request('GET', `/api/admin/day?date=${date}`)).status, 401);
  assert.equal((await stack.request('GET', `/api/admin/day?date=${date}`, { token: 'wrong' })).status, 401);

  const created = await stack.request('POST', '/api/checkout', {
    body: {
      court_key: slotB.court_key,
      start: slotB.start,
      duration_minutes: 60,
      customer: { name: 'Bea Padel', email: 'bea@example.com' },
      payment: { card_number: '4242 4242 4242 4242', expiry: '12/34', cvc: '123' },
    },
  });
  assert.equal(created.status, 201, JSON.stringify(created.body));
  orderB = created.body.order;

  const day = await stack.request('GET', `/api/admin/day?date=${date}`, { admin: true });
  assert.equal(day.status, 200, JSON.stringify(day.body));
  assert.equal(day.body.date, date);
  assert.equal(day.body.summary.confirmed, 1);
  assert.equal(day.body.summary.confirmed_value_cents, orderB.price_cents);
  assert.equal(day.body.bookings.length, 2);
  const rowA = day.body.bookings.find((row) => row.reference === orderA.reference);
  const rowB = day.body.bookings.find((row) => row.reference === orderB.reference);
  assert.equal(rowA.status, 'cancelled');
  assert.equal(rowB.status, 'confirmed');
  assert.equal(rowB.customer_name, 'Bea Padel');
  assert.equal(rowB.court_name, slotB.court_name);
  assert.equal(rowB.price_cents, orderB.price_cents);
});

test('verifies signed companion events and reminders and exposes notifications', async () => {
  const eventBody = JSON.stringify({
    seq: 42,
    id: 'evt-test-42',
    tenant_id: '00000000-0000-4000-8000-000000000001',
    kind: 'booking.created',
    booking_id: orderB.booking_id,
    occurred_at: new Date().toISOString(),
    payload: {
      booking: {
        id: orderB.booking_id,
        status: 'confirmed',
        metadata: { reference: orderB.reference, court_name: orderB.court.name, customer_name: orderB.customer.name },
        allocations: [{ resource_id: 'x', starts_at: orderB.start, ends_at: orderB.end }],
      },
    },
  });

  const unsigned = await stack.request('POST', '/hooks/booking-kit', { rawBody: eventBody, headers: { 'Content-Type': 'application/json' } });
  assert.equal(unsigned.status, 401);
  const badSignature = await stack.request('POST', '/hooks/booking-kit', {
    rawBody: eventBody,
    headers: { 'Content-Type': 'application/json', 'X-Booking-Signature': sign('wrong-secret', eventBody) },
  });
  assert.equal(badSignature.status, 401);

  // Signed with the secondary (previous) secret: rotation list must accept any matching signature.
  const accepted = await stack.request('POST', '/hooks/booking-kit', {
    rawBody: eventBody,
    headers: { 'Content-Type': 'application/json', 'X-Booking-Signature': sign('hook-old-secret', eventBody) },
  });
  assert.equal(accepted.status, 200, JSON.stringify(accepted.body));
  assert.equal(accepted.body.ok, true);

  const reminderBody = JSON.stringify({
    type: 'reminder.due',
    reminder_id: 'rem-test-1',
    booking_id: orderB.booking_id,
    offset_seconds: 3600,
    due_at: orderB.start,
    starts_at: orderB.start,
    summary: 'Padel with Bea',
  });
  const reminderUnsigned = await stack.request('POST', '/hooks/reminders', { rawBody: reminderBody, headers: { 'Content-Type': 'application/json' } });
  assert.equal(reminderUnsigned.status, 401);
  const reminder = await stack.request('POST', '/hooks/reminders', {
    rawBody: reminderBody,
    headers: { 'Content-Type': 'application/json', 'X-Booking-Signature': sign('reminder-secret', reminderBody) },
  });
  assert.equal(reminder.status, 200, JSON.stringify(reminder.body));

  const notifications = await stack.request('GET', '/api/admin/notifications?limit=10', { admin: true });
  assert.equal(notifications.status, 200);
  const items = notifications.body.items;
  assert.ok(items.length >= 2);
  assert.equal(items[0].type, 'reminder');
  assert.equal(items[0].reminder_id, 'rem-test-1');
  assert.equal(items[0].reference, orderB.reference);
  const event = items.find((item) => item.type === 'event' && item.event_id === 'evt-test-42');
  assert.ok(event);
  assert.equal(event.kind, 'booking.created');
  assert.equal(event.reference, orderB.reference);
  assert.equal(event.booking_id, orderB.booking_id);
});

test('persists product state across a restart', async () => {
  await stack.restartProduct();
  const lookupA = await stack.request('GET', `/api/bookings/${orderA.reference}?email=alex@example.com`);
  assert.equal(lookupA.status, 200);
  assert.equal(lookupA.body.order.status, 'cancelled');
  const lookupB = await stack.request('GET', `/api/bookings/${orderB.reference}?email=bea@example.com`);
  assert.equal(lookupB.status, 200);
  assert.equal(lookupB.body.order.status, 'confirmed');
  assert.equal(lookupB.body.order.price_cents, orderB.price_cents);
  const notifications = await stack.request('GET', '/api/admin/notifications?limit=10', { admin: true });
  assert.equal(notifications.status, 200);
  assert.ok(notifications.body.items.some((item) => item.reminder_id === 'rem-test-1'));
});
