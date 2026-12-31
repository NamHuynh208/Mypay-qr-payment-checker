# Configuration

On its first run, Mypay creates `config/mypay.env` with the dashboard password, the API token and the simulator switch. Most people only edit this file and run `docker compose restart app` (Docker) or `./mypay install` (app).

Order of precedence: existing environment variables, then `.env`, then `config/mypay.env`. Put other variables in a `.env` file in the `mypay` folder, then run `docker compose up -d` (Docker) or `./mypay install` (app).

Banks, webhooks, bots and proxies are configured in `config/config.yml` or on the dashboard. See [Banks](banks.md), [API and webhooks](api.md#webhooks) and [Notifications](bots.md).

| Variable                         | Default             | Meaning |
| -------------------------------- | ------------------- | ------- |
| `PORT`                           | `3001`              | HTTP port of Mypay. |
| `MYPAY_HOST`                     | `127.0.0.1`         | IPv4 address to listen on. `0.0.0.0` lets other machines connect without encryption, so keep the default unless a proxy on another machine needs it. The Docker image sets `0.0.0.0` and `docker-compose.yml` limits it to this machine. |
| `GATEWAY_API_TOKEN`              | Generated           | Token of at least 32 characters for `/payments`, `/api/payment-requests` and `/gateways/*`. |
| `ADMIN_PASSWORD`                 | Generated           | Dashboard password, at least 12 characters. Ignored when Cloudflare Access is configured. |
| `SIMULATOR`                      | `false`             | `true` adds the fake bank `test_bank`. Never turn it on when selling for real. The switch in **Settings** on the dashboard wins over it. |
| `KEEP_AWAKE`                     | `true`              | Windows and macOS after `mypay install`: keep the computer from going to sleep by itself. |
| `GATEWAY_PRELOGIN`               | `true`              | Log in to the banks when Mypay starts. |
| `GATEWAY_AUTO_CRON`              | `true`              | Poll the transaction history all the time, not only when a payment is expected. **Settings** on the dashboard wins over it. |
| `PAYMENT_FAST_SCAN_INTERVAL_SEC` | `5`                 | While a payment request is unpaid and has not expired (15 minutes), scan its gateway every N seconds, from 3 to 60. `0` turns this off. **Settings** on the dashboard wins over it. |
| `PAYMENT_CHECK_TIMEOUT_SEC`      | `30`                | Total time allowed for one verification. |
| `PAYMENT_CHECK_INTERVAL_SEC`     | `15`                | Time given to each check, including the pause before the next one. |
| `PAYMENT_CHECK_MAX_ATTEMPTS`     | `2`                 | Maximum number of history reads in one verification. |
| `CAPTCHA_API_BASE_URL`           | Not set             | Base URL of the captcha service for MB Bank and ACB (`POST {url}/resolver`). Without it, you type the captcha on the dashboard. With Docker, set `CAPTCHA_API_BASE_URL_DOCKER` in `.env` instead; for a service on the same machine use `http://host.docker.internal:<port>`. Vietcombank captchas are read locally. |
| `CHROME_PATH`                    | Detected            | Path to Chrome, Chromium or Edge for MB Bank, ACB and Techcombank. |
| `CHROME_SANDBOX`                 | `true`              | `false` starts Chromium on Linux without its sandbox. The Docker image sets this by itself where the sandbox is not possible. |
| `TECHCOMBANK_HEADLESS`           | `false`             | `true` hides the Techcombank browser (Docker sets `true`). `false` opens a browser window and only works outside Docker. |
| `TECHCOMBANK_LOGIN_TIMEOUT_MS`   | `300000`            | How long to wait for you to approve the Techcombank login, in milliseconds. The bank itself ends the request after about 2 minutes. |
| `ACB_MANUAL_LOGIN`               | `false`             | Open the ACB browser for manual verification. Needs a display and only works outside Docker. |
| `SERVICE_DOMAIN`                 | Not set             | HTTPS domain that Telegram calls. Without it, bots use polling. |
| `PAYMENT_CONFIG_PATH`            | `config/config.yml` | Path of the YAML settings file. `mypay.db` and `mypay.env` are stored in the same folder. |
| `MYPAY_KEY_FILE`                 | Depends on the system | File with the key for the [encrypted passwords](installation.md#encrypted-passwords). Mypay creates it if it is missing. |
| `CF_ACCESS_TEAM_DOMAIN`          | Empty               | Cloudflare Access team domain, for example `your-team.cloudflareaccess.com`. |
| `CF_ACCESS_AUD`                  | Empty               | Application Audience (AUD) tag of the Access application. |
| `ADMIN_AUTH_DISABLED`            | `false`             | `true` removes the dashboard login. For local use only, never on a public server. The dashboard then only opens at `localhost`, an IP address, `SERVICE_DOMAIN` or a name in `ADMIN_ALLOWED_HOSTS`. |
| `ADMIN_ALLOWED_HOSTS`            | Empty               | Names of your home network that may open the dashboard while `ADMIN_AUTH_DISABLED=true`, separated by commas, for example `my-pc,nas.lan`. A leading dot allows every name with that ending (`.local`). |

Since 0.2, transactions and the delivery queue are stored in `config/mypay.db` (SQLite). Mypay ignores `REDIS_HOST`, `REDIS_PORT`, `REDIS_PASSWORD`, `DISABLE_SYNC_REDIS` and `VCB_SIDECAR_URL` if they are still in an old `.env`.
