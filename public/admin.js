translatePage();
const apiBase = '/api/admin';
const $ = (selector) => document.querySelector(selector);
const bankModal = $('#bank-modal');
const bankForm = $('#bank-form');
const loginModal = $('#login-modal');
const loginForm = $('#login-form');
const webhookModal = $('#webhook-modal');
const webhookForm = $('#webhook-form');
const defaultVcbUserAgent =
  'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/147.0.7727.56 Safari/537.36';
const bankNames = {
  VCBBANK: ['Vietcombank', 'VCB'],
  MBBANK: ['MB Bank', 'MB'],
  ACBBANK: ['ACB', 'ACB'],
  TPBANK: ['TPBank', 'TP'],
  TECHCOMBANK: ['Techcombank', 'TCB'],
  VPBANK: ['VPBank', 'VPB'],
  VIETINBANK: ['VietinBank', 'CTG'],
  BIDV: ['BIDV', 'BIDV'],
  OCB: ['OCB', 'OCB'],
  TIMO: ['Timo', 'Timo'],
  TEST: [t('Simulated'), 'TEST'],
};
// These banks need their owner at login: captcha, OTP or approval in the app.
const interactiveBanks = ['VIETINBANK', 'BIDV', 'OCB', 'TIMO'];
const bankHints = {
  VPBANK:
    t('In the VPBank NEO app, turn on balance-change sharing and get the share code and PIN. No bank password needed.'),
  BIDV: t('The username is your phone number. After saving, press “Connect”. Opening the BIDV app on your phone ends this session.'),
  VIETINBANK: t('After saving, press “Connect” to enter the captcha.'),
  OCB: t('After saving, press “Connect” to enter the OTP or approve in the OCB OMNI app.'),
  TIMO: t('The username is your phone number. After saving, press “Connect” to enter the OTP.'),
};
// How to read the id of a browser the bank already trusts.
const deviceHelp = {
  TPBANK: {
    steps: [
      t('Log in to https://ebank.tpb.vn/retail/vX/ in your browser.'),
      t('Press F12 and open the Console tab.'),
      t('Paste the command below, press Enter and copy the result (without the quotes).'),
    ],
    script: 'localStorage.deviceId',
  },
  VCBBANK: {
    steps: [
      t('Log in to https://vcbdigibank.vietcombank.com.vn/auth and choose to save the browser when asked.'),
      t('On that same page, press F12 and open the Console tab.'),
      t('Paste the command below, press Enter and copy the code it shows.'),
      t('The User-Agent must come from that same browser: run navigator.userAgent to get it.'),
    ],
    script: `(async () => {
  let vcbRequire;
  window.webpackChunkremotes_authentication.push([
    [Date.now()],
    {},
    (require) => {
      vcbRequire = require;
    },
  ]);
  await Promise.all([vcbRequire.e(4742), vcbRequire.e(5540)]);
  const fingerprint = await vcbRequire(65540).load({ monitoring: false });
  const { visitorId } = await fingerprint.get({});
  prompt('VCB device_id - copy this text', visitorId);
})().catch(console.error);`,
  },
};
const subtitles = {
  overview: t('Follow your cash flow and the activity of your accounts'),
  banks: t('Manage the bank accounts that receive money'),
  transactions: t('History of recorded incoming transactions'),
  webhooks: t('Send transaction notifications to your own system'),
  connect: t('Connect Claude and other apps to Mypay'),
  settings: t('Language, appearance and how often banks are scanned'),
};

let banks = [];
let webhooks = [];
let allTransactions = [];
let editingBankName = null;
let editingWebhookName = null;
let searchTimer;

async function api(path, options = {}) {
  const response = await fetch(`${apiBase}${path}`, {
    headers: { 'Content-Type': 'application/json' },
    credentials: 'same-origin',
    ...options,
  });
  const data = await response.json().catch(() => ({}));
  if (response.status === 401) {
    throw new Error(t('Your session has expired. Reload the page to log in.'));
  }
  if (!response.ok) {
    const message = Array.isArray(data.message)
      ? data.message.join(', ')
      : translateMessage(data.message) || t('Request failed');
    throw new Error(message);
  }
  return data;
}

async function refreshAll() {
  const button = $('#refresh-button');
  button.classList.add('spinning');
  try {
    let overview;
    [overview, banks, webhooks, allTransactions] = await Promise.all([
      api('/overview'),
      api('/banks'),
      api('/webhooks'),
      api('/transactions?limit=500'),
    ]);
    renderOverview(overview);
    renderBanks();
    renderWebhooks();
    if (currentPage() === 'transactions') await loadTransactions();
  } catch (error) {
    showToast(error.message);
  } finally {
    button.classList.remove('spinning');
  }
}

