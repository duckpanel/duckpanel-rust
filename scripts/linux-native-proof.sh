#!/bin/sh
# Compile and run the core's native crash and hang tests on aarch64 Linux in a container.
# Not part of the gate. Needs Docker and the official rust image. The network is off inside, the
# tests run as an unprivileged user, and the build output stays inside the container.
set -eu
cd "$(dirname "$0")/.."
image=${DUCKPANEL_LINUX_IMAGE:-rust:1.99.1}
name=${DUCKPANEL_LINUX_CONTAINER:-duckpanel-linux-native-proof}
registry=${CARGO_HOME:-$HOME/.cargo}/registry
cargo fetch --target aarch64-unknown-linux-gnu >/dev/null
contract=${DUCKPANEL_CONTRACT:+-v "$DUCKPANEL_CONTRACT:/contract:ro" -e DUCKPANEL_CONTRACT=/contract}
trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
# shellcheck disable=SC2086
docker run --rm --name "$name" --network none \
  -v "$PWD:/ro:ro" -v "$registry/cache:/host/cache:ro" -v "$registry/index:/host/index:ro" \
  --user 1000:1000 -e HOME=/tmp -e CARGO_HOME=/tmp/cargo -e CARGO_TARGET_DIR=/tmp/target $contract \
  "$image" sh -c '
    mkdir -p "$CARGO_HOME/registry" &&
    cp -R /host/cache /host/index "$CARGO_HOME/registry/" &&
    mkdir /tmp/src && tar -C /ro --exclude=./target -cf - . | tar -C /tmp/src -xf - && cd /tmp/src &&
    cargo test -p duckpanel --offline --no-fail-fast "$@"' sh "$@"
