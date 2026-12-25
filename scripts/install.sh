#!/bin/sh
# curl -fsSL https://github.com/NamHuynh208/mypay/releases/latest/download/install.sh | sh
set -eu

release='https://github.com/NamHuynh208/mypay/releases/latest/download'
dir="${MYPAY_DIR:-$HOME/mypay}"
new_compose="$dir/.docker-compose.yml.new"
payments_file="$dir/.payments.json.tmp"

fail() {
  printf '\nInstallation failed: %s\n' "$1" >&2
  exit 1
}

cleanup() {
  rm -f "$new_compose" "$payments_file"
}

# </dev/null: the script itself arrives on stdin and docker would swallow it
compose() {
  docker compose -f "$dir/docker-compose.yml" "$@" </dev/null
}

main() {
  command -v docker >/dev/null ||
    fail 'Docker is not installed. Get it at https://docs.docker.com/get-docker/ and run this command again.'
  docker info >/dev/null 2>&1 ||
    fail 'Docker is not running, or this account is not allowed to use it.'
  docker compose version >/dev/null 2>&1 ||
    fail 'Docker Compose is missing. See https://docs.docker.com/compose/install/'
  [ ! -e "$dir/Cargo.toml" ] && [ ! -e "$dir/package.json" ] ||
    fail "$dir contains source code. Set MYPAY_DIR to another folder and run this command again."

  mkdir -p "$dir"
  trap cleanup EXIT
  curl -fsSL "$release/docker-compose.yml" -o "$new_compose" ||
    fail 'Could not download docker-compose.yml. Check your network and run this command again.'

  echo 'Downloading Mypay, the first time can take a few minutes...'
  docker compose -f "$new_compose" pull </dev/null ||
    fail 'Could not download Mypay. Check your network and run this command again.'

  # Version 0.1 kept the transactions in Redis.
  if [ -f "$dir/docker-compose.yml" ] && [ ! -e "$dir/config/mypay.db" ] &&
    compose config --services | grep -qx redis; then
    echo 'Moving the transaction history from Redis to the new version...'
    { compose up -d redis && sleep 2 && compose exec -T redis redis-cli --raw get payments >"$payments_file"; } ||
      fail 'Could not read the transaction history from Redis. Your old data is untouched, run this command again.'
    docker compose -f "$new_compose" run --rm -T app mypay import-payments <"$payments_file" ||
      fail 'Could not move the transaction history to the new version. Your old data is untouched, run this command again.'
  fi

  mv -f "$new_compose" "$dir/docker-compose.yml"
  compose up -d --no-build --remove-orphans ||
    fail "Could not start Mypay. If another program uses port 3001, add the line PORT=3002 to $dir/.env and run this command again."

  url="http://$(compose port app 3001)"
  tries=0
  until curl -s -o /dev/null "$url"; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] ||
      fail "Mypay did not start. To see why: docker compose -f \"$dir/docker-compose.yml\" logs --tail 50 app"
    sleep 1
  done

  password=$(compose exec -T app cat config/mypay.env | sed -n 's/^ADMIN_PASSWORD=//p')
  printf '\nMypay is running: %s\n' "$url"
  [ -z "$password" ] || echo "Dashboard password: $password"
  echo "Your data is in $dir. Keep this folder private."
  echo 'To update, run the same command again.'
}

main
