#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

DUCKPANEL_CONTRACT=${DUCKPANEL_CONTRACT:-$(./scripts/contract.sh)}
DUCKPANEL_CONTRACT=$(cd "$DUCKPANEL_CONTRACT" && pwd)
export DUCKPANEL_CONTRACT
./scripts/format-check.sh
./scripts/lint.sh
./scripts/test.sh
./scripts/audit.sh
./scripts/conformance.sh
(cd crates/tauri-plugin-duckpanel/guest-js && env -u npm_config_allow_scripts npm ci && npx tsc --noEmit && npm run build && npx vitest run && npm audit --audit-level=critical)
