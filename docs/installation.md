# Installation

## One command (recommended)

You need [Docker Desktop](https://www.docker.com/products/docker-desktop/) (Windows, macOS) or Docker Engine with Compose 2.24 or later (Linux). Start Docker, then run one command.

Windows (PowerShell):

```powershell
irm https://github.com/NamHuynh208/mypay/releases/latest/download/install.ps1 | iex
```

macOS, Linux:

```bash
curl -fsSL https://github.com/NamHuynh208/mypay/releases/latest/download/install.sh | sh
```

The script downloads the latest `docker-compose.yml` into a `mypay` folder in your home directory, pulls the image, starts Mypay, then prints the dashboard address and password. To install somewhere else, set `MYPAY_DIR` first. You can read the scripts before running them: [install.ps1](../scripts/install.ps1), [install.sh](../scripts/install.sh).

## From source

### With Docker

1. Get the source code (**Code → Download ZIP** on GitHub, or `git clone`) and open a terminal in that folder.
2. Run:

   ```bash
   docker compose up -d --build
   ```

   The first build can take several minutes.

3. Read the dashboard password from the `ADMIN_PASSWORD` line:

   ```bash
   docker compose exec app cat config/mypay.env
   ```

4. Open <http://localhost:3001> and log in.

### Building it yourself

To run Mypay without Docker you need:

- Rust stable
- CMake, a C/C++ compiler and `clang` (`libclang`)
- On Windows, also [NASM](https://www.nasm.us/)
- Chrome, Chromium or Edge, if you use MB Bank, ACB or Techcombank

```bash
cp .env.example .env
cargo run --release
```

Open <http://localhost:3001> and log in. The dashboard password is in `config/mypay.env`. For every setting, see [config.example.yml](../config/config.example.yml).

## Data and everyday commands

Run these commands in the folder that contains `docker-compose.yml`. Your data is in `config/` (`config.yml`, `mypay.env`, `mypay.db`) and `.browser-data/`. Keep both private: they hold passwords, transaction history and bank sessions.

| Task                                          | Command                                       |
| --------------------------------------------- | --------------------------------------------- |
| Read the log                                  | `docker compose logs -f app`                  |
| Apply changes made in `config/`               | `docker compose restart app`                  |
| Apply changes made in `.env`                  | `docker compose up -d`                        |
| Stop                                          | `docker compose down`                         |
| Enter an ACB SafeKey (leave: Ctrl+P, Ctrl+Q)  | `docker attach "$(docker compose ps -q app)"` |

After changing the source code, run `docker compose up -d --build` to use it.

## Try it before connecting a bank

1. In `config/mypay.env`, change `SIMULATOR=false` to `SIMULATOR=true`. On Linux the file belongs to root, so use `sudo`.
2. Run `docker compose restart app`.
3. Open **Transactions** on the dashboard and create a fake transaction.

Turn the simulator off again before selling for real.

## Let another machine reach Mypay

Mypay only listens on the machine it runs on. If your website is hosted elsewhere, expose Mypay over HTTPS with Cloudflare Tunnel or a reverse proxy such as Caddy or Nginx. Do not open port 3001 to the internet: the password and tokens would travel over unencrypted HTTP.

For stronger protection, use [Cloudflare Access instead of the password](dashboard.md#cloudflare-access-instead-of-the-password).