// ---------- Overview ----------
function dailyTotals(days) {
  const totals = Array.from({ length: days }, () => ({ amount: 0, count: 0 }));
  const start = startOfDay(new Date());
  start.setDate(start.getDate() - (days - 1));
  for (const payment of allTransactions) {
    const index = Math.floor(
      (startOfDay(new Date(payment.date)) - start) / 86400000,
    );
    if (index >= 0 && index < days) {
      totals[index].amount += Number(payment.amount) || 0;
      totals[index].count += 1;
    }
  }
  return totals;
}

function renderOverview(overview) {
  const month = dailyTotals(30);
  const monthAmount = month.reduce((sum, day) => sum + day.amount, 0);
  const monthCount = month.reduce((sum, day) => sum + day.count, 0);

  $('#stat-today-amount').textContent = formatMoney(
    overview.transactions.todayAmount,
  );
  $('#stat-today-count').textContent = overview.transactions.today;
  $(
    '#stat-ready',
  ).textContent = `${overview.banks.ready}/${overview.banks.enabled}`;
  $('#stat-month').textContent = formatMoney(monthAmount);
  $('#flow-count').textContent = monthCount;
  $('#flow-avg').textContent = formatMoney(Math.round(monthAmount / 30));
  $('#flow-status').textContent = overview.banks.errors
    ? t('{} failed', overview.banks.errors)
    : t('Watching');
  $('#flow-status').classList.toggle('is-error', overview.banks.errors > 0);

  renderMiniBars(month.slice(-7).map((day) => day.amount));
  renderSpark(month.slice(-14).map((day) => day.count));
  renderFlowChart(month.map((day) => day.amount));
  renderGauge(overview.banks);

  $('#count-banks').textContent = overview.banks.total;
  $('#count-webhooks').textContent = webhooks.length;
  $('#count-tx').textContent = overview.transactions.total;
  renderCardStack();
  renderRecent(overview.recentTransactions);
}

function renderMiniBars(values) {
  const max = Math.max(...values, 1);
  $('#mini-bars').innerHTML = values
    .map((value) => {
      const height = Math.max(10, Math.round((value / max) * 100));
      return `<span class="${
        value ? '' : 'dim'
      }" style="height:${height}%"></span>`;
    })
    .join('');
}

function renderSpark(values) {
  const points = scalePoints(values, 80, 32, 4);
  $('#spark').innerHTML = `<path d="${smoothPath(points)}" />`;
}

function renderFlowChart(values) {
  const points = scalePoints(values, 600, 150, 14);
  const line = smoothPath(points);
  $('#flow-chart').innerHTML = `
    <defs>
      <linearGradient id="flow-gradient" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0" stop-color="#8aa595" stop-opacity="0.25" />
        <stop offset="1" stop-color="#8aa595" stop-opacity="0" />
      </linearGradient>
    </defs>
    <path class="area" d="${line} L600 150 L0 150 Z" />
    <path class="line" d="${line}" />`;
}

function renderGauge({ enabled, ready, total }) {
  const percent = enabled ? Math.round((ready / enabled) * 100) : 0;
  $('#gauge-enabled').textContent = `${enabled}/${total}`;
  $('#gauge-caption').textContent = enabled
    ? t('{} gateways logged in', ready)
    : t('No gateway is turned on');
  $('#gauge-value').textContent = `${percent}%`;
  $('#gauge-fill').style.strokeDasharray = `${percent} 100`;
}

function renderCardStack() {
  const cards = banks.slice(0, 3);
  $('#card-stack').innerHTML = cards.length
    ? cards
        .map(
          (bank) => `
          <div class="bank-card">
            <span>${escapeHtml(bankName(bank.type))}</span>
            <b>${escapeHtml(groupDigits(bank.account))}</b>
            <span>${escapeHtml(bank.accountName || bank.name)}</span>
          </div>`,
        )
        .join('')
    : `<div class="bank-card"><span>Mypay</span><b>•••• •••• ••••</b><span>${t('No account yet')}</span></div>`;
}

function renderRecent(payments) {
  $('#recent-list').innerHTML = payments.length
    ? payments
        .slice(0, 4)
        .map(
          (payment) => `
          <div class="recent-item">
            <div>
              <strong title="${escapeHtml(payment.content)}">${escapeHtml(
                payment.content || payment.transaction_id,
              )}</strong>
              <small>${formatDate(payment.date)}</small>
            </div>
            <span class="amount-pill">+${formatMoney(payment.amount)}</span>
          </div>`,
        )
        .join('')
    : `<p class="empty">${t('No transactions yet.')}</p>`;
}

