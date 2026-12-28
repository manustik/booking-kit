/* global DEMO_CONFIG */
(() => {
  'use strict';

  const $ = (selector) => document.querySelector(selector);
  const config = window.DEMO_CONFIG || {};
  const timezone = config.timezone || 'Europe/Andorra';

  const timeFmt = new Intl.DateTimeFormat('en-GB', {
    timeZone: timezone,
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  });
  const dayFmt = new Intl.DateTimeFormat('en-GB', {
    timeZone: timezone,
    weekday: 'short',
    day: 'numeric',
    month: 'short',
  });
  const dateTimeFmt = new Intl.DateTimeFormat('en-GB', {
    timeZone: timezone,
    weekday: 'short',
    day: 'numeric',
    month: 'short',
    hour: '2-digit',
    minute: '2-digit',
    hour12: false,
  });

  const state = {
    resources: [],
    resourceById: new Map(),
    slots: [],
    hold: null,
    holdTimer: null,
    busy: false,
    lastSearch: null,
  };

  // ---------------------------------------------------------------------------------------------
  // Helpers
  // ---------------------------------------------------------------------------------------------

  function escapeHtml(value) {
    return String(value ?? '').replace(/[&<>"']/g, (char) => ({
      '&': '&amp;',
      '<': '&lt;',
      '>': '&gt;',
      '"': '&quot;',
      "'": '&#39;',
    })[char]);
  }

  function newIdempotencyKey() {
    if (window.crypto && typeof window.crypto.randomUUID === 'function') {
      return window.crypto.randomUUID();
    }
    return `demo-${Date.now()}-${Math.random().toString(16).slice(2)}`;
  }

  function zonedToUtc(dateStr, timeStr) {
    const [year, month, day] = dateStr.split('-').map(Number);
    const [hour, minute] = timeStr.split(':').map(Number);
    const target = Date.UTC(year, month - 1, day, hour, minute, 0, 0);
    const dtf = new Intl.DateTimeFormat('en-US', {
      timeZone: timezone,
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

  /** Next weekday (Mon-Fri) at least one day ahead in the demo time zone. */
  function nextWeekdayDate() {
    const today = new Intl.DateTimeFormat('en-CA', {
      timeZone: timezone,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
    }).format(new Date());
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

  function formatTime(iso) {
    return timeFmt.format(new Date(iso));
  }

  function formatDay(dateStr) {
    return dayFmt.format(new Date(zonedToUtc(dateStr, '12:00')));
  }

  function formatDateTime(iso) {
    return dateTimeFmt.format(new Date(iso));
  }

  function shortId(id) {
    return String(id || '').slice(0, 8);
  }

  function durationLabel(minutes) {
    if (minutes < 60) return `${minutes} min`;
    const hours = Math.floor(minutes / 60);
    const rest = minutes % 60;
    return rest === 0 ? `${hours} h` : `${hours} h ${rest} min`;
  }

  let toastTimer = null;
  function toast(message, kind = 'info') {
    const node = $('#toast');
    node.textContent = message;
    node.className = `toast show ${kind}`;
    window.clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => {
      node.className = 'toast';
    }, 3600);
  }

  async function api(path, { method = 'GET', body, idempotencyKey } = {}) {
    const headers = { Authorization: `Bearer ${config.apiKey}` };
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    if (idempotencyKey) headers['Idempotency-Key'] = idempotencyKey;
    const response = await fetch(path, {
      method,
      headers,
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    const text = await response.text();
    let data = null;
    try {
      data = text ? JSON.parse(text) : null;
    } catch {
      data = text;
    }
    if (!response.ok) {
      const detail = data && typeof data === 'object' ? data.detail || data.title : text;
      const error = new Error(detail || `Request failed with status ${response.status}`);
      error.status = response.status;
      error.problem = data;
      throw error;
    }
    return data;
  }

  // ---------------------------------------------------------------------------------------------
  // Loading resources, slots, bookings and events
  // ---------------------------------------------------------------------------------------------

  async function loadResources() {
    const payload = await api('/v1/resources?active=true');
    state.resources = payload.items || [];
    state.resourceById = new Map(state.resources.map((resource) => [resource.id, resource]));
    const select = $('#staff');
    const current = select.value;
    select.innerHTML = state.resources
      .map((resource) => `<option value="${escapeHtml(resource.id)}">${escapeHtml(resource.name)}</option>`)
      .join('');
    if (current && state.resourceById.has(current)) select.value = current;
    $('#staff-count').textContent = `${state.resources.length} stylists`;
  }

  function setSlotSummary(text) {
    $('#slot-summary').textContent = text;
  }

  async function searchSlots({ quiet = false } = {}) {
    const staffId = $('#staff').value;
    const date = $('#date').value;
    const durationMinutes = Number($('#duration').value);
    if (!staffId || !date) return;
    if (!quiet) setSlotSummary('Searching…');
    const from = zonedToUtc(date, '09:00');
    const to = zonedToUtc(date, '17:00');
    try {
      const payload = await api('/v1/availability/slots', {
        method: 'POST',
        body: {
          resource_ids: [staffId],
          from,
          to,
          duration_ms: durationMinutes * 60 * 1000,
          step_ms: 15 * 60 * 1000,
          units: 1,
          limit: 40,
        },
      });
      state.slots = payload.slots || [];
      state.lastSearch = { staffId, date, durationMinutes };
      renderSlots();
      const label = state.slots.length === 1 ? '1 start' : `${state.slots.length} starts`;
      setSlotSummary(state.slots.length ? `${label} · ${formatDay(date)}` : `No availability · ${formatDay(date)}`);
    } catch (error) {
      state.slots = [];
      renderSlots();
      setSlotSummary('Could not load availability');
      toast(error.message, 'error');
    }
  }

  function renderSlots() {
    const container = $('#slots');
    if (!state.slots.length) {
      const date = $('#date').value;
      container.innerHTML = `<div class="empty">No slots for ${escapeHtml(formatDay(date))}. The salon works Mon–Fri, 09:00–17:00 (${escapeHtml(timezone)}); try another weekday.</div>`;
      return;
    }
    const durationMinutes = Number($('#duration').value);
    container.innerHTML = state.slots
      .map((slot, index) => `
        <button class="slot" type="button" data-slot="${index}">
          <span class="slot-time">${escapeHtml(formatTime(slot.start))}</span>
          <span class="slot-meta">${escapeHtml(formatTime(slot.start))}–${escapeHtml(formatTime(slot.end))} · ${escapeHtml(durationLabel(durationMinutes))}</span>
        </button>`)
      .join('');
  }

  async function loadBookings() {
    const payload = await api('/v1/bookings?limit=20');
    const items = payload.items || [];
    const container = $('#bookings');
    if (!items.length) {
      container.innerHTML = '<div class="empty">No bookings yet. Pick a slot to create one.</div>';
      return;
    }
    container.innerHTML = items
      .map((booking) => {
        const allocation = booking.allocations && booking.allocations[0];
        const resource = allocation ? state.resourceById.get(allocation.resource_id) : null;
        const staff = resource ? resource.name : 'Stylist';
        const who = booking.metadata && booking.metadata.customer ? booking.metadata.customer : 'Guest';
        const when = allocation ? `${formatDateTime(allocation.starts_at)} – ${formatTime(allocation.ends_at)}` : '—';
        const canCancel = booking.status === 'confirmed';
        return `
          <article class="booking-row">
            <div class="booking-main">
              <div class="booking-title">${escapeHtml(who)} <span class="muted">with ${escapeHtml(staff)}</span></div>
              <div class="booking-when">${escapeHtml(when)}</div>
              <div class="booking-id">booking ${escapeHtml(shortId(booking.id))}</div>
            </div>
            <div class="booking-actions">
              <span class="status ${escapeHtml(booking.status)}">${escapeHtml(booking.status.replace('_', ' '))}</span>
              ${canCancel ? `<button class="btn ghost small danger" type="button" data-cancel="${escapeHtml(booking.id)}">Cancel</button>` : ''}
            </div>
          </article>`;
      })
      .join('');
  }

  async function loadEvents() {
    const payload = await api('/v1/events?limit=30');
    const events = (payload.events || []).slice().reverse();
    const container = $('#events');
    if (!events.length) {
      container.innerHTML = '<div class="empty">No events yet.</div>';
      return;
    }
    container.innerHTML = events
      .map((event) => {
        const tone = String(event.kind || '').startsWith('hold.') ? 'hold' : 'booking';
        return `
          <article class="event-row">
            <span class="event-dot ${tone}"></span>
            <div class="event-body">
              <div class="event-kind">${escapeHtml(event.kind)}</div>
              <div class="event-meta">${escapeHtml(formatDateTime(event.occurred_at))} · #${escapeHtml(event.seq)}</div>
            </div>
          </article>`;
      })
      .join('');
  }

  async function refreshLists() {
    try {
      await Promise.all([loadBookings(), loadEvents()]);
    } catch (error) {
      console.error(error);
    }
  }

  // ---------------------------------------------------------------------------------------------
  // Hold -> confirm -> release flow
  // ---------------------------------------------------------------------------------------------

  function stopHoldTimer() {
    if (state.holdTimer) {
      window.clearInterval(state.holdTimer);
      state.holdTimer = null;
    }
  }

  function holdRemainingMs() {
    if (!state.hold) return 0;
    return new Date(state.hold.expires_at).getTime() - Date.now();
  }

  function updateCountdown() {
    if (!state.hold) return;
    const remaining = holdRemainingMs();
    const node = $('#hold-countdown');
    const bar = $('#hold-progress');
    if (!node) return;
    if (remaining <= 0) {
      node.textContent = 'expired';
      if (bar) bar.style.width = '0%';
      const confirmButton = $('#confirm-hold');
      if (confirmButton) confirmButton.disabled = true;
      if (state.hold.expired !== true) {
        state.hold.expired = true;
        searchSlots({ quiet: true });
        refreshLists();
      }
      return;
    }
    const totalSeconds = Math.ceil(remaining / 1000);
    const minutes = Math.floor(totalSeconds / 60);
    const seconds = String(totalSeconds % 60).padStart(2, '0');
    node.textContent = `${minutes}:${seconds}`;
    if (bar) {
      const total = 10 * 60 * 1000;
      bar.style.width = `${Math.max(0, Math.min(100, (remaining / total) * 100))}%`;
    }
  }

  function renderCheckout() {
    const panel = $('#checkout');
    if (!state.hold) {
      panel.className = 'checkout is-hidden';
      panel.innerHTML = '';
      stopHoldTimer();
      return;
    }
    const hold = state.hold;
    const slot = hold.slot;
    panel.className = 'checkout';
    panel.innerHTML = `
      <div class="checkout-head">
        <div>
          <span class="eyebrow">Slot held</span>
          <h3>${escapeHtml(formatDay(hold.date))} · ${escapeHtml(formatTime(slot.start))}–${escapeHtml(formatTime(slot.end))}</h3>
          <p class="muted">${escapeHtml(hold.staffName)} · ${escapeHtml(hold.customer)} · hold ${escapeHtml(shortId(hold.id))}</p>
        </div>
        <div class="countdown">
          <span class="muted small">expires in</span>
          <strong id="hold-countdown">10:00</strong>
        </div>
      </div>
      <div class="progress"><span id="hold-progress"></span></div>
      <p class="checkout-note">The capacity is reserved for 10 minutes. Confirming uses an idempotency key and turns the hold into a booking.</p>
      <div class="checkout-actions">
        <button class="btn primary" type="button" id="confirm-hold">Confirm booking</button>
        <button class="btn ghost" type="button" id="release-hold">Release hold</button>
      </div>`;
    state.hold.expired = false;
    stopHoldTimer();
    updateCountdown();
    state.holdTimer = window.setInterval(updateCountdown, 250);
  }

  async function releaseHold({ silent = false } = {}) {
    if (!state.hold) return;
    const holdId = state.hold.id;
    try {
      await api(`/v1/holds/${holdId}`, { method: 'DELETE' });
      if (!silent) toast('Hold released — capacity is free again.', 'info');
    } catch (error) {
      if (!silent) toast(error.message, 'error');
    } finally {
      stopHoldTimer();
      state.hold = null;
      renderCheckout();
      await Promise.all([searchSlots({ quiet: true }), refreshLists()]);
    }
  }

  async function pickSlot(index) {
    if (state.busy) return;
    const slot = state.slots[index];
    if (!slot) return;
    const staffId = $('#staff').value;
    const date = $('#date').value;
    const staff = state.resourceById.get(staffId);
    const customer = ($('#customer').value || '').trim() || 'Guest';
    const durationMinutes = Number($('#duration').value);
    state.busy = true;
    try {
      if (state.hold) await releaseHold({ silent: true });
      const hold = await api('/v1/holds', {
        method: 'POST',
        idempotencyKey: newIdempotencyKey(),
        body: {
          allocations: [{ resource_id: staffId, during: { start: slot.start, end: slot.end }, units: 1 }],
          ttl_ms: 10 * 60 * 1000,
          metadata: {
            service: `Haircut · ${durationLabel(durationMinutes)}`,
            customer,
            staff: staff ? staff.name : staffId,
            channel: 'web-demo',
          },
        },
      });
      state.hold = { ...hold, slot, date, staffName: staff ? staff.name : 'Stylist', customer };
      renderCheckout();
      toast(`Slot held for ${formatTime(slot.start)} — confirm within 10 minutes.`, 'success');
      await Promise.all([searchSlots({ quiet: true }), refreshLists()]);
    } catch (error) {
      toast(error.message, 'error');
    } finally {
      state.busy = false;
    }
  }

  async function confirmHold() {
    if (!state.hold || state.busy) return;
    state.busy = true;
    const button = $('#confirm-hold');
    if (button) button.disabled = true;
    try {
      const booking = await api(`/v1/holds/${state.hold.id}/confirm`, {
        method: 'POST',
        idempotencyKey: newIdempotencyKey(),
        body: { metadata: { channel: 'web-demo', customer: state.hold.customer } },
      });
      stopHoldTimer();
      state.hold = null;
      renderCheckout();
      toast(`Booking ${shortId(booking.id)} confirmed.`, 'success');
      await Promise.all([searchSlots({ quiet: true }), refreshLists()]);
    } catch (error) {
      toast(error.message, 'error');
      if (button) button.disabled = false;
    } finally {
      state.busy = false;
    }
  }

  async function cancelBooking(bookingId) {
    try {
      await api(`/v1/bookings/${bookingId}/cancel`, {
        method: 'POST',
        idempotencyKey: newIdempotencyKey(),
        body: { reason: 'cancelled from demo' },
      });
      toast('Booking cancelled — capacity is free again.', 'success');
      await Promise.all([searchSlots({ quiet: true }), refreshLists()]);
    } catch (error) {
      toast(error.message, 'error');
    }
  }

  // ---------------------------------------------------------------------------------------------
  // Wiring
  // ---------------------------------------------------------------------------------------------

  async function init() {
    $('#tz-label').textContent = timezone;
    $('#date').value = nextWeekdayDate();

    if (!config.apiKey) {
      toast('Missing demo config — start the demo with node demo/run.mjs', 'error');
      return;
    }

    try {
      await loadResources();
    } catch (error) {
      toast(`Could not load resources: ${error.message}`, 'error');
      return;
    }
    await Promise.all([refreshLists(), searchSlots()]);

    $('#search-form').addEventListener('submit', (event) => {
      event.preventDefault();
      searchSlots();
    });
    for (const id of ['staff', 'date', 'duration']) {
      $(`#${id}`).addEventListener('change', () => searchSlots());
    }
    $('#slots').addEventListener('click', (event) => {
      const button = event.target.closest('[data-slot]');
      if (button) pickSlot(Number(button.dataset.slot));
    });
    $('#checkout').addEventListener('click', (event) => {
      if (event.target.closest('#confirm-hold')) confirmHold();
      if (event.target.closest('#release-hold')) releaseHold();
    });
    $('#bookings').addEventListener('click', (event) => {
      const button = event.target.closest('[data-cancel]');
      if (button) cancelBooking(button.dataset.cancel);
    });
    $('#refresh-bookings').addEventListener('click', refreshLists);
  }

  document.addEventListener('DOMContentLoaded', init);
})();
