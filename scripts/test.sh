#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo test
exec cargo test -p bevy_duckpanel --features screenshot
