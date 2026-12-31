# Repository guide

The structure of Mypay and the technical rules to know before changing it.

## Runtime

- Language: Rust stable, edition 2021 (`Cargo.toml`).
- HTTP server: Axum (`src/web/`).
- HTTP client with Chrome's TLS fingerprint: `wreq` (`src/http.rs`). Bots use
  `plain_client()` without it, because Discord rejects it.
- Browser automation (MB Bank, ACB, Techcombank): `chromiumoxide` (`src/browser.rs`)
  with an installed Chrome, Chromium or Edge (or `CHROME_PATH`). `turn_off_leak_check()` keeps Google
  Chrome from checking the password: its warning takes every click on the page.
- VCB captcha: `tract-onnx` with the model `assets/vcb_captcha.onnx`, embedded in the binary.
- Storage and queue: SQLite through `rusqlite` (`config/mypay.db`, `src/db.rs`).
- Web assets (`admin-ui/`, `public/`) and `mcp_tools.json` are embedded in the
  binary with `include_str!`.
- Embeddable npm package: `npm/` runs the binary with `mypay embed` (`src/embed.rs`).
- Business settings: `config/config.yml`.
- Environment settings: `.env` and `config/mypay.env`.

## Language

Code, comments, messages and docs are in English, except `README.md`, which is in Vietnamese.
`README.en.md` is the same page in English, and `docs/vi/*.md` are the guides of `docs/*.md` in
Vietnamese, with the same file names and code blocks: change both languages together. The dashboard is written in English and
shown in Vietnamese by default: `public/vi.json` maps each English text (`{}` for a value)
to Vietnamese. Use `t('...')` in scripts and add the translation, `tests/web.rs` fails
without it. Server messages shown on the dashboard go through `translateMessage()`; add
theirs to `vi.json` too, nothing checks those. Vietnamese strings in
`src/gates/` and test data are matched against the banks' own pages and responses.
Do not translate them.

## Commands

Building from source needs Rust stable, CMake, a C/C++ compiler, `clang`
(`libclang`) and, on Windows, NASM (for BoringSSL in `wreq`).

```bash
cp .env.example .env
cargo run
```

Commands of the `mypay` binary:

- `mypay`: run the HTTP server (there is no `serve` command).
- `mypay install` / `mypay uninstall`: keep the server running through systemd, launchd or the
  Task Scheduler (`src/service.rs`), which start the internal command `mypay background`.
- `mypay embed`: JSON-lines engine on stdin/stdout for the `npm/` package.
- `mypay import-payments`: load a JSON list of transactions from stdin into `config/mypay.db`.
- `mypay decrypt-config`: write the secrets in `config.yml` as plain text again (`PaymentConfig::unprotect`).
- `mypay healthcheck`: exit 0 if the server on `PORT` answers `/login`. Docker runs it as root, so
  it must not create files.
- `mypay --version`: print the version.

Checks before finishing a change:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

npm package (build the binary first):

```bash
cd npm && MYPAY_BINARY=../target/debug/mypay node --test
```

## Local environment

With `cargo run`:

```dotenv
PORT=3001
GATEWAY_AUTO_CRON=true
GATEWAY_PRELOGIN=true
PAYMENT_CHECK_TIMEOUT_SEC=30
PAYMENT_CHECK_INTERVAL_SEC=15
PAYMENT_CHECK_MAX_ATTEMPTS=2
```

Order of precedence in `settings::prepare_env` (`src/settings.rs`): existing
environment variables, then `.env`, then `config/mypay.env`. `prepare_env` creates
`config/config.yml` and generates `GATEWAY_API_TOKEN` and `ADMIN_PASSWORD` if they
are missing (except with Cloudflare Access or `ADMIN_AUTH_DISABLED=true`).

## Architecture

### Core and state

- `src/main.rs`: parses the command line, loads `Settings`, starts `App` and the Axum server.
- `src/service.rs`: `mypay install` (as root on Linux only in a folder of root). `stage()` copies
  the new program before anything stops, and `replace()` puts the old one back when the new one
  does not start. `os::installed()` reads which program the system starts: a second folder is
  refused. Also
  `keep_awake()` for `mypay background` (Windows, macOS, off with `KEEP_AWAKE=false`). Part of
  the program, not of the library.
