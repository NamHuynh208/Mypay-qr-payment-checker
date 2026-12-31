# API and webhooks

## How a payment is confirmed

### While a payment is expected

1. Connect a bank on the dashboard. For VietinBank, BIDV, OCB and Timo, press **Connect** to verify the login.
2. Your backend calls `GET /api/payment-requests/targets` and picks a `gatewayName`.
3. It sends `amount` and `gatewayName` to `POST /api/payment-requests`, stores the returned `id` with the order and shows the `qrUrl` image to the customer.
4. While a request is unpaid, Mypay scans that bank every 5 seconds by default. If the bank keeps failing, the pause grows up to 60 seconds.
5. Your backend reads `GET /api/payment-requests/:id`. The status becomes `success` when a transfer matches all of these:
   - the receiving account,
   - the amount,
   - the transfer description,
   - a time no earlier than two minutes before the request was created. If the bank only gives the date, the whole day counts.

   One transfer pays for one request only.

Every call in steps 2 to 5 needs `Authorization: Bearer <GATEWAY_API_TOKEN>`. Call the API from your backend only and never expose this token to a browser.

Mypay passes every new transaction it finds to the webhook and bot filters, so a notification can belong to a different order.

A request expires after 15 minutes (its status becomes `expired`, which is final). If a bank check is still running then, the request first waits for its result, for up to `PAYMENT_CHECK_TIMEOUT_SEC` (30 seconds by default). A transfer that arrives later still reaches your webhook. Requests live in memory and are lost when Mypay restarts. Mypay keeps 20,000 at most and answers 429 above that, so do not let a robot create orders on your website. Valid amounts are `2,000` to `9,999,999,999,999` VND.

### Continuous polling

By default each gateway also reads its history every `repeat_interval_in_sec` (10 seconds for banks added on the dashboard), so transfers without a payment request are found too. Choose another interval or turn it off in **Settings** on the dashboard, or with `GATEWAY_AUTO_CRON=false`. Banks that need you to log in are left alone until you do.

### When your website cannot reach Mypay

Mypay on your own computer cannot be called by a website on the internet, but it can call the website. So leave out `POST /api/payment-requests`:

1. Your website makes its own code for the order, for example `PAY7K2M9XQAB1`, and stores it with the amount.
2. It shows a QR image with both, using your bank's [BIN](banks.md#supported-gateways) and account number:

   ```text
   https://img.vietqr.io/image/970436-ACCOUNT_NUMBER-compact2.png?amount=50000&addInfo=PAY7K2M9XQAB1
   ```

