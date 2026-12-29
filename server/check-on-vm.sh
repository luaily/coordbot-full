#!/usr/bin/env bash
# Copy the server to a Linux x86_64 VM, then check, test and build it there.
# Rust is never built on the Mac or on the production server.
# Usage: server/check-on-vm.sh user@host
set -euo pipefail

host="${1:?usage: server/check-on-vm.sh user@host}"
root="$(cd "$(dirname "$0")/.." && pwd)"
dir="${COORDBOT_BUILD_DIR:-coordbot-build}" # in the VM user's home folder

ssh "$host" "mkdir -p $dir/server/target"
rsync -a --delete --exclude target "$root/server" "$root/shared" "$root/docs" "$host:$dir/"
# Lint, tests and the release build run side by side (lint has its own folder, so none of them wait).
ssh "$host" "cd $dir/server && bash -s" <<'REMOTE'
source ~/.cargo/env 2>/dev/null || PATH="$HOME/.cargo/bin:$PATH"
cargo fmt --check && cargo fetch --quiet || exit 1
cargo clippy --quiet -j 2 --target-dir target/lint --all-targets -- -D warnings >target/lint.log 2>&1 & lint=$!
cargo test --quiet -j 2 >target/test.log 2>&1 & test=$!
cargo build --quiet -j 2 --release >target/release.log 2>&1 & release=$!
failed=0
wait $lint || failed=1
wait $test || failed=1
wait $release || failed=1
cat target/lint.log target/test.log target/release.log
exit $failed
REMOTE
rsync -a "$host:$dir/server/Cargo.lock" "$root/server/Cargo.lock"
echo "Built: $host:$dir/server/target/release/coordbot-server"
