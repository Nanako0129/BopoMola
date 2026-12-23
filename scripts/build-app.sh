#!/bin/bash
# Build the input method bundle (docs/spec/macos-shell.md §1, §1.2, docs/spec/install-and-update.md §2.3, §2.1, §2.6, §6.1, §2.2–§2.4): the Rust
# core, the Swift shell, the bundle with its data, model and licenses, Sparkle.framework (no XPC services) and the standalone
# updater 善解更新.app in Contents/Helpers (docs/spec/install-and-update.md §4), then an ad-hoc signature (without the
# hardened runtime, see the signing step) with the four App Sandbox entitlements on the input method only. Used locally and in CI;
# it never touches a keychain, installs or launches the app. Developer ID signing happens only in
# .github/workflows/release.yml, which signs the app with its own literal copy of the same entitlements.
#
#   scripts/build-app.sh
#
# Environment (all optional):
#   SHANJIE_VERSION  e.g. 0.1.0; otherwise the newest git tag (v0.1.0 -> 0.1.0), otherwise 0.0.0
#   BUNDLE_ID        default com.nyanako.inputmethod.shanjie.dev, the development ID (docs/spec/install-and-update.md §2.1, §2.6, §6.1). The
#                    shipping ID com.nyanako.inputmethod.shanjie is passed explicitly (release.yml;
#                    `make bundle BUNDLE_ID=com.nyanako.inputmethod.shanjie`). The ID alone decides:
#                      shipping ID  善解輸入法.app, 善解輸入法 / BopoMola, with container-migration.plist
#                      any other    善解（開發版）.app, 善解（開發版） / BopoMola (Dev), no migration list
#                    The input mode ID, the connection name, the helper's bundle ID (<ID>.updater), the preferences domain and
#                    the sandbox container all follow the ID.
#   OUT_DIR          default build, relative to the repository; the app is $OUT_DIR/<folder above>
#   SHANJIE_UPDATE_TEST_FEED, SHANJIE_UPDATE_TEST_KEY
#                    both or neither: a local test build for the update device check (docs/spec/install-and-update.md
#                    §10.4) with a test feed URL and a test EdDSA public key instead of the production ones below.
#                    Refused when CI is set. scripts/check-app.sh rejects such a build unless given the same two
#                    variables; release.yml's verify always rejects it.
#   SHANJIE_RELEASE_BUILD
#                    1 only in release.yml's build job: marks the bundle as a release build. The updater starts only in
#                    a release or an update test build (Info.plist ShanjieUpdateBuild: release, test, or local for
#                    every other build), so a copy built here and installed never reads the production feed. Requires
#                    the shipping BUNDLE_ID.
#   SHANJIE_TIMING   1: the timing build (docs/spec/semantic-rerank.md §8.6), compiled with -DSHANJIE_TIMING; the only app build with the
#                    prediction row's timing log (docs/spec/macos-shell.md §14.4). A measuring build only:
#                    refused together with SHANJIE_RELEASE_BUILD. Unset, the swift build command is the same as without it.
#
# The folder name is the user-facing name; the executable (Contents/MacOS/shanjie), the bundle ID and
# the release asset (bopomola-<version>-macos.zip) keep the ASCII name.
set -euo pipefail

# Sparkle (docs/spec/install-and-update.md §2.2, §3.7, §7.2–§7.4). Production values, written here and nowhere else in this script; no
# environment variable overrides them (the test build above is a separate, local-only option). scripts/check-app.sh and
# release.yml compare the bundle's Info.plist with their own copies of these literals.
SPARKLE_PUBLIC_KEY='cM3S7qQf78Hi2yH5gwD+nZm5T/6Vw05tD9ZWET3Rcew='
SPARKLE_FEED_URL='https://raw.githubusercontent.com/Nanako0129/BopoMola/main/appcast.xml'

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
fail() { echo "error: $*" >&2; exit 1; }

# Contract ITEM-E §3.7 F9(d): refuse caller-supplied RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS (which could smuggle cfg flags).
[ -z "${RUSTFLAGS:-}" ] && [ -z "${CARGO_ENCODED_RUSTFLAGS:-}" ] \
  || fail "RUSTFLAGS and CARGO_ENCODED_RUSTFLAGS must be unset when building the app"

# The model is not in git (docs/spec/models.md); check it before spending time on the build.
[ -f data/lm/bigram.sjlm ] || fail "data/lm/bigram.sjlm is missing. Download the sj-lm-7-9.7m release asset:
  gh release download sj-lm-7-9.7m -R Nanako0129/BopoMola -p bigram.sjlm -D data/lm"
