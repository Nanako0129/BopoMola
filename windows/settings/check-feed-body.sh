#!/usr/bin/env bash
# WIN-UPDFEED acceptance 2 (docs/spec/windows-tip.md §7, S8-SEC-02): runs the manifest body snippet of release.yml's
# sign-windows-feed, the lines between `# feed_body:begin` and `# feed_body:end`, against hostile values (a zip or XML
# header, an extra line, newline injection, near-miss versions and digests) on ALL THREE inputs (version, sha256_x64,
# sha256_arm64). Each call must either write exactly the four body lines or fail and leave no file behind.
# release.yml's verify-windows-feed runs it; locally:
#   windows/settings/check-feed-body.sh .github/workflows/release.yml
set -euo pipefail

Y="${1:?usage: check-feed-body.sh <release.yml>}"
T=$(mktemp -d)
trap 'rm -rf -- "$T"' EXIT

[ "$(grep -c '# feed_body:begin$' "$Y" || true)" -eq 1 ] || { echo "error: $Y needs exactly one '# feed_body:begin'" >&2; exit 1; }
[ "$(grep -c '# feed_body:end$' "$Y" || true)" -eq 1 ] || { echo "error: $Y needs exactly one '# feed_body:end'" >&2; exit 1; }
sed -n '/# feed_body:begin$/,/# feed_body:end$/p' "$Y" | sed 's/^ *//' > "$T/snippet.sh"
# shellcheck source=/dev/null
source "$T/snippet.sh"
declare -F feed_body > /dev/null || { echo "error: the snippet does not define feed_body" >&2; exit 1; }

GOOD_SHA_X64=5115555dfdc9f6a5c4a81d16379d5481da2fa877e0d2bfbcfea74a26bb2c9241
GOOD_SHA_ARM64=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
OUT="$T/body.txt"
bad=0

# accept <version> <sha_x64> <sha_arm64>: the output is exactly the four lines.
accept() {
  if ! feed_body "$1" "$2" "$3" "$OUT" 2> "$T/err"; then
    echo "FAIL: refused version=$(printf '%q' "$1") x64=$(printf '%q' "$2") arm64=$(printf '%q' "$3"): $(cat "$T/err")" >&2; bad=1; return
  fi
  printf 'format=shanjie-windows-update-v1\nversion=%s\nsha256_x64=%s\nsha256_arm64=%s\n' "$1" "$2" "$3" > "$T/want"
  cmp -s "$OUT" "$T/want" || { echo "FAIL: wrong body for version=$1" >&2; bad=1; }
}

# refuse <version> <sha_x64> <sha_arm64>: fails, and neither the output nor its temporary file exists afterwards (a stale
# output is planted first, so a refusal that leaves an old body behind is caught too).
refuse() {
  printf 'stale\n' > "$OUT"
  if feed_body "$1" "$2" "$3" "$OUT" 2> /dev/null; then
    echo "FAIL: accepted version=$(printf '%q' "$1") x64=$(printf '%q' "$2") arm64=$(printf '%q' "$3")" >&2; bad=1
  fi
  if [ -e "$OUT" ] || [ -e "$OUT.tmp" ]; then
    echo "FAIL: output left behind for version=$(printf '%q' "$1") x64=$(printf '%q' "$2") arm64=$(printf '%q' "$3")" >&2; bad=1
  fi
  rm -f -- "$OUT" "$OUT.tmp"
}

accept 1.0.0 "$GOOD_SHA_X64" "$GOOD_SHA_ARM64"
accept 0.0.0 "$GOOD_SHA_X64" "$GOOD_SHA_ARM64"
accept 255.255.65535 "$GOOD_SHA_X64" "$GOOD_SHA_ARM64"

for v in $'PK\x03\x04' '<?xml version="1.0" encoding="UTF-8"?>' $'1.0.0\nurl=https://evil.example/' $'1.0.0\n' \
  $'1.0.0\r' $'1.0.0\nsha256_x64='"$GOOD_SHA_X64" $'\n1.0.0' '1.0' '1.0.0.0' '01.0.0' '1.00.0' 'v1.0.0' ' 1.0.0' '1.0.0 ' \
  '' '1.0.0-rc1' '123456.0.0' '1.0.0;x' '１.０.０' '1..0'; do
  refuse "$v" "$GOOD_SHA_X64" "$GOOD_SHA_ARM64"
done

for s in "$(printf '%s' "$GOOD_SHA_X64" | tr 'a-f' 'A-F')" "${GOOD_SHA_X64:0:63}" "${GOOD_SHA_X64}0" "$GOOD_SHA_X64"$'\n' \
  "$GOOD_SHA_X64"$'\nversion=9.9.9' $'PK\x03\x04'"${GOOD_SHA_X64:4}" '<?xml version="1.0"?>' '' "$GOOD_SHA_X64 " \
  " $GOOD_SHA_X64" "${GOOD_SHA_X64:0:63}g"; do
  refuse 1.0.0 "$s" "$GOOD_SHA_ARM64"
  refuse 1.0.0 "$GOOD_SHA_X64" "$s"
done

# All three hostile at once, and a valid version followed by a whole forged manifest.
refuse $'PK\x03\x04' '<?xml version="1.0"?>' $'ed25519=AAAA\n'
refuse $'1.0.0\nsha256_x64='"$GOOD_SHA_X64"$'\nsha256_arm64='"$GOOD_SHA_ARM64"$'\ned25519=AAAA' "$GOOD_SHA_X64" "$GOOD_SHA_ARM64"

if [ "$bad" -ne 0 ]; then echo "error: feed_body failed the hostile-value check" >&2; exit 1; fi
echo "feed_body: 3 accepted, every hostile value refused with no output"
