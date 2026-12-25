translatePage();
const $ = (selector) => document.querySelector(selector);
const STATES = {
  waiting: [t('Waiting'), 'connecting'],
  failed: [t('Failed'), 'error'],
  done: [t('Sent'), 'ready'],
};
const formatDate = new Intl.DateTimeFormat(dateLocale, {
  dateStyle: 'short',
  timeStyle: 'medium',
});
const formatMoney = new Intl.NumberFormat(numberLocale);
let jobs = [];

async function api(path, options) {
  const response = await fetch(`/api/admin/jobs${path}`, options);
  if (response.status === 401) location.assign('/');
  const data = await response.json().catch(() => ({}));
  if (!response.ok) {
    throw new Error(translateMessage(data.message) || `HTTP ${response.status}`);
  }
  return data;
}

async function run(action) {
  const error = $('#error');
  error.classList.add('hidden');
  try {
    await action();
  } catch (reason) {
    error.textContent = reason.message;
    error.classList.remove('hidden');
  }
}

async function load() {
  jobs = await api('');
  render();
}

function render() {
  const state = $('#state').value;
  const shown = jobs.filter((job) => !state || job.state === state);
  $('#empty').classList.toggle('hidden', shown.length > 0);
  $('#jobs').replaceChildren(...shown.map(row));
}

function row(job) {
  const line = document.createElement('tr');
  // Contents and errors come from outside: always text, never HTML.
  const cell = (text, className = '') => {
    const element = line.insertCell();
    element.textContent = text;
    element.className = className;
    return element;
  };
  cell(formatDate.format(new Date(job.updatedAt)));
  cell(`${job.kind === 'bot' ? 'Bot' : 'Webhook'} ${job.target}`);
  cell(job.payment.content, 'content');
  cell(`+${formatMoney.format(job.payment.amount)} ₫`, 'right');
  const [label, style] = STATES[job.state];
  const status = document.createElement('span');
  status.className = `status ${style}`;
  status.textContent = label;
  cell('').append(status);
  cell(translateMessage(job.error) || '', 'content');

  const actions = cell('');
  if (job.state !== 'done' && job.error) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'btn ghost small';
    button.textContent = t('Send again');
    button.addEventListener('click', () => {
      button.disabled = true;
      run(async () => {
        await api(`/${job.kind}/${encodeURIComponent(job.id)}/retry`, {
          method: 'POST',
        });
        await load();
      }).finally(() => (button.disabled = false));
    });
    actions.append(button);
  }
  return line;
}

$('#state').addEventListener('change', render);
$('#refresh').addEventListener('click', () => run(load));
run(load);
