#!/usr/bin/env bash
# Checks and builds the committed code on a VM, then installs it on the server.
# Usage: server/deploy/deploy.sh user@build-vm server
set -euo pipefail
vm="${1:?usage: deploy.sh user@build-vm server}"
host="${2:?usage: deploy.sh user@build-vm server}"
here="$(cd "$(dirname "$0")" && pwd)"
export COORDBOT_BUILD_DIR="${COORDBOT_BUILD_DIR:-coordbot-deploy-build}"

[ -z "$(git -C "$here" status --porcelain -- "$here/.." "$here/../../shared" "$here/../../docs")" ] ||
  { echo "Commit the server's changes first, so the running version has a name." >&2; exit 1; }
version="$(git -C "$here" rev-parse --short=10 HEAD)"
"$here/../check-on-vm.sh" "$vm"

files="$(mktemp -d)"
trap 'rm -rf "$files"' EXIT
cp "$here"/* "$files/"
scp -q "$vm:$COORDBOT_BUILD_DIR/server/target/release/coordbot-server" "$files/"
there="$(ssh "$host" mktemp -d)"
scp -q "$files"/* "$host:$there/"
ssh "$host" "sudo bash $there/install.sh $version; code=\$?; rm -r $there; exit \$code"
