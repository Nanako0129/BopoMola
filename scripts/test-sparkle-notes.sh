#!/usr/bin/env bash
# Tests the Sparkle release-notes filter and post-generate_appcast validator in
# .github/workflows/release.yml (`# sparkle_notes:begin..end` and
# `# appcast_check:begin..end`, docs/spec/release-and-ci.md §5.4 and §6):
# - runs the notes filter on every docs/releases/v[0-9]*.md in the repo (so a
#   release PR cannot introduce a Markdown table or GitHub alert that Sparkle 2.11.1 breaks);
# - checks that v1.0.0..v1.2.2 strip the GitHub-only download block cleanly while
#   preserving the opening summary, changelog bullets, contributor thanks and URL;
# - checks that older notes without a download section pass through unchanged;
# - checks synthetic edge cases and hostile inputs (tables, single-column tables,
#   blockquote tables, GitHub alerts, duplicate/unterminated download sections,
#   empty input) fail closed and leave no output file behind.
#
#   scripts/test-sparkle-notes.sh [.github/workflows/release.yml]
set -euo pipefail

fail() { echo "FAIL: $*" >&2; exit 1; }
ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
Y="${1:-$ROOT/.github/workflows/release.yml}"
T="$(mktemp -d)"
trap 'rm -rf -- "$T"' EXIT

[ "$(grep -c '# sparkle_notes:begin$' "$Y" || true)" -eq 1 ] \
  || fail "$Y needs exactly one '# sparkle_notes:begin'"
[ "$(grep -c '# sparkle_notes:end$' "$Y" || true)" -eq 1 ] \
  || fail "$Y needs exactly one '# sparkle_notes:end'"

python3 -I - "$Y" "$T/sparkle_notes.py" <<'PY'
import sys, textwrap
yml, out = sys.argv[1:3]
lines = open(yml, encoding="utf-8").read().splitlines()
b = [i for i, l in enumerate(lines) if l.endswith("# sparkle_notes:begin")]
e = [i for i, l in enumerate(lines) if l.endswith("# sparkle_notes:end")]
assert len(b) == 1 and len(e) == 1 and b[0] < e[0]
body = textwrap.dedent("\n".join(lines[b[0] + 1 : e[0]])) + "\n"
with open(out, "w", encoding="utf-8", newline="\n") as fh:
    fh.write(body)
PY

FILTER="$T/sparkle_notes.py"
OUT="$T/out.md"

run_accept() {  # run_accept <label> <src>
  local label="$1" src="$2"
  if ! python3 -I "$FILTER" "$src" "$OUT" 2>"$T/err"; then
    fail "$label: refused unexpectedly: $(cat "$T/err")"
  fi
  [ -s "$OUT" ] || fail "$label: produced empty output"
  [ ! -e "$OUT.tmp" ] || fail "$label: left temporary file behind"
}

run_refuse() {  # run_refuse <label> <src>
  local label="$1" src="$2"
  printf 'stale\n' > "$OUT"
  if python3 -I "$FILTER" "$src" "$OUT" 2>/dev/null; then
    fail "$label: accepted unexpectedly"
  fi
  [ ! -e "$OUT" ] || fail "$label: left output file behind"
  [ ! -e "$OUT.tmp" ] || fail "$label: left temporary file behind"
}

# 1. Every shipped version release note in docs/releases/v[0-9]*.md must pass cleanly.
count=0
for f in "$ROOT"/docs/releases/v[0-9]*.md; do
  name="$(basename "$f")"
  run_accept "$name" "$f"
  if grep -q '下載哪一個檔' "$OUT"; then
    fail "$name: download heading survived in Sparkle notes"
  fi
  if grep -Eq '\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]' "$OUT"; then
    fail "$name: GitHub alert survived in Sparkle notes"
  fi
  count=$((count + 1))
done
[ "$count" -ge 20 ] || fail "expected at least 20 version release notes, found $count"