- `src/app.rs`: creates every service and the `Hub`, which connects the `Events` of
  gateways and checkout to `Payments`, `Webhooks`, `Bots` and `Jobs`.
- `src/settings.rs`: reads and validates environment variables (`Settings::from_vars`,
  `Settings::for_embedding`), `prepare_env`.
- `src/payment_config.rs`: reads and writes `config/config.yml` through a temporary file
  and an atomic rename (`write_private`, mode `0600` on Unix). The fields in `SECRETS` are stored as
  `{encrypted: ...}`; add new secret fields there. Older versions refuse that form instead of
  sending it to a bank, so keep it a mapping.
- `src/secrets.rs`: the key of `config.yml` (`KeyPlace`: DPAPI, macOS keychain, or a file) and
  AES-256-GCM (`Vault`). Only `src/main.rs` sets `Settings::config_key`, so tests never touch a real
  key. A key is never replaced. `protect()` runs after a good start, so a failed update can go back.
- `src/db.rs`: opens `config/mypay.db` (mode `0600`, `journal_mode=DELETE`,
  `synchronous=FULL` to be safe on Docker bind mounts).
- `src/error.rs`: `AppError`. Status 500 is always logged internally and only returns
  `"Internal server error"` to the HTTP client.

### Gateways

- `src/gates/mod.rs`: the `Bank` trait, `GateContext` and `create_bank()`.
- `src/gates/config.rs`: the `GateConfig` struct and YAML validation.
- `src/gates/login.rs`: `Owner`, `LoginState`, `LoginChallenge` and `Approval` for banks
  with step-by-step login.
- `src/gates/manager.rs`: `GateManager`, cron, pre-login (`warm_up`), `keep_alive`,
  protection against duplicate scans (`running_scan`), `GateState` and `simulate_payment`.
- `src/gates/simulator.rs`: the in-memory `test_bank` while the simulator is on.
- `src/gates/device.rs`: `DeviceFinder` opens a browser window in which the owner logs in to
  VCB or TPBank and reads the Device ID there. The id never goes to the dashboard:
  `BankInput::device_from_window` holds the id of the window, so two open pages cannot mix them up.
- `src/gates/*`: one implementation per bank, `vcb_crypto.rs`, `vcb_captcha.rs`.

`Bank::history(&mut self, cx: &GateContext)` returns `Result<Vec<Payment>>` with
`Payment` (`src/types.rs`):

```rust
pub struct Payment {
    pub transaction_id: String,
    pub content: String,
    pub amount: i64,
    pub date: DateTime<Utc>,
    pub gate: GateType,
    pub account_receiver: String,
}
```

`GateManager::scan()` keeps one running `Shared` future per gateway, so concurrent
requests never call the bank in parallel. The proxy is read again with
`Proxies::get()` before every operation because its IP address can rotate. A gateway whose
`proxy` is not in `config.yml` fails instead of calling the bank from this address.

A bank that refuses a login must answer with `refused()` (`src/gates/mod.rs`), which makes a
`LoginRefused`. `GateManager` then stops logging in: until the bank is saved again when the
details are wrong (`for_good`), otherwise for `LOGIN_PAUSES`. Never repeat a refused password.
Details that are wrong for good are remembered over a restart as an HMAC (`refused_logins` in
`mypay.db`, `Events::login_refused`).
`Gate::check_ready()` checks this again after waiting for the bank. `start_login()` only stops at
`for_good`: during a pause the owner may try at once. After a failed scan everyone gets the same error for `ERROR_PAUSE`.

A bank that is down says nothing about the session: `http::is_outage()` recognizes it, and
`session_ended()` (`src/gates/mod.rs`) keeps the session for one scan. Where only the owner can log
in, an outage never ends it.

`ScanSettings` (`src/settings.rs`) holds the scan intervals. The environment gives the first
values, `settings.scan` in `config.yml` wins (`PUT /api/admin/settings/scan`), and
`GateManager::set_scan_settings()` applies a change to running loops at once.

### Checkout

- `src/checkout.rs`: creates VietQR requests, fast background scans, matching (`verify`)
  and `find_transfer()` for `POST /api/public/check`.

