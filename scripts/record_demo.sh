#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [[ ! -f certs/localtest.me.pem || ! -f certs/rootCA.pem ]]; then
  echo "[record_demo] Generating local TLS certs..."
  ./scripts/setup-certs.sh
fi

echo "[record_demo] Ensuring workspace binaries are up to date..."
if [[ -d /Library/Developer/CommandLineTools ]]; then
  DEVELOPER_DIR=/Library/Developer/CommandLineTools cargo build --workspace
else
  cargo build --workspace
fi

exec node scripts/record_demo.mjs