shasum -a 256 -c data/bigram.sjlm.sha256 >/dev/null \
  || fail "data/lm/bigram.sjlm does not match data/bigram.sjlm.sha256; download sj-lm-7-9.7m again"
[ -f data/lm/classes.sjc ] || fail "data/lm/classes.sjc is missing (the word-class term of the model, S2k). Download the sj-wc-6-512c release asset:
  gh release download sj-wc-6-512c -R Nanako0129/BopoMola -p classes.sjc -D data/lm"
shasum -a 256 -c data/classes.sjc.sha256 >/dev/null \
  || fail "data/lm/classes.sjc does not match data/classes.sjc.sha256; download sj-wc-6-512c again"
# The Kneser-Ney side file (docs/spec/decoder.md §3.3): bound to sj-lm-7-9.7m's hash; the core turns the term on
# when it sits beside the model, and the small model below records its SHA-256.
[ -f data/lm/kn.sjkn ] || fail "data/lm/kn.sjkn is missing (the Kneser-Ney side file of the model). Download the sj-kn-2-397k release asset:
  gh release download sj-kn-2-397k -R Nanako0129/BopoMola -p kn.sjkn -D data/lm"
shasum -a 256 -c data/kn.sjkn.sha256 >/dev/null \
  || fail "data/lm/kn.sjkn does not match data/kn.sjkn.sha256; download sj-kn-2-397k again"
# The small model behind 語意校正 (docs/spec/semantic-rerank.md §8.3), paired with sj-lm-7-9.7m's and sj-kn-2-397k's hashes (SJTL0006).
[ -f data/lm/tinylm.sjtl ] || fail "data/lm/tinylm.sjtl is missing (the small model of 語意校正, S7c). Download the sj-sr-10-31m release asset (會意 SJ-SR-10-31M):
  gh release download sj-sr-10-31m -R Nanako0129/BopoMola -p tinylm.sjtl -D data/lm"
shasum -a 256 -c data/tinylm.sjtl.sha256 >/dev/null \
  || fail "data/lm/tinylm.sjtl does not match data/tinylm.sjtl.sha256; download sj-sr-10-31m (會意 SJ-SR-10-31M) again"
# The trigram table of the formal profile (docs/spec/decoder.md §3.4): bound to the bigram model's hash; the core loads it from beside the model.
[ -f data/lm/trigram.sjt3 ] || fail "data/lm/trigram.sjt3 is missing (the trigram table of the formal profile). Download the sj-cx-3-7.7m release asset:
  gh release download sj-cx-3-7.7m -R Nanako0129/BopoMola -p trigram.sjt3 -D data/lm"
shasum -a 256 -c data/trigram.sjt3.sha256 >/dev/null \
  || fail "data/lm/trigram.sjt3 does not match data/trigram.sjt3.sha256; download sj-cx-3-7.7m again"
# The trigram table of the chat profile (docs/spec/decoder.md §3.6): bound to the same bigram.sjlm; the core loads it from beside the model too, and a
# missing one would silently leave chat on the bigram.
[ -f data/lm/trigram-chat.sjt3 ] || fail "data/lm/trigram-chat.sjt3 is missing (the trigram table of the chat profile, docs/spec/decoder.md §3.4). Download the sj-cx-3-950k release asset:
  gh release download sj-cx-3-950k -R Nanako0129/BopoMola -p trigram-chat.sjt3 -D data/lm"
shasum -a 256 -c data/trigram-chat.sjt3.sha256 >/dev/null \
  || fail "data/lm/trigram-chat.sjt3 does not match data/trigram-chat.sjt3.sha256; download sj-cx-3-950k again"
# The colloquial table of the chat rerank (docs/spec/semantic-rerank.md §4.6) and the list that attributes the public sentences
# its counts come from (docs/spec/semantic-rerank.md §4.7): both are assets of the data release sj-cl-2-69k, and both must match the hashes recorded in git.
[ -f data/lm/colloquial.sjlm ] || fail "data/lm/colloquial.sjlm is missing (the colloquial table, 常談). Download the sj-cl-2-69k release assets:
  gh release download sj-cl-2-69k -R Nanako0129/BopoMola -p colloquial.sjlm -p colloquial-attribution.tsv -D data/lm"
[ -s data/lm/colloquial-attribution.tsv ] || fail "data/lm/colloquial-attribution.tsv is missing or empty (the attribution list of the colloquial table). Download the sj-cl-2-69k release assets:
  gh release download sj-cl-2-69k -R Nanako0129/BopoMola -p colloquial.sjlm -p colloquial-attribution.tsv -D data/lm"
