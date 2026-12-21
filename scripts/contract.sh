#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

tag=$(cat CONTRACT_VERSION)
dir=".cache/sdk-contract-$tag"
if [[ ! -d "$dir/.git" ]]; then
  echo "Fetching duckpanel contract $tag" >&2
  git clone --depth 1 --branch "$tag" https://github.com/duckpanel/sdk-contract.git "$dir" >&2
fi
(cd "$dir" && env -u npm_config_allow_scripts npm ci) >&2
echo "$dir"
