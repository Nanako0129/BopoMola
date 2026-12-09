#!/bin/bash
# The data tree's version rule (LINUX-C9a §2.2 item 6; docs/spec/linux.md §7). packaging/linux/data-tree.sha256 lists every file of the tree
# installed in /usr/share/bopomola/data as `<SHA-256>  <path relative to data/>`, sorted with LC_ALL=C; the hash of that whole list is the
# tree's total hash.
#
#   data-tree.sh manifest <tree>             prints the list for a built tree (its data/ folder)
#   data-tree.sh check <tree> <repo> [base]  the tree's total hash equals the stored list's; and when the stored list differs from the one
#                                            at <base> (the merge base), packaging/linux/data-version differs too
#   data-tree.sh self-test                   the three cases: a changed data file alone fails, a new list without a new data-version
#                                            fails, both together pass (a throwaway git repository in a temporary folder)
set -euo pipefail
LIST=packaging/linux/data-tree.sha256
VERS=packaging/linux/data-version

sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }

manifest() {
  local f
  (cd "$1" && find . -type f -print | sed 's|^\./||' | LC_ALL=C sort | while IFS= read -r f; do
    printf '%s  %s\n' "$(sha "$f" | awk '{print $1}')" "$f"
  done)
}

# The blob of <path> at <rev>, or nothing when it is not there.
at() { git -C "$1" cat-file -e "$2:$3" 2>/dev/null && git -C "$1" show "$2:$3" || true; }

check() {
  local tree="$1" repo="$2" base="${3:-}" tmp
  tmp="$(mktemp -d)"
  manifest "$tree" > "$tmp/computed"
  [ -s "$tmp/computed" ] || { echo "error: the data tree $tree is empty" >&2; rm -rf "$tmp"; return 1; }
  [ -f "$repo/$LIST" ] || { echo "error: $LIST is missing" >&2; rm -rf "$tmp"; return 1; }
  local want got
  want="$(sha "$repo/$LIST" | awk '{print $1}')"
  got="$(sha "$tmp/computed" | awk '{print $1}')"
  if [ "$want" != "$got" ]; then
    echo "error: the data tree's total hash $got is not the one of $LIST ($want); the files that differ:" >&2
    diff -u "$repo/$LIST" "$tmp/computed" >&2 || true
    echo "If the change is intended, store the list above in $LIST and raise $VERS." >&2
    rm -rf "$tmp"; return 1
  fi
  echo "data tree: total hash $got equals $LIST"
  if [ -n "$base" ]; then
    if [ "$(at "$repo" "$base" "$LIST")" != "$(cat "$repo/$LIST")" ]; then
      if [ "$(at "$repo" "$base" "$VERS")" = "$(cat "$repo/$VERS")" ]; then
        echo "error: $LIST changed since $base but $VERS did not" >&2; rm -rf "$tmp"; return 1
      fi
      echo "data tree: changed since $base, and $VERS changed with it"
    else
      echo "data tree: unchanged since $base"
    fi
  fi
  rm -rf "$tmp"
}

self_test() {
  local t self; t="$(mktemp -d)"; self="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
  local r="$t/repo" tree="$t/tree"
  mkdir -p "$r/packaging/linux" "$tree/lexicon" "$tree/lm"
  printf 'one\n' > "$tree/lexicon/a.tsv"; printf 'two\n' > "$tree/lm/b.sjlm"
  git -C "$r" init -q
  git -C "$r" -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m base
  manifest "$tree" > "$r/$LIST"; printf '2026.01.01\n' > "$r/$VERS"
  git -C "$r" add -A && git -C "$r" -c user.name=t -c user.email=t@example.invalid commit -q -m first
  local base; base="$(git -C "$r" rev-parse HEAD)"
  local ok=1
  # 1. One data file changed, the stored list not updated: red.
  printf 'one changed\n' > "$tree/lexicon/a.tsv"
  if bash "$self" check "$tree" "$r" "$base" >/dev/null 2>&1; then echo "FAIL case 1: a changed data file passed"; ok=0; else echo "ok case 1: a changed data file alone fails"; fi
  # 2. The list updated, data-version not: red.
  manifest "$tree" > "$r/$LIST"
  if bash "$self" check "$tree" "$r" "$base" >/dev/null 2>&1; then echo "FAIL case 2: a new list without a new data-version passed"; ok=0; else echo "ok case 2: a new list without a new data-version fails"; fi
  # 3. Both: green.
  printf '2026.01.02\n' > "$r/$VERS"
  if bash "$self" check "$tree" "$r" "$base" >/dev/null 2>&1; then echo "ok case 3: list and data-version together pass"; else echo "FAIL case 3: list and data-version together failed"; ok=0; fi
  rm -rf "$t"
  [ "$ok" = 1 ] || { echo "data-tree self-test FAILED" >&2; return 1; }
  echo "data-tree self-test passed"
}

case "${1:-}" in
  manifest) manifest "$2" ;;
  check) shift; check "$@" ;;
  self-test) self_test ;;
  *) echo "usage: data-tree.sh manifest <tree> | check <tree> <repo> [base] | self-test" >&2; exit 2 ;;
esac
