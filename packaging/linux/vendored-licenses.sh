#!/bin/bash
# Generates vendored-crates.txt for bopomola-engine (LINUX-C9a §2.3 item 5, docs/spec/linux.md §9):
#   1. Sorted index of external crates linked into bopomola-engine (`<name> v<ver> ... <license>`)
#   2. Top-level LICENSE*/LICENCE*/COPYING*/NOTICE* texts from each crate's vendored directory under vendor/
#
# Usage: bash packaging/linux/vendored-licenses.sh <output-path>
set -euo pipefail

[ "$#" -eq 1 ] && [ -n "$1" ] || { echo "usage: $0 <output-path>" >&2; exit 2; }
out="$1"

CARGO_CONFIG=(
  --config 'source.crates-io.replace-with="vendored-sources"'
  --config 'source.vendored-sources.directory="vendor"'
)

# No local workspace crates (` (/...`), strip duplicate-node ` (*)` markers, sort deterministically.
index="$(cargo tree --locked --offline -p bopomola-engine -e normal,build --prefix none --format '{p} {l}' "${CARGO_CONFIG[@]}" \
  | sed 's/ (\*)$//' | sed '/ (\//d' | LC_ALL=C sort -u)"
[ -n "$index" ] || { echo "error: cargo tree produced no external crates" >&2; exit 1; }

tmp="$(mktemp "${out}.XXXXXX")"
trap 'rm -f "$tmp"' EXIT

{
  printf '%s\n' "$index"
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    read -r name raw_ver _ <<< "$line"
    ver="${raw_ver#v}"
    if [ -d "vendor/$name-$ver" ]; then
      dir="vendor/$name-$ver"
    elif [ -d "vendor/$name" ]; then
      dir="vendor/$name"
    else
      echo "error: vendored directory for $name $ver not found under vendor/" >&2
      exit 1
    fi
    while IFS= read -r f; do
      [ -n "$f" ] || continue
      printf '\n=== %s %s (%s) ===\n' "$name" "$ver" "$(basename "$f")"
      cat "$f"
      if [ -s "$f" ] && [ -n "$(tail -c 1 "$f" | tr -d '\0')" ]; then printf '\n'; fi
    done < <(find "$dir" -maxdepth 1 -type f \( -iname 'LICENSE*' -o -iname 'LICENCE*' -o -iname 'COPYING*' -o -iname 'NOTICE*' \) -print | LC_ALL=C sort)
  done <<< "$index"
} > "$tmp"

mv "$tmp" "$out"
chmod 0644 "$out"
