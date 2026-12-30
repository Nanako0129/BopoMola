#!/usr/bin/env bash
# Tests scripts/ci-changes.sh (docs/spec/release-and-ci.md §1.2): each case feeds a list of paths and compares the eight lines it prints,
# names and values (`run=… core=… mac_app=… win=… win_msi=… linux=… linux_fcitx5_old=… python=…`, in that order).
# ci.yml's `changes` job runs this before it uses the script's output; any wrong case fails that job.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fails=0
n=0

fmt() {
  local run core mac_app win win_msi linux linux_fcitx5_old python
  read -r run core mac_app win win_msi linux linux_fcitx5_old python <<< "$1"
  printf 'run=%s core=%s mac_app=%s win=%s win_msi=%s linux=%s linux_fcitx5_old=%s python=%s' \
    "$run" "$core" "$mac_app" "$win" "$win_msi" "$linux" "$linux_fcitx5_old" "$python"
}

check() {   # check "<run> <core> <mac_app> <win> <win_msi> <linux> <linux_fcitx5_old> <python>" path...
  local want
  want=$(fmt "$1"); shift
  local got
  got=$(printf '%s\n' "$@" | "$here/ci-changes.sh" | tr '\n' ' ' | sed 's/ $//')
  n=$((n + 1))
  if [ "$got" != "$want" ]; then
    echo "FAIL: [$*] -> '$got', expected '$want'"
    fails=$((fails + 1))
  fi
}

ALL="true true true true true true true true"
NONE="false false false false false false false false"

check_empty() {   # no input at all
  local want got
  want=$(fmt "$ALL")
  got=$("$here/ci-changes.sh" < /dev/null | tr '\n' ' ' | sed 's/ $//')
  n=$((n + 1))
  if [ "$got" != "$want" ]; then echo "FAIL: [empty input] -> '$got', expected '$want'"; fails=$((fails + 1)); fi
}

check_no_trailing_nl() {   # last line without a trailing newline is still processed
  local want got
  want=$(fmt "true true true true false true false true")
  got=$(printf 'docs/x.md\ncore/src/lib.rs' | "$here/ci-changes.sh" | tr '\n' ' ' | sed 's/ $//')
  n=$((n + 1))
  if [ "$got" != "$want" ]; then echo "FAIL: [no trailing nl] -> '$got', expected '$want'"; fails=$((fails + 1)); fi
}

# Documentation, site, and benchmark records only: nothing runs.
check "$NONE" docs/spec/x.md
check "$NONE" site/data/bench.json eval/bench/kpi/v1.json eval/bench/results/v1.json README.md
check "$NONE" macos/README.md windows/README.md linux/README.md scripts/deploy-site.sh

# Single-platform shells:
# macOS shell only: swift and shell only.
check "true false true false false false false false" macos/Sources/ShanjieKit/Shell.swift
check "true false true false false false false false" macos/Tests/ShanjieKitTests/PackSwitchTests.swift docs/x.md
# Linux engine / settings only: linux-engine and linux-settings-old (not linux-fcitx5-old).
check "true false false false false true false false" linux/engine/src/main.rs
check "true false false false false true false false" linux/settings/src/main.rs
check "true false false false false true false false" linux/settings-file/src/lib.rs
check "true false false false false true false false" linux/packaging/build.sh
# Linux fcitx5 addon and C header: linux-engine and linux-fcitx5-old.
check "true false false false false true true false" linux/fcitx5/src/bopomola.cpp
check "true false false false false true true false" linux/fcitx5-client/include/bopomola_client.h
check "true false false false false true true true" linux/ci/old-distro.sh
# Linux fcitx5-client Rust source (not C header): linux-engine only.
check "true false false false false true false false" linux/fcitx5-client/src/lib.rs
# Linux packaging (deb/rpm/repo scripts & keyring): linux-engine + linux-settings-old + python (test_linux_release_workflow.py); skips Windows/macOS/core.
check "true false false false false true false true" packaging/linux/install-test.sh
check "true false false false false true true true" packaging/linux/distros.json
check "true false false false false true false true" packaging/linux/bopomola-archive-keyring.asc
# Windows crates shared with linux/engine & linux/fcitx5-client via path dep / #[path]: windows + windows-msi + linux-engine.
check "true false false true true true false false" windows/proto/src/lib.rs
check "true false false true true true false false" windows/host/src/engine.rs
check "true false false true true true false false" windows/tip/src/lib.rs
# Windows-only crates & scripts (not read by Linux): windows + windows-msi only; no core/macOS/Linux/Python.
check "true false false true true false false false" windows/settings/src/lib.rs
check "true false false true true false false true" scripts/windows/build-msi.ps1
# Windows signing & feed-body scripts: also run python (workflow security tests & check-feed-body.sh check them against release.yml).
check "true false false true true false false true" scripts/windows/sign-windows.ps1
check "true false false true true false false true" scripts/windows/test-sign-windows.ps1
check "true false false true true false false true" windows/settings/check-feed-body.sh
check "true false false true true false false true" windows/settings/src/updater.rs