Checkout requests live in memory, expire after 15 minutes (for good, but a check that is still
running finishes first, `Checkout::expire()`; kept in the map for up to
24 hours) and are lost on restart. While a request is unpaid, `Checkout` scans its
gateway every `ScanSettings::order_interval_in_sec` (default 5 s, backing off to 60 s on
errors) and reports `transfers_seen` so webhooks and bots fire. It stops when nothing
is waiting. `POST /api/public/check` (merchant, webhook token) also keeps this loop
running for 5 more minutes and reuses scan results for up to 10 seconds. Verification
follows `PAYMENT_CHECK_TIMEOUT_SEC`, `PAYMENT_CHECK_INTERVAL_SEC` and
`PAYMENT_CHECK_MAX_ATTEMPTS`. A match needs the receiving account, the amount, the
description (normalized to uppercase ASCII letters and digits) and the time
(`>= created_at - 120s`, or the same day when the bank gives no time). `Db::claim_transfer()`
stores which code each transfer has paid for before anything is confirmed, so it never pays for two,
also after a restart. A shop's own code never
takes a transfer that names a payment request, and `names()` keeps `DH1234` out of `DH12345`.

### Embedded library (`npm/` and `src/embed.rs`)

- `src/embed.rs`: the JSON-lines protocol on stdin/stdout for `mypay embed`.
- `npm/index.js`, `npm/index.d.ts`: the Node.js package (`createMypay()`). It spawns
  `npm/bin/mypay-<platform>-<arch>[.exe]` or `MYPAY_BINARY`. Every method, including
  `stop()`, returns a `Promise`. Read `docs/embedding-nodejs.md` before changing this API.

### Payment events (`Hub`)

The event flow in `src/app.rs`:

```text
GateManager / Checkout
  -> Events::transfers_seen() (Hub)
  -> Payments::add() (one SQLite transaction: store new payments + create a NewJob per webhook and bot)
  -> Jobs::wake()
  -> background workers deliver to webhooks, Telegram, Discord and email
```

`Payments` (`src/payments.rs`) removes duplicates by `transaction_id` in SQLite (the same id
with another amount, or 3 days apart, is another transfer and gets `#<day>-<amount>` added; with
another account and description too, `#<day>-<amount>-<account>`),
`Events::stored()` gives the record as it was stored, which checkout needs for `claim_transfer()`,
deletes transactions older than 180 days and keeps at most the 500 latest in memory.

### Web, admin and MCP

- `src/web/mod.rs`: the router, token and session guards, `check_same_site`,
  `/payments`, `/api/payment-requests/*`, `/gateways/*`, `/api/public/check`,
  `/bot/telegram`, `/demo`, `/admin/queues`.
- `src/web/auth.rs`: `AdminAuth` and `CfAccess`. With both `CF_ACCESS_TEAM_DOMAIN` and
  `CF_ACCESS_AUD`, only Cloudflare Access is used (the `Cf-Access-Jwt-Assertion` JWT is
  verified). Otherwise `ADMIN_PASSWORD` is used (a `mypay_session` cookie signed with HMAC
  for 7 days, or Bearer, limited to 5 wrong attempts per minute). The browser keeps the cookie
  for a year: an expired one still proves an earlier login, and those browsers have their own
  limit, so strangers cannot lock the owner out. A right password of `UNGUESSABLE` length always
  works. `Db::end_session()` remembers sessions that were logged out before they expire.
  `ADMIN_AUTH_DISABLED=true` is for local use only.
- `src/web/admin.rs`: overview, bank CRUD and toggle (answers `400` with a reason for
  invalid settings), interactive login, transactions, simulation.
- `src/web/mcp.rs` and `src/web/mcp_tools.json`: stateless MCP Streamable HTTP at
  `POST /mcp`. `WRITE_TOOLS` need `settings.mcp_write` in
  `config.yml` (`PUT /api/admin/settings/mcp-write`, no MCP tool may change it); results with transfer descriptions go
  through `untrusted()`.
- `public/prefs.js`: language, theme and refresh interval, kept in `localStorage` and applied
  before the page is drawn. The server puts `public/vi.json` in front of it.
