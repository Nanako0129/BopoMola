#!/bin/bash
# Headless IBus E2E on the installed packages (LINUX-C9a §2.4 item 4; docs/spec/linux.md §6, §7), run as an ordinary user by
# packaging/linux/install-test.sh. Unlike e2e.sh it points nothing at a checkout: ibus-daemon keeps the distribution's default cache (no
# --cache=none) and reads /usr/share/ibus/component/bopomola.xml (IBUS_COMPONENT_PATH unset), and BOPOMOLA_DATA=/nonexistent, which a
# release build must ignore (LINUX-C2S §2.4): the engine has to load /usr/share/bopomola/data. Only the D-Bus session and the daemon's
# socket are private (a temporary folder).
# usage: e2e-installed.sh <ibus_e2e.py>    Needs: ibus, dbus-run-session, python3 with gi and the IBus 1.0 typelib.
set -euo pipefail
PY="$1"
C=/usr/share/ibus/component/bopomola.xml
[ "$(id -u)" != 0 ] || { echo "FAIL run as an ordinary user, not root"; exit 2; }
# The component runs exactly the installed engine, and no placeholder is left.
python3 - "$C" <<'EOF'
import re, sys, xml.etree.ElementTree as ET
path = sys.argv[1]
text = open(path, encoding="utf-8").read()
exec_ = ET.parse(path).getroot().findtext("exec")
assert exec_ == "/usr/libexec/bopomola/bopomola-engine --ibus", f"component <exec> is {exec_!r}"
assert not re.search(r"@[A-Za-z_]+@", text), "a @...@ placeholder is left in the component"
print("PASS component <exec> is the installed engine, no placeholder")
EOF
T=$(mktemp -d)
cat > "$T/inner.sh" <<'EOF'
set -euo pipefail
ibus-daemon --single --panel=disable --config=disable --address="$IBUS_ADDRESS" 2>> "$T/daemon.err" &
DAEMON=$!
cleanup() { kill "$DAEMON" 2>/dev/null || true; wait "$DAEMON" 2>/dev/null || true; }
trap cleanup EXIT
for _ in $(seq 1 100); do [ -S "${IBUS_ADDRESS#unix:path=}" ] && break; sleep 0.1; done
python3 "$PY"
EOF
unset IBUS_COMPONENT_PATH
export IBUS_ADDRESS="unix:path=$T/ibus.sock" BOPOMOLA_DATA=/nonexistent T PY
export XDG_DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}" XDG_CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}" XDG_CACHE_HOME="${XDG_CACHE_HOME:-$HOME/.cache}"
mkdir -p "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME"
rc=0
dbus-run-session -- bash "$T/inner.sh" || rc=$?
[ ! -e "$XDG_DATA_HOME/bopomola" ] || { echo "FAIL learning folder created"; rc=1; }
if grep -q CRITICAL "$T/daemon.err" 2>/dev/null; then echo "FAIL ibus-daemon CRITICAL:"; grep CRITICAL "$T/daemon.err" | sort | uniq -c | head -5; rc=1; fi
rm -rf "$T"
exit "$rc"
