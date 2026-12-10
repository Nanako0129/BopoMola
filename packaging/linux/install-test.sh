#!/bin/bash
# The install test of the Linux packages (LINUX-C9a §2.4; docs/spec/linux.md §9), run as root in a clean container of the same distribution
# with no repository checkout (so no data/ folder): /t holds only the two packages, this script, the E2E scripts and the expected lists
# written by `build.sh expected` on the runner.
#
#   install-test.sh deb|rpm <version>
#
# Order: the packages' dependencies and the test tools, the user `tester`, the removal snapshot's self-test and the "before" snapshot;
# the engine alone must be refused; both packages installed; file list and modes; tester reads every data file; --version, package
# version and component <version> agree; the E2E on the installed paths (as tester); the same E2E with bigram.sjlm removed must fail;
# purge; the "after" snapshot equals the "before" one.
set -euo pipefail
fmt="$1" want_version="$2"
T=/t
fail() { echo "FAIL $*" >&2; exit 1; }
pass() { echo "PASS $*"; }
ENGINE_PKG="$(ls "$T"/bopomola-engine[_-]*."$fmt")"
DATA_PKG="$(ls "$T"/bopomola-data[_-]*."$fmt")"

# ---- dependencies and tools ----
if [ "$fmt" = deb ]; then
  export DEBIAN_FRONTEND=noninteractive
  # Minimized Ubuntu container images exclude /usr/share/doc/* via dpkg path-exclude, skipping packaged doc/license files while
  # dpkg -L still lists them; remove it before apt-get install and before snap-before so unpacked files match the package manifest.
  rm -f /etc/dpkg/dpkg.cfg.d/excludes
  apt-get update -q
  # The engine's own dependencies (from its fields, versions and our own data package left out), then the E2E tools.
  deps="$(dpkg-deb -f "$ENGINE_PKG" Depends Recommends | sed -E 's/^[A-Za-z-]+: //; s/\([^)]*\)//g' | tr ',' '\n' | sed 's/[[:space:]]//g' | grep -v '^bopomola-' | grep . || true)"
  # shellcheck disable=SC2086
  apt-get install -yq --no-install-recommends $deps ibus gir1.2-ibus-1.0 python3 python3-gi dbus util-linux passwd findutils diffutils
else
  deps="$(rpm -qp --requires --recommends "$ENGINE_PKG" | grep -Ev '^(rpmlib\(|bopomola-)' | awk '{print $1}' || true)"
  # shellcheck disable=SC2086
  dnf install -y $deps ibus ibus-libs python3 python3-gobject /usr/bin/dbus-run-session /usr/sbin/useradd /usr/sbin/runuser findutils diffutils
fi
id tester >/dev/null 2>&1 || useradd -m tester

# Report only (§2.3 item 3, docs/spec/linux.md §9): whether the distribution's ibus package has a trigger on /usr/share/ibus/component.
# The packages ship no maintainer script either way; the E2E below (default cache) is what must pass.
if [ "$fmt" = deb ]; then
  if grep -Eq '^interest(-noawait)?[[:space:]]+/usr/share/ibus/component' /var/lib/dpkg/info/ibus.triggers 2>/dev/null; then echo "TRIGGER ibus: dpkg trigger on /usr/share/ibus/component present"
  else echo "TRIGGER ibus: no dpkg trigger on /usr/share/ibus/component"; fi
else
  if rpm -q --filetriggers ibus 2>/dev/null | grep -q /usr/share/ibus/component; then echo "TRIGGER ibus: rpm file trigger on /usr/share/ibus/component present"
  else echo "TRIGGER ibus: no rpm file trigger on /usr/share/ibus/component"; fi
fi

# ---- removal snapshot (§2.4 item 6) ----
# Excluded: only the package databases, /var/lib/{dpkg,apt,rpm,dnf}, and where those are links, their targets (Fedora keeps the rpm database
# in /usr/lib/sysimage/rpm behind the /var/lib/rpm link, and dnf5 its state in /usr/lib/sysimage/libdnf5, the place of dnf4's /var/lib/dnf).
EXCLUDE=(/var/lib/dpkg /var/lib/apt /var/lib/rpm /var/lib/dnf)
if [ -L /var/lib/rpm ]; then EXCLUDE+=("$(readlink -f /var/lib/rpm)"); fi
if [ -d /usr/lib/sysimage/libdnf5 ]; then EXCLUDE+=(/usr/lib/sysimage/libdnf5); fi
snapshot() {
  local args=() p
  for p in "${EXCLUDE[@]}"; do args+=(-path "$p" -prune -o); done
  find /usr /etc /var/lib -xdev "${args[@]}" -print | LC_ALL=C sort
}
snapshot > /tmp/snap-a
touch /var/lib/bopomola-snapshot-self-test
snapshot > /tmp/snap-b
rm -f /var/lib/bopomola-snapshot-self-test
if diff -q /tmp/snap-a /tmp/snap-b >/dev/null; then fail "snapshot self-test: one more file was not seen"; fi
pass "snapshot self-test: one more file is seen"
snapshot > /tmp/snap-before