# 2. v1.2.2 specific content preservation: summary, bullets, contributor thanks, trailing-space URL.
run_accept "v1.2.2 detail" "$ROOT/docs/releases/v1.2.2.md"
python3 -I - "$OUT" <<'PY'
import sys
txt = open(sys.argv[1], encoding="utf-8").read()
assert txt.startswith("發佈 1.2.2："), "missing opening summary"
assert "\n\n- **完整右方數字鍵盤支援**" in txt, "expected single blank line before first bullet"
assert "\n\n\n" not in txt, "unexpected triple newline"
assert "下載哪一個檔" not in txt
assert "bopomola-1.2.2-x64-setup.exe" not in txt
assert "[!WARNING]" not in txt
assert "**感謝本次參與貢獻的社群開發者**" in txt
assert txt.endswith("安裝與使用說明：https://bopomola.dev/ \n"), repr(txt[-60:])
PY

# 3. Release note without a download section passes through verbatim (v0.9.1).
run_accept "v0.9.1 passthrough" "$ROOT/docs/releases/v0.9.1.md"
cmp -s "$ROOT/docs/releases/v0.9.1.md" "$OUT" || fail "v0.9.1.md changed on passthrough"

# 4. Synthetic accepted cases:
#    - heading-style download section followed by ## heading
#    - pipes in normal prose / inline code / fenced code block
#    - inline triple backticks do not mask a real table below
cat > "$T/heading-dl.md" <<'EOF'
發佈 9.9.9：測試摘要。

## 下載哪一個檔

| 系統 | 檔名 |
|---|---|
| macOS | `a.zip` |

> [!WARNING]
> 測試警告

## 更新內容

- 第一項：支援 `a | b` 與普通直線 | 不會誤判。
- 第二項：

```sh
brew upgrade --cask nanako0129/tap/bopomola
```
EOF
run_accept "heading-dl" "$T/heading-dl.md"
python3 -I - "$OUT" <<'PY'
import sys
txt = open(sys.argv[1], encoding="utf-8").read()
assert txt.startswith("發佈 9.9.9：測試摘要。\n\n## 更新內容\n\n- 第一項")
assert "下載哪一個檔" not in txt
assert "brew upgrade --cask" in txt
PY

# Download section at top of file (no opening summary) still works cleanly.
cat > "$T/top-dl.md" <<'EOF'
**下載哪一個檔**

| A | B |
|---|---|
| 1 | 2 |

- 只有條列
EOF
run_accept "top-dl" "$T/top-dl.md"
[ "$(cat "$OUT")" = "- 只有條列" ] || fail "top-dl unexpected output: $(cat "$OUT")"

# UTF-8 BOM before a top-of-file download section is stripped cleanly.
python3 -I -c 'import sys; open(sys.argv[1], "wb").write("\ufeff**下載哪一個檔**\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n- 帶 BOM\n".encode("utf-8"))' "$T/bom-dl.md"
run_accept "bom-dl" "$T/bom-dl.md"
[ "$(cat "$OUT")" = "- 帶 BOM" ] || fail "bom-dl unexpected output: $(cat "$OUT")"

# Download section followed by `*`, `+`, ordered list, or indented top-level list stops at the list item (never drops it).
for spec in '* 修正輸入' '+ 新增項目' '1. 有序條列' '  - 縮排條列'; do
  cat > "$T/dl-list.md" <<EOF
發佈 9.9.9。

**下載哪一個檔**

