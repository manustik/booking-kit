'use strict';

(() => {
  const TIMEZONE = 'Europe/Madrid';
  const CURRENCY = 'EUR';
  const DEMO_CARD = '4242 4242 4242 4242';
  const DEMO_EXPIRY = '12/34';
  const DEMO_CVC = '123';

  const state = {
    view: 'book',
    date: '',
    duration: 60,
    availability: null,
    catalog: null,
    selected: null,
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

  function formatCents(cents, currency = CURRENCY) {
    if (cents === null || cents === undefined || Number.isNaN(Number(cents))) return '—';
    return new Intl.NumberFormat('en-IE', { style: 'currency', currency }).format(Number(cents) / 100);
  }

  function formatTime(iso) {
    if (!iso) return '—';
    return new Intl.DateTimeFormat('en-GB', {
      timeZone: TIMEZONE,
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
    }).format(new Date(iso));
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

  function formatDateTime(iso) {
    if (!iso) return '—';
    const date = new Date(iso);
    return `${dayLabel(clubDateString(date))} · ${formatTime(iso)}`;
  }

  function formatRange(startIso, endIso) {
    const sameDay = clubDateString(new Date(startIso)) === clubDateString(new Date(endIso));
    return sameDay ? `${formatTime(startIso)} – ${formatTime(endIso)}` : `${formatTime(startIso)} → ${formatDateTime(endIso)}`;
  }

  function statusBadge(status) {
    return el('span', `badge badge-${status || 'confirmed'}`, status || 'confirmed');
  }

  function showBox(node, message, kind = '') {
    node.textContent = message || '';
    node.className = `notice${kind ? ` notice-${kind}` : ''}`;
    node.hidden = !message;
  }

  function hideBox(node) {
    node.hidden = true;
    node.textContent = '';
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
      const error = new Error(payload?.code && payload.code !== 'validation_error' ? `${message}` : message);
      error.status = response.status;
      error.code = payload?.code;
      error.fields = payload?.errors;
      throw error;
    }
    return payload;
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

  // -------------------------------------------------------------------------------------------
  // Tabs
  // -------------------------------------------------------------------------------------------

  function setView(view) {
    state.view = view;
    for (const section of document.querySelectorAll('.view')) {
      section.classList.toggle('is-active', section.id === `view-${view}`);
    }
    for (const tab of document.querySelectorAll('.tab')) {
      tab.classList.toggle('is-active', tab.dataset.nav === view);
    }
    if (view === 'book') loadAvailability();
    if (view === 'admin') loadAdmin();
    window.scrollTo({ top: 0, behavior: 'smooth' });
  }

  // -------------------------------------------------------------------------------------------
  // Book a court
  // -------------------------------------------------------------------------------------------

  function initDateInputs() {
    const today = clubDateString(new Date());
    state.date = addDays(today, 1);
    const dateInput = $('date-input');
    dateInput.min = today;
    dateInput.max = addDays(today, 60);
    dateInput.value = state.date;
    state.adminDate = state.date;
    const adminDate = $('admin-date');
    adminDate.min = today;
    adminDate.max = addDays(today, 60);
    adminDate.value = state.adminDate;
  }

  function renderSkeletons() {
    const board = $('courts-board');
    clear(board);
    for (let i = 0; i < 3; i++) board.appendChild(el('div', 'skeleton'));
  }

  function renderAvailability() {
    const board = $('courts-board');
    clear(board);
    const data = state.availability;
    if (!data) return;
    for (const court of data.courts) {
      const slots = data.slots.filter((slot) => slot.court_key === court.key);
      const card = el('article', 'court-card');
      const head = el('div', 'court-head');
      const titleWrap = el('div');
      titleWrap.appendChild(el('h3', null, court.name));
      titleWrap.appendChild(el('p', null, court.blurb));
      head.appendChild(titleWrap);
      head.appendChild(el('span', 'court-count', slots.length === 1 ? '1 slot' : `${slots.length} slots`));
      card.appendChild(head);
      if (slots.length === 0) {
        card.appendChild(el('div', 'empty-state', 'No courts available for this day and duration.'));
      } else {
        const grid = el('div', 'slot-grid');
        for (const slot of slots) {
          const button = el('button', `slot${slot.peak ? ' is-peak' : ''}`);
          button.type = 'button';
          button.setAttribute('aria-label', `${court.name}, ${formatTime(slot.start)} to ${formatTime(slot.end)}, ${formatCents(slot.price_cents)}, ${slot.price_label}`);
          button.appendChild(el('span', 'slot-time', formatTime(slot.start)));
          button.appendChild(el('span', 'slot-meta', slot.price_label));
          button.appendChild(el('span', 'slot-price', formatCents(slot.price_cents)));
          button.addEventListener('click', () => openCheckout(slot, court));
          grid.appendChild(button);
        }
        card.appendChild(grid);
      }
      board.appendChild(card);
    }
    if (data.slots.length === 0) {
      const empty = el('div', 'empty-state', 'No availability on this date. Try another day or duration.');
      board.appendChild(empty);
    }
  }

  async function loadAvailability() {
    const status = $('availability-status');
    hideBox(status);
    renderSkeletons();
    try {
      const data = await api('GET', `/api/availability?date=${encodeURIComponent(state.date)}&duration=${state.duration}`);
      state.availability = data;
      renderAvailability();
    } catch (error) {
      state.availability = null;
      clear($('courts-board'));
      showBox(status, `Could not load availability: ${error.message}`, 'error');
    }
  }

  function openCheckout(slot, court) {
    state.selected = { slot, court };
    const data = state.catalog;
    const summary = $('checkout-summary');
    clear(summary);
    summary.appendChild(el('div', 'summary-title', `${court.name} · ${dayLabel(state.date)}`));
    summary.appendChild(el('div', 'summary-meta', `${formatTime(slot.start)} – ${formatTime(slot.end)} · ${state.duration} min · ${slot.price_label}`));
    const total = el('div', 'summary-total');
    total.appendChild(el('span', null, 'Total to pay'));
    total.appendChild(el('strong', null, formatCents(slot.price_cents)));
    summary.appendChild(total);

    hideBox($('checkout-error'));
    const form = $('checkout-form');
    if (!$('checkout-card').value) $('checkout-card').value = DEMO_CARD;
    if (!$('checkout-expiry').value) $('checkout-expiry').value = DEMO_EXPIRY;
    if (!$('checkout-cvc').value) $('checkout-cvc').value = DEMO_CVC;
    if (!data) return;
    $('checkout-modal').hidden = false;
    $('checkout-name').focus();
  }

  function closeCheckout() {
    $('checkout-modal').hidden = true;
    state.selected = null;
    hideBox($('checkout-error'));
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
    payButton.disabled = true;
    payButton.textContent = 'Processing…';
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
      await loadAvailability();
    } catch (error) {
      showBox($('checkout-error'), error.message, 'error');
    } finally {
      payButton.disabled = false;
      payButton.textContent = 'Pay & confirm';
    }
  }

  function showConfirmation(order) {
    const card = $('confirmation');
    $('confirmation-title').textContent = `See you on court, ${order.customer.name.split(' ')[0]}.`;
    $('confirmation-detail').textContent = `Your reference is ${order.reference}. Keep it together with your email to view or cancel the booking.`;
    fillDetails($('confirmation-grid'), [
      ['Reference', order.reference],
      ['Court', order.court.name],
      ['When', `${dayLabel(clubDateString(new Date(order.start)))} · ${formatRange(order.start, order.end)}`],
      ['Duration', `${order.duration_minutes} minutes`],
      ['Total paid', `${formatCents(order.price_cents)} (${order.price_label})`],
      ['Payment', `${order.payment.provider} · ${order.payment.reference} · card •••• ${order.payment.card_last4}`],
      ['Email', order.customer.email],
    ]);
    card.hidden = false;
    card.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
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
    title.appendChild(el('span', 'muted small', `Booking ${order.booking_id}`));
    head.appendChild(title);
    head.appendChild(statusBadge(order.status));
    card.appendChild(head);

    const grid = el('dl', 'confirm-grid');
    fillDetails(grid, [
      ['When', `${dayLabel(clubDateString(new Date(order.start)))} · ${formatRange(order.start, order.end)}`],
      ['Duration', `${order.duration_minutes} minutes`],
      ['Total', `${formatCents(order.price_cents)} (${order.price_label})`],
      ['Customer', order.customer.name],
      ['Email', order.customer.email],
      ['Payment', `${order.payment.provider} · ${order.payment.reference} · card •••• ${order.payment.card_last4}`],
      ['Cancelled', order.cancelled_at ? formatDateTime(order.cancelled_at) : ''],
      ['Reason', order.cancel_reason || ''],
    ]);
    card.appendChild(grid);

    const actions = el('div', 'booking-actions');
    if (order.status === 'confirmed') {
      const cancelButton = el('button', 'btn btn-danger btn-small', 'Cancel booking');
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

  async function submitManage(event) {
    event.preventDefault();
    const reference = $('manage-reference').value.trim().toUpperCase();
    const email = $('manage-email').value.trim();
    hideBox($('manage-error'));
    clear($('manage-result'));
    if (!reference || !email) {
      showBox($('manage-error'), 'Enter your booking reference and email.', 'error');
      return;
    }
    try {
      const result = await api('GET', `/api/bookings/${encodeURIComponent(reference)}?email=${encodeURIComponent(email)}`);
      renderManageResult(result.order, reference, email);
    } catch (error) {
      showBox($('manage-error'), error.message, 'error');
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
      root.appendChild(el('div', 'empty-state', 'No bookings for this day yet.'));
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
      const timeTd = el('td', 'nowrap', formatRange(row.start, row.end));
      tr.appendChild(timeTd);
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
      root.appendChild(el('div', 'empty-state', 'No companion webhooks or reminders yet. Configure the companion to POST to /hooks/booking-kit and /hooks/reminders.'));
      return;
    }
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
      root.appendChild(row);
    }
  }

  function shortId(value) {
    const text = String(value || '');
    return text.length > 12 ? `${text.slice(0, 8)}…` : text;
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
      if (!silent) button.disabled = false;
    }
  }

  // -------------------------------------------------------------------------------------------
  // Bootstrap
  // -------------------------------------------------------------------------------------------

  async function init() {
    initDateInputs();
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

    $('date-input').addEventListener('change', (event) => {
      state.date = event.target.value || state.date;
      $('confirmation').hidden = true;
      loadAvailability();
    });
    $('duration-group').addEventListener('click', (event) => {
      const button = event.target.closest('button[data-duration]');
      if (!button) return;
      state.duration = Number(button.dataset.duration);
      for (const item of $('duration-group').querySelectorAll('button')) {
        item.classList.toggle('is-active', item === button);
      }
      $('confirmation').hidden = true;
      loadAvailability();
    });
    $('refresh-availability').addEventListener('click', loadAvailability);

    $('checkout-form').addEventListener('submit', submitCheckout);
    for (const trigger of document.querySelectorAll('[data-close-modal]')) {
      trigger.addEventListener('click', closeCheckout);
    }
    document.addEventListener('keydown', (event) => {
      if (event.key === 'Escape' && !$('checkout-modal').hidden) closeCheckout();
    });

    $('confirmation-manage').addEventListener('click', () => {
      const detail = $('confirmation-grid');
      const values = Object.fromEntries(Array.from(detail.querySelectorAll('div')).map((item) => [item.querySelector('dt').textContent, item.querySelector('dd').textContent]));
      $('manage-reference').value = values.Reference || '';
      $('manage-email').value = values.Email || '';
      setView('manage');
      $('manage-form').requestSubmit();
    });
    $('confirmation-new').addEventListener('click', () => {
      $('confirmation').hidden = true;
      window.scrollTo({ top: 0, behavior: 'smooth' });
    });

    $('manage-form').addEventListener('submit', submitManage);

    $('admin-refresh').addEventListener('click', () => loadAdmin());
    $('admin-date').addEventListener('change', (event) => {
      state.adminDate = event.target.value || state.adminDate;
      loadAdmin();
    });
    state.adminTimer = window.setInterval(() => {
      if (state.view === 'admin' && document.visibilityState === 'visible') loadAdmin(true);
    }, 10000);

    try {
      const catalog = await api('GET', '/api/catalog');
      state.catalog = catalog;
      state.adminTokenRequired = Boolean(catalog.admin?.token_required);
      const legend = catalog.durations
        .map((duration) => `${duration.minutes} min: ${formatCents(duration.off_peak_cents)} off-peak / ${formatCents(duration.peak_cents)} peak`)
        .join(' · ');
      $('price-legend').textContent = `${legend} · Peak = weekends & weekdays from 18:00`;
      $('footer-status').textContent = `${catalog.club.name} · ${catalog.club.timezone} · payments: ${catalog.payment.provider}`;
    } catch (error) {
      $('price-legend').textContent = 'Catalog unavailable';
    }
    await loadAvailability();
  }

  document.addEventListener('DOMContentLoaded', init);
})();
