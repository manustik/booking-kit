#!/usr/bin/env node
// Pista Pádel Club — reference product example on top of booking-kit.
//
// This Node server (standard library only) sits between the browser UI and `bookingd`:
//   - seeds three padel courts and 07:00-23:00 Europe/Madrid schedules in bookingd;
//   - quotes prices with product rules (off-peak / peak, 60 or 90 minutes);
//   - runs the hold -> simulated card payment -> confirm flow through bookingd;
//   - stores orders (reference, customer, price) and companion notifications in a local JSON file;
//   - verifies signed webhooks/reminders from booking-kit-companion and exposes an admin API.
//
// The payment provider is a deterministic mock (test card 4242 4242 4242 4242): no real charges
// and no card data is stored or logged. Replace `chargeMockPayment` with a real PSP in production.

import http from 'node:http';
import { createHmac, randomBytes, timingSafeEqual } from 'node:crypto';
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  writeFileSync,
} from 'node:fs';
import path from 'node:path';
import { performance } from 'node:perf_hooks';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const PUBLIC_DIR = path.join(HERE, 'public');

// ---------------------------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------------------------

function env(name, fallback = '') {
  const value = process.env[name];
  return value === undefined || value === '' ? fallback : value;
}

const config = {
  host: env('HOST', '127.0.0.1'),
  port: Number(env('PORT', '3000')),
  bookingUrl: env('BOOKING_URL', 'http://127.0.0.1:8080').replace(/\/+$/, ''),
  bookingApiKey: env('BOOKING_API_KEY'),
  dataDir: env('PRODUCT_DATA_DIR', path.join(HERE, 'data')),
  adminToken: env('ADMIN_TOKEN'),
  webhookSecret: env('WEBHOOK_SECRET'),
  reminderSecret: env('REMINDER_SECRET'),
};
const TENANT_ID = env('TENANT_ID', '00000000-0000-4000-8000-000000000001');

// ---------------------------------------------------------------------------------------------
// Product rules (this is the vertical layer: booking-kit never sees any of this)
// ---------------------------------------------------------------------------------------------

const CLUB = {
  name: 'Pista Pádel Club',
  tagline: 'Book your court in seconds.',
  timezone: 'Europe/Madrid',
  opens: '07:00',
  closes: '23:00',
  currency: 'EUR',
  openMinute: 7 * 60,
  closeMinute: 23 * 60,
};

const COURTS = [
  { key: 'center', name: 'Center Court', kind: 'padel_court', blurb: 'Panoramic glass court · covered' },
  { key: 'court-2', name: 'Court 2', kind: 'padel_court', blurb: 'Covered court · LED lighting' },
  { key: 'court-3', name: 'Court 3', kind: 'padel_court', blurb: 'Outdoor court · floodlit' },
];

const DURATIONS = {
  60: { minutes: 60, offPeakCents: 700, peakCents: 1100 },
  90: { minutes: 90, offPeakCents: 1000, peakCents: 1600 },
};

const STEP_MS = 30 * 60 * 1000;
const MIN_ADVANCE_MS = 15 * 60 * 1000;
const HOLD_TTL_MS = 10 * 60 * 1000;
const MAX_BODY_BYTES = 32 * 1024;
const MAX_HOOK_BYTES = 64 * 1024;
const MAX_NOTIFICATIONS = 100;
const TEST_CARD_NUMBER = '4242424242424242';

// ---------------------------------------------------------------------------------------------
// Time helpers (Europe/Madrid, DST-safe via Intl)
// ---------------------------------------------------------------------------------------------

const LOCAL_FORMAT = new Intl.DateTimeFormat('en-GB', {
  timeZone: CLUB.timezone,
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hourCycle: 'h23',
  weekday: 'short',
});

function localInfo(date) {
  const parts = {};
  for (const part of LOCAL_FORMAT.formatToParts(date)) parts[part.type] = part.value;
  return {
    year: Number(parts.year),
    month: Number(parts.month),
    day: Number(parts.day),
    hour: Number(parts.hour),
    minute: Number(parts.minute),
    second: Number(parts.second),
    weekday: parts.weekday,
  };
}

function localWallAsUtcMs(date) {
  const info = localInfo(date);
  return Date.UTC(info.year, info.month - 1, info.day, info.hour, info.minute, info.second);
}

// Converts a club-local date (YYYY-MM-DD) and time (HH:MM) to a UTC Date.
function zonedTimeToUtc(dateStr, timeStr) {
  const [year, month, day] = dateStr.split('-').map(Number);
  const [hour, minute] = timeStr.split(':').map(Number);
  let ts = Date.UTC(year, month - 1, day, hour, minute, 0);
  for (let i = 0; i < 3; i++) {
    const offset = localWallAsUtcMs(new Date(ts)) - ts;
    ts -= offset;
  }
  return new Date(ts);
}

function validateDateStr(dateStr) {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(dateStr || '')) {
    throw new HttpError(422, 'validation_error', 'date must use the YYYY-MM-DD format');
  }
  const [year, month, day] = dateStr.split('-').map(Number);
  const probe = new Date(Date.UTC(year, month - 1, day));
  if (
    probe.getUTCFullYear() !== year ||
    probe.getUTCMonth() !== month - 1 ||
    probe.getUTCDate() !== day
  ) {
    throw new HttpError(422, 'validation_error', `invalid calendar date: ${dateStr}`);
  }
  return dateStr;
}