| 系統 | 檔名 |
|---|---|
| macOS | \`a.zip\` |

$spec

## 其他資訊
EOF
  run_accept "dl-end ($spec)" "$T/dl-list.md"
  grep -Fqx "$spec" "$OUT" || fail "dl-end ($spec): list item was dropped"
  grep -Fqx '## 其他資訊' "$OUT" || fail "dl-end ($spec): trailing heading missing"
done

# Download section followed by a bullet starting with an inline fenced code block stops at that bullet.
cat > "$T/dl-inline-fence-bullet.md" <<'EOF'
發佈 9.9.9。

**下載哪一個檔**

| 系統 | 檔名 |
|---|---|
| macOS | `a.zip` |

- ~~~text
  保留內容
  ~~~

## 其他資訊
EOF
run_accept "dl-end inline fence bullet" "$T/dl-inline-fence-bullet.md"
grep -Fqx -- '- ~~~text' "$OUT" || fail "dl-inline-fence-bullet: bullet was dropped"
grep -Fq '保留內容' "$OUT" || fail "dl-inline-fence-bullet: bullet content missing"
grep -Fqx '## 其他資訊' "$OUT" || fail "dl-inline-fence-bullet: trailing heading missing"

# 5. Synthetic refused cases (must fail closed with no output left behind).
cat > "$T/table-outside.md" <<'EOF'
發佈 9.9.9。

- 項目一

| 項目 | 數字 |
|---|---|
| A | 1 |
EOF
run_refuse "table outside download block" "$T/table-outside.md"

cat > "$T/table-no-outer-pipes.md" <<'EOF'
發佈 9.9.9。

A | B
---|---
1 | 2
EOF
run_refuse "table without outer pipes" "$T/table-no-outer-pipes.md"

cat > "$T/table-single-col.md" <<'EOF'
發佈 9.9.9。

| A |
|---|
| 1 |
EOF
run_refuse "single-column table" "$T/table-single-col.md"

cat > "$T/table-single-hyphen.md" <<'EOF'
發佈 9.9.9。

| A | B |
| - | :-: |
| 1 | 2 |
EOF
run_refuse "single-hyphen GFM table delimiter" "$T/table-single-hyphen.md"

cat > "$T/table-in-blockquote.md" <<'EOF'
發佈 9.9.9。

> | A | B |
> |---|---|
> | 1 | 2 |
EOF
run_refuse "table inside blockquote" "$T/table-in-blockquote.md"

cat > "$T/table-nested-list-bq.md" <<'EOF'
發佈 9.9.9。

- 外層
  - 內層

    > | A | B |
    > |---|---|
    > | 1 | 2 |
EOF
run_refuse "blockquote table inside 2-level nested list" "$T/table-nested-list-bq.md"

cat > "$T/table-inline-list-bq.md" <<'EOF'
發佈 9.9.9。

- > | A | B |
  > |---|---|
  > | 1 | 2 |
EOF
run_refuse "blockquote table inline in list item" "$T/table-inline-list-bq.md"

cat > "$T/table-after-list-fence-close4.md" <<'EOF'
發佈 9.9.9。

- item
  ```text
  code
    ```

| A | B |
|---|---|
| 1 | 2 |
EOF
run_refuse "table after 4-space-closed list-indented fence" "$T/table-after-list-fence-close4.md"

cat > "$T/table-after-list-fence-dedent.md" <<'EOF'
發佈 9.9.9。

- item
  ```text
  code

| A | B |
|---|---|
| 1 | 2 |
EOF
run_refuse "table after unclosed list-indented fence exited by dedent" "$T/table-after-list-fence-dedent.md"

cat > "$T/table-after-top-indented-fence.md" <<'EOF'
發佈 9.9.9。

  ```text
foo
  ```

  | A | B |
  |---|---|
  | 1 | 2 |
EOF
run_refuse "table after top-level indented fence with column-0 body" "$T/table-after-top-indented-fence.md"

cat > "$T/table-after-inline-list-fence.md" <<'EOF'
發佈 9.9.9。

- ```text
  code
  ```

  | A | B |
  |---|---|
  | 1 | 2 |
EOF
run_refuse "table after inline list fence" "$T/table-after-inline-list-fence.md"

cat > "$T/table-after-fence-inner-backticks.md" <<'EOF'
發佈 9.9.9。

```
    ```