# Cross-surface union:
check "true false true true true false false false" macos/Sources/ShanjieKit/Shell.swift windows/settings/src/lib.rs
check "true false true true true true false false" macos/Sources/ShanjieKit/Shell.swift windows/host/src/main.rs
check "true false true false false true false false" macos/Sources/ShanjieKit/Shell.swift linux/engine/src/main.rs

# Core, CLI, eval, tools, and data:
# core/*: all runtime platforms + python, skips 60m windows-msi and C++-only linux-fcitx5-old on PR.
check "true true true true false true false true" core/src/lib.rs
check "true true true true false true false true" macos/Sources/ShanjieKit/Shell.swift core/src/lib.rs
# cli/*: core + mac_app (swift/shell build shanjie-eval) + win (rowstats) + python; skips linux & win_msi.
check "true true true true false false false true" cli/src/main.rs
# eval/golden/*: also runs mac_app (swift runs macOS-only libm/Accelerate goldens).
check "true true true true false false false true" eval/golden/digits-score.txt
# eval/* (e.g. reported typos): core + win (rowstats) + python; skips macOS, linux, win_msi.
check "true true false true false false false true" eval/dev/user-reported.txt
# Pure Python benchmark/KPI and release-workflow scripts (checked by changes + python, incl. shanjie-settings updater parity): python only.
check "true false false false false false false true" tools/bench.py
check "true false false false false false false true" tools/test_bench.py eval/bench/results/v1.json docs/releases/v1.md
check "true false false false false false false true" tools/kpi.py tools/test_kpi.py
check "true false false false false false false true" .github/workflows/release.yml
check "true false false false false false false true" .github/workflows/release.yml docs/releases/v1.3.2.md site/install.html README.md
check "true false false false false false false true" scripts/test-sparkle-notes.sh
check "true false false false false false false true" tools/test_linux_release_workflow.py tools/test_sign_windows_workflow.py
check "true false false true true false false true" .github/workflows/release.yml scripts/windows/sign-windows.ps1
check "true false false false false true false true" .github/workflows/release.yml packaging/linux/repo-build.sh
# Other tools/*: core (cli/tests invokes build_probe.py) + python; skips macOS, windows, linux.
check "true true false false false false false true" tools/build_probe.py
check "true true true false false false false true" macos/Sources/ShanjieKit/Shell.swift tools/build_probe.py
# data/*: everything except C++-only linux-fcitx5-old.
check "true true true true true true false true" data/lexicon/names-add.tsv
check "true true true true true true false true" windows/tip/src/lib.rs data/lexicon/names-add.tsv

# Conservative fallback (everything runs):
check "$ALL" Cargo.lock
check "$ALL" Cargo.toml
check "$ALL" .github/workflows/ci.yml
check "$ALL" .github/workflows/release.yml.bak
check "$ALL" scripts/test-sparkle-notes.sh.x
check "$ALL" scripts/build-app.sh
check "$ALL" scripts/fetch-models.sh
check "$ALL" LICENSES/x
check "$ALL" LICENSES/data.md
check "$ALL" macos/Sources/ShanjieKit/Shell.swift Cargo.lock

# Prefix traps: only the whole folder names count.
check "$ALL" macosx/a
check "$ALL" windowsfoo/a
check "$ALL" linuxfoo/a
check "$ALL" corefoo/a
check "$ALL" clifoo/a
check "$ALL" evalfoo/a
check "$ALL" toolsfoo/a
check "$ALL" datafoo/a
check "$ALL" scripts/windowsx.sh
check "$ALL" scripts/windows
check "$ALL" packaging/linuxfoo/a
check "$ALL" packaging/other/a
# linux/fcitx5x/ does not match linux/fcitx5/*, falls into linux/* (no linux_fcitx5_old).
check "true false false false false true false false" linux/fcitx5x/a

# Blank lines are ignored; no paths at all means everything runs.
check "true false true false false false false false" "" macos/a.swift ""
check "$ALL" "" ""
check_empty
check_no_trailing_nl

if [ "$fails" -ne 0 ]; then echo "test-ci-changes: $fails of $n cases failed"; exit 1; fi
echo "test-ci-changes: $n cases passed"
