#!/bin/bash
# Headless IBus E2E for bopomola-engine (docs/spec/linux.md §6): a private D-Bus session and a private ibus-daemon on a socket in a
# fresh temp folder; the component XML points at the given engine binary; nothing of the desktop's IBus is touched.
# usage: linux/engine/e2e/e2e.sh <path to bopomola-engine> [repo root holding data/]
# Needs: ibus (ibus-daemon), dbus-run-session, python3 with gi and IBus 1.0 typelib. Exit 0 only when every check passes.
set -euo pipefail
ENGINE=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
ROOT=${2:-$(cd "$(dirname "$0")/../../.." && pwd)}
HERE=$(cd "$(dirname "$0")" && pwd)
[ -x "$ENGINE" ] || { echo "no engine binary at $ENGINE"; exit 2; }
[ -d "$ROOT/data/lm" ] || { echo "no models under $ROOT/data"; exit 2; }
T=$(mktemp -d)
mkdir -p "$T/component" "$T/data" "$T/config" "$T/cache"
python3 -c 'import sys, xml.etree.ElementTree as ET; t = ET.parse(sys.argv[1]); t.find(".//exec").text = f"{sys.argv[3]} --ibus"; t.write(sys.argv[2], encoding="utf-8", xml_declaration=True)' "$ROOT/linux/engine/data/bopomola.xml.in" "$T/component/bopomola.xml" "$ENGINE"
cat >| "$T/inner.sh" <<'EOF'
set -euo pipefail
ibus-daemon --single --panel=disable --config=disable --cache=none --address="$IBUS_ADDRESS" 2>> "$T/daemon.err" &
DAEMON=$!
cleanup() { kill "$DAEMON" 2>/dev/null || true; wait "$DAEMON" 2>/dev/null || true; }
trap cleanup EXIT
for _ in $(seq 1 100); do [ -S "${IBUS_ADDRESS#unix:path=}" ] && break; sleep 0.1; done
python3 "$HERE/ibus_e2e.py"
EOF
export IBUS_ADDRESS="unix:path=$T/ibus.sock" IBUS_COMPONENT_PATH="$T/component" BOPOMOLA_DATA="$ROOT" HERE T
export XDG_DATA_HOME="$T/data" XDG_CONFIG_HOME="$T/config" XDG_CACHE_HOME="$T/cache"
rc=0
dbus-run-session -- bash "$T/inner.sh" || rc=$?
[ ! -e "$T/data/bopomola" ] || { echo "FAIL learning folder created"; rc=1; }
# A malformed IBus value shows up only as a CRITICAL in the daemon's stderr (the test still passes): count it as a failure.
if grep -q CRITICAL "$T/daemon.err" 2>/dev/null; then echo "FAIL ibus-daemon CRITICAL:"; grep CRITICAL "$T/daemon.err" | sort | uniq -c | head -5; rc=1; fi
rm -rf "$T"
exit "$rc"