shasum -a 256 -c data/colloquial.sjlm.sha256 data/colloquial-attribution.tsv.sha256 >/dev/null \
  || fail "data/lm/colloquial.sjlm or colloquial-attribution.tsv does not match its data/*.sha256; download sj-cl-2-69k again"
# The one list of bundled models and their About-page names (docs/spec/models.md): hashes against data/*.sha256 and data/lm.
scripts/check-models.sh build "$ROOT" || exit 1
# The lexicon, pack and licence files every package carries: scripts/bundled-data.txt is the one list (LINUX-C9a §2.2 item 6).
BUNDLED=()
for manifest in scripts/bundled-data.txt scripts/bundled-data-macos.txt; do
  while IFS=$'\t' read -r kind f; do
    case "$kind" in '' | '#'*) continue ;; lexicon | pack | license | resource) ;; *) fail "$manifest: unknown kind '$kind'" ;; esac
    [ -f "$f" ] || fail "$f is missing"
    BUNDLED+=("$kind" "$f")
  done < "$manifest"
done
[ "${#BUNDLED[@]}" -gt 0 ] || fail "scripts/bundled-data.txt lists no file"
[ -f LICENSES/Sparkle-MIT.txt ] || fail "LICENSES/Sparkle-MIT.txt is missing"

SHIPPING_ID=com.nyanako.inputmethod.shanjie
BUNDLE_ID="${BUNDLE_ID:-$SHIPPING_ID.dev}"
[[ "$BUNDLE_ID" =~ ^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]] || fail "BUNDLE_ID '$BUNDLE_ID' is not a reverse-DNS identifier"
# docs/spec/install-and-update.md §2.1, §2.6, §6.1: the names by ID (scripts/check-app.sh and install-ime.sh use the same table). The base display
# name must equal the folder name.
if [ "$BUNDLE_ID" = "$SHIPPING_ID" ]; then
  NAME_ZH=善解輸入法 NAME_EN=BopoMola
else
  NAME_ZH=善解（開發版） NAME_EN="BopoMola (Dev)"
