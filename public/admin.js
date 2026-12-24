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
};
// These banks need their owner at login: captcha, OTP or approval in the app.
const interactiveBanks = ['VIETINBANK', 'BIDV', 'OCB', 'TIMO'];
const bankHints = {
  VPBANK:
    'Trong app VPBank NEO, bật chia sẻ biến động số dư rồi lấy mã chia sẻ và PIN. Không cần mật khẩu ngân hàng.',
  BIDV: 'Tên đăng nhập là số điện thoại. Sau khi lưu, bấm “Kết nối”. Mở app BIDV trên điện thoại sẽ làm phiên này bị thoát.',
  VIETINBANK: 'Sau khi lưu, bấm “Kết nối” để nhập captcha.',
  OCB: 'Sau khi lưu, bấm “Kết nối” để nhập OTP hoặc duyệt trên app OCB OMNI.',
  TIMO: 'Tên đăng nhập là số điện thoại. Sau khi lưu, bấm “Kết nối” để nhập OTP.',
};
const subtitles = {
  overview: 'Theo dõi dòng tiền và hoạt động các tài khoản của bạn',
  banks: 'Quản lý các tài khoản ngân hàng nhận tiền',
  transactions: 'Lịch sử giao dịch tiền vào đã ghi nhận',
  webhooks: 'Gửi thông báo giao dịch tới hệ thống của bạn',
  connect: 'Kết nối Claude và ứng dụng khác với Mypay',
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
    throw new Error(
      'Phiên Cloudflare Access đã hết. Tải lại trang để đăng nhập.',
    );
  }
  if (!response.ok) {
    const message = Array.isArray(data.message)
      ? data.message.join(', ')
      : data.message || 'Yêu cầu thất bại';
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
    ? `${overview.banks.errors} lỗi`
    : 'Đang theo dõi';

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
    ? `${ready} gateway đăng nhập thành công`
    : 'Chưa có gateway nào được bật';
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
    : '<div class="bank-card"><span>Mypay</span><b>•••• •••• ••••</b><span>Chưa có tài khoản</span></div>';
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
    : '<p class="empty">Chưa có giao dịch.</p>';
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
              <label class="switch" title="Bật hoặc tắt gateway">
                <input type="checkbox" data-bank-toggle="${escapeHtml(
                  bank.name,
                )}" ${bank.enabled ? 'checked' : ''}
                  aria-label="Bật gateway ${escapeHtml(bank.name)}" />
                <span></span>
              </label>
            </div>
            <div class="meta">
              <div><span>Số tài khoản</span><strong>${escapeHtml(
                bank.account,
              )}</strong></div>
              <div><span>Chủ tài khoản</span><strong>${escapeHtml(
                bank.accountName || '—',
              )}</strong></div>
              <div><span>Tên đăng nhập</span><strong>${escapeHtml(
                bank.maskedLoginId || '—',
              )}</strong></div>
              <div><span>Bank BIN</span><strong>${escapeHtml(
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
                      )}" type="button">Kết nối</button>`
                    : ''
                }
                <button class="btn ghost small" data-bank-edit="${escapeHtml(
                  bank.name,
                )}" type="button">Sửa</button>
              </div>
              ${
                bank.status.message
                  ? `<p class="item-error">${escapeHtml(
                      bank.status.message,
                    )}</p>`
                  : ''
              }
            </div>
          </article>`,
        )
        .join('')
    : '<article class="card empty-card"><p class="empty">Chưa có ngân hàng. Bấm “Thêm ngân hàng” để bắt đầu.</p></article>';
}

async function toggleBank(input) {
  input.disabled = true;
  try {
    await api(`/banks/${encodeURIComponent(input.dataset.bankToggle)}/toggle`, {
      method: 'PATCH',
      body: JSON.stringify({ enabled: input.checked }),
    });
    showToast(input.checked ? 'Đã bật ngân hàng' : 'Đã tắt ngân hàng');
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
    ? 'Để trống để giữ tên đăng nhập hiện tại'
    : '';
  $('#bank-password').placeholder = bank
    ? 'Để trống để giữ mật khẩu hiện tại'
    : '';
  $('#device-id').placeholder = bank?.deviceIdConfigured
    ? 'Để trống để giữ Device ID hiện tại'
    : '';
  $('#bank-modal-title').textContent = bank
    ? `Sửa ${bankName(bank.type)}`
    : 'Thêm ngân hàng';
  $('#bank-submit-button').textContent = bank
    ? 'Lưu thay đổi'
    : 'Lưu ngân hàng';
  $('#bank-enabled-label').textContent = bank
    ? 'Bật gateway sau khi lưu'
    : 'Bật và đăng nhập ngay sau khi thêm';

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
    ? 'Mã chia sẻ (KeyShare)'
    : 'Tên đăng nhập';
  $('#bank-password-label').textContent = isShare
    ? 'PIN chia sẻ'
    : 'Mật khẩu ngân hàng';
  $('#bank-hint').textContent = bankHints[type] || '';
  $('#bank-hint').classList.toggle('hidden', !bankHints[type]);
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
        ? 'Đã cập nhật, đang đăng nhập lại.'
        : interactiveBanks.includes(payload.type)
        ? 'Đã thêm ngân hàng. Bấm “Kết nối” để đăng nhập.'
        : 'Đã thêm ngân hàng, đang đăng nhập nền.',
    );
  }
});

// ---------- Bank login ----------
let loginBankName = null;
let loginChallengeId = null;

async function openLoginModal(name) {
  loginBankName = name;
  $('#login-modal-title').textContent = `Kết nối ${name}`;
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
      showToast('Đã kết nối ngân hàng');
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
    challenge?.message || (connecting ? 'Đang liên hệ ngân hàng…' : '');
  loginForm.classList.toggle('hidden', !needsCode);
  $('#login-error').textContent = error || '';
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
              <div><span>Regex nội dung</span><strong><code>${escapeHtml(
                webhook.contentRegex,
              )}</code></strong></div>
              <div><span>Regex tài khoản</span><strong><code>${escapeHtml(
                webhook.accountRegex,
              )}</code></strong></div>
              <div class="wide"><span>Token</span><strong>${
                webhook.tokenConfigured ? 'Đã cấu hình (ẩn)' : 'Chưa có'
              }</strong></div>
            </div>
            <div class="item-foot">
              <button class="btn primary small" data-webhook-test="${escapeHtml(
                webhook.name,
              )}" type="button">Gửi thử</button>
              <div class="actions">
                <button class="btn ghost small" data-webhook-edit="${escapeHtml(
                  webhook.name,
                )}" type="button">Sửa</button>
                <button class="btn danger small" data-webhook-delete="${escapeHtml(
                  webhook.name,
                )}" type="button">Xóa</button>
              </div>
            </div>
          </article>`,
        )
        .join('')
    : '<article class="card empty-card"><p class="empty">Chưa có webhook. Bấm “Thêm webhook” để nhận thông báo giao dịch.</p></article>';
}

