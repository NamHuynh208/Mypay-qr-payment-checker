# Dashboard and MCP

## Logging in

By default the dashboard uses the password `ADMIN_PASSWORD` from `config/mypay.env`. A session lasts 7 days, and changing the password logs everyone out. After 5 wrong passwords within a minute, everyone has to wait one minute.

### Cloudflare Access instead of the password

When both `CF_ACCESS_TEAM_DOMAIN` and `CF_ACCESS_AUD` are set, the password is turned off. Every request to `/`, `/api/admin/*`, `/mcp` and `/admin/queues` must carry a valid `Cf-Access-Jwt-Assertion` header. Mypay checks the signature, issuer, audience and expiry itself, so reaching the port directly still gives 401.

1. In Zero Trust, open **Access → Applications → Add → Self-hosted** and enter Mypay's domain.
2. Add an `Allow` policy for your email address, and a `Service Auth` policy if you use MCP or the API.
3. Copy the **Application Audience (AUD) Tag** into `CF_ACCESS_AUD` and the team domain into `CF_ACCESS_TEAM_DOMAIN`.

## What the dashboard does

- Shows 30 days of cash flow, the status of each gateway and the latest transactions.
- Adds, edits, turns on and turns off bank gateways, including `device_id` for TPBank and Vietcombank and `user_agent` for Vietcombank.
- Guides you through captcha, OTP and app approval for VietinBank, BIDV, OCB and Timo.
- Searches and filters the 500 latest transactions.
- Adds, edits, deletes and tests webhooks. A stored webhook token is never sent back to the browser; leave the field empty while editing to keep it.

Gateway states are `idle`, `connecting`, `ready`, `scanning`, `error` and `disabled`. Open `/demo` to look around with sample data.

## Simulator

`SIMULATOR=true` adds a fake bank named `test_bank` and a form on the **Transactions** page that creates fake incoming transfers. Webhooks and matching work as usual, and the QR code is an image that cannot be scanned. Turn it off before selling for real, because anyone who can open the dashboard can create fake transactions.

## Delivery queue

`/admin/queues` lists every webhook and bot delivery. Filter by status (**All**, **Failed**, **Waiting**, **Sent**) and press **Send again** on a failed one. It uses the same login as the dashboard.

## MCP server

`POST /mcp` is a stateless MCP Streamable HTTP endpoint with the same login as the dashboard. With the password:

```bash
claude mcp add --transport http mypay http://localhost:3001/mcp \
  --header "Authorization: Bearer <ADMIN_PASSWORD>"
```

With Cloudflare Access, the client sends an Access service token:

```bash
claude mcp add --transport http mypay https://<domain>/mcp \
  --header "CF-Access-Client-Id: <client-id>" \
  --header "CF-Access-Client-Secret: <client-secret>"
```

On Windows, `scripts/add-mcp.ps1` does this for you and asks for the secret in a hidden prompt.

| Tools | |
| ----- | --- |
| Read  | `get_overview`, `list_banks`, `list_transactions`, `list_webhooks`, `get_payment_request` |
| Write | `create_payment_request`, `verify_payment_request`, `create_webhook`, `update_webhook`, `delete_webhook`, `test_webhook`, `set_bank_enabled`, `scan_gateway` |
| Simulator only | `simulate_payment` |

There is deliberately no tool for adding a bank, so bank passwords never pass through an AI. Add banks on the dashboard.