fi
OUT_DIR="${OUT_DIR:-build}"
# rm -rf below acts on $OUT_DIR/<name>.app: keep it inside the repository.
[[ -n "$OUT_DIR" && "$OUT_DIR" != /* && "/$OUT_DIR/" != */../* ]] || fail "OUT_DIR must be a relative path inside the repository"

VERSION="${SHANJIE_VERSION:-}"
if [ -z "$VERSION" ]; then
  VERSION="$(git tag --list 'v[0-9]*' --sort=-v:refname 2>/dev/null | head -n 1 || true)"
  VERSION="${VERSION#v}"
fi
VERSION="${VERSION:-0.0.0}"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "version '$VERSION' is not MAJOR.MINOR.PATCH"

FEED_URL="$SPARKLE_FEED_URL"
ED_KEY="$SPARKLE_PUBLIC_KEY"
if [ -n "${SHANJIE_UPDATE_TEST_FEED:-}${SHANJIE_UPDATE_TEST_KEY:-}" ]; then
  [ -z "${CI:-}" ] || fail "the update test build is local only (CI is set)"
  [ -n "${SHANJIE_UPDATE_TEST_FEED:-}" ] && [ -n "${SHANJIE_UPDATE_TEST_KEY:-}" ] \
    || fail "SHANJIE_UPDATE_TEST_FEED and SHANJIE_UPDATE_TEST_KEY go together"
  # Sparkle 2.9.3 refuses file:// for the feed and the download ("The download request URL must use http or https",
  # measured 2026-10-16), so a local test feed is served over http from this machine only. App Transport Security does
  # not block http to 127.0.0.1 without any NSAppTransportSecurity key (measured 2026-10-16: 200 from 127.0.0.1,
  # NSURLErrorDomain -1022 from http://example.com, same binary).
  [[ "$SHANJIE_UPDATE_TEST_FEED" =~ ^(https://|http://127\.0\.0\.1(:[0-9]+)?/)[^[:space:]\<\>\&]+$ ]] \
    || fail "SHANJIE_UPDATE_TEST_FEED is not an https:// or http://127.0.0.1 URL"
  [ "$SHANJIE_UPDATE_TEST_KEY" != "$SPARKLE_PUBLIC_KEY" ] || fail "the update test build must not use the production key"
  FEED_URL="$SHANJIE_UPDATE_TEST_FEED"
  ED_KEY="$SHANJIE_UPDATE_TEST_KEY"
fi
UPDATE_BUILD=local
RELEASE_FLAGS=()
case "${SHANJIE_RELEASE_BUILD:-}" in
  "") ;;
  1) [ "$ED_KEY" = "$SPARKLE_PUBLIC_KEY" ] || fail "SHANJIE_RELEASE_BUILD and the update test build exclude each other"
     [ "$BUNDLE_ID" = "$SHIPPING_ID" ] || fail "SHANJIE_RELEASE_BUILD=1 requires BUNDLE_ID=$SHIPPING_ID (docs/spec/install-and-update.md §2.1, §2.6, §6.1)"
     UPDATE_BUILD=release
     RELEASE_FLAGS=(-Xswiftc -DSHANJIE_RELEASE_BUILD) ;;
  *) fail "SHANJIE_RELEASE_BUILD must be 1 or unset" ;;
esac
[ "$ED_KEY" = "$SPARKLE_PUBLIC_KEY" ] || UPDATE_BUILD="test"
# An EdDSA public key is 32 bytes: 44 base64 characters ending in one '='.
[[ "$ED_KEY" =~ ^[A-Za-z0-9+/]{43}=$ ]] || fail "the Sparkle public key is not 44 base64 characters"

TIMING_FLAGS=()
case "${SHANJIE_TIMING:-}" in
  "") ;;
  1) [ -z "${SHANJIE_RELEASE_BUILD:-}" ] || fail "SHANJIE_TIMING and SHANJIE_RELEASE_BUILD exclude each other"
     TIMING_FLAGS=(-Xswiftc -DSHANJIE_TIMING) ;;
  *) fail "SHANJIE_TIMING must be 1 or unset" ;;
esac

cargo build --release --locked -p core
# The evaluation CLI builds lexicon-core.sjlx, predidx-core.sjpi and bigram.sjli below (docs/spec/lexicon-binary.md §7, docs/spec/prediction-index-binary.md §5,
# docs/spec/models.md §2.4); scripts/check-app.sh rebuilds them with the same binary.
cargo build --release --locked -p cli --bin shanjie-eval
# --force-resolved-versions: Sparkle exactly as macos/Package.resolved pins it, never re-resolved.
swift build -c release --package-path macos --force-resolved-versions ${TIMING_FLAGS[@]+"${TIMING_FLAGS[@]}"} \
  ${RELEASE_FLAGS[@]+"${RELEASE_FLAGS[@]}"}
BIN_DIR="$(swift build -c release --package-path macos --force-resolved-versions --show-bin-path)"
BIN="$BIN_DIR/Shanjie"
[ -x "$BIN" ] || fail "the Swift build produced no executable"
[ -d "$BIN_DIR/Sparkle.framework" ] || fail "the Swift build left no Sparkle.framework beside the executable"
# Whether an unsigned host may update is compiled into 善解更新 (docs/spec/install-and-update.md §4.3, DeveloperID.developmentMark). Look at
# the executable, not at the flags given above: a release build with the mark would skip the signature check, and a mark missing from any
# other build means the text changed and this check sees nothing.
UPDATER_MARK='development build: update signatures are not enforced'
if grep -qaF "$UPDATER_MARK" "$BIN_DIR/ShanjieUpdater"; then
  [ "$UPDATE_BUILD" != release ] || fail "the release updater was compiled without SHANJIE_RELEASE_BUILD"
else
  [ "$UPDATE_BUILD" = release ] || fail "the updater lacks its development mark; the release check above it would see nothing"
fi

mkdir -p "$ROOT/$OUT_DIR"
# Keeps Spotlight and LaunchServices from indexing local bundles, so the system never finds (or
# launches) a build/ copy of the input method by its bundle ID.
touch "$ROOT/$OUT_DIR/.metadata_never_index"

# The prediction row's timing log writes when keys were typed (docs/spec/macos-shell.md §14.4): only the measuring build carries it. Look at the
# executable, not at the flags given above. A measuring build without the text means the text changed and this check sees nothing.
PRED_LOG_MARK='the prediction timing log file was refused'
if grep -qaF "$PRED_LOG_MARK" "$BIN"; then
  [ "${SHANJIE_TIMING:-}" = 1 ] || fail "the executable carries the prediction timing log without SHANJIE_TIMING=1"
else
  [ "${SHANJIE_TIMING:-}" != 1 ] || fail "the measuring build lacks the prediction timing log, or its error text changed"
fi

APP="$ROOT/$OUT_DIR/$NAME_ZH.app"
# Both folder names, not only this ID's: a bundle left from a build with the other ID would otherwise sit next to this one
# and be checked, wrapped by `make installer` or run by mistake.
rm -rf "$ROOT/$OUT_DIR/善解輸入法.app" "$ROOT/$OUT_DIR/善解（開發版）.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/zh-Hant.lproj" "$APP/Contents/Resources/en.lproj" \
  "$APP/Contents/Resources/LICENSES"
cp "$BIN" "$APP/Contents/MacOS/shanjie"

# Sparkle.framework in Contents/Frameworks/Updater (the executable's rpath besides SwiftPM's @loader_path,
# macos/Package.swift), with no XPC services, no Autoupdate and no Updater.app: the input method only probes the feed
# (SUEnableInstallerLauncherService false), and the install runs in 善解更新.app, outside the sandbox, with its own copy of the
# framework, which keeps Autoupdate and Updater.app (docs/spec/install-and-update.md §2.2, §2.3, §3.6, §2.4, §2.5, §7.2). With no XPC service in the
# bundle, the system has nothing to remember by path (the folder name Updater is history from the earlier layout, where Installer.xpc was kept and the framework's folder had to change whenever the services did; docs/spec/install-and-update.md §2.2–§2.4).
strip_xpc() {  # strip_xpc <Sparkle.framework>: Versions/B/XPCServices and the top-level symlink to it
  rm -rf "$1/Versions/B/XPCServices" "$1/XPCServices"
  [ -z "$(find "$1" -name '*.xpc')" ] || fail "an .xpc is left in $1"
  for code in "$1/Versions/B/Autoupdate" "$1/Versions/B/Updater.app"; do
    [ -e "$code" ] || fail "$code is missing; Sparkle's layout changed"
  done
}
mkdir -p "$APP/Contents/Frameworks/Updater"
ditto "$BIN_DIR/Sparkle.framework" "$APP/Contents/Frameworks/Updater/Sparkle.framework"
SPARKLE="$APP/Contents/Frameworks/Updater/Sparkle.framework"
strip_xpc "$SPARKLE"
# Only the probe runs here: two programs fewer that could be submitted outside the sandbox (S6). Not a mitigation against
# code already running in the process, only less to ship.
# The top-level symlinks to them go too, or they would dangle.
rm -rf "$SPARKLE/Versions/B/Autoupdate" "$SPARKLE/Versions/B/Updater.app" "$SPARKLE/Autoupdate" "$SPARKLE/Updater.app"

# 善解更新.app (docs/spec/install-and-update.md §4.1–§4.5, §2.4, §2.5, §7.2): not sandboxed, not LSUIElement, and no SU* keys:
# Sparkle reads those from the host, the input method that contains it. Its own Sparkle.framework has no XPC
# services either.
HELPER="$APP/Contents/Helpers/善解更新.app"
ENABLE="$APP/Contents/Helpers/善解輸入法"
[ -x "$BIN_DIR/ShanjieUpdater" ] || fail "the Swift build produced no ShanjieUpdater executable"
[ -x "$BIN_DIR/ShanjieEnable" ] || fail "the Swift build produced no ShanjieEnable executable"
mkdir -p "$HELPER/Contents/MacOS" "$HELPER/Contents/Resources" "$HELPER/Contents/Frameworks"
cp "$BIN_DIR/ShanjieUpdater" "$HELPER/Contents/MacOS/shanjie-updater"
install -m 755 "$BIN_DIR/ShanjieEnable" "$ENABLE"
# 善解設定.app (docs/spec/macos-shell.md §9.1, SETTINGS-PROC-1): the settings window in its own process, started by the input method
# with posix_spawn. LSUIElement; sandboxed with only app-sandbox and inherit (it takes the input method's sandbox), signed with the
# identifier $BUNDLE_ID.settings. No Sparkle and no core: the executable links neither (check-app.sh asserts it).
SETTINGS_APP="$APP/Contents/Helpers/善解設定.app"
[ -x "$BIN_DIR/ShanjieSettings" ] || fail "the Swift build produced no ShanjieSettings executable"
mkdir -p "$SETTINGS_APP/Contents/MacOS"
install -m 755 "$BIN_DIR/ShanjieSettings" "$SETTINGS_APP/Contents/MacOS/shanjie-settings"
# One ID per build, in both Info.plists: the handshake refuses a settings program from another build (an input method still running
# from before an update). Not a security measure; holding the two pipes is the only authentication (docs/spec/macos-shell.md §9.4).
BUILD_ID="$(uuidgen)"
ditto "$BIN_DIR/Sparkle.framework" "$HELPER/Contents/Frameworks/Sparkle.framework"
HSPARKLE="$HELPER/Contents/Frameworks/Sparkle.framework"
strip_xpc "$HSPARKLE"

RES="$APP/Contents/Resources"
# The lexicon and the optional word packs, as scripts/bundled-data.txt lists them (the comments there say what each file is): lexicon files in
# Resources, pack files in Resources/packs (the shell passes Resources/packs to shanjie_engine_new_packs). Licences go in below.
# digits.tsv is copied in this loop before lexicon-core.sjlx is built: the lexicon file carries the digit table (docs/spec/lexicon-binary.md §5).
mkdir -p "$RES/packs"
for ((i = 0; i < ${#BUNDLED[@]}; i += 2)); do
  case "${BUNDLED[i]}" in lexicon | resource) cp "${BUNDLED[i+1]}" "$RES/" ;; pack) cp "${BUNDLED[i+1]}" "$RES/packs/" ;; esac
done
# lexicon-core.sjlx: the always-on lexicon precompiled from the four texts and variant-order.tsv just copied, and the digit table of the digits.tsv
# just copied (docs/spec/lexicon-binary.md §7). Optional for the core (without it the engine builds the lexicon and the digit table from the texts, and
# nothing says so), so check-app.sh requires it and rebuilds it to compare.
target/release/shanjie-eval lexbin build --lexicon "$RES" --out "$RES/lexicon-core.sjlx"
# english-auto.sjea: the sorted binary image of english.tsv copied in the loop above (docs/spec/english-mixed.md §1.2). Keep english.tsv in place for src_size checks.
target/release/shanjie-eval engauto build --lexicon "$RES" --out "$RES/english-auto.sjea"
# predidx-core.sjpi: the prediction index of that lexicon (docs/spec/prediction-index-binary.md §5), bound to the .sjlx just built, to data/lm/bigram.sjlm and
# to the two side files beside it (kn.sjkn, classes.sjc), the three files this script has hashed against their recorded hashes above and copies below. Optional for the core (without it the engine builds the index at run
# time, and nothing says so), so check-app.sh requires it and rebuilds it to compare.
target/release/shanjie-eval predidx build --lexicon "$RES" --lm data/lm/bigram.sjlm --out "$RES/predidx-core.sjpi"
while IFS=$'\t' read -r mf _; do cp -L "data/lm/$mf" "$RES/"; done < data/models.tsv   # -L: the worktree's model may be a symlink; models.tsv is the one list
# bigram.sjli: the word offsets and back-off weights of the bigram.sjlm just copied (the file this script hashed against data/bigram.sjlm.sha256), precompiled
# beside it (docs/spec/models.md §2.4). Not a model (no row in models.tsv): derived from one. Optional for the core (without it the engine builds the two
# tables on the heap at load time, and nothing says so), so check-app.sh requires it and rebuilds it to compare.
target/release/shanjie-eval lmidx build --lm "$RES/bigram.sjlm" --out "$RES/bigram.sjli"
cp data/models.tsv "$RES/"
swift scripts/make-icon.swift "$RES/shanjie.tiff"
scripts/compile-app-icon.sh "$RES"   # the app icon (docs/spec/macos-shell.md §1.4): Assets.car and AppIcon.icns
cp "$RES/AppIcon.icns" "$HELPER/Contents/Resources/"   # the helper's Dock icon while it runs
cat > "$HELPER/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <!-- The helper has no .lproj of its own; without these, Sparkle's dialogs follow the development region (English).
       With them the framework picks its own zh_TW strings for a zh-Hant system (checked in a VM). -->
  <key>CFBundleLocalizations</key><array><string>zh-Hant</string><string>en</string></array>
  <key>CFBundleAllowMixedLocalizations</key><true/>
  <key>CFBundleExecutable</key><string>shanjie-updater</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID.updater</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>善解更新</string>
  <key>CFBundleDisplayName</key><string>善解更新</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
EOF
plutil -lint "$HELPER/Contents/Info.plist" >/dev/null
cat > "$SETTINGS_APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>zh-Hant</string>
  <key>CFBundleExecutable</key><string>shanjie-settings</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID.settings</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>善解設定</string>
  <key>CFBundleDisplayName</key><string>善解設定</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
  <key>ShanjieBuildID</key><string>$BUILD_ID</string>
</dict>
</plist>
EOF
plutil -lint "$SETTINGS_APP/Contents/Info.plist" >/dev/null

# The licence files of scripts/bundled-data.txt (-L: the worktree's colloquial-attribution.tsv may be a symlink), then the attribution file
# (scripts/attribution.sh: the one copy of its text, shared with the Linux packages and the Windows installer).
for ((i = 0; i < ${#BUNDLED[@]}; i += 2)); do
  case "${BUNDLED[i]}" in license) cp -L "${BUNDLED[i+1]}" "$RES/LICENSES/" ;; esac
done
# Sparkle.framework ships in Contents/Frameworks/Updater: its MIT notice with the bundled third-party notices (Sparkle's LICENSE, 2.11.1).
cp LICENSES/Sparkle-MIT.txt "$RES/LICENSES/"
scripts/attribution.sh > "$RES/LICENSES/CC-BY-SA-4.0-attribution.txt"

# One input mode (docs/spec/macos-shell.md §7); the keyboard layout is chosen in its menu, not by mode.
MODE="$BUNDLE_ID.zhuyin"
strings_for() {  # strings_for <lproj> <name>
  cat > "$RES/$1/InfoPlist.strings" <<EOF
"CFBundleName" = "$2";
"CFBundleDisplayName" = "$2";
"$MODE" = "$2";
EOF
}
strings_for zh-Hant.lproj "$NAME_ZH"
strings_for en.lproj "$NAME_EN"

mode() {
  cat <<EOF
      <key>$1</key>
      <dict>
        <key>TISIntendedLanguage</key><string>zh-Hant</string>
        <key>TISIconIsTemplate</key><true/>
        <key>tsInputModeAlternateMenuIconFileKey</key><string>shanjie.tiff</string>
        <key>tsInputModeCharacterRepertoireKey</key><array><string>Hant</string><string>Han</string></array>
        <key>tsInputModeDefaultStateKey</key><true/>
        <key>tsInputModeIsVisibleKey</key><true/>
        <key>tsInputModeMenuIconFileKey</key><string>shanjie.tiff</string>
        <key>tsInputModePaletteIconFileKey</key><string>shanjie.tiff</string>
        <key>tsInputModePrimaryInScriptKey</key><true/>
        <key>tsInputModeScriptKey</key><string>smTradChinese</string>
      </dict>
EOF
}

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>shanjie</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>$NAME_EN</string>
  <!-- Finder applies the localized names only when this base display name equals the folder name
       ($NAME_ZH.app); the English name comes from en.lproj. Unverified on a real system. -->
  <key>CFBundleDisplayName</key><string>$NAME_ZH</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundleIconName</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
  <key>LSHasLocalizedDisplayName</key><true/>
  <key>LSEnvironment</key>
  <dict>
    <key>MallocSpaceEfficient</key><string>1</string>
  </dict>
  <key>NSPrincipalClass</key><string>NSApplication</string>
  <key>InputMethodConnectionName</key><string>${BUNDLE_ID}_Connection</string>
  <key>InputMethodServerControllerClass</key><string>ShanjieInputController</string>
  <key>InputMethodServerDelegateClass</key><string>ShanjieInputController</string>
  <key>TICapsLockLanguageSwitchCapable</key><true/>
  <key>TISInputSourceID</key><string>$BUNDLE_ID</string>
  <key>TISIntendedLanguage</key><string>zh-Hant</string>
  <!-- Sparkle (docs/spec/install-and-update.md §2.2, §3.7). No SUEnableJavaScript and no
       SUEnableDownloaderService; SUEnableInstallerLauncherService false (no XPC services: the install is 善解更新.app's, which
       reads the feed and the key from here). A local build never starts the updater. -->
  <key>ShanjieUpdateBuild</key><string>$UPDATE_BUILD</string>
  <key>ShanjieBuildID</key><string>$BUILD_ID</string>
  <key>SUFeedURL</key><string>$FEED_URL</string>
  <key>SUPublicEDKey</key><string>$ED_KEY</string>
  <key>SURequireSignedFeed</key><true/>
  <key>SURequireFeedBundleIdentifier</key><true/>
  <key>SUVerifyUpdateBeforeExtraction</key><true/>
  <key>SUAllowsAutomaticUpdates</key><false/>
  <key>SUAllowsPackageUpdates</key><false/>
  <key>SUAllowsKeyRotationBeforeExtraction</key><false/>
  <key>SUEnableAutomaticChecks</key><false/>
  <key>SUEnableInstallerLauncherService</key><false/>
  <key>SUEnableSystemProfiling</key><false/>
  <key>tsInputMethodCharacterRepertoireKey</key><array><string>Hant</string></array>
  <key>tsInputMethodIconFileKey</key><string>shanjie.tiff</string>
  <key>ComponentInputModeDict</key>
  <dict>
    <key>tsInputModeListKey</key>
    <dict>
$(mode "$MODE")
    </dict>
    <key>tsVisibleInputModeOrderedArrayKey</key>
    <array>
      <string>$MODE</string>
    </array>
  </dict>
</dict>
</plist>
EOF
plutil -lint "$APP/Contents/Info.plist" >/dev/null

# docs/spec/install-and-update.md §2.1: only the shipping ID carries the migration list. With no list the system is expected not to move
# the user's data into a development or throwaway build's container (an inference; CI asserts it,
# scripts/test-sandbox-migration.sh). Preferences are not listed: the system moved them by itself
# (the same test asserts it). New-word learning lives in the same learning.tsv, so it moves with the folder.
if [ "$BUNDLE_ID" = "$SHIPPING_ID" ]; then
  cat > "$RES/container-migration.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Move</key>
  <array>
    <string>${ApplicationSupport}/shanjie</string>
  </array>
</dict>
</plist>
PLIST
  plutil -lint "$RES/container-migration.plist" >/dev/null
fi

# docs/spec/install-and-update.md §2.3, §2.2, §3.6: exactly four entitlements, derived from BUNDLE_ID: the
# sandbox, the network (the feed probe), read-only access to the file the user picks in the open panel (the 雙拼 custom scheme
# import, docs/spec/macos-shell.md §9.3) and the IMK connection name (must equal InputMethodConnectionName above). Checked by
# scripts/check-entitlements.sh; release.yml signs with its own literals. The file stays next to the app
# in $OUT_DIR (ignored by git).
ENTITLEMENTS="$ROOT/$OUT_DIR/.entitlements-$BUNDLE_ID.plist"
cat > "$ENTITLEMENTS" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>com.apple.security.app-sandbox</key><true/>
  <key>com.apple.security.network.client</key><true/>
  <key>com.apple.security.files.user-selected.read-only</key><true/>
  <key>com.apple.security.temporary-exception.mach-register.global-name</key>
  <array>
    <string>${BUNDLE_ID}_Connection</string>
  </array>
</dict>
</plist>
PLIST
plutil -lint "$ENTITLEMENTS" >/dev/null
# 善解設定.app: exactly the sandbox and inherit (it runs in the input method's sandbox). check-entitlements.sh compares the set.
SETTINGS_ENTITLEMENTS="$ROOT/$OUT_DIR/.entitlements-$BUNDLE_ID.settings.plist"
cat > "$SETTINGS_ENTITLEMENTS" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>com.apple.security.app-sandbox</key><true/>
  <key>com.apple.security.inherit</key><true/>
</dict>
</plist>
PLIST
plutil -lint "$SETTINGS_ENTITLEMENTS" >/dev/null

# Every file readable by others and none writable by group or others (cp keeps a source file's 0600 and a umask may leave
# group write; a root-owned bundle in /Library must load for the user and must not be changeable by anyone else,
# docs/spec/install-and-update.md §2.4, §2.5, §7.2); check-app.sh asserts both.
chmod -R a+rX,go-w "$APP"

# Ad-hoc, inside out, never --deep (docs/spec/install-and-update.md §2.4, §2.5, §7.2): the helper's Autoupdate, Updater.app and framework, the
# helper app (no entitlements), then the input method's framework (no Autoupdate or Updater.app left in it), then the input
# method, the only one with --entitlements. Removing parts broke each framework's own seal, hence signing them here. No
# hardened runtime: with it, library validation refuses the ad-hoc Sparkle.framework (dyld: "mapping process and mapped file
# (non-platform) have different Team IDs", measured 2026-10-16 with --selftest), since ad-hoc code has no Team ID to match; the
# sandbox does not need it. The shipped app gets the runtime from release.yml's Developer ID signature.
for code in "$HSPARKLE/Versions/B/Autoupdate" "$HSPARKLE/Versions/B/Updater.app" "$HSPARKLE" "$HELPER" "$SPARKLE"; do
  codesign --force --sign - "$code"
done
codesign --force --sign - --identifier "$BUNDLE_ID.enable" "$ENABLE"
codesign --force --sign - --entitlements "$SETTINGS_ENTITLEMENTS" "$SETTINGS_APP"
codesign --force --sign - --entitlements "$ENTITLEMENTS" "$APP"
# Under a strict umask (e.g. 077 on hardened runners), codesign writes Contents/_CodeSignature/CodeResources
# as 0600 (lacking o+r). Modes are not part of the code signature, so normalize again before verifying (same
# as release.yml after stapling).
chmod -R a+rX,go-w "$APP"
codesign --verify --strict --deep "$APP"
case "$UPDATE_BUILD" in
  release) echo "built $APP ($BUNDLE_ID $VERSION, ad-hoc, release build: the updater starts)" ;;
  test) echo "built $APP ($BUNDLE_ID $VERSION, ad-hoc, UPDATE TEST BUILD: test feed and key, the updater starts)" ;;
  *) echo "built $APP ($BUNDLE_ID $VERSION, ad-hoc, local build: the updater never starts)" ;;
esac
