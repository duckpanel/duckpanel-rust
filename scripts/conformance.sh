#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
contract=${DUCKPANEL_CONTRACT:-$(./scripts/contract.sh)}

cargo build --release -p conformance-adapter
node "$contract/dist/cli.js" --adapter ./target/release/conformance-adapter
node "$contract/dist/cli.js" --adapter ./target/release/conformance-server-adapter
node "$contract/dist/cli.js" --adapter ./target/release/conformance-bevy-adapter
