#!/bin/bash
# Headless fcitx5 E2E for the 善解 addon (LINUX-C5 §2.3 item 2; docs/spec/linux.md §7.8): a private D-Bus session and a private
# fcitx5 with only keyboard, dbus, dbusfrontend, kimpanel and this addon (`--disable=all`; dbus depends on keyboard), configuration, data and runtime folders in a fresh temp
# folder; the test speaks org.fcitx.Fcitx.InputMethod1 / InputContext1 and mocks org.kde.impanel over D-Bus. Nothing of the desktop's fcitx5 is touched.
# usage: linux/fcitx5/e2e/e2e.sh <libbopomola.so> <bopomola-engine built with --features dev> [repo root holding data/]
# The addon must have been linked with a client built with BOPOMOLA_ENGINE_PATH=<that engine> and --features dev.
# Needs: fcitx5 (with the dbus, dbusfrontend and kimpanel modules), dbus-run-session, python3 with gi. Exit 0 only when every check passes.
set -euo pipefail
SO=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
ENGINE=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
ROOT=${3:-$(cd "$(dirname "$0")/../../.." && pwd)}
HERE=$(cd "$(dirname "$0")" && pwd)
[ -f "$SO" ] || { echo "no addon at $SO"; exit 2; }
[ -x "$ENGINE" ] || { echo "no engine binary at $ENGINE"; exit 2; }
[ -d "$ROOT/data/lm" ] || { echo "no models under $ROOT/data"; exit 2; }
FRONTEND=$(find /usr/lib /usr/lib64 -name libdbusfrontend.so -print -quit 2>/dev/null || true)
[ -n "$FRONTEND" ] || { echo "no fcitx5 dbusfrontend module"; exit 2; }
KIMPANEL="$(dirname "$FRONTEND")/libkimpanel.so"
[ -f "$KIMPANEL" ] || { echo "no fcitx5 kimpanel module at $KIMPANEL"; exit 2; }
T=$(mktemp -d)
mkdir -p "$T/addons" "$T/data/fcitx5/addon" "$T/data/fcitx5/inputmethod" "$T/config/fcitx5" "$T/run"
chmod 700 "$T/run"
cp "$SO" "$T/addons/libbopomola.so"
cp "$ROOT/linux/fcitx5/data/bopomola-addon.conf" "$T/data/fcitx5/addon/bopomola.conf"
cp "$ROOT/linux/fcitx5/data/bopomola-im.conf" "$T/data/fcitx5/inputmethod/bopomola.conf"
# One group whose first (and so inactive-state) input method is this addon's: every new input context types with it. The second one is there
# to be switched to.
cat >| "$T/config/fcitx5/profile" <<'PROFILE'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=bopomola

[Groups/0/Items/0]
Name=bopomola
Layout=

[Groups/0/Items/1]
Name=keyboard-us
Layout=

[GroupOrder]
0=Default
PROFILE
cat >| "$T/inner.sh" <<'INNER'
set -euo pipefail
fcitx5 --disable=all --enable=keyboard,dbus,dbusfrontend,kimpanel,bopomola 2>> "$T/fcitx5.err" &
FCITX=$!
cleanup() { kill "$FCITX" 2>/dev/null || true; wait "$FCITX" 2>/dev/null || true; }
trap cleanup EXIT
FCITX_PID=$FCITX python3 "$HERE/fcitx5_e2e.py"
INNER
export FCITX_ADDON_DIRS="$T/addons:$(dirname "$FRONTEND")" XDG_DATA_HOME="$T/data" XDG_CONFIG_HOME="$T/config" XDG_RUNTIME_DIR="$T/run"
export BOPOMOLA_DATA="$ROOT" HOME="$T" ENGINE HERE T
rc=0
dbus-run-session -- bash "$T/inner.sh" || rc=$?
# R2: fcitx5's stderr (the engine inherits it) holds only fixed lines, never typed text.
if grep -q -e '測' -e '試' -e '你' -e '電' "$T/fcitx5.err" 2>/dev/null; then echo "FAIL typed text in stderr"; rc=1; fi
if [ "$rc" != 0 ]; then echo "--- fcitx5 stderr (last 40 lines)"; tail -40 "$T/fcitx5.err" 2>/dev/null || true; fi
rm -rf "$T"
exit "$rc"
