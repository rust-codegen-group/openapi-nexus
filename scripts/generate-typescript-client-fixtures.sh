#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || -z "$1" ]]; then
  echo "Usage: generate-typescript-client-fixtures.sh <empty-output-directory>" >&2
  exit 1
fi
output="$1"
case "$output" in
  /*) ;;
  *) output="$(pwd -P)/$output" ;;
esac
root="$(cd "$(dirname "$0")/.." && pwd -P)"
cd "$root"
exec cargo run --quiet --locked --example generate_typescript_fixtures -- "$output"
