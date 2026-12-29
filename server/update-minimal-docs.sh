#!/usr/bin/env bash
# Copies coordbot minimal's docs here, because the website shows them too.
# Edit them in minimal's repository, never here.
# Usage: server/update-minimal-docs.sh path/to/ClaudeCoordbot
set -euo pipefail
from="${1:?usage: server/update-minimal-docs.sh path/to/ClaudeCoordbot}/docs"
[ -s "$from/README.md" ] || { echo "No docs in $from" >&2; exit 1; }
rsync -a --delete --include='*.md' --exclude='*' "$from/" "$(dirname "$0")/web/minimal-docs/"