3. It waits for the [webhook](#webhooks), and finds the order by the code and the amount.

Keep **Scan all the time** on in **Settings**, because Mypay does not know when an order is waiting. The **Webhooks & API** page of the dashboard has a prompt for AI tools that builds all of this with your account filled in.

## VietQR

`qrUrl` is a VietQR Quick Link:

```text
https://img.vietqr.io/image/<BANK_ID>-<ACCOUNT_NO>-qr_only.png
```

The customer must transfer the exact amount with the exact `description`. To check right away, call `POST /api/payment-requests/:id/verify`. These variables limit the total time, the pause and the number of reads of one verification:

```dotenv
PAYMENT_CHECK_TIMEOUT_SEC=30
PAYMENT_CHECK_INTERVAL_SEC=15
PAYMENT_CHECK_MAX_ATTEMPTS=2
```

If the first read finds nothing, Mypay waits and reads again. If the bank itself fails, the request reports that error instead of "not found".

Each `verify` attempt writes a `PaymentCheck` log line with the gateway, the attempt, the number of transactions read and whether one matched. Fast scans only write it when a transfer matches. The line never contains passwords, tokens or transfer descriptions.

## API

These routes need `Authorization: Bearer <GATEWAY_API_TOKEN>` and answer 401 without it. Errors look like `{"message": "..."}`.

### Payments

| Method | Route                              | Purpose                                    |
| ------ | ---------------------------------- | ------------------------------------------ |
| `GET`  | `/payments`                        | Stored payments, 500 at most.              |
| `GET`  | `/api/payment-requests/targets`    | Accounts that can receive money by VietQR. |
| `POST` | `/api/payment-requests`            | Create a payment request.                  |
| `GET`  | `/api/payment-requests/:id`        | Read the status of a request.              |
| `POST` | `/api/payment-requests/:id/verify` | Read the bank history and check a request. |

```bash
curl -X POST http://localhost:3001/api/payment-requests \
  -H "Authorization: Bearer $GATEWAY_API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"amount":50000,"gatewayName":"mb_bank_1"}'
```

### Gateways

Pause the polling of a gateway for a number of seconds:

```bash
curl -H "Authorization: Bearer $GATEWAY_API_TOKEN" \
  'http://localhost:3001/gateways/stop-gate?name=mb_bank_1&time_in_sec=600'
```

This only affects continuous polling; on-demand checks still reach the bank. When the pause ends, polling of that gateway starts even if `GATEWAY_AUTO_CRON=false`. A new pause replaces the running one.

Scan a gateway now:

```bash
curl -X POST -H "Authorization: Bearer $GATEWAY_API_TOKEN" \
  -H 'Content-Type: application/json' -d '{"name":"mb_bank_1"}' \
  http://localhost:3001/gateways/scan
```

It returns `{"payments":[...]}`, 400 without a name, 404 for an unknown gateway, or 429 with `retryAfterSeconds` when called again within 15 seconds, also after an error. It only returns the list: nothing is stored and no webhook is sent.

## Webhooks

![The Webhooks & API page](images/webhooks.png)

Add webhooks on the dashboard or in `config/config.yml`:

```yml
webhooks:
  local_webhook:
    url: 'http://localhost:4000/api/payment/callback'
    token: 'local-webhook-token'
    conditions:
      content_regex: '.*'
      account_regex: '.*'
```

A webhook only receives transactions that match both regexes. With a regex that is not valid, Mypay does not start and names it in the log. Mypay sends this JSON in a `POST` request:

```json
{
  "token": "local-webhook-token",
  "payment": {
    "transaction_id": "mbbank-FT26163080804748",
    "amount": 50000,
    "content": "PAYABC234XYZ",
    "date": "2026-06-12T12:00:00.000Z",
    "gate": "MBBANK",
    "account_receiver": "0123456789"
  }
}
```

Deliveries are stored in `config/mypay.db` and tried again until your server answers with a 2xx status: 9 times within about a day, with pauses that grow from 1 minute to 12 hours. Redirects are not followed, so enter the final address. Use `https://` outside your own network, because the token is part of the request. Check the `token`, and ignore a `transaction_id` you have already handled. If a bank uses a reference again for another transfer, Mypay adds the day and the amount to it (`...#20261225-50000`), so the id stays unique. [AGENTS.md](../AGENTS.md#webhook) lists the full rules for a safe receiver.

### Try webhooks on your own machine

This small Node.js server prints every webhook it receives. It is for local tests only.

```bash
node -e "
const http = require('http');
http.createServer((req, res) => {
  let body = '';
  req.on('data', (data) => body += data);
  req.on('end', () => {
    console.log('WEBHOOK:', body);
    res.writeHead(200);
    res.end('OK');
  });
}).listen(4000, '0.0.0.0', () => console.log('Listening on port 4000'));
"
```

Leave it running and check it from a second terminal:

```bash
curl -i -X POST http://localhost:4000/api/payment/callback \
  -H 'Content-Type: application/json' \
  -d '{"token":"local-webhook-token","payment":{"amount":20000,"content":"PAYTEST"}}'
```

The first terminal prints:

```text
WEBHOOK: {"token":"local-webhook-token","payment":{"amount":20000,"content":"PAYTEST"}}
```

The right webhook URL depends on where each side runs:

| Mypay runs    | Your receiver runs             | URL                                                 |
| ------------- | ------------------------------ | --------------------------------------------------- |
| On the host   | On the host                    | `http://localhost:4000/...`                         |
| In Docker     | On the host                    | `http://host.docker.internal:4000/...`              |
| In Docker     | In the same Compose project    | `http://<service name>:4000/...`                    |

Inside a container, `localhost` is the container itself. The Compose files in this repository already map `host.docker.internal` on Linux. After editing `config/config.yml`, run `docker compose restart app` (Docker) or `./mypay install` (app).

A token needs at least 16 characters; **Generate** on the dashboard makes one. Shorter ones from an older installation keep working, but replace them, because anyone may try tokens at `/api/public/check`. When you move a webhook to another server or port, enter a new token too.

## "I have paid" button

`POST /api/public/check` lets your backend ask whether an order has been paid. Two layers protect it:

- Mypay: `Authorization: Bearer <webhook token>`. The answer only covers transactions that match that webhook's `content_regex` and `account_regex`.
- Cloudflare Access, if you use it: a separate application for `/api/public` with a Service Auth policy and a service token for the merchant (`CF-Access-Client-Id` and `CF-Access-Client-Secret` headers). That token cannot open the dashboard, the admin API or `/mcp`.

```bash
curl -X POST http://localhost:3001/api/public/check \
  -H "Authorization: Bearer $WEBHOOK_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"content":"PAY7K2M9XQAB","amount":50000}'
```

The order code needs at least 6 letters or digits. `DH1234` is not found in `DH12345`, but give all codes the same length anyway, so that no code is part of another one. A transfer that has paid for one code is not counted for another. Mypay looks for it in the normalized description of transfers from the last 24 hours with the exact amount. Results are reused for 10 seconds. After each call Mypay keeps scanning for 5 more minutes (every 5 seconds by default), so a transfer that arrives later still triggers the webhook.

The answer is `{"paid": true, "payment": {...}}` or `{"paid": false, "payment": null}`; 401 for a wrong token, 400 for invalid data, 503 when the bank cannot be read. Behind Cloudflare Access, `scripts/test-public-check.ps1` tries both layers without showing your tokens.
