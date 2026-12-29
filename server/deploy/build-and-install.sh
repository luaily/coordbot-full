#!/usr/bin/env bash
# Builds the checked-out version and installs it on this same machine. Also updates it.
# Run it as a normal user who may use sudo: server/deploy/build-and-install.sh
set -euo pipefail
[ "$(id -u)" != 0 ] || { echo "Run it as a normal user. It asks for sudo when it needs it." >&2; exit 1; }
here="$(cd "$(dirname "$0")" && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
command -v cargo >/dev/null || { echo "Install Rust first: https://rustup.rs" >&2; exit 1; }

version="$(git -C "$here" rev-parse --short=10 HEAD)"
[ -z "$(git -C "$here" status --porcelain)" ] || version="$version-changed"
(cd "$here/.." && cargo build --release --locked)

files="$(mktemp -d)"
trap 'rm -r "$files"' EXIT
cp "$here"/* "$here/../target/release/coordbot-server" "$files/"
sudo bash "$files/install.sh" "$version"
