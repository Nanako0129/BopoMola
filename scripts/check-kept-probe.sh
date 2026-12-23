#!/usr/bin/env bash
# No shipping build has the core's `kept-probe` feature (core/Cargo.toml): it lets the hosts' tests read, in numbers, what the engine keeps of the text
# (docs/spec/privacy.md §5.2). Reads the feature set cargo would build each shipping package with, from Cargo.lock and the manifests; builds nothing.
set -euo pipefail
cd "$(dirname "$0")/.."

# tree PACKAGE TARGET EDGES: the lines of `cargo tree` for the core package, with its features.
tree() {
  local out
  out="$(cargo tree --locked -p "$1" --target "$2" -e "$3" -f '{p} [{f}]')"
  grep -E '(^|[^[:alnum:]_-])core v0\.0\.0 ' <<< "$out" || { echo "error: cargo tree shows no core package under $1 ($2)" >&2; exit 1; }
}

# The check can fail: with dev-dependencies the host's tests do have it.
with_tests="$(tree shanjie-host x86_64-pc-windows-msvc all)"
grep -q 'kept-probe' <<< "$with_tests" || { echo "error: the host's tests no longer turn kept-probe on, so this check proves nothing" >&2; exit 1; }

# macOS links the core's static library; the evaluation CLI, the Windows host and the Linux engine link the crate.
while read -r package target; do
  shipped="$(tree "$package" "$target" no-dev)"
  if grep -q 'kept-probe' <<< "$shipped"; then
    echo "error: $package ($target) would be built with kept-probe" >&2
    exit 1
  fi
  echo "$package ($target): no kept-probe"
done <<'PACKAGES'
core aarch64-apple-darwin
core x86_64-apple-darwin
cli aarch64-apple-darwin
cli x86_64-pc-windows-msvc
cli x86_64-unknown-linux-gnu
shanjie-host x86_64-pc-windows-msvc
shanjie-host aarch64-pc-windows-msvc
bopomola-engine x86_64-unknown-linux-gnu
bopomola-engine aarch64-unknown-linux-gnu
PACKAGES
