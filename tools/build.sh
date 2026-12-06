#!/usr/bin/env bash
# Builds the release app into target/release and the website into
# website/dist.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo build --release -p stem-separator
(cd website && npm ci && npm run build)
