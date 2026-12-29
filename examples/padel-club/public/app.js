'use strict';

(() => {
  const TIMEZONE = 'Europe/Madrid';
  const CURRENCY = 'EUR';
  const DEMO_CARD = '4242 4242 4242 4242';
  const DEMO_EXPIRY = '12/34';
  const DEMO_CVC = '123';
  const DAYS_IN_STRIP = 8;
  const MAX_ADVANCE_DAYS = 60;

  const TIME_FILTERS = [
    { key: 'all', label: 'All day' },
    { key: 'morning', label: 'Morning', hint: 'until 12:00' },
    { key: 'afternoon', label: 'Afternoon', hint: '12–18' },
    { key: 'evening', label: 'Evening', hint: 'from 18:00' },
  ];

  const state = {
    view: 'book',
    today: '',
    date: '',
    windowStart: '',
    duration: 60,
    courtKey: null,
    timeFilter: 'all',
    availability: null,
    loading: false,
    requestSeq: 0,
    catalog: null,
    selected: null,
    lastOrder: null,
    lastFocused: null,
    toastTimer: null,
    adminDate: '',
    adminTokenRequired: false,
    adminTimer: null,
  };

  const $ = (id) => document.getElementById(id);

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function clear(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  // -------------------------------------------------------------------------------------------
  // Dates, money and time helpers
  // -------------------------------------------------------------------------------------------

  function clubDateString(date) {
    const parts = new Intl.DateTimeFormat('en-CA', {
      timeZone: TIMEZONE,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
    }).formatToParts(date);
    const values = Object.fromEntries(parts.map((part) => [part.type, part.value]));
    return `${values.year}-${values.month}-${values.day}`;
  }

  function addDays(dateStr, days) {
    const [year, month, day] = dateStr.split('-').map(Number);
    const shifted = new Date(Date.UTC(year, month - 1, day + days));
    const mm = String(shifted.getUTCMonth() + 1).padStart(2, '0');
    const dd = String(shifted.getUTCDate()).padStart(2, '0');
    return `${shifted.getUTCFullYear()}-${mm}-${dd}`;
  }

  function daysBetween(fromStr, toStr) {
    const [fy, fm, fd] = fromStr.split('-').map(Number);
    const [ty, tm, td] = toStr.split('-').map(Number);
    return Math.round((Date.UTC(ty, tm - 1, td) - Date.UTC(fy, fm - 1, fd)) / 86400000);
  }

  function formatCents(cents, currency = CURRENCY) {
    if (cents === null || cents === undefined || Number.isNaN(Number(cents))) return '—';
    return new Intl.NumberFormat('en-IE', { style: 'currency', currency }).format(Number(cents) / 100);
  }

  function formatCentsShort(cents) {
    if (cents % 100 === 0) return `€${cents / 100}`;
    return formatCents(cents);
  }

  function formatTime(iso) {
    if (!iso) return '—';
    return new Intl.DateTimeFormat('en-GB', {
      timeZone: TIMEZONE,
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23',
    }).format(new Date(iso));
  }

  function clubHour(iso) {
    if (!iso) return 0;
    return Number(new Intl.DateTimeFormat('en-GB', {
      timeZone: TIMEZONE,
      hour: '2-digit',
      hourCycle: 'h23',
    }).format(new Date(iso)));
  }

  function dayLabel(dateStr) {
    const date = new Date(`${dateStr}T12:00:00Z`);
    return new Intl.DateTimeFormat('en-GB', {
      timeZone: TIMEZONE,
      weekday: 'short',
      day: 'numeric',
      month: 'short',
    }).format(date);
  }

  function longDayLabel(dateStr) {
    const date = new Date(`${dateStr}T12:00:00Z`);
    return new Intl.DateTimeFormat('en-GB', {
      timeZone: TIMEZONE,
      weekday: 'long',
      day: 'numeric',
      month: 'long',
    }).format(date);
  }

  function formatDateTime(iso) {
    if (!iso) return '—';
    const date = new Date(iso);
    return `${dayLabel(clubDateString(date))} · ${formatTime(iso)}`;
  }

  function formatRange(startIso, endIso) {
    const sameDay = clubDateString(new Date(startIso)) === clubDateString(new Date(endIso));
    return sameDay ? `${formatTime(startIso)} – ${formatTime(endIso)}` : `${formatTime(startIso)} → ${formatDateTime(endIso)}`;
  }

  function isWeekend(dateStr) {
    const day = new Date(`${dateStr}T12:00:00Z`).getUTCDay();
    return day === 0 || day === 6;
  }

  function timeBand(iso) {
    const hour = clubHour(iso);
    if (hour < 12) return 'morning';
    if (hour < 18) return 'afternoon';
    return 'evening';
  }

  function statusBadge(status) {
    const value = status || 'confirmed';
    const label = value.charAt(0).toUpperCase() + value.slice(1);
    return el('span', `badge badge-${value}`, label);
  }

  function shortId(value) {
    const text = String(value || '');
    return text.length > 12 ? `${text.slice(0, 8)}…` : text;
  }

  // -------------------------------------------------------------------------------------------
  // UI helpers
  // -------------------------------------------------------------------------------------------

  function showBox(node, message, kind = '') {
    node.textContent = message || '';
    node.className = `notice${kind ? ` notice-${kind}` : ''}`;
    node.hidden = !message;
  }

  function hideBox(node) {
    node.hidden = true;
    node.textContent = '';
  }

  function showToast(message) {
    const toast = $('toast');
    if (!toast) return;
    toast.textContent = message;
    toast.classList.add('is-visible');
    window.clearTimeout(state.toastTimer);
    state.toastTimer = window.setTimeout(() => toast.classList.remove('is-visible'), 2600);
  }

  function fillDetails(container, rows) {
    clear(container);
    for (const [label, value] of rows) {
      if (value === undefined || value === null || value === '') continue;
      const wrap = el('div');
      wrap.appendChild(el('dt', null, label));
      wrap.appendChild(el('dd', null, value));
      container.appendChild(wrap);
    }
  }

  async function api(method, path, { body, admin = false } = {}) {
    const headers = { Accept: 'application/json' };
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    if (admin) {
      const token = $('admin-token').value.trim();
      if (token) headers.Authorization = `Bearer ${token}`;
    }
    let response;
    try {
      response = await fetch(path, {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
      });
    } catch {
      throw new Error('Network error: the product server is not reachable.');
    }
    const text = await response.text();
    let payload = null;
    try {
      payload = text ? JSON.parse(text) : null;
    } catch {
      payload = null;
    }
    if (!response.ok) {
      const message = payload?.detail || payload?.error || `Request failed with HTTP ${response.status}`;
      const error = new Error(message);
      error.status = response.status;
      error.code = payload?.code;
      error.fields = payload?.errors;
      throw error;
    }
    return payload;
  }

  // -------------------------------------------------------------------------------------------
  // Navigation
  // -------------------------------------------------------------------------------------------

  function setView(view, { scroll = true } = {}) {
    if (!['book', 'manage', 'admin'].includes(view)) view = 'book';
    state.view = view;
    for (const section of document.querySelectorAll('.view')) {
      section.classList.toggle('is-active', section.id === `view-${view}`);
    }
    for (const pill of document.querySelectorAll('.nav-pill')) {
      const active = pill.dataset.nav === view;
      pill.classList.toggle('is-active', active);
      if (active) pill.setAttribute('aria-current', 'page');
      else pill.removeAttribute('aria-current');
    }
    try {
      const target = `#${view}`;
      if (window.location.hash !== target) window.history.replaceState(null, '', target);
    } catch {
      // ignore history failures (sandboxed contexts)
    }
    if (view === 'book') loadAvailability();
    if (view === 'admin') loadAdmin();
    if (scroll) window.scrollTo({ top: 0, behavior: 'smooth' });
  }

  // -------------------------------------------------------------------------------------------
  // Book a court — date strip, duration, courts, filters, slots
  // -------------------------------------------------------------------------------------------

  function initDates() {
    state.today = clubDateString(new Date());
    state.date = addDays(state.today, 1);
    state.windowStart = state.today;
    state.adminDate = state.date;
    const adminDate = $('admin-date');
    adminDate.min = state.today;
    adminDate.max = addDays(state.today, MAX_ADVANCE_DAYS);
    adminDate.value = state.adminDate;
  }

  function renderDateStrip() {
    const strip = $('date-strip');
    clear(strip);
    const maxDate = addDays(state.today, MAX_ADVANCE_DAYS);
    for (let i = 0; i < DAYS_IN_STRIP; i++) {
      const date = addDays(state.windowStart, i);
      if (date > maxDate) break;
      const [year, month, day] = date.split('-').map(Number);
      const utc = new Date(Date.UTC(year, month - 1, day, 12));
      const weekday = new Intl.DateTimeFormat('en-GB', { timeZone: 'UTC', weekday: 'short' }).format(utc);
      const monthName = new Intl.DateTimeFormat('en-GB', { timeZone: 'UTC', month: 'short' }).format(utc);

      const chip = el('button', 'date-chip');
      chip.type = 'button';
      chip.dataset.date = date;
      const classes = ['date-chip'];
      if (date === state.date) classes.push('is-active');
      if (date === state.today) classes.push('is-today');
      if (isWeekend(date)) classes.push('is-weekend');
      chip.className = classes.join(' ');
      chip.setAttribute('aria-pressed', date === state.date ? 'true' : 'false');
      chip.setAttribute('aria-label', `${longDayLabel(date)}${date === state.today ? ' (today)' : ''}`);
      chip.appendChild(el('span', 'date-chip-day', weekday));
      chip.appendChild(el('span', 'date-chip-date', String(day)));
      chip.appendChild(el('span', 'date-chip-month', monthName));
      chip.addEventListener('click', () => selectDate(date));
      strip.appendChild(chip);
    }

    const lastDate = addDays(state.windowStart, DAYS_IN_STRIP - 1);
    $('date-range-label').textContent = `${dayLabel(state.windowStart)} — ${dayLabel(lastDate > maxDate ? maxDate : lastDate)}`;
    $('date-prev').disabled = state.windowStart <= state.today;
    $('date-next').disabled = lastDate >= maxDate;

    const activeChip = strip.querySelector('.is-active');
    if (activeChip && state.view === 'book' && activeChip.scrollIntoView) {
      activeChip.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    }
  }

  function selectDate(date) {
    if (!date || date === state.date) return;
    const offset = daysBetween(state.today, date);
    state.date = date;
    if (offset >= 0 && offset < DAYS_IN_STRIP && date < state.windowStart) {
      state.windowStart = date;
    }
    $('confirmation').hidden = true;
    renderDateStrip();
    loadAvailability();
  }

  function shiftWindow(delta) {
    const maxDate = addDays(state.today, MAX_ADVANCE_DAYS);
    let next = addDays(state.windowStart, delta);
    if (next < state.today) next = state.today;
    const maxStart = addDays(maxDate, -(DAYS_IN_STRIP - 1));
    if (next > maxStart) next = maxStart;
    if (next === state.windowStart) return;
    state.windowStart = next;
    // The previous selection is no longer visible: select the first day of the new window
    // so the strip and the slot board never disagree.
    state.date = next;
    $('confirmation').hidden = true;
    renderDateStrip();
    loadAvailability();
  }

  function renderCourtTabs() {
    const root = $('court-tabs');
    clear(root);
    const data = state.availability;
    if (!data) return;
    data.courts.forEach((court, index) => {
      const slots = data.slots.filter((slot) => slot.court_key === court.key);
      const tab = el('button', 'court-tab');
      tab.type = 'button';
      tab.setAttribute('role', 'tab');
      const active = court.key === state.courtKey;
      tab.setAttribute('aria-selected', active ? 'true' : 'false');
      tab.className = `court-tab${active ? ' is-active' : ''}`;
      tab.appendChild(el('span', 'court-index', String(index + 1).padStart(2, '0')));
      const body = el('span', 'court-tab-body');
      body.appendChild(el('span', 'court-tab-name', court.name));
      body.appendChild(el('span', 'court-tab-meta', court.blurb));
      tab.appendChild(body);
      const count = el('span', `court-tab-count${slots.length === 0 ? ' is-empty' : ''}`, slots.length === 0 ? 'full' : `${slots.length} slots`);
      tab.appendChild(count);
      tab.addEventListener('click', () => {
        if (state.courtKey === court.key) return;
        state.courtKey = court.key;
        renderCourtTabs();
        renderTimeFilters();
        renderBoard();
      });
      root.appendChild(tab);
    });
  }

  function activeCourtSlots() {
    const data = state.availability;
    if (!data) return [];
    return data.slots.filter((slot) => slot.court_key === state.courtKey);
  }

  function renderTimeFilters() {
    const root = $('time-filters');
    clear(root);
    if (!state.availability) return;
    const slots = activeCourtSlots();
    const counts = { all: slots.length, morning: 0, afternoon: 0, evening: 0 };
    for (const slot of slots) counts[timeBand(slot.start)] += 1;

    for (const filter of TIME_FILTERS) {
      const button = el('button', `filter-chip${state.timeFilter === filter.key ? ' is-active' : ''}`);
      button.type = 'button';
      button.setAttribute('aria-pressed', state.timeFilter === filter.key ? 'true' : 'false');
      button.title = filter.hint ? `${filter.label} (${filter.hint})` : filter.label;
      button.appendChild(document.createTextNode(filter.label));
      button.appendChild(el('small', null, String(counts[filter.key])));
      if (counts[filter.key] === 0 && filter.key !== 'all') button.disabled = true;
      button.addEventListener('click', () => {
        if (state.timeFilter === filter.key) return;
        state.timeFilter = filter.key;
        renderTimeFilters();
        renderBoard();
      });
      root.appendChild(button);
    }
  }

  function renderSkeletons() {
    const board = $('slot-board');
    clear(board);
    for (let i = 0; i < 8; i++) board.appendChild(el('div', 'slot-skeleton'));
  }

  function renderBoard() {
    const board = $('slot-board');
    clear(board);
    const data = state.availability;
    if (!data) return;

    const court = data.courts.find((item) => item.key === state.courtKey);
    let slots = activeCourtSlots();
    const totalForCourt = slots.length;
    if (state.timeFilter !== 'all') {
      slots = slots.filter((slot) => timeBand(slot.start) === state.timeFilter);
    }
    slots = [...slots].sort((a, b) => String(a.start).localeCompare(String(b.start)));

    if (totalForCourt === 0) {
      const empty = el('div', 'empty-state');
      empty.appendChild(el('strong', null, 'No courts left for this day'));
      empty.appendChild(el('p', null, 'Every slot for this duration is taken. Try another date or a shorter match.'));
      board.appendChild(empty);
      return;
    }
    if (slots.length === 0) {
      const empty = el('div', 'empty-state');
      empty.appendChild(el('strong', null, 'Nothing free in this part of the day'));
      const filter = TIME_FILTERS.find((item) => item.key === state.timeFilter);
      empty.appendChild(el('p', null, `${court ? court.name : 'This court'} has no free slots ${filter ? filter.label.toLowerCase() : 'here'}. Pick another filter or day.`));
      board.appendChild(empty);
      return;
    }

    for (const slot of slots) {
      const button = el('button', `slot-card${slot.peak ? ' is-peak' : ''}`);
      button.type = 'button';
      button.setAttribute('aria-label', `${court.name}, ${formatTime(slot.start)} to ${formatTime(slot.end)}, ${formatCents(slot.price_cents)}, ${slot.price_label}`);
      button.appendChild(el('span', 'slot-time', formatTime(slot.start)));
      button.appendChild(el('span', 'slot-end', `until ${formatTime(slot.end)}`));
      const foot = el('span', 'slot-foot');
      foot.appendChild(el('span', 'slot-price', formatCents(slot.price_cents)));
      foot.appendChild(el('span', 'slot-tag', slot.peak ? 'Peak' : 'Off-peak'));
      button.appendChild(foot);
      button.addEventListener('click', () => openCheckout(slot, court));
      board.appendChild(button);
    }
  }

  async function loadAvailability() {
    const status = $('availability-status');
    hideBox(status);
    const seq = ++state.requestSeq;
    state.loading = true;
    renderSkeletons();
    try {
      const data = await api('GET', `/api/availability?date=${encodeURIComponent(state.date)}&duration=${state.duration}`);
      if (seq !== state.requestSeq) return;
      state.availability = data;
      state.loading = false;
      if (!state.courtKey || !data.courts.some((court) => court.key === state.courtKey)) {
        const firstWithSlots = data.courts.find((court) => data.slots.some((slot) => slot.court_key === court.key));
        state.courtKey = (firstWithSlots || data.courts[0] || {}).key || null;
      }
      renderCourtTabs();
      renderTimeFilters();
      renderBoard();
    } catch (error) {
      if (seq !== state.requestSeq) return;
      state.loading = false;
      state.availability = null;
      clear($('slot-board'));
      clear($('court-tabs'));
      clear($('time-filters'));
      showBox(status, `Could not load availability: ${error.message}`, 'error');
    }
  }

  // -------------------------------------------------------------------------------------------
  // Checkout modal
  // -------------------------------------------------------------------------------------------

  function openCheckout(slot, court) {
    if (!court) return;
    state.selected = { slot, court };
    const summary = $('checkout-summary');
    clear(summary);
    summary.appendChild(el('div', 'summary-title', court.name));
    summary.appendChild(el('div', 'summary-meta', `${longDayLabel(state.date)} · ${formatTime(slot.start)} – ${formatTime(slot.end)} · ${state.duration} min · ${slot.price_label}`));

    const rows = el('div', 'ticket-rows');
    const addRow = (label, value) => {
      const row = el('div', 'ticket-row');
      row.appendChild(el('span', null, label));
      row.appendChild(el('strong', null, value));
      rows.appendChild(row);
    };
    addRow('Date', dayLabel(state.date));
    addRow('Time', `${formatTime(slot.start)} – ${formatTime(slot.end)}`);
    addRow('Duration', `${state.duration} min`);
    addRow('Rate', slot.price_label);
    summary.appendChild(rows);

    const total = el('div', 'summary-total');
    total.appendChild(el('span', null, 'Total to pay'));
    total.appendChild(el('strong', null, formatCents(slot.price_cents)));
    summary.appendChild(total);

    hideBox($('checkout-error'));
    if (!$('checkout-card').value) $('checkout-card').value = DEMO_CARD;
    if (!$('checkout-expiry').value) $('checkout-expiry').value = DEMO_EXPIRY;
    if (!$('checkout-cvc').value) $('checkout-cvc').value = DEMO_CVC;
    const payLabel = $('pay-label');
    if (payLabel) payLabel.textContent = `Pay ${formatCents(slot.price_cents)} & confirm`;
    const payButton = $('pay-button');
    payButton.disabled = false;

    state.lastFocused = document.activeElement;
    $('checkout-modal').hidden = false;
    document.body.style.overflow = 'hidden';
    window.setTimeout(() => $('checkout-name').focus(), 30);
  }

  function closeCheckout() {
    if ($('checkout-modal').hidden) return;
    $('checkout-modal').hidden = true;
    document.body.style.overflow = '';
    state.selected = null;
    hideBox($('checkout-error'));
    const payLabel = $('pay-label');
    if (payLabel) payLabel.textContent = 'Pay & confirm';
    if (state.lastFocused && typeof state.lastFocused.focus === 'function') {
      state.lastFocused.focus();
    }
  }

  function trapModalFocus(event) {
    const modal = $('checkout-modal');
    if (modal.hidden || event.key !== 'Tab') return;
    const focusable = Array.from(modal.querySelectorAll('button, input, [href], select, textarea'))
      .filter((node) => !node.disabled && node.offsetParent !== null);
    if (focusable.length === 0) return;
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  }

  // Light input formatting for the demo card fields.
  function wireCardFormatting() {
    $('checkout-card').addEventListener('input', (event) => {
      const digits = event.target.value.replace(/\D/g, '').slice(0, 19);
      event.target.value = digits.replace(/(.{4})/g, '$1 ').trim();
    });
    $('checkout-expiry').addEventListener('input', (event) => {
      const digits = event.target.value.replace(/\D/g, '').slice(0, 4);
      event.target.value = digits.length > 2 ? `${digits.slice(0, 2)}/${digits.slice(2)}` : digits;
    });
    $('checkout-cvc').addEventListener('input', (event) => {
      event.target.value = event.target.value.replace(/\D/g, '').slice(0, 4);
    });
  }

  function clientValidateCheckout() {
    const name = $('checkout-name').value.trim();
    const email = $('checkout-email').value.trim();
    const card = $('checkout-card').value.replace(/[\s-]/g, '');
    const expiry = $('checkout-expiry').value.trim();
    const cvc = $('checkout-cvc').value.trim();
    if (name.length < 2) return 'Enter your full name.';
    if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) return 'Enter a valid email address.';
    if (!/^\d{13,19}$/.test(card)) return 'Enter a valid card number (demo: 4242 4242 4242 4242).';
    if (!/^(0[1-9]|1[0-2])\/\d{2}$/.test(expiry)) return 'Expiry must use MM/YY format.';
    if (!/^\d{3,4}$/.test(cvc)) return 'CVC must be 3 or 4 digits.';
    return '';
  }

  async function submitCheckout(event) {
    event.preventDefault();
    if (!state.selected) return;
    const problem = clientValidateCheckout();
    if (problem) {
      showBox($('checkout-error'), problem, 'error');
      return;
    }
    const payButton = $('pay-button');
    const payLabel = $('pay-label');
    payButton.disabled = true;
    if (payLabel) payLabel.textContent = 'Processing payment…';
    hideBox($('checkout-error'));
    try {
      const result = await api('POST', '/api/checkout', {
        body: {
          court_key: state.selected.court.key,
          start: state.selected.slot.start,
          duration_minutes: state.duration,
          customer: { name: $('checkout-name').value.trim(), email: $('checkout-email').value.trim() },
          payment: {
            card_number: $('checkout-card').value.trim(),
            expiry: $('checkout-expiry').value.trim(),
            cvc: $('checkout-cvc').value.trim(),
          },
        },
      });
      closeCheckout();
      showConfirmation(result.order);
      showToast('Booking confirmed');
      await loadAvailability();
    } catch (error) {
      showBox($('checkout-error'), error.message, 'error');
      payButton.disabled = false;
      if (payLabel) payLabel.textContent = state.selected ? `Pay ${formatCents(state.selected.slot.price_cents)} & confirm` : 'Pay & confirm';
    }
  }

  // -------------------------------------------------------------------------------------------
  // Confirmation
  // -------------------------------------------------------------------------------------------

  function showConfirmation(order) {
    state.lastOrder = order;
    const card = $('confirmation');
    $('confirmation-title').textContent = `See you on court, ${order.customer.name.split(' ')[0]}.`;
    $('confirmation-detail').textContent = `Your court is locked in. Keep the reference below together with your email to view or cancel the booking.`;
    $('confirmation-reference').textContent = order.reference;
    fillDetails($('confirmation-grid'), [
      ['Court', order.court.name],
      ['When', `${dayLabel(clubDateString(new Date(order.start)))} · ${formatRange(order.start, order.end)}`],
      ['Duration', `${order.duration_minutes} minutes`],
      ['Total paid', `${formatCents(order.price_cents)} · ${order.price_label}`],
      ['Payment', `${order.payment.provider} · card •••• ${order.payment.card_last4}`],
      ['Email', order.customer.email],
    ]);
    card.hidden = false;
    card.scrollIntoView({ behavior: 'smooth', block: 'center' });
  }

  async function copyReference() {
    const text = $('confirmation-reference').textContent || '';
    if (!text) return;
    let copied = false;
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
        copied = true;
      }
    } catch {
      copied = false;
    }
    if (!copied) {
      try {
        const area = document.createElement('textarea');
        area.value = text;
        area.setAttribute('readonly', '');
        area.style.position = 'fixed';
        area.style.opacity = '0';
        document.body.appendChild(area);
        area.select();
        copied = document.execCommand('copy');
        document.body.removeChild(area);
      } catch {
        copied = false;
      }
    }
    showToast(copied ? `Reference ${text} copied` : `Reference: ${text}`);
  }

  // -------------------------------------------------------------------------------------------
  // Manage booking
  // -------------------------------------------------------------------------------------------

  function renderManageResult(order, reference, email) {
    const root = $('manage-result');
    clear(root);
    const card = el('div', 'booking-card');
    const head = el('div', 'booking-card-head');
    const title = el('div');
    title.appendChild(el('h3', null, `${order.court.name} · ${order.reference}`));
    title.appendChild(el('span', 'muted small', `Booking ${shortId(order.booking_id)}`));
    head.appendChild(title);
    head.appendChild(statusBadge(order.status));
    card.appendChild(head);

    const grid = el('dl', 'confirm-grid');
    fillDetails(grid, [
      ['When', `${dayLabel(clubDateString(new Date(order.start)))} · ${formatRange(order.start, order.end)}`],
      ['Duration', `${order.duration_minutes} minutes`],
      ['Total', `${formatCents(order.price_cents)} · ${order.price_label}`],
      ['Customer', order.customer.name],
      ['Email', order.customer.email],
      ['Payment', `${order.payment.provider} · card •••• ${order.payment.card_last4}`],
      ['Cancelled', order.cancelled_at ? formatDateTime(order.cancelled_at) : ''],
      ['Reason', order.cancel_reason || ''],
    ]);
    card.appendChild(grid);

    const actions = el('div', 'booking-actions');
    if (order.status === 'confirmed') {
      const cancelButton = el('button', 'btn btn-danger btn-sm', 'Cancel booking');
      cancelButton.type = 'button';
      cancelButton.addEventListener('click', async () => {
        if (!window.confirm(`Cancel booking ${order.reference}? This frees the court immediately.`)) return;
        cancelButton.disabled = true;
        cancelButton.textContent = 'Cancelling…';
        hideBox($('manage-error'));
        try {
          const result = await api('POST', `/api/bookings/${encodeURIComponent(order.reference)}/cancel`, {
            body: { email, reason: 'customer requested via product' },
          });
          renderManageResult(result.order, reference, email);
          showBox($('manage-error'), 'Booking cancelled. The court is available again.', 'ok');
          showToast('Booking cancelled');
        } catch (error) {
          cancelButton.disabled = false;
          cancelButton.textContent = 'Cancel booking';
          showBox($('manage-error'), error.message, 'error');
        }
      });
      actions.appendChild(cancelButton);
      actions.appendChild(el('span', 'muted small', 'Cancellation is immediate and frees the slot.'));
    } else if (order.status === 'cancelled') {
      actions.appendChild(el('span', 'muted small', 'This booking was cancelled.'));
    } else {
      actions.appendChild(el('span', 'muted small', `This booking is ${order.status}; it can no longer be cancelled online.`));
    }
    card.appendChild(actions);
    root.appendChild(card);
  }

  function renderManageEmpty() {
    const root = $('manage-result');
    clear(root);
    const empty = el('div', 'empty-state');
    empty.appendChild(el('span', 'empty-icon', '⌕'));
    empty.appendChild(el('strong', null, 'No booking loaded yet'));
    empty.appendChild(el('p', null, 'Your booking details will appear here once you search with your reference and email.'));
    root.appendChild(empty);
  }

  async function submitManage(event) {
    event.preventDefault();
    const reference = $('manage-reference').value.trim().toUpperCase();
    const email = $('manage-email').value.trim();
    hideBox($('manage-error'));
    if (!reference || !email) {
      showBox($('manage-error'), 'Enter your booking reference and email.', 'error');
      return;
    }
    const button = event.submitter || $('manage-form').querySelector('button[type="submit"]');
    if (button) {
      button.disabled = true;
      button.textContent = 'Searching…';
    }
    try {
      const result = await api('GET', `/api/bookings/${encodeURIComponent(reference)}?email=${encodeURIComponent(email)}`);
      renderManageResult(result.order, reference, email);
    } catch (error) {
      renderManageEmpty();
      showBox($('manage-error'), error.message, 'error');
    } finally {
      if (button) {
        button.disabled = false;
        button.textContent = 'Find booking';
      }
    }
  }

  // -------------------------------------------------------------------------------------------
  // Admin
  // -------------------------------------------------------------------------------------------

  function renderAdminBookings(data) {
    const root = $('admin-bookings');
    clear(root);
    $('admin-bookings-meta').textContent = `${data.bookings.length} ${data.bookings.length === 1 ? 'booking' : 'bookings'} · ${dayLabel(data.date)}`;
    if (data.bookings.length === 0) {
      const empty = el('div', 'empty-state');
      empty.appendChild(el('strong', null, 'No bookings for this day yet'));
      empty.appendChild(el('p', null, 'Bookings made through the product UI will show up here in real time.'));
      root.appendChild(empty);
      return;
    }
    const table = el('table');
    const thead = el('thead');
    const headRow = el('tr');
    for (const label of ['Time', 'Court', 'Status', 'Customer', 'Reference', 'Price']) headRow.appendChild(el('th', null, label));
    thead.appendChild(headRow);
    table.appendChild(thead);
    const tbody = el('tbody');
    for (const row of data.bookings) {
      const tr = el('tr');
      tr.appendChild(el('td', 'nowrap', formatRange(row.start, row.end)));
      tr.appendChild(el('td', null, row.court_name));
      const statusTd = el('td');
      statusTd.appendChild(statusBadge(row.status));
      tr.appendChild(statusTd);
      const customerTd = el('td');
      customerTd.appendChild(el('span', null, row.customer_name || 'Walk-in / other'));
      if (row.customer_email) customerTd.appendChild(el('small', null, row.customer_email));
      tr.appendChild(customerTd);
      tr.appendChild(el('td', null, row.reference || '—'));
      tr.appendChild(el('td', 'nowrap', formatCents(row.price_cents, row.currency)));
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);
    root.appendChild(table);
  }

  function renderAdminNotifications(items) {
    const root = $('admin-notifications');
    clear(root);
    if (!items || items.length === 0) {
      const empty = el('div', 'empty-state');
      empty.appendChild(el('strong', null, 'No signals yet'));
      empty.appendChild(el('p', null, 'Companion webhooks and reminders will appear here. Configure the companion to POST to /hooks/booking-kit and /hooks/reminders.'));
      root.appendChild(empty);
      return;
    }
    const list = el('div', 'notif-list');
    for (const item of items) {
      const row = el('div', 'notif');
      const head = el('div', 'notif-head');
      const kindLabel = item.type === 'reminder' ? 'Reminder' : item.kind || 'event';
      head.appendChild(el('span', `notif-kind${item.type === 'reminder' ? ' is-reminder' : ''}`, kindLabel));
      head.appendChild(el('span', 'muted small', formatDateTime(item.received_at)));
      row.appendChild(head);
      row.appendChild(el('div', 'notif-summary', item.summary || ''));
      const metaParts = [];
      if (item.reference) metaParts.push(item.reference);
      if (item.booking_id) metaParts.push(`booking ${shortId(item.booking_id)}`);
      if (item.event_id) metaParts.push(`event ${shortId(item.event_id)}`);
      if (item.reminder_id) metaParts.push(`reminder ${shortId(item.reminder_id)}`);
      if (metaParts.length > 0) row.appendChild(el('div', 'notif-meta', metaParts.join(' · ')));
      list.appendChild(row);
    }
    root.appendChild(list);
  }

  async function loadAdmin(silent = false) {
    const errorBox = $('admin-error');
    const button = $('admin-refresh');
    if (state.adminTokenRequired && !$('admin-token').value.trim()) {
      if (!silent) {
        showBox(errorBox, 'Enter the ADMIN_TOKEN configured for the product server, then choose Load day.');
        clear($('admin-summary'));
        clear($('admin-bookings'));
        clear($('admin-notifications'));
      }
      return;
    }
    if (!silent) {
      hideBox(errorBox);
      button.disabled = true;
      button.textContent = 'Loading…';
    }
    try {
      try {
        sessionStorage.setItem('pista-admin-token', $('admin-token').value);
      } catch {
        // ignore storage failures
      }
      const [day, notifications] = await Promise.all([
        api('GET', `/api/admin/day?date=${encodeURIComponent(state.adminDate)}`, { admin: true }),
        api('GET', '/api/admin/notifications?limit=40', { admin: true }),
      ]);
      hideBox(errorBox);
      const cards = $('admin-summary');
      clear(cards);
      const summaryItems = [
        ['Confirmed bookings', day.summary.confirmed],
        ['Confirmed value', formatCents(day.summary.confirmed_value_cents, day.summary.currency)],
        ['All statuses', day.summary.bookings],
        ['Notifications', (notifications.items || []).length],
      ];
      for (const [label, value] of summaryItems) {
        const card = el('div', 'card');
        card.appendChild(el('div', 'label', label));
        card.appendChild(el('div', 'value', value));
        cards.appendChild(card);
      }
      renderAdminBookings(day);
      renderAdminNotifications(notifications.items);
    } catch (error) {
      if (!silent) {
        showBox(errorBox, error.status === 401 ? 'Unauthorized: enter the ADMIN_TOKEN configured for the product server.' : error.message, 'error');
        clear($('admin-summary'));
        clear($('admin-bookings'));
        clear($('admin-notifications'));
      }
    } finally {
      if (!silent) {
        button.disabled = false;
        button.textContent = 'Load day';
      }
    }
  }

  // -------------------------------------------------------------------------------------------
  // Bootstrap
  // -------------------------------------------------------------------------------------------

  function applyCatalog(catalog) {
    state.catalog = catalog;
    state.adminTokenRequired = Boolean(catalog.admin?.token_required);
    const legend = catalog.durations
      .map((duration) => `${duration.minutes} min ${formatCentsShort(duration.off_peak_cents)}–${formatCentsShort(duration.peak_cents)}`)
      .join(' · ');
    $('price-legend').textContent = `${legend} · Peak = weekends & weekdays from 18:00`;
    $('footer-status').textContent = `${catalog.club.name} · ${catalog.club.timezone} · payments: ${catalog.payment.provider}`;
    for (const button of $('duration-group').querySelectorAll('button[data-duration]')) {
      const duration = catalog.durations.find((item) => item.minutes === Number(button.dataset.duration));
      const small = button.querySelector('small');
      if (duration && small) small.textContent = `from ${formatCentsShort(duration.off_peak_cents)}`;
    }
  }

  async function init() {
    initDates();
    renderDateStrip();
    try {
      const savedToken = sessionStorage.getItem('pista-admin-token');
      if (savedToken) $('admin-token').value = savedToken;
    } catch {
      // ignore storage failures
    }

    for (const trigger of document.querySelectorAll('[data-nav]')) {
      trigger.addEventListener('click', (event) => {
        event.preventDefault();
        setView(trigger.dataset.nav);
      });
    }

    $('hero-book').addEventListener('click', () => {
      const target = $('booking');
      target.scrollIntoView({ behavior: 'smooth', block: 'start' });
      const activeChip = $('date-strip').querySelector('.is-active');
      if (activeChip) window.setTimeout(() => activeChip.focus({ preventScroll: true }), 350);
    });

    $('date-prev').addEventListener('click', () => shiftWindow(-DAYS_IN_STRIP));
    $('date-next').addEventListener('click', () => shiftWindow(DAYS_IN_STRIP));

    $('duration-group').addEventListener('click', (event) => {
      const button = event.target.closest('button[data-duration]');
      if (!button) return;
      const next = Number(button.dataset.duration);
      if (next === state.duration) return;
      state.duration = next;
      for (const item of $('duration-group').querySelectorAll('button')) {
        item.classList.toggle('is-active', item === button);
        item.setAttribute('aria-pressed', item === button ? 'true' : 'false');
      }
      $('confirmation').hidden = true;
      loadAvailability();
    });
    for (const item of $('duration-group').querySelectorAll('button')) {
      item.setAttribute('aria-pressed', item.classList.contains('is-active') ? 'true' : 'false');
    }

    $('refresh-availability').addEventListener('click', loadAvailability);

    $('checkout-form').addEventListener('submit', submitCheckout);
    wireCardFormatting();
    for (const trigger of document.querySelectorAll('[data-close-modal]')) {
      trigger.addEventListener('click', closeCheckout);
    }
    document.addEventListener('keydown', (event) => {
      if (event.key === 'Escape' && !$('checkout-modal').hidden) closeCheckout();
      trapModalFocus(event);
    });

    $('copy-reference').addEventListener('click', copyReference);

    $('confirmation-manage').addEventListener('click', () => {
      const order = state.lastOrder;
      if (!order) return;
      $('manage-reference').value = order.reference;
      $('manage-email').value = order.customer.email;
      setView('manage');
      $('manage-form').requestSubmit();
    });
    $('confirmation-new').addEventListener('click', () => {
      $('confirmation').hidden = true;
      $('booking').scrollIntoView({ behavior: 'smooth', block: 'start' });
    });

    $('manage-form').addEventListener('submit', submitManage);

    $('admin-refresh').addEventListener('click', () => loadAdmin());
    $('admin-date').addEventListener('change', (event) => {
      state.adminDate = event.target.value || state.adminDate;
      loadAdmin();
    });
    $('admin-token').addEventListener('keydown', (event) => {
      if (event.key === 'Enter') {
        event.preventDefault();
        loadAdmin();
      }
    });
    state.adminTimer = window.setInterval(() => {
      if (state.view === 'admin' && document.visibilityState === 'visible') loadAdmin(true);
    }, 10000);

    const hashView = (window.location.hash || '').replace('#', '');
    setView(['book', 'manage', 'admin'].includes(hashView) ? hashView : 'book', { scroll: false });

    try {
      const catalog = await api('GET', '/api/catalog');
      applyCatalog(catalog);
    } catch (error) {
      $('price-legend').textContent = 'Catalog unavailable';
      showBox($('availability-status'), `Catalog unavailable: ${error.message}`, 'error');
    }
    await loadAvailability();
    if (state.view === 'admin') loadAdmin();
  }

  document.addEventListener('DOMContentLoaded', init);
})();
