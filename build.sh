#!/bin/sh
# Builds the page, then the daemon with the page embedded: target/release/tidepoold
set -eu
cd "$(dirname "$0")"
(cd web && npm ci && npm run build)
cargo build --release
