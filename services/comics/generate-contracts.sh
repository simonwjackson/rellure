#!/usr/bin/env bash
set -euo pipefail

crate_dir="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$crate_dir/../.." && pwd)"
output="$root/contracts/generated"
check=false
if [[ "${1:-}" == "--check" ]]; then
  check=true
  temporary="$(mktemp -d)"
  trap 'rm -rf "$temporary"' EXIT
  output="$temporary"
fi
mkdir -p "$output"

typeshare "$root/contracts/comics-rpc" --lang=typescript --output-file="$output/comics.ts"
sed -i -e 's/[[:space:]]\+$//' "$output/comics.ts"
perl -0pi -e 's/\n+\z/\n/' "$output/comics.ts"
cargo run --quiet --manifest-path "$crate_dir/Cargo.toml" --example generate-contract -- "$output/comics.schema.json"

if $check; then
  diff -u "$root/contracts/generated/comics.ts" "$output/comics.ts"
  diff -u "$root/contracts/generated/comics.schema.json" "$output/comics.schema.json"
fi