function addDays(dateStr, days) {
  const [year, month, day] = dateStr.split('-').map(Number);
  const shifted = new Date(Date.UTC(year, month - 1, day + days));
  const mm = String(shifted.getUTCMonth() + 1).padStart(2, '0');
  const dd = String(shifted.getUTCDate()).padStart(2, '0');
  return `${shifted.getUTCFullYear()}-${mm}-${dd}`;
}

function quotePrice(startMs, minutes) {
  const duration = DURATIONS[minutes];
  const info = localInfo(new Date(startMs));
  const weekend = info.weekday === 'Sat' || info.weekday === 'Sun';
  const peak = weekend || info.hour >= 18;
  return {
    cents: peak ? duration.peakCents : duration.offPeakCents,
    label: peak ? 'Peak' : 'Off-peak',
    peak,
  };
}

// ---------------------------------------------------------------------------------------------
// Errors, logging and small HTTP helpers
// ---------------------------------------------------------------------------------------------

class HttpError extends Error {
  constructor(status, code, detail, errors) {
    super(detail);
    this.status = status;
    this.code = code;
    this.detail = detail;
    this.errors = errors;
  }
}

class BookingError extends Error {
  constructor(status, payload, message) {
    super(message || payload?.detail || `bookingd HTTP ${status}`);
    this.status = status;
    this.code = payload?.code;
    this.payload = payload;
  }
}

function log(level, msg, fields = {}) {
  console.log(JSON.stringify({ time: new Date().toISOString(), level, msg, ...fields }));
}

function sendJson(res, status, payload, extraHeaders = {}) {
  const body = payload === undefined ? '' : JSON.stringify(payload);
  res.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Cache-Control': 'no-store',
    'X-Content-Type-Options': 'nosniff',
    ...extraHeaders,
  });
  res.end(body);
}

function sendProblem(res, error) {
  const status = error instanceof HttpError ? error.status : 500;
  const code = error instanceof HttpError ? error.code : 'internal_error';
  const detail = error instanceof HttpError ? error.detail : 'unexpected server error';
  const title = STATUS_TITLES[status] || 'Error';
  const payload = {
    type: `https://booking-kit.dev/problems/${code}`,
    title,
    status,
    code,
    detail,
  };
  if (error instanceof HttpError && Array.isArray(error.errors) && error.errors.length > 0) {
    payload.errors = error.errors;
  }
  const body = JSON.stringify(payload);
  res.writeHead(status, {
    'Content-Type': 'application/problem+json; charset=utf-8',
    'Cache-Control': 'no-store',
    'X-Content-Type-Options': 'nosniff',
  });
  res.end(body);
}

const STATUS_TITLES = {
  400: 'Bad Request',
  401: 'Unauthorized',
  402: 'Payment Required',
  404: 'Not Found',
  409: 'Conflict',
  413: 'Payload Too Large',
  422: 'Unprocessable Content',
  500: 'Internal Server Error',
  502: 'Bad Gateway',
  503: 'Service Unavailable',
};