```

| A | B |
|---|---|
| 1 | 2 |
EOF
run_refuse "table after top-level fence containing 4-space-indented backticks" "$T/table-after-fence-inner-backticks.md"

cat > "$T/table-after-nested-dedent-closed4.md" <<'EOF'
發佈 9.9.9。

- item
  - nested
  ```text
  code
    ```

| A | B |
|---|---|
| 1 | 2 |
EOF
run_refuse "table after nested-list partial-dedent fence closed at 4 spaces" "$T/table-after-nested-dedent-closed4.md"

cat > "$T/table-after-nested-dedent-unclosed.md" <<'EOF'
發佈 9.9.9。

- item
  - nested
  ```text
  code

| A | B |
|---|---|
| 1 | 2 |
EOF
run_refuse "table after nested-list partial-dedent unclosed fence" "$T/table-after-nested-dedent-unclosed.md"

cat > "$T/table-after-empty-list-item-fence.md" <<'EOF'
發佈 9.9.9。

-
  ```text
  code

| A | B |
|---|---|
| 1 | 2 |
EOF
run_refuse "table after empty list item fence" "$T/table-after-empty-list-item-fence.md"

cat > "$T/table-after-5space-list-item-fence.md" <<'EOF'
發佈 9.9.9。

-     foo
  ```text
  code

| A | B |
|---|---|
| 1 | 2 |
EOF
run_refuse "table after 5-space-after-marker list item fence" "$T/table-after-5space-list-item-fence.md"

cat > "$T/table-after-non-interrupting-ordered.md" <<'EOF'
摘要段落
2. ~~~

   | A | B |
   |---|---|
   | 1 | 2 |
EOF
run_refuse "table after paragraph-continuing ordered marker with fence" "$T/table-after-non-interrupting-ordered.md"

cat > "$T/inline-backticks-then-table.md" <<'EOF'
發佈 9.9.9：```inline``` 不是程式碼區塊。

| A | B |
|---|---|
| 1 | 2 |
EOF
run_refuse "table after inline triple-backtick code span" "$T/inline-backticks-then-table.md"

cat > "$T/alert-outside.md" <<'EOF'
發佈 9.9.9。

- 項目一

> [!NOTE]
> 不支援的提示框
EOF
run_refuse "GitHub alert outside download block" "$T/alert-outside.md"

cat > "$T/nested-alert.md" <<'EOF'
發佈 9.9.9。

>> [!caution]
>> 巢狀提示框
EOF
run_refuse "nested lowercase GitHub alert" "$T/nested-alert.md"

cat > "$T/alert-nested-list-bq.md" <<'EOF'
發佈 9.9.9。

- 外層
  - 內層

    > [!WARNING]
    > 提醒
EOF
run_refuse "blockquote GitHub alert inside 2-level nested list" "$T/alert-nested-list-bq.md"

cat > "$T/alert-inline-list-bq.md" <<'EOF'
發佈 9.9.9。

- > [!WARNING]
  > 提醒
EOF
run_refuse "inline list blockquote GitHub alert" "$T/alert-inline-list-bq.md"

cat > "$T/alert-ordered-list-bq.md" <<'EOF'
發佈 9.9.9。

1. > [!NOTE]
   > 提醒
EOF
run_refuse "ordered list inline blockquote GitHub alert" "$T/alert-ordered-list-bq.md"

cat > "$T/dup-dl.md" <<'EOF'
發佈 9.9.9。

**下載哪一個檔**

- 項目一

**下載哪一個檔**

- 項目二
EOF
run_refuse "duplicate download sections" "$T/dup-dl.md"

cat > "$T/unterminated-dl.md" <<'EOF'
發佈 9.9.9。

**下載哪一個檔**

| 系統 | 檔名 |
|---|---|
| macOS | `a.zip` |
EOF
run_refuse "unterminated download section" "$T/unterminated-dl.md"

printf '   \n\n\t\n' > "$T/empty.md"
run_refuse "whitespace-only notes" "$T/empty.md"

