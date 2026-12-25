# Changelog

This file follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org).

## [Unreleased]

Will be released as 0.2.0.

### Added

- `/admin/queues`, a built-in page for webhook and bot deliveries with a **Send again** button.
- A **Settings** page on the dashboard: Vietnamese or English, light or dark mode, automatic refresh, and how often the banks are scanned. Scan settings apply without a restart.
- Program files for Linux, macOS and Windows, so Docker is optional. The one-command installer asks which one you want.
- `mypay install` keeps Mypay running: it starts with the computer and again after a crash, on Windows, macOS and Linux, without administrator rights. `mypay uninstall` turns that off. The Docker version is always on too.

### Changed

- Mypay is now a single Rust program (`mypay`). The server no longer needs Node.js, Redis or `vcb-sidecar`.
- Outside Docker, Mypay uses port 3001 instead of 3000 and only accepts connections from the same machine, unless `MYPAY_HOST` says otherwise.
- Transactions and the delivery queue are stored in SQLite (`config/mypay.db`) instead of Redis.
- Vietcombank captchas are read by a bundled ONNX model, and requests use Chrome's TLS fingerprint, with `proxy` support.
- MB Bank, ACB and Techcombank use the Chrome, Chromium or Edge already on the machine (or `CHROME_PATH`) instead of Playwright.
- Invalid bank settings on the dashboard answer `400` with a reason instead of `500`.
- Every method of the embedded `createMypay()` returns a `Promise`, including `stop()`. Vietcombank no longer needs `solveCaptcha`.
- API messages, logs and documentation are in English. The dashboard stays in Vietnamese by default and can be switched to English.

### Removed

- Redis, BullMQ, Bull Board, `vcb-sidecar`, Playwright and `docker-compose.dev.yml`.
- The variables `DISABLE_SYNC_REDIS`, `REDIS_HOST`, `REDIS_PORT`, `REDIS_PASSWORD` and `VCB_SIDECAR_URL` are ignored.

### Upgrading

- Move your transactions from Redis to `config/mypay.db`. The one-command installer does it for you. See [From 0.1 to 0.2](docs/upgrading.md#from-01-to-02).
- If you embed Mypay in Node.js, add `await` to every call. See [the embedding guide](docs/embedding-nodejs.md#from-01-to-02).
- If your code compares the text of error messages, use the HTTP status instead, because the messages are now in English.

## 0.1.0 (never published)

The first version, written in NestJS.

- One-command installation, and automatic creation of `config.yml`, the dashboard password and the API token.
- Password login, with Cloudflare Access as an option.
- `SIMULATOR=true` with the fake bank `test_bank`.
- Embeddable `createMypay()` for Node.js.
- Sample shops for Express, Next.js and PHP, and `AGENTS.md` for AI tools.

[Unreleased]: https://github.com/NamHuynh208/mypay/commits/main