# ---- dependency refusal (§2.4 item 5) ----
if [ "$fmt" = deb ]; then
  if apt-get install -yq "$ENGINE_PKG"; then fail "apt installed the engine without the data package"; fi
  if dpkg-query -W -f='${Status}' bopomola-engine 2>/dev/null | grep -q 'install ok installed'; then fail "the engine is installed after the refusal"; fi
else
  if dnf install -y "$ENGINE_PKG"; then fail "dnf installed the engine without the data package"; fi
  if rpm -q bopomola-engine >/dev/null 2>&1; then fail "the engine is installed after the refusal"; fi
fi
pass "the engine alone is refused"

# ---- install (§2.4 item 1) ----
if [ "$fmt" = deb ]; then apt-get install -yq "$DATA_PKG" "$ENGINE_PKG"; else dnf install -y "$DATA_PKG" "$ENGINE_PKG"; fi

# File list and modes of the installed packages, in the form of the expected lists.
installed_list() {
  local p
  if [ "$fmt" = deb ]; then
    dpkg -L "$1" | while IFS= read -r p; do
      if [ "$p" = /. ]; then echo ./; elif [ -d "$p" ] && [ ! -L "$p" ]; then echo ".$p/"; else echo ".$p"; fi
    done
  else
    rpm -ql "$1"
  fi
}
for name in bopomola-engine bopomola-data; do
  installed_list "$name" | LC_ALL=C sort > "/tmp/inst-$name"
  sed 's/ elf$//' "$T/expected-$name.txt" | LC_ALL=C sort > "/tmp/exp-$name"
  [ -s "/tmp/exp-$name" ] || fail "$name: empty expected list"
  diff -u "/tmp/exp-$name" "/tmp/inst-$name" || fail "$name: installed files differ from the expected list"
  while IFS= read -r e; do
    p="${e#.}"; p="${p%/}"; [ -n "$p" ] || p=/
    st="$(stat -c '%A %U:%G' "$p")"
    if [ -d "$p" ]; then want="drwxr-xr-x root:root"
    elif grep -qxF "$e elf" "$T/expected-$name.txt"; then want="-rwxr-xr-x root:root"
    else want="-rw-r--r-- root:root"; fi
    [ "$st" = "$want" ] || fail "$name: $p is $st, expected $want"
  done < "/tmp/exp-$name"
  pass "$name: installed files, owners and modes"
done

# ---- everything else runs as tester (§2.4 item 2) ----
as_tester() { runuser -u tester -- env -i HOME=/home/tester USER=tester PATH=/usr/sbin:/usr/bin:/sbin:/bin LANG=C.UTF-8 \
  XDG_DATA_HOME=/home/tester/.local/share XDG_CONFIG_HOME=/home/tester/.config XDG_CACHE_HOME=/home/tester/.cache "$@"; }
as_tester find /usr/share/bopomola -type f -exec cat {} + > /dev/null || fail "tester cannot read every file under /usr/share/bopomola"
pass "tester reads every file under /usr/share/bopomola"

# ---- version (§2.4 item 3) ----
v_engine="$(as_tester /usr/libexec/bopomola/bopomola-engine --version)"
if [ "$fmt" = deb ]; then v_pkg="$(dpkg-query -W -f='${Version}' bopomola-engine)"; else v_pkg="$(rpm -q --qf '%{VERSION}' bopomola-engine)"; fi
v_xml="$(sed -n 's|.*<version>\(.*\)</version>.*|\1|p' /usr/share/ibus/component/bopomola.xml)"
echo "versions: engine '$v_engine', package '$v_pkg', component '$v_xml', build '$want_version'"
[ "$v_engine" = "$v_pkg" ] && [ "$v_pkg" = "$v_xml" ] && [ "$v_xml" = "$want_version" ] || fail "the three versions differ"
pass "engine --version, package version and component <version> agree"

# ---- E2E on the installed paths (§2.4 item 4) ----
as_tester bash "$T/e2e-installed.sh" "$T/ibus_e2e.py" || fail "the installed E2E failed"
pass "installed E2E"
# Without the bigram model the same test must fail: the engine reads only /usr/share/bopomola/data.
rm /usr/share/bopomola/data/lm/bigram.sjlm
neg_rc=0
neg_out="$(as_tester bash "$T/e2e-installed.sh" "$T/ibus_e2e.py" 2>&1)" || neg_rc=$?
printf '%s\n' "$neg_out"
[ "$neg_rc" -ne 0 ] || fail "the installed E2E passed without bigram.sjlm"
grep -qF 'engine never handled a key' <<< "$neg_out" || fail "negative E2E failed for an unexpected reason (missing 'engine never handled a key')"
! grep -qF 'FAIL ibus-daemon CRITICAL:' <<< "$neg_out" || fail "negative E2E hit an ibus-daemon CRITICAL error"
pass "installed E2E fails without bigram.sjlm"

# ---- purge and compare (§2.4 item 6) ----
if [ "$fmt" = deb ]; then apt-get purge -yq bopomola-engine bopomola-data; else dnf remove -y bopomola-engine bopomola-data; fi
snapshot > /tmp/snap-after
diff -u /tmp/snap-before /tmp/snap-after || fail "files under /usr /etc /var/lib differ after purge"
pass "purge leaves /usr /etc /var/lib as before the install"
echo "INSTALL TEST PASSED ($fmt, $want_version)"