- `public/guide/*.svg`: the pictures of the step by step guides in the **Add bank** dialog (`bankGuides` in
  `public/admin.js`), also used by `docs/banks.md`. One sheet per bank, 3 x 2 pictures of 280 x 210, drawn
  with made-up data: no screenshots of a real account.
- `admin-ui/*`, `public/*`: the dashboard, the login page and the queue page
  `/admin/queues` (uses `GET /api/admin/jobs` and `POST /api/admin/jobs/:kind/:id/retry`).
- `site/`: the documentation site. `bash site/build.sh` builds `docs/` with mdBook into `site/out`
  (`/vi/` is the default, `/en/`) and the demo of the dashboard in `/demo/`. New guides go into both `SUMMARY.md` files. The pictures in
  `docs/images/` show the demo page: `name.vi.png` in Vietnamese, `name.png` in English.

The admin supports ACB, MB Bank, TPBank, VCB, Techcombank, VPBank, VietinBank, BIDV,
OCB and Timo (`GateType::is_admin_managed()`). Never return a raw password, `device_id`
or `login_id` to the frontend (only `maskedLoginId`). VCB returns `userAgent` because it
is not a credential.

### Queue, bots and webhooks

- `src/jobs.rs`: the SQLite queue (`jobs`) and workers for `JobKind::Webhook` and
  `JobKind::Bot`. At most 9 attempts in about 22 hours (`PAUSES`). `done` jobs are
  deleted after 72 hours and `failed` jobs after 720 hours. At most 5 deliveries per receiver run
  at once. A job whose webhook or bot is gone fails at once.
