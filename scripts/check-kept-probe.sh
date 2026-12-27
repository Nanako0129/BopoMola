#!/usr/bin/env bash
# No shipping build has the core's `kept-probe` feature (core/Cargo.toml): it lets the hosts' tests read, in numbers, what the engine keeps of the text
# (docs/spec/privacy.md §5.2). Two checks, nothing is built:
# 1. every package that links the core, with the features cargo would build it with, read from the manifests and the lock files;
# 2. no script, workflow or build file names the feature, or uses a flag that turns it on without naming it: `--all-features`, and `--all-targets`, which
#    also builds the tests with their dev-dependencies.
set -euo pipefail
cd "$(dirname "$0")/.."
fail() { echo "error: $*" >&2; exit 1; }

# core_features EDGES TARGET ARGS...: a line with the features of the core for each time `cargo tree` lists it, without its path, which can have any name;
# nothing for a package that does not link it.
core_features() {
  local edges="$1" target="$2" out
  shift 2
  out="$(cargo tree --locked "$@" --target "$target" -e "$edges" -f '{p} [{f}]')" || fail "cargo tree $* ($target) failed"
  grep -E '(^|[^[:alnum:]_-])core v0\.0\.0 ' <<< "$out" | sed -E 's/^.* \[([^][]*)\]( \(\*\))?$/features: \1/' || true
}

# The first check can fail: with dev-dependencies the host's tests do have it.
grep -q 'kept-probe' <<< "$(core_features all x86_64-pc-windows-msvc -p shanjie-host)" ||
  fail "the host's tests no longer turn kept-probe on, so this check proves nothing"

# Every member of the workspace, so a new program that links the core is checked too, and the Linux settings program, which is not a member. The core by
# itself (macOS and iOS link its static library) with its default features; the others with every feature they have, `release-ids` among them, except one
# called `kept-probe`: a program for measurements may offer it, and only a command that names it turns it on, which the second check looks for.
features_of() { # cargo metadata ARGS...: a line per package, its name and its features joined with commas
  cargo metadata --locked --no-deps --format-version 1 "$@" | python3 -c 'import json, sys
for p in json.load(sys.stdin)["packages"]: print(p["name"], ",".join(f for f in p["features"] if f != "kept-probe"))'
}
members="$(features_of)"
linked=""
check() { # NAME ARGS...
  local name="$1" target lines
  shift
  for target in aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios x86_64-pc-windows-msvc aarch64-pc-windows-msvc x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
    lines="$(core_features no-dev "$target" "$@")"
    [ -n "$lines" ] || continue
    ! grep -q 'kept-probe' <<< "$lines" || fail "$name ($target) would be built with kept-probe"
    case " $linked " in *" $name "*) ;; *) linked="$linked $name" ;; esac
  done
}
while read -r member features; do
  if [ "$member" = core ]; then check core -p core; else check "$member" -p "$member" --features "$features"; fi
done <<< "$members"
read -r member features <<< "$(features_of --manifest-path linux/settings/Cargo.toml)"
check "$member" --manifest-path linux/settings/Cargo.toml --features "$features"
# The programs known to link it: one that is missing here means the reading above went wrong, not that all is well.
for name in core cli shanjie-host shanjie-settings bopomola-engine bopomola-settings; do
  case " $linked " in *" $name "*) ;; *) fail "cargo tree shows no core package under $name" ;; esac
done
echo "no kept-probe in:$linked"

# Comments and this script's own name are not a use. Manifests are read above, Rust source only asks for the feature.
turns_on='kept[-_]probe|--all-(features|targets)'
used="$(git grep -nIE -e "$turns_on" -- . ':!*.md' ':!*.rs' ':!*Cargo.toml' ':!scripts/check-kept-probe.sh'; git grep -nIE -e "$turns_on" -- '*build.rs' || true)"
used="$(grep -E "^[^:]+:[0-9]+:.*($turns_on)" <<< "${used//check-kept-probe.sh/}" | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(#|//)' || true)"
[ -z "$used" ] || fail "a build command could turn kept-probe on:"$'\n'"$used"
echo "no script, workflow or build file names it, or uses --all-features or --all-targets"