python3 -I -c 'import sys; open(sys.argv[1], "wb").write("\ufeff".encode("utf-8"))' "$T/bom-only.md"
run_refuse "BOM-only notes" "$T/bom-only.md"

# 6. Post-generate_appcast validator (`# appcast_check:begin..end` in release.yml):
#    single <channel> with direct-child <sparkle:bundleIdentifier> == ["com.nyanako.inputmethod.shanjie"].
[ "$(grep -c '# appcast_check:begin$' "$Y" || true)" -eq 1 ] \
  || fail "$Y needs exactly one '# appcast_check:begin'"
[ "$(grep -c '# appcast_check:end$' "$Y" || true)" -eq 1 ] \
  || fail "$Y needs exactly one '# appcast_check:end'"

python3 -I - "$Y" "$T/appcast_check.py" <<'PY'
import sys, textwrap
yml, out = sys.argv[1:3]
lines = open(yml, encoding="utf-8").read().splitlines()
b = [i for i, l in enumerate(lines) if l.endswith("# appcast_check:begin")]
e = [i for i, l in enumerate(lines) if l.endswith("# appcast_check:end")]
assert len(b) == 1 and len(e) == 1 and b[0] < e[0]
body = textwrap.dedent("\n".join(lines[b[0] + 1 : e[0]])) + "\n"
with open(out, "w", encoding="utf-8", newline="\n") as fh:
    fh.write(body)
PY

APPCAST_CHECK="$T/appcast_check.py"
TEST_URL="https://github.com/Nanako0129/BopoMola/releases/download/v9.9.9/bopomola-9.9.9-macos.zip"
TEST_LEN="12345"
TEST_VER="9.9.9"
PRIOR_URL="https://github.com/Nanako0129/BopoMola/releases/download/v1.3.1/bopomola-1.3.1-macos.zip"

cat > "$T/prior-appcast.xml" <<EOF
<?xml version="1.0" standalone="yes"?>
<rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
  <channel>
    <title>善解輸入法</title>
    <item>
      <title>1.3.1</title>
      <sparkle:version>1.3.1</sparkle:version>
      <enclosure url="$PRIOR_URL" length="11111" type="application/octet-stream" sparkle:edSignature="AAAA"/>
    </item>
  </channel>
</rss>
EOF

write_appcast() {  # write_appcast <out> <channel_extra> <item_extra>
  cat > "$1" <<EOF
<?xml version="1.0" standalone="yes"?>
<rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
  <channel>
    <title>善解輸入法</title>
$2
    <item>
      <title>$TEST_VER</title>
      <sparkle:version>$TEST_VER</sparkle:version>
      <description sparkle:format="markdown">- Test release notes</description>
$3
      <enclosure url="$TEST_URL" length="$TEST_LEN" type="application/octet-stream" sparkle:edSignature="BBBB"/>
    </item>
    <item>
      <title>1.3.1</title>
      <sparkle:version>1.3.1</sparkle:version>
      <enclosure url="$PRIOR_URL" length="11111" type="application/octet-stream" sparkle:edSignature="AAAA"/>
    </item>
  </channel>
</rss>
EOF
}

appcast_accept() {  # appcast_accept <label> <xml>
  local label="$1" xml="$2"
  if ! python3 -I "$APPCAST_CHECK" "$xml" "$TEST_URL" "$TEST_LEN" "$TEST_VER" "$T/prior-appcast.xml" >"$T/ac.out" 2>"$T/ac.err"; then
    fail "appcast_check ($label): refused unexpectedly: $(cat "$T/ac.err")"
  fi
  grep -qx 'the new appcast item is complete' "$T/ac.out" \
    || fail "appcast_check ($label): unexpected stdout: $(cat "$T/ac.out")"
}

