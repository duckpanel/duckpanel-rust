#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo clippy --all-targets -- -D warnings
exec cargo clippy -p bevy_duckpanel --all-targets --features screenshot -- -D warnings