async function readRawBody(req, limit) {
  let size = 0;
  const chunks = [];
  for await (const chunk of req) {
    size += chunk.length;
    if (size > limit) throw new HttpError(413, 'payload_too_large', `request body exceeds ${limit} bytes`);
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

async function readJsonBody(req, limit = MAX_BODY_BYTES) {
  const raw = await readRawBody(req, limit);
  if (raw.length === 0) return {};
  let parsed;
  try {
    parsed = JSON.parse(raw.toString('utf8'));
  } catch {
    throw new HttpError(400, 'validation_error', 'request body must be valid JSON');
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new HttpError(400, 'validation_error', 'request body must be a JSON object');
  }
  return parsed;
}

function splitSecrets(raw) {
  return String(raw || '')
    .split(',')
    .map((value) => value.trim())
    .filter(Boolean);
}

function verifySignature(secrets, header, rawBody) {
  if (!header || typeof header !== 'string' || secrets.length === 0) return false;
  const candidates = header
    .split(',')
    .map((value) => value.trim())
    .filter(Boolean)
    .map((value) => Buffer.from(value));
  for (const secret of secrets) {
    const expected = Buffer.from(`sha256=${createHmac('sha256', secret).update(rawBody).digest('hex')}`);
    for (const candidate of candidates) {
      if (candidate.length === expected.length && timingSafeEqual(candidate, expected)) return true;
    }
  }
  return false;
}

function requireAdmin(req) {
  if (!config.adminToken) return;
  const header = req.headers.authorization || '';
  const token = header.startsWith('Bearer ') ? header.slice('Bearer '.length).trim() : '';
  const supplied = Buffer.from(token);
  const expected = Buffer.from(config.adminToken);
  if (supplied.length !== expected.length || !timingSafeEqual(supplied, expected)) {
    throw new HttpError(401, 'unauthorized', 'admin token required');
  }
}

// ---------------------------------------------------------------------------------------------
// bookingd client
// ---------------------------------------------------------------------------------------------

async function booking(method, pathname, { body, idempotencyKey, timeoutMs = 8000 } = {}) {
  const headers = { Accept: 'application/json' };
  if (config.bookingApiKey) headers.Authorization = `Bearer ${config.bookingApiKey}`;
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  if (idempotencyKey) headers['Idempotency-Key'] = idempotencyKey;
  let response;
  try {
    response = await fetch(`${config.bookingUrl}${pathname}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(timeoutMs),
    });
  } catch (error) {
    const wrapped = new BookingError(0, null, `bookingd unreachable: ${error.message}`);
    wrapped.unreachable = true;
    throw wrapped;
  }
  const text = await response.text();
  let payload = null;
  if (text) {
    try {
      payload = JSON.parse(text);
    } catch {
      payload = null;
    }
  }
  if (!response.ok) {
    throw new BookingError(response.status, payload, payload?.detail || `bookingd HTTP ${response.status}`);
  }
  return payload;
}

function mapBookingError(error) {
  if (error instanceof HttpError) return error;
  if (error instanceof BookingError) {
    if (error.unreachable) {
      return new HttpError(503, 'bookingd_unavailable', 'The booking service is temporarily unreachable. Try again shortly.');
    }
    if (error.status === 409) {
      if (error.code === 'insufficient_capacity') {
        return new HttpError(409, 'slot_unavailable', 'That slot was just taken. Pick another time.');
      }
      if (error.code === 'hold_expired' || error.code === 'hold_not_active') {
        return new HttpError(409, 'hold_expired', 'The hold expired before payment completed. Please try again.');
      }
      if (error.code === 'invalid_transition') {
        return new HttpError(409, 'invalid_transition', error.payload?.detail || 'The booking cannot change state right now.');
      }
      return new HttpError(409, error.code || 'conflict', error.payload?.detail || 'Booking conflict.');
    }
    if (error.status === 422) {
      return new HttpError(422, error.code || 'validation_error', error.payload?.detail || 'Booking validation failed.', error.payload?.errors);
    }
    if (error.status === 404) {
      return new HttpError(404, 'not_found', 'Booking not found.');
    }
    return new HttpError(502, 'bookingd_error', error.payload?.detail || 'The booking service rejected the request.');
  }
  return new HttpError(500, 'internal_error', 'unexpected server error');
}

// ---------------------------------------------------------------------------------------------
// Seeding courts and schedules in bookingd (idempotent, retried lazily)
// ---------------------------------------------------------------------------------------------

const WEEKDAYS = ['monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday', 'sunday'];
let seeded = false;
let seedingPromise = null;
let seedError = null;

async function seed() {
  const list = await booking('GET', '/v1/resources?kind=padel_court');
  const byName = new Map((list.items || []).map((resource) => [resource.name, resource]));
  for (const court of COURTS) {
    let resource = byName.get(court.name);
    if (!resource) {
      resource = await booking('POST', '/v1/resources', {
        body: {
          kind: court.kind,
          name: court.name,
          policy: {
            capacity: 1,
            buffer_before_ms: 0,
            buffer_after_ms: 0,
            min_duration_ms: 60 * 60 * 1000,
            max_duration_ms: 90 * 60 * 1000,
            min_advance_ms: MIN_ADVANCE_MS,
          },
          metadata: { product: 'pista-padel-example', court_key: court.key, blurb: court.blurb },
        },
      });
    }
    court.resourceId = resource.id;
    let hasSchedule = true;
    try {
      await booking('GET', `/v1/resources/${resource.id}/schedule`);
    } catch (error) {
      if (error instanceof BookingError && error.status === 404) hasSchedule = false;
      else throw error;
    }
    if (!hasSchedule) {
      await booking('PUT', `/v1/resources/${resource.id}/schedule`, {
        body: {
          timezone: CLUB.timezone,
          windows: WEEKDAYS.map((weekday) => ({
            weekday,
            start: `${CLUB.opens}:00`,
            end: `${CLUB.closes}:00`,
          })),
          exceptions: [],
        },
      });
    }
  }
  log('info', 'courts seeded', {
    tenant: TENANT_ID,
    courts: COURTS.map((court) => ({ key: court.key, resource_id: court.resourceId })),
  });
}

async function ensureSeeded() {
  if (seeded) return;
  if (!seedingPromise) {
    seedingPromise = seed()
      .then(() => {
        seeded = true;
        seedError = null;
      })
      .catch((error) => {
        seedError = error;
        throw error;
      })
      .finally(() => {
        seedingPromise = null;
      });
  }
  return seedingPromise;
}

async function withBooking(handler) {
  try {
    await ensureSeeded();
    return await handler();
  } catch (error) {
    throw mapBookingError(error);
  }
}

function courtByKey(key) {
  const court = COURTS.find((item) => item.key === key);
  if (!court) throw new HttpError(422, 'validation_error', `unknown court: ${key}`);
  return court;
}

function courtByResourceId(resourceId) {
  return COURTS.find((item) => item.resourceId === resourceId) || null;
}

// ---------------------------------------------------------------------------------------------
// Product state: orders and companion notifications (atomic JSON file, 0600)
// ---------------------------------------------------------------------------------------------

let state = { orders: {}, notifications: [] };
const statePath = path.join(config.dataDir, 'product-state.json');

function loadState() {
  if (!existsSync(statePath)) return;
  try {
    const parsed = JSON.parse(readFileSync(statePath, 'utf8'));
    state = {
      orders: parsed.orders && typeof parsed.orders === 'object' ? parsed.orders : {},
      notifications: Array.isArray(parsed.notifications) ? parsed.notifications.slice(0, MAX_NOTIFICATIONS) : [],
    };
  } catch (error) {
    log('error', 'could not load product state', { path: statePath, error: error.message });
  }
}

function saveState() {
  mkdirSync(config.dataDir, { recursive: true, mode: 0o700 });
  const tmp = `${statePath}.${process.pid}.tmp`;
  writeFileSync(tmp, `${JSON.stringify(state, null, 2)}\n`, { mode: 0o600 });
  renameSync(tmp, statePath);
  try {
    chmodSync(statePath, 0o600);
  } catch {
    // best effort on platforms without POSIX modes
  }
}

function pushNotification(notification) {
  state.notifications.unshift({ id: randomBytes(4).toString('hex'), received_at: new Date().toISOString(), ...notification });
  state.notifications = state.notifications.slice(0, MAX_NOTIFICATIONS);
  saveState();
}

function newReference() {
  const alphabet = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
  for (let attempt = 0; attempt < 20; attempt++) {
    let code = '';
    for (const byte of randomBytes(6)) code += alphabet[byte % alphabet.length];
    const reference = `PAD-${code}`;
    if (!state.orders[reference]) return reference;
  }
  return `PAD-${randomBytes(6).toString('hex').toUpperCase()}`;
}

function normalizeReference(value) {
  return String(value || '').trim().toUpperCase();
}

function normalizeEmail(value) {
  return typeof value === 'string' ? value.trim().toLowerCase() : '';
}

const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

function validateCustomer(customer) {
  const input = customer && typeof customer === 'object' ? customer : {};
  const name = typeof input.name === 'string' ? input.name.trim() : '';
  const email = normalizeEmail(input.email);
  const errors = [];
  if (name.length < 2 || name.length > 80) errors.push({ field: 'customer.name', message: 'must be 2-80 characters' });
  if (!EMAIL_RE.test(email) || email.length > 254) errors.push({ field: 'customer.email', message: 'must be a valid email address' });
  if (errors.length > 0) throw new HttpError(422, 'validation_error', 'Invalid customer details.', errors);
  return { name, email };
}

function publicOrder(order, liveBooking) {
  const result = {
    reference: order.reference,
    booking_id: order.bookingId,
    status: liveBooking?.status ?? order.status,
    court: { key: order.courtKey, name: order.courtName },
    start: order.start,
    end: order.end,
    duration_minutes: order.durationMinutes,
    price_cents: order.priceCents,
    price_label: order.priceLabel,
    currency: order.currency,
    customer: order.customer,
    payment: {
      provider: order.payment.provider,
      status: order.payment.status,
      reference: order.payment.reference,
      card_last4: order.payment.cardLast4,
    },
    created_at: order.createdAt,
  };
  if (order.cancelledAt) result.cancelled_at = order.cancelledAt;
  if (order.cancelReason) result.cancel_reason = order.cancelReason;
  return result;
}

function findOrderForCustomer(reference, email) {
  const order = state.orders[normalizeReference(reference)];
  if (!order || normalizeEmail(email) !== order.customer.email) {
    throw new HttpError(404, 'not_found', 'No booking matches that reference and email.');
  }
  return order;
}

async function liveBooking(order) {
  try {
    return await booking('GET', `/v1/bookings/${order.bookingId}`);
  } catch (error) {
    if (error instanceof BookingError && error.status === 404) return null;
    throw error;
  }
}

// ---------------------------------------------------------------------------------------------
// Mock payment provider (replace with a real PSP in production)
// ---------------------------------------------------------------------------------------------

function parseExpiryMs(expiry) {
  const match = /^(0[1-9]|1[0-2])\/(\d{2})$/.exec(String(expiry || '').trim());
  if (!match) return null;
  const month = Number(match[1]);
  const year = 2000 + Number(match[2]);
  return Date.UTC(year, month, 0, 23, 59, 59);
}

function chargeMockPayment(payment) {
  if (!payment || typeof payment !== 'object') {
    throw new HttpError(422, 'validation_error', 'Payment details are required.', [
      { field: 'payment', message: 'card_number, expiry and cvc are required' },
    ]);
  }
  const number = String(payment.card_number ?? '').replace(/[\s-]/g, '');
  const expiry = String(payment.expiry ?? '').trim();
  const cvc = String(payment.cvc ?? '').trim();
  const expiryMs = parseExpiryMs(expiry);
  if (!/^\d{13,19}$/.test(number)) {
    throw new HttpError(402, 'payment_declined', 'Card number is not valid.');
  }
  if (expiryMs === null || expiryMs < Date.now()) {
    throw new HttpError(402, 'payment_declined', 'Card expiry must be a future MM/YY date.');
  }
  if (!/^\d{3,4}$/.test(cvc)) {
    throw new HttpError(402, 'payment_declined', 'CVC must be 3 or 4 digits.');
  }
  if (number !== TEST_CARD_NUMBER) {
    throw new HttpError(402, 'payment_declined', 'Demo payments accept only the test card 4242 4242 4242 4242.');
  }
  return {
    provider: 'mock',
    status: 'paid',
    reference: `pay_${randomBytes(6).toString('hex')}`,
    cardLast4: number.slice(-4),
  };
}

// ---------------------------------------------------------------------------------------------
// Handlers: public API
// ---------------------------------------------------------------------------------------------

function handleCatalog() {
  return {
    club: {
      name: CLUB.name,
      tagline: CLUB.tagline,
      timezone: CLUB.timezone,
      opens: CLUB.opens,
      closes: CLUB.closes,
      currency: CLUB.currency,
    },
    courts: COURTS.map((court) => ({ key: court.key, name: court.name, blurb: court.blurb })),
    durations: Object.values(DURATIONS).map((duration) => ({
      minutes: duration.minutes,
      off_peak_cents: duration.offPeakCents,
      peak_cents: duration.peakCents,
    })),
    payment: {
      provider: 'mock',
      test_card: TEST_CARD_NUMBER,
      note: 'Demo only: no real charges. Use 4242 4242 4242 4242 with any future expiry and CVC.',
    },
    hooks: {
      events_configured: splitSecrets(config.webhookSecret).length > 0,
      reminders_configured: splitSecrets(config.reminderSecret).length > 0,
    },
    admin: {
      token_required: Boolean(config.adminToken),
    },
  };
}

async function handleAvailability(query) {
  const date = validateDateStr(query.get('date'));
  const duration = Number(query.get('duration') || '60');
  if (!DURATIONS[duration]) {
    throw new HttpError(422, 'validation_error', 'duration must be 60 or 90 minutes');
  }
  return withBooking(async () => {
    const from = zonedTimeToUtc(date, CLUB.opens);
    const to = zonedTimeToUtc(date, CLUB.closes);
    const result = await booking('POST', '/v1/availability/slots', {
      body: {
        resource_ids: COURTS.map((court) => court.resourceId),
        from: from.toISOString(),
        to: to.toISOString(),
        duration_ms: duration * 60 * 1000,
        step_ms: STEP_MS,
        units: 1,
        limit: 500,
      },
    });
    const order = new Map(COURTS.map((court, index) => [court.key, index]));
    const slots = [];
    for (const slot of result.slots || []) {
      const court = courtByResourceId(slot.resource_id);
      if (!court) continue;
      const startMs = Date.parse(slot.start);
      const info = localInfo(new Date(startMs));
      const localDate = `${info.year}-${String(info.month).padStart(2, '0')}-${String(info.day).padStart(2, '0')}`;
      if (localDate !== date) continue;
      const price = quotePrice(startMs, duration);
      slots.push({
        court_key: court.key,
        court_name: court.name,
        start: slot.start,
        end: slot.end,
        price_cents: price.cents,
        price_label: price.label,
        peak: price.peak,
        remaining_units: slot.remaining_units,
      });
    }
    slots.sort((a, b) => Date.parse(a.start) - Date.parse(b.start) || order.get(a.court_key) - order.get(b.court_key));
    return {
      date,
      duration_minutes: duration,
      timezone: CLUB.timezone,
      opens: CLUB.opens,
      closes: CLUB.closes,
      currency: CLUB.currency,
      courts: COURTS.map((court) => ({ key: court.key, name: court.name, blurb: court.blurb })),
      slots,
    };
  });
}

async function handleCheckout(req) {
  const body = await readJsonBody(req);
  const court = courtByKey(typeof body.court_key === 'string' ? body.court_key : '');
  const duration = Number(body.duration_minutes);
  if (!DURATIONS[duration]) {
    throw new HttpError(422, 'validation_error', 'duration_minutes must be 60 or 90');
  }
  const customer = validateCustomer(body.customer);
  const startMs = Date.parse(typeof body.start === 'string' ? body.start : '');
  if (!Number.isFinite(startMs)) {
    throw new HttpError(422, 'validation_error', 'start must be an ISO-8601 timestamp');
  }
  const startDate = new Date(startMs);
  const info = localInfo(startDate);
  const startMinute = info.hour * 60 + info.minute;
  if (info.second !== 0 || info.minute % 30 !== 0) {
    throw new HttpError(422, 'validation_error', 'start must be on a 30-minute slot boundary');
  }
  if (startMinute < CLUB.openMinute || startMinute + duration > CLUB.closeMinute) {
    throw new HttpError(422, 'outside_hours', `courts can be booked between ${CLUB.opens} and ${CLUB.closes} local time for ${duration} minutes`);
  }
  if (startMs < Date.now() + MIN_ADVANCE_MS - 1000) {
    throw new HttpError(422, 'advance_violation', 'Choose a time at least 15 minutes from now.');
  }
  if (startMs > Date.now() + 366 * 24 * 60 * 60 * 1000) {
    throw new HttpError(422, 'validation_error', 'start is too far in the future');
  }
  const startIso = startDate.toISOString();
  const endIso = new Date(startMs + duration * 60 * 1000).toISOString();
  const price = quotePrice(startMs, duration);

  return withBooking(async () => {
    const reference = newReference();
    const baseMetadata = {
      reference,
      product: 'pista-padel-example',
      court_key: court.key,
      customer_name: customer.name,
      customer_email: customer.email,
      price_cents: price.cents,
      currency: CLUB.currency,
    };

    // 1. Hold the slot (short TTL) so nothing else can take it while "paying".
    let hold;
    try {
      hold = await booking('POST', '/v1/holds', {
        idempotencyKey: `hold-${reference}`,
        body: {
          allocations: [{ resource_id: court.resourceId, during: { start: startIso, end: endIso }, units: 1 }],
          ttl_ms: HOLD_TTL_MS,
          metadata: baseMetadata,
        },
      });
    } catch (error) {
      if (error instanceof BookingError && error.code === 'insufficient_capacity') {
        throw new HttpError(409, 'slot_unavailable', 'That slot was just taken. Pick another time.');
      }
      throw error;
    }

    // 2. Charge the (mock) payment; release the hold if payment fails.
    let payment;
    try {
      payment = chargeMockPayment(body.payment);
    } catch (error) {
      await booking('DELETE', `/v1/holds/${hold.id}`).catch(() => {});
      throw error;
    }

    // 3. Confirm the hold: the hold becomes a confirmed booking.
    let confirmed;
    try {
      confirmed = await booking('POST', `/v1/holds/${hold.id}/confirm`, {
        idempotencyKey: `confirm-${reference}`,
        body: {
          metadata: {
            ...baseMetadata,
            payment_provider: payment.provider,
            payment_reference: payment.reference,
            card_last4: payment.cardLast4,
          },
        },
      });
    } catch (error) {
      await booking('DELETE', `/v1/holds/${hold.id}`).catch(() => {});
      throw error;
    }

    const allocation = (confirmed.allocations || [])[0] || {};
    const order = {
      reference,
      bookingId: confirmed.id,
      courtKey: court.key,
      courtName: court.name,
      timezone: CLUB.timezone,
      start: allocation.starts_at || startIso,
      end: allocation.ends_at || endIso,
      durationMinutes: duration,
      priceCents: price.cents,
      priceLabel: price.label,
      currency: CLUB.currency,
      customer,
      payment: {
        provider: payment.provider,
        status: payment.status,
        reference: payment.reference,
        cardLast4: payment.cardLast4,
      },
      status: confirmed.status || 'confirmed',
      createdAt: new Date().toISOString(),
    };
    state.orders[reference] = order;
    saveState();
    log('info', 'booking confirmed', {
      reference,
      booking_id: order.bookingId,
      court: court.key,
      start: order.start,
      price_cents: order.priceCents,
    });
    return { order: publicOrder(order, confirmed) };
  });
}

async function handleGetBooking(reference, query) {
  const email = query.get('email') || '';
  return withBooking(async () => {
    const order = findOrderForCustomer(reference, email);
    const live = await liveBooking(order);
    if (!live) throw new HttpError(404, 'not_found', 'The booking no longer exists in the booking service.');
    return { order: publicOrder(order, live) };
  });
}

async function handleCancelBooking(reference, req) {
  const body = await readJsonBody(req);
  return withBooking(async () => {
    const order = findOrderForCustomer(reference, body.email);
    if (order.status === 'cancelled') {
      const live = await liveBooking(order);
      return { order: publicOrder(order, live) };
    }
    const reason = typeof body.reason === 'string' ? body.reason.trim().slice(0, 200) : '';
    let cancelled;
    try {
      cancelled = await booking('POST', `/v1/bookings/${order.bookingId}/cancel`, {
        idempotencyKey: `cancel-${order.reference}`,
        body: { reason: reason || 'customer requested via product' },
      });
    } catch (error) {
      if (error instanceof BookingError && error.code === 'invalid_transition') {
        const live = await liveBooking(order);
        throw new HttpError(409, 'invalid_transition', `This booking cannot be cancelled (status: ${live?.status ?? 'unknown'}).`);
      }
      throw error;
    }
    order.status = 'cancelled';
    order.cancelledAt = new Date().toISOString();
    if (reason) order.cancelReason = reason;
    saveState();
    log('info', 'booking cancelled', { reference: order.reference, booking_id: order.bookingId });
    return { order: publicOrder(order, cancelled) };
  });
}

async function handleAdminDay(query) {
  const date = validateDateStr(query.get('date'));
  return withBooking(async () => {
    const from = zonedTimeToUtc(date, '00:00').toISOString();
    const to = zonedTimeToUtc(addDays(date, 1), '00:00').toISOString();
    const params = new URLSearchParams({
      from,
      to,
      status: 'confirmed,cancelled,completed,no_show',
      limit: '200',
    });
    const page = await booking('GET', `/v1/bookings?${params.toString()}`);
    const ordersByBooking = new Map(Object.values(state.orders).map((order) => [order.bookingId, order]));
    const rows = [];
    for (const booking of page.items || []) {
      const order = ordersByBooking.get(booking.id);
      const allocation = (booking.allocations || [])[0];
      if (!allocation) continue;
      const court = courtByResourceId(allocation.resource_id);
      const metadata = booking.metadata || {};
      const priceCents = order?.priceCents ?? (Number.isFinite(Number(metadata.price_cents)) ? Number(metadata.price_cents) : null);
      rows.push({
        booking_id: booking.id,
        reference: order?.reference ?? metadata.reference ?? null,
        court_key: court?.key ?? null,
        court_name: court?.name ?? allocation.resource_id,
        start: allocation.starts_at,
        end: allocation.ends_at,
        status: booking.status,
        customer_name: order?.customer.name ?? metadata.customer_name ?? null,
        customer_email: order?.customer.email ?? null,
        price_cents: priceCents,
        currency: order?.currency ?? metadata.currency ?? CLUB.currency,
        source: order ? 'product' : 'bookingd',
      });
    }
    rows.sort((a, b) => Date.parse(a.start) - Date.parse(b.start));
    const confirmed = rows.filter((row) => row.status === 'confirmed');
    return {
      date,
      timezone: CLUB.timezone,
      bookings: rows,
      summary: {
        bookings: rows.length,
        confirmed: confirmed.length,
        confirmed_value_cents: confirmed.reduce((total, row) => total + (row.price_cents || 0), 0),
        currency: CLUB.currency,
      },
    };
  });
}

function handleAdminNotifications(query) {
  const limit = Math.min(100, Math.max(1, Number(query.get('limit') || '50') || 50));
  return { items: state.notifications.slice(0, limit) };
}

// ---------------------------------------------------------------------------------------------
// Companion webhooks (events and reminders) with HMAC-SHA256 verification
// ---------------------------------------------------------------------------------------------

async function handleEventHook(req) {
  const secrets = splitSecrets(config.webhookSecret);
  if (secrets.length === 0) throw new HttpError(503, 'webhook_not_configured', 'WEBHOOK_SECRET is not configured');
  const raw = await readRawBody(req, MAX_HOOK_BYTES);
  if (!verifySignature(secrets, req.headers['x-booking-signature'], raw)) {
    throw new HttpError(401, 'invalid_signature', 'invalid webhook signature');
  }
  let event;
  try {
    event = JSON.parse(raw.toString('utf8'));
  } catch {
    throw new HttpError(400, 'validation_error', 'event body must be valid JSON');
  }
  if (!event || typeof event.kind !== 'string') {
    throw new HttpError(400, 'validation_error', 'event payload is missing kind');
  }
  const booking = event.payload?.booking;
  const hold = event.payload?.hold;
  const bookingMetadata = booking?.metadata && typeof booking.metadata === 'object' ? booking.metadata : {};
  const holdMetadata = hold?.metadata && typeof hold.metadata === 'object' ? hold.metadata : {};
  const metadata = Object.keys(bookingMetadata).length > 0 ? bookingMetadata : holdMetadata;
  const bookingId = booking?.id || hold?.confirmed_booking_id || event.booking_id || null;
  const reference = typeof metadata.reference === 'string' ? normalizeReference(metadata.reference) : null;

  // Keep local order status in sync if the booking changed outside this product (e.g. admin/CLI).
  const order = Object.values(state.orders).find(
    (item) => (bookingId && item.bookingId === bookingId) || (reference && item.reference === reference),
  );
  let synced = false;
  if (order && event.kind === 'booking.cancelled' && order.status !== 'cancelled') {
    order.status = 'cancelled';
    order.cancelledAt = event.occurred_at || new Date().toISOString();
    synced = true;
  }
  if (booking && typeof booking.status === 'string' && order && ['confirmed', 'completed', 'no_show', 'cancelled'].includes(booking.status)) {
    if (order.status !== booking.status) {
      order.status = booking.status;
      synced = true;
    }
  }

  const start = order?.start || booking?.allocations?.[0]?.starts_at || hold?.allocations?.[0]?.starts_at || null;
  const courtName =
    order?.courtName ||
    metadata.court_name ||
    COURTS.find((court) => court.key === metadata.court_key)?.name ||
    metadata.court_key ||
    null;
  pushNotification({
    type: 'event',
    kind: event.kind,
    event_id: event.id || null,
    event_seq: typeof event.seq === 'number' ? event.seq : null,
    booking_id: order?.bookingId ?? bookingId,
    reference: order?.reference ?? reference ?? null,
    summary: summarizeEvent(event.kind, order, { customer: metadata.customer_name, court: courtName, start }),
  });
  if (synced) saveState();
  log('info', 'companion event received', { kind: event.kind, event_id: event.id || null, booking_id: bookingId });
  return { ok: true };
}

function formatClubDate(iso) {
  if (!iso) return '';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return '';
  return new Intl.DateTimeFormat('en-GB', {
    timeZone: CLUB.timezone,
    weekday: 'short',
    day: 'numeric',
    month: 'short',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  }).format(date);
}

function summarizeEvent(kind, order, details = {}) {
  const who = order?.customer.name || details.customer || 'customer';
  const court = order?.courtName || details.court || 'court';
  const when = formatClubDate(order?.start || details.start || '');
  return `${kind.replaceAll('.', ' ')} · ${who} · ${court}${when ? ` · ${when}` : ''}`;
}

async function handleReminderHook(req) {
  const secrets = splitSecrets(config.reminderSecret);
  if (secrets.length === 0) throw new HttpError(503, 'reminder_hook_not_configured', 'REMINDER_SECRET is not configured');
  const raw = await readRawBody(req, MAX_HOOK_BYTES);
  if (!verifySignature(secrets, req.headers['x-booking-signature'], raw)) {
    throw new HttpError(401, 'invalid_signature', 'invalid reminder signature');
  }
  let reminder;
  try {
    reminder = JSON.parse(raw.toString('utf8'));
  } catch {
    throw new HttpError(400, 'validation_error', 'reminder body must be valid JSON');
  }
  if (!reminder || reminder.type !== 'reminder.due' || typeof reminder.reminder_id !== 'string') {
    throw new HttpError(400, 'validation_error', 'invalid reminder payload');
  }
  const order = Object.values(state.orders).find((item) => item.bookingId === reminder.booking_id);
  const startsAt = reminder.starts_at || order?.start || null;
  pushNotification({
    type: 'reminder',
    kind: 'reminder.due',
    reminder_id: reminder.reminder_id,
    booking_id: reminder.booking_id || null,
    reference: order?.reference ?? null,
    summary: `reminder · ${order?.customer.name || 'customer'} · ${order?.courtName || 'court'}${startsAt ? ` · ${startsAt}` : ''}`,
    starts_at: startsAt,
    offset_seconds: reminder.offset_seconds ?? null,
  });
  log('info', 'companion reminder received', { reminder_id: reminder.reminder_id, booking_id: reminder.booking_id || null });
  return { ok: true };
}

// ---------------------------------------------------------------------------------------------
// Static files (no external assets; strict CSP)
// ---------------------------------------------------------------------------------------------

const STATIC_FILES = {
  '/': { file: 'index.html', type: 'text/html; charset=utf-8' },
  '/index.html': { file: 'index.html', type: 'text/html; charset=utf-8' },
  '/app.js': { file: 'app.js', type: 'text/javascript; charset=utf-8' },
  '/styles.css': { file: 'styles.css', type: 'text/css; charset=utf-8' },
  '/favicon.svg': { file: 'favicon.svg', type: 'image/svg+xml' },
};

const STATIC_HEADERS = {
  'Cache-Control': 'no-store',
  'X-Content-Type-Options': 'nosniff',
  'Referrer-Policy': 'no-referrer',
  'X-Frame-Options': 'DENY',
  'Content-Security-Policy':
    "default-src 'none'; style-src 'self'; script-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
};

function serveStatic(res, entry) {
  let body;
  try {
    body = readFileSync(path.join(PUBLIC_DIR, entry.file));
  } catch {
    sendProblem(res, new HttpError(404, 'not_found', 'not found'));
    return;
  }
  res.writeHead(200, { 'Content-Type': entry.type, ...STATIC_HEADERS });
  res.end(body);
}

// ---------------------------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------------------------

async function route(req, res) {
  const url = new URL(req.url, 'http://localhost');
  const pathname = url.pathname;
  const method = req.method || 'GET';

  if (method === 'GET' && STATIC_FILES[pathname]) {
    serveStatic(res, STATIC_FILES[pathname]);
    return;
  }
  if (method === 'GET' && pathname === '/healthz') {
    sendJson(res, 200, { status: 'ok', service: 'pista-padel-club' });
    return;
  }
  if (method === 'GET' && pathname === '/readyz') {
    try {
      await ensureSeeded();
      const ready = await booking('GET', '/readyz');
      sendJson(res, 200, { status: 'ready', bookingd: ready?.status ?? 'ready', courts: COURTS.map((court) => ({ key: court.key, resource_id: court.resourceId })) });
    } catch (error) {
      const mapped = mapBookingError(error);
      sendProblem(res, mapped.status === 503 || mapped.status === 502 ? mapped : new HttpError(503, 'not_ready', `booking service not ready: ${mapped.detail}`));
    }
    return;
  }
  if (method === 'GET' && pathname === '/api/catalog') {
    sendJson(res, 200, handleCatalog());
    return;
  }
  if (method === 'GET' && pathname === '/api/availability') {
    sendJson(res, 200, await handleAvailability(url.searchParams));
    return;
  }
  if (method === 'POST' && pathname === '/api/checkout') {
    sendJson(res, 201, await handleCheckout(req));
    return;
  }
  const bookingMatch = /^\/api\/bookings\/([^/]+)$/.exec(pathname);
  if (bookingMatch && method === 'GET') {
    sendJson(res, 200, await handleGetBooking(decodeURIComponent(bookingMatch[1]), url.searchParams));
    return;
  }
  const cancelMatch = /^\/api\/bookings\/([^/]+)\/cancel$/.exec(pathname);
  if (cancelMatch && method === 'POST') {
    sendJson(res, 200, await handleCancelBooking(decodeURIComponent(cancelMatch[1]), req));
    return;
  }
  if (pathname === '/api/admin/day' && method === 'GET') {
    requireAdmin(req);
    sendJson(res, 200, await handleAdminDay(url.searchParams));
    return;
  }
  if (pathname === '/api/admin/notifications' && method === 'GET') {
    requireAdmin(req);
    sendJson(res, 200, handleAdminNotifications(url.searchParams));
    return;
  }
  if (pathname === '/hooks/booking-kit' && method === 'POST') {
    sendJson(res, 200, await handleEventHook(req));
    return;
  }
  if (pathname === '/hooks/reminders' && method === 'POST') {
    sendJson(res, 200, await handleReminderHook(req));
    return;
  }
  throw new HttpError(404, 'not_found', 'route not found');
}

const server = http.createServer(async (req, res) => {
  const started = performance.now();
  let status = 500;
  const originalWriteHead = res.writeHead.bind(res);
  res.writeHead = (code, ...args) => {
    status = code;
    return originalWriteHead(code, ...args);
  };
  const pathname = (() => {
    try {
      return new URL(req.url, 'http://localhost').pathname;
    } catch {
      return req.url || '';
    }
  })();
  try {
    await route(req, res);
  } catch (error) {
    const mapped = mapBookingError(error);
    if (!(error instanceof HttpError) && mapped.status >= 500) {
      log('error', 'request failed', { method: req.method, path: pathname, code: mapped.code, error: mapped.detail });
    }
    if (!res.headersSent) sendProblem(res, mapped);
    else res.end();
  } finally {
    log('info', 'request', {
      method: req.method,
      path: pathname,
      status,
      elapsed_ms: Math.round((performance.now() - started) * 10) / 10,
    });
  }
});

// ---------------------------------------------------------------------------------------------
// Startup
// ---------------------------------------------------------------------------------------------

function validateStartup() {
  if (!config.bookingApiKey) {
    console.error('pista-padel: BOOKING_API_KEY is required (create one with: bookingd api-key create --tenant ' + TENANT_ID + ')');
    process.exit(1);
  }
  if (!Number.isInteger(config.port) || config.port < 0 || config.port > 65535) {
    console.error(`pista-padel: invalid PORT: ${process.env.PORT}`);
    process.exit(1);
  }
  if (!config.webhookSecret) console.warn('pista-padel: WEBHOOK_SECRET is empty; /hooks/booking-kit will reject deliveries (503)');
  if (!config.reminderSecret) console.warn('pista-padel: REMINDER_SECRET is empty; /hooks/reminders will reject deliveries (503)');
  if (!config.adminToken) console.warn('pista-padel: ADMIN_TOKEN is empty; /api/admin/* is open (set ADMIN_TOKEN in production)');
}

async function main() {
  validateStartup();
  loadState();
  try {
    await ensureSeeded();
  } catch (error) {
    log('warn', 'initial seeding failed; will retry on demand', { error: mapBookingError(error).detail });
  }
  server.listen(config.port, config.host, () => {
    const address = server.address();
    const port = typeof address === 'object' && address ? address.port : config.port;
    log('info', 'product listening', { address: `http://${config.host}:${port}`, port, booking_url: config.bookingUrl });
  });
  const shutdown = () => {
    log('info', 'shutting down');
    server.close(() => process.exit(0));
    setTimeout(() => process.exit(0), 3000).unref();
  };
  process.on('SIGINT', shutdown);
  process.on('SIGTERM', shutdown);
}

export { quotePrice, zonedTimeToUtc, addDays, validateDateStr, splitSecrets, verifySignature, summarizeEvent, DURATIONS, COURTS, CLUB };

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
