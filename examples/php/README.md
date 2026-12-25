# PHP sample shop

Creates an order, shows the QR code, receives the webhook and marks the order as paid exactly once. Needs PHP 8.1 or later with pdo_sqlite.

1. Turn on the simulator: set `SIMULATOR=true` in Mypay's `config/mypay.env`, then run `docker compose restart app` (Docker) or `./mypay install` (app).
2. On the dashboard, add a webhook with the URL `http://host.docker.internal:4000/api/mypay` and copy its token.
3. Start the shop:

   ```bash
   export MYPAY_URL=http://localhost:3001
   export MYPAY_API_TOKEN=...
   export MYPAY_WEBHOOK_TOKEN=...
   export MYPAY_GATEWAY=test_bank
   php -S 0.0.0.0:4000 index.php
   ```

4. Open <http://localhost:4000> and press the buy button.
5. On the **Transactions** page of the dashboard, create a fake transaction with the same description and 50,000 VND. The order page switches to "Paid" by itself.

On Linux, if the webhook does not arrive, check whether a firewall stops Docker from reaching port 4000.