appcast_refuse() {  # appcast_refuse <label> <xml> <expected_err>
  local label="$1" xml="$2" expected="$3"
  if python3 -I "$APPCAST_CHECK" "$xml" "$TEST_URL" "$TEST_LEN" "$TEST_VER" "$T/prior-appcast.xml" >"$T/ac.out" 2>"$T/ac.err"; then
    fail "appcast_check ($label): accepted unexpectedly"
  fi
  grep -qF "$expected" "$T/ac.err" \
    || fail "appcast_check ($label): refused for another reason: $(cat "$T/ac.err")"
}

# Positive case: single <channel> with exact direct-child <sparkle:bundleIdentifier>.
write_appcast "$T/ac-ok.xml" '    <sparkle:bundleIdentifier>com.nyanako.inputmethod.shanjie</sparkle:bundleIdentifier>' ''
appcast_accept "valid bundleIdentifier" "$T/ac-ok.xml"

# Negative 1: missing <sparkle:bundleIdentifier>.
write_appcast "$T/ac-missing.xml" '' ''
appcast_refuse "missing bundleIdentifier" "$T/ac-missing.xml" "bundleIdentifier"

# Negative 2: wrong <sparkle:bundleIdentifier>.
write_appcast "$T/ac-wrong.xml" '    <sparkle:bundleIdentifier>com.example.other</sparkle:bundleIdentifier>' ''
appcast_refuse "wrong bundleIdentifier" "$T/ac-wrong.xml" "bundleIdentifier"

# Negative 3: extra <sparkle:bundleIdentifier> alongside shipping ID.
write_appcast "$T/ac-extra.xml" $'    <sparkle:bundleIdentifier>com.nyanako.inputmethod.shanjie</sparkle:bundleIdentifier>\n    <sparkle:bundleIdentifier>com.example.extra</sparkle:bundleIdentifier>' ''
appcast_refuse "extra bundleIdentifier" "$T/ac-extra.xml" "bundleIdentifier"

# Negative 4: duplicate shipping <sparkle:bundleIdentifier>.
write_appcast "$T/ac-dup.xml" $'    <sparkle:bundleIdentifier>com.nyanako.inputmethod.shanjie</sparkle:bundleIdentifier>\n    <sparkle:bundleIdentifier>com.nyanako.inputmethod.shanjie</sparkle:bundleIdentifier>' ''
appcast_refuse "duplicate bundleIdentifier" "$T/ac-dup.xml" "bundleIdentifier"

# Negative 5: <sparkle:bundleIdentifier> nested inside <item> instead of direct child of <channel>.
write_appcast "$T/ac-item-nested.xml" '' '      <sparkle:bundleIdentifier>com.nyanako.inputmethod.shanjie</sparkle:bundleIdentifier>'
appcast_refuse "item-nested bundleIdentifier" "$T/ac-item-nested.xml" "bundleIdentifier"

# Negative 6: multiple <channel> elements.
cat > "$T/ac-two-channels.xml" <<EOF
<?xml version="1.0" standalone="yes"?>
<rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
  <channel>
    <sparkle:bundleIdentifier>com.nyanako.inputmethod.shanjie</sparkle:bundleIdentifier>
    <item>
      <sparkle:version>$TEST_VER</sparkle:version>
      <description sparkle:format="markdown">- Test release notes</description>
      <enclosure url="$TEST_URL" length="$TEST_LEN" type="application/octet-stream" sparkle:edSignature="BBBB"/>
    </item>
    <item>
      <sparkle:version>1.3.1</sparkle:version>
      <enclosure url="$PRIOR_URL" length="11111" type="application/octet-stream" sparkle:edSignature="AAAA"/>
    </item>
  </channel>
  <channel>
    <sparkle:bundleIdentifier>com.example.evil</sparkle:bundleIdentifier>
  </channel>
</rss>
EOF
appcast_refuse "two channels" "$T/ac-two-channels.xml" "<channel>"

echo "sparkle-notes: $count release notes + synthetic cases + appcast_check ok"
