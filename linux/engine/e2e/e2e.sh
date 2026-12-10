#!/bin/bash
# Headless IBus E2E for bopomola-engine (docs/spec/linux.md §6): a private D-Bus session and two private ibus-daemons (A, and B
# for the second-engine check) on sockets in a fresh temp folder, sharing one XDG_DATA_HOME; the component XML points at the
# given engine binary; nothing of the desktop's IBus is touched.
# usage: linux/engine/e2e/e2e.sh <path to bopomola-engine built with --features dev> [repo root holding data/]
# The 19 marks are checked under key scheme 2 and punctuation layout 2 (the Linux defaults, LINUX-C8); also the backtick symbol menu and Shift+Space full width.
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
# --verbose: without it ibus-daemon starts components with stdout and stderr on /dev/null (bus/component.c), so the engine's
# `rerank threads` line below would never reach daemon.err. It adds only DEBUG and WARNING lines of the daemon (CRITICAL is printed either way).
ibus-daemon --single --panel=disable --config=disable --cache=none --verbose --address="$IBUS_ADDRESS" 2>> "$T/daemon.err" &
DAEMON=$!
# ibus-daemon refuses to start when IBUS_ADDRESS already reaches a daemon: B gets its own address in its environment.
IBUS_ADDRESS="$IBUS_ADDRESS2" ibus-daemon --single --panel=disable --config=disable --cache=none --address="$IBUS_ADDRESS2" 2>> "$T/daemon2.err" &
DAEMON2=$!
cleanup() { kill "$DAEMON" "$DAEMON2" 2>/dev/null || true; wait "$DAEMON" "$DAEMON2" 2>/dev/null || true; }
trap cleanup EXIT
for _ in $(seq 1 100); do [ -S "${IBUS_ADDRESS#unix:path=}" ] && [ -S "${IBUS_ADDRESS2#unix:path=}" ] && break; sleep 0.1; done
DAEMON_PID=$DAEMON python3 "$HERE/ibus_e2e.py"
EOF
export IBUS_ADDRESS="unix:path=$T/ibus.sock" IBUS_ADDRESS2="unix:path=$T/ibus2.sock" IBUS_COMPONENT_PATH="$T/component" BOPOMOLA_DATA="$ROOT" HERE T
export XDG_DATA_HOME="$T/data" XDG_CONFIG_HOME="$T/config" XDG_CACHE_HOME="$T/cache"
rc=0
dbus-run-session -- bash "$T/inner.sh" || rc=$?
# A malformed IBus value shows up only as a CRITICAL in a daemon's stderr (the test still passes): count it as a failure.
for e in "$T/daemon.err" "$T/daemon2.err"; do
  if grep -q CRITICAL "$e" 2>/dev/null; then echo "FAIL ibus-daemon CRITICAL:"; grep CRITICAL "$e" | sort | uniq -c | head -5; rc=1; fi
done
# R2: the engine's stderr (it shares the daemons') holds only fixed English lines, never typed text.
if grep -q -e '測' -e '試' -e '你' -e '電' "$T/daemon.err" "$T/daemon2.err" 2>/dev/null; then echo "FAIL typed text in stderr"; rc=1; fi
# LINUX-MT-2 (docs/spec/linux.md §2): the engine reads its rerank threads back before it is installed and prints them with the CPU count;
# the engine that got installed is set to 4 on 4 or more CPUs, else it stays at 1.
line=$(grep -a -m1 -E '^bopomola-engine: rerank threads [0-9]+ \(parallelism [0-9]+\)$' "$T/daemon.err" || true)
if [ -z "$line" ]; then
  echo "FAIL no 'bopomola-engine: rerank threads' line in the daemon's stderr"; rc=1
else
  n=$(printf '%s\n' "$line" | sed -E 's/^.*rerank threads ([0-9]+) .*$/\1/')
  p=$(printf '%s\n' "$line" | sed -E 's/^.*\(parallelism ([0-9]+)\)$/\1/')
  want=1; [ "$p" -ge 4 ] && want=4
  if [ "$n" = "$want" ]; then echo "ok $line"; else echo "FAIL $line (want $want)"; rc=1; fi
fi
rm -rf "$T"
exit "$rc"