// ---------- Banks ----------
function renderBanks() {
  const grid = $('#banks-grid');
  grid.innerHTML = banks.length
    ? banks
        .map(
          (bank) => `
          <article class="card">
            <div class="item-head">
              <div class="item-title">
                <span class="bank-badge">${bankShortName(bank.type)}</span>
                <div>
                  <h3>${escapeHtml(bankName(bank.type))}</h3>
                  <p>${escapeHtml(bank.name)}</p>
                </div>
              </div>
              <label class="switch" title="${t('Turn the gateway on or off')}">
                <input type="checkbox" data-bank-toggle="${escapeHtml(
                  bank.name,
                )}" ${bank.enabled ? 'checked' : ''}
                  aria-label="${t('Turn on gateway {}', escapeHtml(bank.name))}" />
                <span></span>
              </label>
            </div>
            <div class="meta">
              <div><span>${t('Account number')}</span><strong>${escapeHtml(
                bank.account,
              )}</strong></div>
              <div><span>${t('Account holder')}</span><strong>${escapeHtml(
                bank.accountName || '—',
              )}</strong></div>
              <div><span>${t('Username')}</span><strong>${escapeHtml(
                bank.maskedLoginId || '—',
              )}</strong></div>
              <div><span>${t('Bank BIN')}</span><strong>${escapeHtml(
                bank.bankId || '—',
              )}</strong></div>
            </div>
            <div class="item-foot">
              ${statusBadge(bank.status)}
              <div class="actions">
                ${
                  bank.enabled && interactiveBanks.includes(bank.type)
                    ? `<button class="btn primary small" data-bank-login="${escapeHtml(
                        bank.name,
                      )}" type="button">${t('Connect')}</button>`
                    : ''
                }
                <button class="btn ghost small" data-bank-edit="${escapeHtml(
                  bank.name,
                )}" type="button">${t('Edit')}</button>
              </div>
              ${
                bank.status.message
                  ? `<p class="item-error">${escapeHtml(
                      translateMessage(bank.status.message),
                    )}</p>`
                  : ''
              }
            </div>
          </article>`,
        )
        .join('')
    : `<article class="card empty-card"><p class="empty">${t('No banks yet. Press “Add bank” to start.')}</p></article>`;
}

async function toggleBank(input) {
  input.disabled = true;
  try {
    await api(`/banks/${encodeURIComponent(input.dataset.bankToggle)}/toggle`, {
      method: 'PATCH',
      body: JSON.stringify({ enabled: input.checked }),
    });
    showToast(input.checked ? t('Bank turned on') : t('Bank turned off'));
    await refreshAll();
  } catch (error) {
    input.checked = !input.checked;
    showToast(error.message);
  } finally {
    input.disabled = false;
  }
}

function openBankModal(name) {
  const bank = name ? banks.find((item) => item.name === name) : null;
  editingBankName = bank?.name || null;
  bankForm.reset();
  $('#bank-form-error').classList.add('hidden');
  $('#bank-name').readOnly = Boolean(bank);
  $('#bank-login-id').placeholder = bank
    ? t('Leave empty to keep the current username')
    : '';
  $('#bank-password').placeholder = bank
    ? t('Leave empty to keep the current password')
    : '';
  $('#device-id').placeholder = bank?.deviceIdConfigured
    ? t('Leave empty to keep the current Device ID')
    : '';
  $('#bank-modal-title').textContent = bank
    ? t('Edit {}', bankName(bank.type))
    : t('Add bank');
  $('#bank-submit-button').textContent = bank
    ? t('Save changes')
    : t('Save bank');
  $('#bank-enabled-label').textContent = bank
    ? t('Turn the gateway on after saving')
    : t('Turn on and log in right after adding');

  if (bank) {
    bankForm.elements.name.value = bank.name;
    bankForm.elements.type.value = bank.type;
    bankForm.elements.account.value = bank.account;
    bankForm.elements.accountName.value = bank.accountName || '';
    bankForm.elements.bankId.value = bank.bankId || '';
    bankForm.elements.userAgent.value = bank.userAgent || '';
    bankForm.elements.enabled.checked = bank.enabled;
  }
  updateBankFields(!bank);
  bankModal.classList.remove('hidden');
  (bank ? bankForm.elements.account : bankForm.elements.name).focus();
}

function updateBankFields(setDefaultBankId = true) {
  const type = $('#bank-type').value;
  const defaults = {
    MBBANK: '970422',
    ACBBANK: '970416',
    TPBANK: '970423',
    VCBBANK: '970436',
    TECHCOMBANK: '970407',
    VPBANK: '970432',
    VIETINBANK: '970415',
    BIDV: '970418',
    OCB: '970448',
    TIMO: '963388',
  };
  if (setDefaultBankId) $('#bank-id').value = defaults[type];
  const requiresDevice = type === 'TPBANK' || type === 'VCBBANK';
  const isShare = type === 'VPBANK';
  $('#bank-login-id-label').textContent = isShare
    ? t('Share code (KeyShare)')
    : t('Username');
  $('#bank-password-label').textContent = isShare
    ? t('Sharing PIN')
    : t('Bank password');
  $('#bank-hint').textContent = bankHints[type] || '';
  $('#bank-hint').classList.toggle('hidden', !bankHints[type]);
  const help = deviceHelp[type];
  $('#device-help').classList.toggle('hidden', !help);
  if (help) {
    $('#device-steps').innerHTML = help.steps
      .map((step) => `<li>${escapeHtml(step)}</li>`)
      .join('');
    $('#device-script').textContent = help.script;
  }
  const requiresUserAgent = type === 'VCBBANK';
  const requiresCredentials = type !== 'TECHCOMBANK';
  $('#bank-login-id').required = requiresCredentials && !editingBankName;
  $('#bank-password').required = requiresCredentials && !editingBankName;
  $('#device-id-field').classList.toggle('hidden', !requiresDevice);
  $('#device-id').required = requiresDevice && !editingBankName;
  $('#user-agent-field').classList.toggle('hidden', !requiresUserAgent);
  const userAgent = $('#bank-user-agent');
  userAgent.required = requiresUserAgent;
  if (requiresUserAgent && !userAgent.value.trim())
    userAgent.value = defaultVcbUserAgent;
}

bankForm.addEventListener('submit', async (event) => {
  event.preventDefault();
  const formData = new FormData(bankForm);
  const payload = Object.fromEntries(
    [
      'name',
      'type',
      'loginId',
      'password',
      'account',
      'accountName',
      'bankId',
      'deviceId',
      'userAgent',
    ].map((key) => [key, formData.get(key)]),
  );
  payload.enabled = formData.get('enabled') === 'on';
  const wasEditing = Boolean(editingBankName);
  await submitForm(bankForm, '#bank-form-error', () =>
    api(
      wasEditing ? `/banks/${encodeURIComponent(editingBankName)}` : '/banks',
      {
        method: wasEditing ? 'PATCH' : 'POST',
        body: JSON.stringify(payload),
      },
    ),
  );
  if (bankModal.classList.contains('hidden')) {
    showToast(
      wasEditing
        ? t('Updated, logging in again.')
        : interactiveBanks.includes(payload.type)
        ? t('Bank added. Press “Connect” to log in.')
        : t('Bank added, logging in in the background.'),
    );
  }
});

// ---------- Bank login ----------
let loginBankName = null;
let loginChallengeId = null;

async function openLoginModal(name) {
  loginBankName = name;
  $('#login-modal-title').textContent = t('Connect {}', name);
  showLoginState({ connecting: true });
  loginModal.classList.remove('hidden');
  await pollLogin(name, 'POST');
}

async function pollLogin(name, method = 'GET') {
  try {
    const state = await api(`/banks/${encodeURIComponent(name)}/login`, {
      method,
    });
    // The modal may have been closed or reopened for another bank meanwhile.
    if (loginBankName !== name) return;
    if (state.connected) {
      closeModals();
      showToast(t('Bank connected'));
      await refreshAll();
      return;
    }
    showLoginState(state);
    if (state.connecting)
      setTimeout(() => {
        if (loginBankName === name) pollLogin(name);
      }, 1500);
    else await refreshAll();
  } catch (error) {
    if (loginBankName === name) showLoginState({ error: error.message });
  }
}

function showLoginState({ connecting, challenge, error }) {
  const needsCode = Boolean(challenge) && challenge.kind !== 'approve';
  $('#login-message').textContent =
    translateMessage(challenge?.message) ||
    (connecting ? t('Contacting the bank…') : '');
  loginForm.classList.toggle('hidden', !needsCode);
  $('#login-error').textContent = translateMessage(error) || '';
  $('#login-error').classList.toggle('hidden', !error);
  // Polling must not wipe a code that is being typed.
  if (loginChallengeId === (challenge?.id || null)) return;
  loginChallengeId = challenge?.id || null;
  loginForm.reset();
  const image = $('#login-image');
  image.classList.toggle('hidden', !challenge?.image);
  if (challenge?.image) image.src = challenge.image;
  if (needsCode) $('#login-value').focus();
}

loginForm.addEventListener('submit', async (event) => {
  event.preventDefault();
  const submit = loginForm.querySelector('button[type="submit"]');
  submit.disabled = true;
  try {
    await api(`/banks/${encodeURIComponent(loginBankName)}/login/answer`, {
      method: 'POST',
      body: JSON.stringify({
        id: loginChallengeId,
        value: $('#login-value').value.trim(),
      }),
    });
  } catch (error) {
    showToast(error.message);
  } finally {
    submit.disabled = false;
  }
});

// ---------- Transactions ----------
async function loadTransactions() {
  const query = $('#transaction-search').value.trim();
  const gate = $('#transaction-bank-filter').value;
  const params = new URLSearchParams({ limit: '500' });
  if (query) params.set('query', query);
  if (gate) params.set('gate', gate);
  try {
    const transactions = await api(`/transactions?${params}`);
    $('#transactions-body').innerHTML = transactions
      .map(
        (payment) => `
        <tr>
          <td>${formatDate(payment.date)}</td>
          <td><span class="status ready">${escapeHtml(
            bankName(payment.gate),
          )}</span></td>
          <td class="content">${escapeHtml(payment.content)}</td>
          <td>${escapeHtml(payment.account_receiver)}</td>
          <td>${escapeHtml(payment.transaction_id)}</td>
          <td class="right">+${formatMoney(payment.amount)}</td>
        </tr>`,
      )
      .join('');
    $('#transactions-empty').classList.toggle(
      'hidden',
      transactions.length > 0,
    );
  } catch (error) {
    showToast(error.message);
  }
}

// ---------- Webhooks ----------
function renderWebhooks() {
  $('#webhooks-grid').innerHTML = webhooks.length
    ? webhooks
        .map(
          (webhook) => `
          <article class="card">
            <div class="item-head">
              <div class="item-title">
                <span class="bank-badge">
                  <svg viewBox="0 0 24 24" width="20" height="20"><path d="M10 14a4 4 0 0 1 0-5.7l2.6-2.6a4 4 0 0 1 5.7 5.7l-1.3 1.3" /><path d="M14 10a4 4 0 0 1 0 5.7l-2.6 2.6a4 4 0 0 1-5.7-5.7l1.3-1.3" /></svg>
                </span>
                <div>
                  <h3>${escapeHtml(webhook.name)}</h3>
                  <p title="${escapeHtml(webhook.url)}">${escapeHtml(
                    webhook.url,
                  )}</p>
                </div>
              </div>
            </div>
            <div class="meta">
              <div><span>${t('Description regex')}</span><strong><code>${escapeHtml(
                webhook.contentRegex,
              )}</code></strong></div>
              <div><span>${t('Account regex')}</span><strong><code>${escapeHtml(
                webhook.accountRegex,
              )}</code></strong></div>
              <div class="wide"><span>${t('Token')}</span><strong>${
                webhook.tokenConfigured ? t('Set (hidden)') : t('Not set')
              }</strong></div>
            </div>
            <div class="item-foot">
              <button class="btn primary small" data-webhook-test="${escapeHtml(
                webhook.name,
              )}" type="button">${t('Send test')}</button>
              <div class="actions">
                <button class="btn ghost small" data-webhook-edit="${escapeHtml(
                  webhook.name,
                )}" type="button">${t('Edit')}</button>
                <button class="btn danger small" data-webhook-delete="${escapeHtml(
                  webhook.name,
                )}" type="button">${t('Delete')}</button>
              </div>
            </div>
          </article>`,
        )
        .join('')
    : `<article class="card empty-card"><p class="empty">${t('No webhooks yet. Press “Add webhook” to be notified about transactions.')}</p></article>`;
}

function openWebhookModal(name) {
  const webhook = name ? webhooks.find((item) => item.name === name) : null;
  editingWebhookName = webhook?.name || null;
  webhookForm.reset();
  $('#webhook-form-error').classList.add('hidden');
  $('#webhook-modal-title').textContent = webhook
    ? t('Edit {}', webhook.name)
    : t('Add webhook');
  $('#webhook-name').readOnly = Boolean(webhook);
  $('#webhook-token').required = !webhook;
  $('#webhook-token').placeholder = webhook
    ? t('Leave empty to keep the current token')
    : '';
  if (webhook) {
    webhookForm.elements.name.value = webhook.name;
    webhookForm.elements.url.value = webhook.url;
    webhookForm.elements.contentRegex.value = webhook.contentRegex;
    webhookForm.elements.accountRegex.value = webhook.accountRegex;
  } else {
    generateToken();
  }
  webhookModal.classList.remove('hidden');
  (webhook ? webhookForm.elements.url : webhookForm.elements.name).focus();
}

function generateToken() {
  const bytes = crypto.getRandomValues(new Uint8Array(24));
  $('#webhook-token').value = Array.from(bytes, (byte) =>
    byte.toString(16).padStart(2, '0'),
  ).join('');
}

webhookForm.addEventListener('submit', async (event) => {
  event.preventDefault();
  const payload = Object.fromEntries(new FormData(webhookForm));
  const wasEditing = Boolean(editingWebhookName);
  await submitForm(webhookForm, '#webhook-form-error', () =>
    api(
      wasEditing
        ? `/webhooks/${encodeURIComponent(editingWebhookName)}`
        : '/webhooks',
      {
        method: wasEditing ? 'PATCH' : 'POST',
        body: JSON.stringify(payload),
      },
    ),
  );
  if (webhookModal.classList.contains('hidden')) {
    showToast(
      wasEditing
        ? t('Webhook updated')
        : t('Webhook added. Remember to save the token.'),
    );
  }
});

async function testWebhook(button) {
  button.disabled = true;
  button.textContent = t('Sending…');
  try {
    const result = await api(
      `/webhooks/${encodeURIComponent(button.dataset.webhookTest)}/test`,
      {
        method: 'POST',
      },
    );
    showToast(
      result.ok
        ? t('Success: HTTP {} ({} ms)', result.status, result.ms)
        : t(
            'Failed: {}',
            result.status
              ? `HTTP ${result.status}`
              : translateMessage(result.error),
          ),
      4000,
    );
  } catch (error) {
    showToast(error.message);
  } finally {
    button.disabled = false;
    button.textContent = t('Send test');
  }
}

async function deleteWebhook(name) {
  if (
    !window.confirm(t('Delete webhook "{}"? This cannot be undone.', name))
  )
    return;
  try {
    await api(`/webhooks/${encodeURIComponent(name)}`, { method: 'DELETE' });
    showToast(t('Webhook deleted'));
    await refreshAll();
  } catch (error) {
    showToast(error.message);
  }
}

// ---------- Settings ----------
const settingsForm = $('#settings-form');
const intervalText = (seconds) => {
  if (seconds === 60) return t('Every minute');
  return seconds % 60
    ? t('Every {} seconds', seconds)
    : t('Every {} minutes', seconds / 60);
};

/** Fills a select, keeping a value set by hand in .env or config.yml. */
function setIntervals(select, seconds, value, first = []) {
  const all = [...new Set(value ? [...seconds, value] : seconds)];
  select.replaceChildren(
    ...first,
    ...all.sort((a, b) => a - b).map((item) => new Option(intervalText(item), item)),
  );
  select.value = value ?? '';
}

function renderSettings({ version, scan }) {
  $('#about-version').textContent = version;
  const { order_interval_in_sec, continuous, continuous_interval_in_sec } = scan;
  setIntervals(
    settingsForm.elements.order,
    [3, 5, 10, 15, 30, 60],
    order_interval_in_sec,
    order_interval_in_sec ? [] : [new Option(t('Off'), 0)],
  );
  if (!order_interval_in_sec) settingsForm.elements.order.value = '0';
  settingsForm.elements.continuous.checked = continuous;
  setIntervals(
    settingsForm.elements.continuousInterval,
    [10, 30, 60, 120, 300, 600, 1800],
    continuous_interval_in_sec,
    [new Option(t('As set for each bank'), '')],
  );
  updateSettingsFields();
  // Only now does the form hold what the server has.
  settingsForm.querySelector('button[type="submit"]').disabled = false;
}

function updateSettingsFields() {
  settingsForm.elements.continuousInterval.disabled =
    !settingsForm.elements.continuous.checked;
}

async function loadSettings() {
  try {
    renderSettings(await api('/settings'));
  } catch (error) {
    showToast(error.message);
  }
}

settingsForm.elements.continuous.addEventListener('change', updateSettingsFields);
settingsForm.addEventListener('submit', async (event) => {
  event.preventDefault();
  const { order, continuous, continuousInterval } = settingsForm.elements;
  const submit = settingsForm.querySelector('button[type="submit"]');
  submit.disabled = true;
  try {
    renderSettings(
      await api('/settings/scan', {
        method: 'PUT',
        body: JSON.stringify({
          order_interval_in_sec: Number(order.value),
          continuous: continuous.checked,
          continuous_interval_in_sec: Number(continuousInterval.value) || null,
        }),
      }),
    );
    showToast(t('Settings saved'));
  } catch (error) {
    showToast(error.message);
  } finally {
    submit.disabled = false;
  }
});

document.querySelectorAll('[data-pref]').forEach((input) => {
  const key = input.dataset.pref;
  if (input.type === 'radio') input.checked = input.value === prefs.get(key);
  else {
    setIntervals(input, [15, 30, 60, 300], undefined, [new Option(t('Off'), 0)]);
    input.value = prefs.get(key);
  }
  input.addEventListener('change', () => {
    prefs.set(key, input.value);
    if (key === 'theme') applyTheme();
    if (key === 'refresh') scheduleRefresh();
    if (key === 'lang') {
      // Come back to this page in the new language.
      location.hash = 'settings';
      location.reload();
    }
  });
});

let refreshTimer;
function scheduleRefresh() {
  clearInterval(refreshTimer);
  const seconds = Number(prefs.get('refresh'));
  if (!seconds) return;
  refreshTimer = setInterval(() => {
    // Not while nobody looks, under an open form, or under the keyboard focus.
    const busy = document.querySelector(
      '.modal-backdrop:not(.hidden), .list-grid :focus-visible',
    );
    if (!document.hidden && !busy) refreshAll();
  }, seconds * 1000);
}

// ---------- Shared ----------
async function submitForm(form, errorSelector, request) {
  const errorElement = $(errorSelector);
  const submit = form.querySelector('button[type="submit"]');
  errorElement.classList.add('hidden');
  submit.disabled = true;
  try {
    await request();
    closeModals();
    await refreshAll();
  } catch (error) {
    errorElement.textContent = error.message;
    errorElement.classList.remove('hidden');
  } finally {
    submit.disabled = false;
  }
}

function closeModals() {
  bankModal.classList.add('hidden');
  webhookModal.classList.add('hidden');
  loginModal.classList.add('hidden');
  loginBankName = null;
  editingBankName = null;
  editingWebhookName = null;
}

function currentPage() {
  return (
    document.querySelector('.rail-item.active')?.dataset.page || 'overview'
  );
}

function setPage(page) {
  document.querySelectorAll('.rail-item[data-page]').forEach((item) => {
    item.classList.toggle('active', item.dataset.page === page);
  });
  document.querySelectorAll('.page').forEach((section) => {
    section.classList.toggle('active', section.id === `page-${page}`);
  });
  $('#page-subtitle').textContent = subtitles[page];
  if (page === 'transactions') loadTransactions();
  if (page === 'settings') loadSettings();
  window.scrollTo({ top: 0 });
}

async function loadIdentity() {
  try {
    const { user, passwordLogin, simulator } = await api('/me');
    renderConnectInfo(passwordLogin);
    $('#simulator-banner').classList.toggle('hidden', !simulator);
    $('#simulator-form').classList.toggle('hidden', !simulator);
    $('#about-simulator').textContent = simulator ? t('On') : t('Off');
    const name = user.includes('@') ? user.split('@')[0] : user;
    $('#greeting').textContent = t('Hello, {}!', name);
    $('#profile-name').textContent = name;
    $('#profile-email').textContent = user;
    $('#avatar').textContent = name.charAt(0);
    $('#avatar').title = user;
    $('#profile-avatar').textContent = name.charAt(0);
  } catch (error) {
    showToast(error.message);
  }
}

function renderConnectInfo(passwordLogin) {
  const url = `${location.origin}/mcp`;
  $('#mcp-url').textContent = url;
  if (passwordLogin) {
    $('#mcp-help').textContent =
      t('Clients send the dashboard password (ADMIN_PASSWORD) in a header. With Claude Code:');
  }
  const headers = passwordLogin
    ? ['  --header "Authorization: Bearer <ADMIN_PASSWORD>"']
    : [
        '  --header "CF-Access-Client-Id: <client-id>" \\',
        '  --header "CF-Access-Client-Secret: <client-secret>"',
      ];
  $('#mcp-command').textContent = [
    `claude mcp add --transport http mypay ${url} \\`,
    ...headers,
  ].join('\n');
}

document.addEventListener('click', (event) => {
  const target = event.target.closest('button, [data-close-modal]');
  if (!target) return;
  const { dataset } = target;
  if (dataset.page) setPage(dataset.page);
  else if (dataset.openPage) setPage(dataset.openPage);
  else if (dataset.action === 'add-bank') openBankModal();
  else if (dataset.bankEdit) openBankModal(dataset.bankEdit);
  else if (dataset.bankLogin) openLoginModal(dataset.bankLogin);
  else if (dataset.webhookEdit) openWebhookModal(dataset.webhookEdit);
  else if (dataset.webhookTest) testWebhook(target);
  else if (dataset.webhookDelete) deleteWebhook(dataset.webhookDelete);
  else if ('closeModal' in dataset) closeModals();
});

document.addEventListener('change', (event) => {
  if (event.target.dataset.bankToggle) toggleBank(event.target);
});

[bankModal, webhookModal, loginModal].forEach((modal) =>
  modal.addEventListener('click', (event) => {
    if (event.target === modal) closeModals();
  }),
);
document.addEventListener('keydown', (event) => {
  if (event.key === 'Escape') closeModals();
});

$('#simulator-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const form = event.target;
  try {
    await api('/simulate', {
      method: 'POST',
      body: JSON.stringify(Object.fromEntries(new FormData(form))),
    });
    form.reset();
    showToast(t('Fake transaction created'));
    await refreshAll();
  } catch (error) {
    showToast(error.message);
  }
});
$('#device-copy').addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText($('#device-script').textContent);
    showToast(t('Command copied'));
  } catch {
    showToast(t('Could not copy, select the command and press Ctrl+C'));
  }
});
$('#add-webhook-button').addEventListener('click', () => openWebhookModal());
$('#webhook-token-generate').addEventListener('click', generateToken);
$('#refresh-button').addEventListener('click', refreshAll);
$('#bank-type').addEventListener('change', () => updateBankFields(true));
$('#transaction-bank-filter').addEventListener('change', loadTransactions);
$('#transaction-search').addEventListener('input', () => {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(loadTransactions, 250);
});
$('#search-form').addEventListener('submit', (event) => {
  event.preventDefault();
  $('#transaction-search').value = $('#global-search').value;
  setPage('transactions');
});

// ---------- Helpers ----------
function scalePoints(values, width, height, pad) {
  const max = Math.max(...values, 1);
  const step = values.length > 1 ? width / (values.length - 1) : width;
  return values.map((value, index) => [
    index * step,
    height - pad - (value / max) * (height - pad * 2),
  ]);
}

// Catmull-Rom spline through the points, as cubic Bézier segments.
function smoothPath(points) {
  if (!points.length) return '';
  let path = `M${points[0][0]} ${points[0][1]}`;
  for (let i = 0; i < points.length - 1; i += 1) {
    const [p0, p1, p2, p3] = [
      points[i - 1] || points[i],
      points[i],
      points[i + 1],
      points[i + 2] || points[i + 1],
    ];
    const c1 = [p1[0] + (p2[0] - p0[0]) / 6, p1[1] + (p2[1] - p0[1]) / 6];
    const c2 = [p2[0] - (p3[0] - p1[0]) / 6, p2[1] - (p3[1] - p1[1]) / 6];
    path += ` C${c1[0]} ${c1[1]} ${c2[0]} ${c2[1]} ${p2[0]} ${p2[1]}`;
  }
  return path;
}

function startOfDay(date) {
  const copy = new Date(date);
  copy.setHours(0, 0, 0, 0);
  return copy;
}

function statusBadge(status) {
  const labels = {
    ready: t('Ready'),
    connecting: t('Logging in'),
    scanning: t('Checking'),
    error: t('Error'),
    disabled: t('Off'),
    idle: t('Waiting for login'),
  };
  return `<span class="status ${escapeHtml(status.state)}">${escapeHtml(
    labels[status.state] || status.state,
  )}</span>`;
}

function bankName(type) {
  return bankNames[type]?.[0] || type;
}

function bankShortName(type) {
  return bankNames[type]?.[1] || '?';
}

function groupDigits(value) {
  return String(value || '')
    .replace(/(.{4})/g, '$1 ')
    .trim();
}

function formatMoney(value) {
  return `${new Intl.NumberFormat(numberLocale).format(Number(value) || 0)} ₫`;
}

function formatDate(value) {
  return new Intl.DateTimeFormat(dateLocale, {
    dateStyle: 'short',
    timeStyle: 'short',
  }).format(new Date(value));
}

function escapeHtml(value) {
  return String(value ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#039;');
}

let toastTimer;
function showToast(message, duration = 2600) {
  const toast = $('#toast');
  toast.textContent = message;
  toast.classList.remove('hidden');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => toast.classList.add('hidden'), duration);
}

loadIdentity();
refreshAll();
scheduleRefresh();
if (location.hash === '#settings') {
  history.replaceState(null, '', location.pathname);
  setPage('settings');
}
