#!/usr/bin/env bash
# Runs on the server, as root, started by deploy.sh: installs one version and goes back to the
# previous one, with its data, if the new one doesn't answer.
# Usage: install.sh <version>   (next to coordbot-server and the unit files)
set -euo pipefail
version="${1:?version}"
[[ "$version" =~ ^[0-9a-z-]{4,40}$ ]] || { echo "bad version name" >&2; exit 1; }
from="$(cd "$(dirname "$0")" && pwd)"
base=/opt/coordbot
data=/var/lib/coordbot
db="$data/coordbot.db"
saved="$data/before-deploy"
as_coordbot() { runuser -u coordbot -- "$@"; }

getent passwd coordbot >/dev/null ||
  useradd --system --user-group --no-create-home --home-dir "$data" --shell /usr/sbin/nologin coordbot
install -d -m 0755 "$base" "$base/releases" "$base/releases/$version"
install -d -m 0750 -o root -g coordbot /etc/coordbot
install -d -m 0700 -o coordbot -g coordbot "$data" "$data/backups"
[ -e /etc/coordbot/server.env ] || install -m 0640 -o root -g coordbot "$from/server.env" /etc/coordbot/server.env
install -m 0755 "$from/coordbot-server" "$base/releases/$version/coordbot-server"
install -m 0755 "$from/coordbot-secrets" /usr/local/sbin/coordbot-secrets
install -m 0644 "$from"/coordbot*.service "$from"/coordbot*.timer /etc/systemd/system/
systemctl daemon-reload

port="$(sed -n 's/^COORDBOT_LISTEN=.*:\([0-9]*\)$/\1/p' /etc/coordbot/server.env)"
answers() {
  for _ in $(seq 20); do
    [ "$(curl -fsS -m 2 "http://127.0.0.1:${port:-8787}/healthz" 2>/dev/null)" = ok ] && return 0
    sleep 0.5
  done
  return 1
}

before="$(readlink "$base/current" || true)"
go_back() { # whatever went wrong after the server was stopped
  trap - EXIT
  echo "coordbot $version could not be installed. The server's last messages:" >&2
  journalctl -u coordbot -n 15 --no-pager -o cat >&2
  systemctl stop coordbot || true
  if [ -z "$before" ]; then
    echo "There is no earlier version to go back to." >&2
    exit 1
  fi
  ln -sfn "$before" "$base/current"
  if [ -n "$switched" ] && [ -n "$copy" ]; then
    rm -f "$db-wal" "$db-shm"
    as_coordbot cp "$copy" "$db"
  fi
  systemctl start coordbot || true
  if answers; then
    echo "Went back to $(basename "$before")." >&2
  else
    echo "The earlier version doesn't answer either." >&2
  fi
  exit 1
}
copy=""
switched=""
trap go_back EXIT
systemctl stop coordbot 2>/dev/null || true
if [ -e "$db" ]; then
  # In its own folder, so deployments don't push out the daily copies.
  install -d -m 0700 -o coordbot -g coordbot "$saved"
  rm -f "$saved"/*.db
  copy="$(as_coordbot env COORDBOT_DB="$db" "$before/coordbot-server" backup "$saved")"
fi
switched=yes
ln -sfn "$base/releases/$version" "$base/current"
systemctl enable -q coordbot coordbot-backup.timer coordbot-tunnel
systemctl start coordbot coordbot-backup.timer
answers || exit 1
trap - EXIT

# Keep the running version and the two before it.
# shellcheck disable=SC2012 # the names are our own
ls -1dt "$base"/releases/* | { grep -vxF "$base/releases/$version" || true; } | tail -n +3 | xargs -r rm -r --
echo "coordbot $version is running."