- `src/webhooks.rs`: load, save, remove and test webhooks, filter by `Conditions`
  (`fancy_regex` imitates JavaScript's `RegExp(..., 'gmi')`), constant-time token comparison.
  Redirects are never followed, because the body holds the token. New tokens need `MIN_TOKEN`
  characters, and an address on another host or port needs a new token (`same_server()`). When
  editing webhooks and bots, a missing field keeps its value and a blank one is emptied.
- `src/bots/mod.rs`: Telegram (webhook with `SERVICE_DOMAIN`, long polling otherwise), Discord
  webhooks (`chat_chanel_id` is the webhook ID, `token` is the webhook token) and email, edited
  through `/api/admin/bots`. One `Listener` per Telegram token, however many entries use it.
  `start_link()` finds the chat of a new bot from a one-time code (`/api/admin/telegram-link`).
  Commands and reports only cover what the entry reports (`covers()`).
  `discord_text()` escapes what goes to Discord, because strangers write the descriptions.
- `src/bots/text.rs`: message texts, translated through `public/vi.json` like the dashboard.
- `src/bots/mail.rs`: SMTP through `lettre`, always encrypted. A stored password is never sent
  to another server or login than the one it was entered for.
- `Events::gate_failing` fires once per outage from `GateManager::set_failed()`: 6 errors in a
  row, or a login only the owner can do. `gate_recovered` follows from `set_ready()`, after a scan or
  a login by the owner. The errors are counted per gateway name, so saving a bank changes nothing.

### Simulator and integration guide

- `settings.simulator` in `config.yml` (`PUT /api/admin/settings/simulator`) wins over
  `SIMULATOR=true`. It adds the in-memory gateway `test_bank` (`GateType::Test`).
  `GateManager::simulate_payment()` emits fake transactions. `TEST` is rejected in
  `config.yml`, no new bank can be named `test_bank`, and sums leave fake money out.
- `AGENTS.md` is for AI tools that add Mypay to another application. When the API or the
  webhook changes, update it together with `examples/`.

## Bank-specific behavior

### MB Bank (`src/gates/mbbank.rs`)

- Logs in through Chrome/Chromium (`--headless=new`, `src/browser.rs`).
- The captcha comes from the `/getCaptchaImage` response and is solved through
  `CAPTCHA_API_BASE_URL`.
- After login, the history API is called with the session ID and device ID.
- Without a captcha service, MB Bank and ACB work like the interactive banks below:
  `GateManager::needs_owner()` is true, the owner types the captcha and scans never log in.
- When reading the history fails, only the session for the next scan is refreshed. The
  failed request is not retried.

### ACB (`src/gates/acb.rs`)

- Uses the persistent profile `.browser-data/acb-<gateway-name>`.
- Solves the captcha through `CAPTCHA_API_BASE_URL` (at most 3 attempts).
- A new device needs the SafeKey. With a captcha service scans log in by themselves and stop there
  (`DEVICE_ERROR`), so the owner can press "Connect" for ACB in both cases.
- `ACB_MANUAL_LOGIN=true` opens the browser for manual verification.
- After login, the cookies are moved to a `wreq::cookie::Jar`.
- If the history is missing (no `#table1`), it drops the session, logs in again and
  retries exactly once, but never right after a login in the same scan.

### TPBank (`src/gates/tpbank.rs`)

- Logs in and reads the history through the API (`wreq` with Chrome TLS). Needs `device_id`.
- The access token is dropped 10 seconds before it expires.
- If the history answers HTTP 401, it drops the token, logs in again and retries exactly once.
- The time is taken from `transactionDate`, then `valueDate`, then `bookingDate`
  (`types::bank_date`). In every bank a row without a readable date is skipped with an error in
  the log (`types::readable`).
- If TPBank only returns today's date without a time, the scan time is used, so checkout
  does not reject a transfer that just arrived.

### Vietcombank (`src/gates/vcb.rs`, `src/gates/vcb_crypto.rs`, `src/gates/vcb_captcha.rs`)

- Solves the captcha locally with the ONNX model `assets/vcb_captcha.onnx` (`tract-onnx`).
- Requests and responses use AES-CTR + RSA encryption in `vcb_crypto.rs`.
- Needs `device_id`. The same `user_agent` must be used for captcha, login and history.
- `browser()` derives `DT`, `PM` and `OV` from the User-Agent.
- Code `20231` means the browser is not verified or the fingerprint does not match.
- The history covers 30 days at most; asking for more fails with code `030`.
- Do not change the public/private keys or metadata without comparing them with the VCB
  frontend.

### Techcombank (`src/gates/techcombank.rs`)

- Uses the persistent profile `.browser-data/techcombank-<gateway-name>` and keeps the tab
  open between scans so the session approved in the app is not lost.
- With `TECHCOMBANK_HEADLESS=false` and no `login_id`/`password`, it opens a window for the
  owner to log in. With `true` (or on a server) both are required.
- When the API answers `401`, it reloads the dashboard once to refresh the token, without
  entering the password again. `ended` holds the token that was refused, which the page may keep.
- The page logs out after 5 minutes without a hand on it (ng2-idle), whatever is requested, so
  `fetch()` sends it a scroll event. It also loads itself again after a login: `eval_again()`.
- The history stays old until `refresh()` asks the bank to look for new transfers (`REFRESH`), as
  its own page does before it reads.
- The bank ends every session 30 minutes after the login: the last refresh token already expires then. Only a new
  approval helps.

### VPBank (`src/gates/vpbank.rs`)

- Reads the balance-change sharing feed: `login_id` = KeyShare, `password` = PIN.
- Only accepts amounts with an explicit `+`. Do not relax this without a real sample.

### VietinBank, BIDV, OCB, Timo (`GateType::is_interactive()`)

- Only log in when the owner presses "Connect" (`POST /api/admin/banks/:name/login`). Ask
  for a captcha or OTP through `Owner::ask()` and wait for app approval through
  `Owner::approval()`. Background scans must never log in by themselves (except Timo, once
  on 401 with a trusted device).
- `GateManager::keep_alive()` scans every 2 minutes through `scan_gate()`.
- BIDV (`src/gates/bidv.rs`) changes its token after every response, so never call it in
  parallel. The approved device is stored in `.browser-data/bidv-<name>.json`. The captcha
  request must send `Accept: image/*`.
- Timo (`src/gates/timo.rs`): `APP_VERSION` must match the Timo web app, otherwise it
  answers code 6777. The random id of the trusted device is stored in `.browser-data/timo-<name>.json`.

## Configuration invariants

The schema is checked in `GateConfig::parse` (`src/gates/config.rs`) and
`Web::create_bank` (`src/web/admin.rs`).

- Gateway names created in the admin: 3-50 ASCII letters, digits, `_` or `-`.
- `config.yml` uses `#[serde(deny_unknown_fields)]` on `GateConfig`.
- `repeat_interval_in_sec`: 1-120.
- `get_transaction_day_limit`: 1-100, default 14.
- `get_transaction_count_limit`: 1-100, default 100.
- Every bank except `TECHCOMBANK` needs `login_id` and `password`.
- `TPBANK` and `VCBBANK` need `device_id`.
- `user_agent` is at most 500 characters, `account_name` 50 and `bank_id` 20.

When adding a field:

1. Update `GateConfig` (`src/gates/config.rs`), and `BankInput` (`src/web/admin.rs`) if it
   can be edited in the UI.
2. Update `config/config.example.yml` and `docs/banks.md`.
3. Update `npm/index.d.ts` if the embedded version exposes it.
4. If it is sensitive, test that an empty input keeps the old value when editing.

## Adding a gateway

1. Add a variant to `GateType` (`src/types.rs`), with its BIN in `GateType::bank()`.
2. Create a module in `src/gates/` that implements the `Bank` trait.
3. Register it in `create_bank()` (`src/gates/mod.rs`) and add validation to `GateConfig`
   (`src/gates/config.rs`).
4. If the admin manages it, update `admin-ui/admin.html` and `public/admin.js`
   (`bankNames`, `interactiveBanks`, `bankHints`...).
5. Update `npm/index.js` and `npm/index.d.ts` (`GateType`).
6. Write unit tests in `#[cfg(test)] mod tests` for parsing, session expiry and retries.

## Testing guidance

- `tests/golden/*.json` holds HTTP conversations recorded from the old version with
  made-up accounts. `src/gates/golden.rs` replays them to make sure requests and
  `transaction_id` match exactly.
- HTTP tests for the web, admin and MCP are in `tests/web.rs`.
- npm package tests are in `npm/index.test.js`.
- `translateMessage()` of the dashboard is tested in `tests/prefs.test.mjs` (`node --test tests/prefs.test.mjs`).
- Parsers of HTML and API responses need tests for valid responses and for missing data.
- Session expiry needs tests for logging in again and for the retry limit.
- Editing in the admin needs a test that an empty string keeps the old credential. Secrets
  must not leak into JSON responses or error messages (`Debug` is written by hand for
  `GateConfig` and `ProxyConfig`).

## Operational notes

- Never commit `config/config.yml`, `config/mypay.env`, `config/mypay.db` or `.browser-data`.
- Never log passwords, tokens, cookies, SafeKeys, OTPs, the full configuration or URLs that
  contain secrets (use `error.without_uri()` on `wreq` errors). `may_log()` (`src/main.rs`) keeps
  the messages to Chrome out of the log.
- The server listens on `127.0.0.1` unless `MYPAY_HOST` is set (the Docker image sets `0.0.0.0`).
- `scripts/docker-entrypoint.sh` starts the container as root, gives `config/` and `.browser-data/`
  to a normal user and runs Mypay as that user. It sets `CHROME_SANDBOX=false` where Docker does
  not allow the namespaces that Chromium's sandbox needs (`seccomp=unconfined` in the Compose files).
- Payment requests live in memory only. A restart loses the ones still waiting.
- The `PaymentCheck` log line never contains credentials or transfer descriptions.
- `/payments`, `/api/payment-requests*` and `/gateways/*` use `AdminAuth::check_api_token()`
  (Bearer `GATEWAY_API_TOKEN`). Add new routes to the check list in `src/web/mod.rs` and to
  `tests/web.rs`.
- Proxies are loaded once in `App::start`. Changing `proxies` in the YAML needs a restart.
- Adding or editing a gateway in the admin writes the YAML atomically and calls
  `GateManager::apply()` right away, without a restart.
- Avoid unrelated refactoring in the gateways: bank flows change easily and are hard to
  test end to end.

## Project memory guidelines

`memory/` is local only and is never committed.

- Before starting a task, read `memory/activeContext.md` and `memory/progress.md`.
- After finishing a task or changing direction, update both files.
- When the project structure, stack or code conventions change, update `memory/architecture.md`.
