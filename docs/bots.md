# Telegram and Discord bots

After changing `bots` in `config/config.yml`, run `docker compose restart app` (Docker) or `./mypay install` (app).

## Telegram

```yml
bots:
  telegram_payment:
    type: 'TELEGRAM'
    token: 'BOT_TOKEN'
    chat_chanel_id: 'CHAT_ID'
    conditions:
      content_regex: '.*'
      account_regex: '.*'
    admin_ids:
      - 'TELEGRAM_USER_ID'
```

The field really is spelled `chat_chanel_id`; it is kept for existing settings files.

Commands:

- `/chatid`: show the chat ID.
- `/userid`: show the user ID.
- `/stopCron`: pause polling of every gateway for 5 minutes.
- `/stopCron 10`: pause polling for 10 minutes, 60 at most.
- `/startCron`: resume polling.

`/stopCron` and `/startCron` only work for users listed in `admin_ids`. When the pause ends, polling starts even if `GATEWAY_AUTO_CRON=false`.

Without `SERVICE_DOMAIN`, the bot uses Telegram polling. With it, Mypay registers this webhook:

```text
https://<SERVICE_DOMAIN>/bot/<BOT_TOKEN>
```

The domain needs valid HTTPS and must point to Mypay.

## Discord

Create a Discord webhook and split its URL:

```text
https://discord.com/api/webhooks/<WEBHOOK_ID>/<WEBHOOK_TOKEN>
```

```yml
bots:
  discord_payment:
    type: 'DISCORD'
    chat_chanel_id: 'WEBHOOK_ID'
    token: 'WEBHOOK_TOKEN'
    conditions:
      content_regex: '.*'
      account_regex: '.*'
```