function openWebhookModal(name) {
  const webhook = name ? webhooks.find((item) => item.name === name) : null;
  editingWebhookName = webhook?.name || null;
  webhookForm.reset();
  $('#webhook-form-error').classList.add('hidden');
  $('#webhook-modal-title').textContent = webhook
    ? `Sửa ${webhook.name}`
    : 'Thêm webhook';
  $('#webhook-name').readOnly = Boolean(webhook);
  $('#webhook-token').required = !webhook;
  $('#webhook-token').placeholder = webhook
    ? 'Để trống để giữ token hiện tại'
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
        ? 'Đã cập nhật webhook'
        : 'Đã thêm webhook. Hãy lưu lại token.',
    );
  }
});

async function testWebhook(button) {
  button.disabled = true;
  button.textContent = 'Đang gửi…';
  try {
    const result = await api(
      `/webhooks/${encodeURIComponent(button.dataset.webhookTest)}/test`,
      {
        method: 'POST',
      },
    );
    showToast(
      result.ok
        ? `Thành công: HTTP ${result.status} (${result.ms} ms)`
        : `Thất bại: ${result.status ? `HTTP ${result.status}` : result.error}`,
      4000,
    );
  } catch (error) {
    showToast(error.message);
  } finally {
    button.disabled = false;
    button.textContent = 'Gửi thử';
  }
}

async function deleteWebhook(name) {
  if (
    !window.confirm(`Xóa webhook "${name}"? Thao tác này không hoàn tác được.`)
  )
    return;
  try {
    await api(`/webhooks/${encodeURIComponent(name)}`, { method: 'DELETE' });
    showToast('Đã xóa webhook');
    await refreshAll();
  } catch (error) {
    showToast(error.message);
  }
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
  window.scrollTo({ top: 0 });
}

async function loadIdentity() {
  try {
    const { user } = await api('/me');
    const name = user.includes('@') ? user.split('@')[0] : user;
    $('#greeting').textContent = `Xin chào, ${name}!`;
    $('#profile-name').textContent = name;
    $('#profile-email').textContent = user;
    $('#avatar').textContent = name.charAt(0);
    $('#avatar').title = user;
    $('#profile-avatar').textContent = name.charAt(0);
  } catch (error) {
    showToast(error.message);
  }
}

function renderConnectInfo() {
  const url = `${location.origin}/mcp`;
  $('#mcp-url').textContent = url;
  $('#mcp-command').textContent = [
    `claude mcp add --transport http mypay ${url} \\`,
    '  --header "CF-Access-Client-Id: <client-id>" \\',
    '  --header "CF-Access-Client-Secret: <client-secret>"',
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
    ready: 'Sẵn sàng',
    connecting: 'Đang đăng nhập',
    scanning: 'Đang kiểm tra',
    error: 'Có lỗi',
    disabled: 'Đã tắt',
    idle: 'Chờ đăng nhập',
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
  return `${new Intl.NumberFormat('vi-VN').format(Number(value) || 0)}đ`;
}

function formatDate(value) {
  return new Intl.DateTimeFormat('vi-VN', {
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

renderConnectInfo();
loadIdentity();
refreshAll();
