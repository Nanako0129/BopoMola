#!/bin/bash
# The data tree's version rule (LINUX-C9a §2.2 item 6; docs/spec/linux.md §9). packaging/linux/data-tree.sha256 lists every file of the tree
# installed in /usr/share/bopomola/data as `<SHA-256>  <path relative to data/>`, sorted with LC_ALL=C; the hash of that whole list is the
# tree's total hash.
#
#   data-tree.sh manifest <tree>             prints the list for a built tree (its data/ folder)
#   data-tree.sh check <tree> <repo> [base]  the tree's total hash equals the stored list's; and when the stored list differs from the one
#                                            at <base> (the main before the change), packaging/linux/data-version is a later date too
#                                            (a package manager offers only a higher version); without new data it is not an earlier one
#   data-tree.sh self-test                   seven cases: a changed data file alone fails, a new list without a new data-version fails,
#                                            a comment-only data-version edit fails, both together pass, an invalid base fails, a new list
#                                            with an earlier data-version fails, and an earlier data-version alone fails
set -euo pipefail
LIST=packaging/linux/data-tree.sha256
VERS=packaging/linux/data-version

sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }

manifest() {
  local f h
  (cd "$1" && find . -type f -print | sed 's|^\./||' | LC_ALL=C sort | while IFS= read -r f; do
    h="$(sha "$f" | awk '{print $1}')" || return 1
    [ -n "$h" ] || return 1
    printf '%s  %s\n' "$h" "$f"
  done)
}

# The blob of <path> at <rev>, or nothing when it is not there.
at() { git -C "$1" cat-file -e "$2:$3" 2>/dev/null && git -C "$1" show "$2:$3" || true; }

parse_version() { awk '!/^#/ && NF {print $1; exit}'; }

check() {
  local tree="$1" repo="$2" base="${3:-}" tmp
  tmp="$(mktemp -d)"
  manifest "$tree" > "$tmp/computed"
  [ -s "$tmp/computed" ] || { echo "error: the data tree $tree is empty" >&2; rm -rf "$tmp"; return 1; }
  [ -f "$repo/$LIST" ] || { echo "error: $LIST is missing" >&2; rm -rf "$tmp"; return 1; }
  [ -f "$repo/$VERS" ] || { echo "error: $VERS is missing" >&2; rm -rf "$tmp"; return 1; }
  local cur_ver base_ver
  cur_ver="$(parse_version < "$repo/$VERS")"
  if [[ ! "$cur_ver" =~ ^[0-9]{4}\.[0-9]{2}\.[0-9]{2}$ ]]; then
    echo "error: $VERS is not YYYY.MM.DD (got '$cur_ver')" >&2; rm -rf "$tmp"; return 1
  fi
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
    if ! git -C "$repo" rev-parse --verify "${base}^{commit}" >/dev/null 2>&1; then
      echo "error: invalid base revision '$base'" >&2; rm -rf "$tmp"; return 1
    fi
    base_ver="$(at "$repo" "$base" "$VERS" | parse_version)"   # YYYY.MM.DD: the order of the text is the order of the dates
    if [[ "$cur_ver" < "$base_ver" ]]; then
      echo "error: $VERS went back since $base ($base_ver -> $cur_ver)" >&2; rm -rf "$tmp"; return 1
    fi
    if [ "$(at "$repo" "$base" "$LIST")" != "$(cat "$repo/$LIST")" ]; then
      if [ "$base_ver" = "$cur_ver" ]; then
        echo "error: $LIST changed since $base but $VERS did not ($cur_ver)" >&2; rm -rf "$tmp"; return 1
      fi
      echo "data tree: changed since $base, and $VERS changed with it ($base_ver -> $cur_ver)"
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
  # 3. Comment-only edit to data-version: red.
  printf '2026.01.01 # note\n' > "$r/$VERS"
  if bash "$self" check "$tree" "$r" "$base" >/dev/null 2>&1; then echo "FAIL case 3: comment-only data-version edit passed"; ok=0; else echo "ok case 3: comment-only data-version edit fails"; fi
  # 4. List and data-version both updated: green.
  printf '2026.01.02\n' > "$r/$VERS"
  if bash "$self" check "$tree" "$r" "$base" >/dev/null 2>&1; then echo "ok case 4: list and data-version together pass"; else echo "FAIL case 4: list and data-version together failed"; ok=0; fi
  # 5. Invalid base revision: red.
  if bash "$self" check "$tree" "$r" "0000000000000000000000000000000000000000" >/dev/null 2>&1; then echo "FAIL case 5: invalid base revision passed"; ok=0; else echo "ok case 5: invalid base revision fails"; fi
  # 6. New data with an earlier data-version: red, and for that reason.
  local said
  printf '2025.12.31\n' > "$r/$VERS"
  if said="$(bash "$self" check "$tree" "$r" "$base" 2>&1)" || [[ "$said" != *"went back"* ]]; then echo "FAIL case 6: new data with an earlier data-version passed"; ok=0; else echo "ok case 6: new data with an earlier data-version fails"; fi
  # 7. The data as at the base, data-version earlier: red, and for that reason.
  printf 'one\n' > "$tree/lexicon/a.tsv"; manifest "$tree" > "$r/$LIST"
  if said="$(bash "$self" check "$tree" "$r" "$base" 2>&1)" || [[ "$said" != *"went back"* ]]; then echo "FAIL case 7: an earlier data-version alone passed"; ok=0; else echo "ok case 7: an earlier data-version alone fails"; fi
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
