#!/usr/bin/env bash
# Decides which of ci.yml's test jobs have anything to test (docs/spec/release-and-ci.md §1.2). Reads the changed paths on stdin, one per line,
# and prints eight lines in fixed order:
#   run=…              whether any test job runs at all: true unless every path is documentation (docs/, specs included), the website
#                      (site/, its data files included) or a cross-version benchmark record (eval/bench/results/ and eval/bench/kpi/),
#                      which no build or test reads. LICENSES/ is bundled into the app and MSI, so it always turns everything on.
#   core=…             PR runs the five release `core-pr` shards, `debug` core/cli steps, `debug-tests`, `windows` core/rowstats steps,
#                      `windows-tests`, `rowstats` (with `win`), and `swift`'s `macOS-only core checks (PR)`.
#   mac_app=…          PR runs the macOS `swift` and `shell` jobs.
#   win=…              PR runs `windows`, `windows-crates` (and the Linux-side Windows crate tests in `debug`).
#   win_msi=…          PR runs `windows-msi` (x64 & arm64) and `windows-release-ids`. Pure `core/*` / `cli/*` / `eval/*` PRs skip them
#                      because `windows` and `windows-crates` already build and test all x64/i686/arm64 Windows binaries; `windows-msi`
#                      and `windows-release-ids` still run on `windows/*`, `scripts/windows/*`, `data/*`, `LICENSES/*`,
#                      root/non-Linux-packaging/CI changes, and every non-narrowed `main` push.
#   linux=…            PR runs `linux-engine` (IBus, socket, and fcitx5 headless E2Es; `linux/settings` tests) and `linux-settings-old`.
#   linux_fcitx5_old=… PR runs `linux-fcitx5-old` (C++ addon compile check on Ubuntu 22.04 and Debian 12; reads `linux/fcitx5/*` and
#                      `linux/fcitx5-client/include/*`; its script is in `linux/ci/`, its images in
#                      `packaging/linux/distros.json`).
#   python=…           PR runs `python` (tools/data/eval tests, Linux/Windows release workflow tests, and Rust-vs-Python parity checks).
# The seven surface flags narrow every pull request, and on a push to main also allow pure `python`/release-workflow commits
# (run=true, python=true, all other six flags false) to run only `changes` + `python` when the previous main push run succeeded.
# Unrecognized paths or empty input turn everything on (run more, never less). scripts/test-ci-changes.sh tests these rules.
#
#   git diff --name-only BASE...HEAD | scripts/ci-changes.sh >> "$GITHUB_OUTPUT"
set -euo pipefail

run=false
core=false
mac_app=false
win=false
win_msi=false
linux=false
linux_fcitx5_old=false
python=false
seen=false

set_all() {
  run=true
  core=true
  mac_app=true
  win=true
  win_msi=true
  linux=true
  linux_fcitx5_old=true
  python=true
}

while IFS= read -r f || [ -n "$f" ]; do
  [ -n "$f" ] || continue
  seen=true
  case "$f" in
    LICENSES/*) set_all ;;
    docs/* | docs/spec/* | site/* | site/data/* | scripts/deploy-site.sh | *.md | eval/bench/results/* | eval/bench/kpi/*) ;;
    macos/*) run=true; mac_app=true ;;
    linux/fcitx5/* | linux/fcitx5-client/include/*) run=true; linux=true; linux_fcitx5_old=true ;;
    linux/ci/* | packaging/linux/distros.json) run=true; linux=true; linux_fcitx5_old=true; python=true ;;
    linux/*) run=true; linux=true ;;
    packaging/linux/*) run=true; linux=true; python=true ;;
    windows/proto/* | windows/host/* | windows/tip/*) run=true; win=true; win_msi=true; linux=true ;;
    scripts/windows/build-msi.ps1 | scripts/windows/sign-windows.ps1 | scripts/windows/test-sign-windows.ps1 | scripts/windows/JsignNameLauncher.java) run=true; win=true; win_msi=true; python=true ;;
    windows/settings/check-feed-body.sh | windows/settings/src/updater.rs) run=true; win=true; win_msi=true; python=true ;;
    windows/* | scripts/windows/*) run=true; win=true; win_msi=true ;;
    core/*) run=true; core=true; mac_app=true; win=true; linux=true; python=true ;;
    cli/*) run=true; core=true; mac_app=true; win=true; python=true ;;
    eval/golden/*) run=true; core=true; mac_app=true; win=true; python=true ;;
    eval/*) run=true; core=true; win=true; python=true ;;
    .github/workflows/release.yml | scripts/test-sparkle-notes.sh | tools/test_linux_release_workflow.py | tools/test_sign_windows_workflow.py | tools/bench.py | tools/test_bench.py | tools/kpi.py | tools/test_kpi.py) run=true; python=true ;;
    tools/*) run=true; core=true; python=true ;;
    data/*) run=true; core=true; mac_app=true; win=true; win_msi=true; linux=true; python=true ;;
    *) set_all ;;
  esac
done
if [ "$seen" = false ]; then set_all; fi
printf 'run=%s\ncore=%s\nmac_app=%s\nwin=%s\nwin_msi=%s\nlinux=%s\nlinux_fcitx5_old=%s\npython=%s\n' \
  "$run" "$core" "$mac_app" "$win" "$win_msi" "$linux" "$linux_fcitx5_old" "$python"
