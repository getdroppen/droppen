#!/usr/bin/env bash
# Install Playwright OS deps (`install-deps`) via apt-install.sh (120s timeout
# + one retry after dpkg/mirror recovery), then browsers as the runner user.
set -euo pipefail

[ "$#" -ge 1 ] || { echo "usage: install-playwright.sh <browser>..." >&2; exit 2; }
DIR=$(cd "$(dirname "$0")" && pwd -P)
ROOT=$(cd "$DIR/../.." && pwd -P)
PATH="$PATH:$ROOT/e2e/node_modules/.bin"

bash "$DIR/apt-install.sh" --timeout 120 --run playwright install-deps "$@"
timeout -k 10 120 playwright install "$@"
