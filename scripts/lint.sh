#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
exec cargo clippy --all-targets -- -D warnings
