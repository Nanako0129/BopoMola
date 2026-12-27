#!/bin/bash
# The install test of the Linux packages (LINUX-C9a / LINUX-C9a2 §3.4; docs/spec/linux.md §9), run as root in a clean container
# of the same distribution with no repository checkout (so no data/ folder): /t holds only the four packages, this script, the
# E2E scripts and the expected lists written by `build.sh expected` on the runner.
#
#   install-test.sh deb|rpm|pkg <version>
#
# Order: the packages' dependencies and test tools, user `tester`, trigger reports, snapshot self-test & snap-before;
# dependency refusals (engine alone, fcitx5 alone, settings alone); all four packages installed; file lists/owners/modes;
# ldd & entry-point path checks; tester reads /usr/share/bopomola; 6-way version match; 4 settings CLI/root tests;
# fcitx5 E2E & IBus E2E on installed paths; negative E2E with bigram.sjlm removed; purge & snap-after == snap-before.
set -euo pipefail
fmt="$1" want_version="$2"
T=/t
fail() { echo "FAIL $*" >&2; exit 1; }
pass() { echo "PASS $*"; }
ext_of() {
  case "$1" in
    deb) echo deb ;;
    rpm) echo rpm ;;
    pkg) echo pkg.tar.zst ;;
    *) fail "unsupported fmt '$1'" ;;
  esac
}
ext="$(ext_of "$fmt")"
if [ "$fmt" = pkg ]; then
  LIBEXEC_DIR="${BOPOMOLA_LIBEXEC_DIR:-/usr/lib/bopomola}"
else
  LIBEXEC_DIR="${BOPOMOLA_LIBEXEC_DIR:-/usr/libexec/bopomola}"
fi
export BOPOMOLA_LIBEXEC_DIR="$LIBEXEC_DIR"
ENGINE_PKG="$(ls "$T"/bopomola-engine[_-]*."$ext")"
SETTINGS_PKG="$(ls "$T"/bopomola-settings[_-]*."$ext")"
FCITX5_PKG="$(ls "$T"/bopomola-fcitx5[_-]*."$ext")"
DATA_PKG="$(ls "$T"/bopomola-data[_-]*."$ext")"

# ---- dependencies and tools ----
case "$fmt" in
  deb)
    export DEBIAN_FRONTEND=noninteractive
    # Minimized Ubuntu container images exclude /usr/share/doc/* via dpkg path-exclude, skipping packaged doc/license files while
    # dpkg -L still lists them; remove it before apt-get install and before snap-before so unpacked files match the package manifest.
    rm -f /etc/dpkg/dpkg.cfg.d/excludes
    apt-get update -q
    # Aggregate runtime dependencies of all three binary packages (stripping versions, taking first alternative of `|`, dropping bopomola-*).
    mapfile -t deps < <(
      for p in "$ENGINE_PKG" "$SETTINGS_PKG" "$FCITX5_PKG"; do
        dpkg-deb -f "$p" Depends Recommends
      done \
        | sed -E 's/^[A-Za-z-]+: //; s/\([^)]*\)//g' \
        | tr ',' '\n' \
        | sed -E 's/\|.*$//; s/[[:space:]]//g' \
        | grep -v '^bopomola-' \
        | grep . \
        | LC_ALL=C sort -u || true
    )
    apt-get install -yq --no-install-recommends "${deps[@]}" \
      ibus gir1.2-ibus-1.0 fcitx5 fcitx5-modules python3 python3-gi dbus util-linux passwd findutils diffutils ;;
  rpm)
    mapfile -t deps < <(
      for p in "$ENGINE_PKG" "$SETTINGS_PKG" "$FCITX5_PKG"; do
        rpm -qp --requires --recommends "$p"
      done \
        | grep -Ev '^(rpmlib\(|rtld\(|bopomola-)' \
        | awk '{print $1}' \
        | LC_ALL=C sort -u || true
    )
    . "$T/fedora-mirrors.sh"
    fedora_mirrors
    dnf install -y "${deps[@]}" \
      ibus ibus-libs fcitx5 python3 python3-gobject /usr/bin/dbus-run-session /usr/sbin/useradd /usr/sbin/runuser findutils diffutils ;;
  pkg)
    arch="$(uname -m)"
    case "$arch" in
      x86_64)
        keyring=archlinux
        cat > /etc/pacman.d/mirrorlist <<'EOF'
Server = https://geo.mirror.pkgbuild.com/$repo/os/$arch
Server = https://mirror.rackspace.com/archlinux/$repo/os/$arch
Server = https://mirrors.kernel.org/archlinux/$repo/os/$arch
EOF
        ;;
      aarch64)
        keyring=archlinuxarm
        if ! grep -Eq '^[[:space:]]*DisableSandbox([[:space:]]|$)' /etc/pacman.conf; then
          sed -i '/^\[options\]/a DisableSandbox' /etc/pacman.conf
        fi
        cat > /etc/pacman.d/mirrorlist <<'EOF'
Server = https://fl.us.mirror.archlinuxarm.org/$arch/$repo
Server = https://nj.us.mirror.archlinuxarm.org/$arch/$repo
Server = https://ca.us.mirror.archlinuxarm.org/$arch/$repo
Server = https://eu.mirror.archlinuxarm.org/$arch/$repo
EOF
        ;;
      *) fail "unsupported Arch architecture '$arch'" ;;
    esac
    pacman-key --init
    pacman-key --populate "$keyring"
    if awk '!/^[[:space:]]*#/ && /(^|[^A-Za-z0-9_])(Never|TrustAll)([^A-Za-z0-9_]|$)/' /etc/pacman.conf | grep -q .; then
      fail "/etc/pacman.conf contains forbidden Never or TrustAll"
    fi
    sig_out="$(pacman-conf SigLevel)"
    if grep -Eq 'Never|TrustAll' <<< "$sig_out" || ! grep -qxF 'PackageRequired' <<< "$sig_out" || ! grep -qxF 'PackageTrustedOnly' <<< "$sig_out"; then
      fail "global pacman-conf SigLevel failed policy check: $sig_out"
    fi
    while IFS= read -r repo; do
      [ -n "$repo" ] || continue
      sig_out="$(pacman-conf --repo="$repo" SigLevel)"
      [ -n "$sig_out" ] || continue
      if grep -Eq 'Never|TrustAll' <<< "$sig_out" || ! grep -qxF 'PackageRequired' <<< "$sig_out" || ! grep -qxF 'PackageTrustedOnly' <<< "$sig_out"; then
        fail "repo '$repo' SigLevel failed policy check: $sig_out"
      fi
    done < <(pacman-conf --repo-list)
    mapfile -t deps < <(
      for p in "$ENGINE_PKG" "$SETTINGS_PKG" "$FCITX5_PKG"; do
        bsdtar -xOf "$p" .PKGINFO | awk -F' = ' '$1 == "depend" {print $2}'
      done \
        | sed -E 's/[<>=].*$//' \
        | grep -v '^bopomola-' \
        | grep . \
        | LC_ALL=C sort -u || true
    )
    pacman -Syu --noconfirm --needed "${deps[@]}" \
      ibus fcitx5 python python-gobject dbus util-linux shadow findutils diffutils
    # `--needed` skips packages already installed as `--asdeps` without changing their install
    # reason; if an upstream base upgrade (e.g. `core/base 3-4` dropping `gcc-libs`) orphans a
    # pre-existing dependency, `pacman -Rns` later would remove files that already existed in
    # `snap-before`. Mark every package installed before `snap-before` explicit so `-Rns` only
    # removes the four `bopomola-*` packages (matching `apt-get purge` / `dnf remove`).
    mapfile -t pre_deps < <(pacman -Qqd || true)
    if [ "${#pre_deps[@]}" -gt 0 ]; then
      pacman -D --asexplicit --noconfirm "${pre_deps[@]}" >/dev/null
    fi ;;
  *) fail "unsupported fmt '$fmt'" ;;
esac
id tester >/dev/null 2>&1 || useradd -m tester
# Prime PAM session state (e.g. pam_lastlog2 creating /var/lib/lastlog/lastlog2.db on Arch) before snap-before
# so the post-purge snapshot keeps EXCLUDE strictly limited to package databases.
runuser -u tester -- true

# Report only (§2.3 item 3, docs/spec/linux.md §9): whether the distribution's ibus/fcitx5 packages have triggers.
# Our packages ship no maintainer scripts or triggers either way; the installed E2Es below are what must pass.
case "$fmt" in
  deb)
    if grep -Eq '^interest(-noawait)?[[:space:]]+/usr/share/ibus/component' /var/lib/dpkg/info/ibus.triggers 2>/dev/null; then
      echo "TRIGGER ibus: dpkg trigger on /usr/share/ibus/component present"
    else
      echo "TRIGGER ibus: no dpkg trigger on /usr/share/ibus/component"
    fi
    if grep -Eq '^interest(-noawait)?[[:space:]]+/usr/(share|lib).*fcitx5' /var/lib/dpkg/info/fcitx5*.triggers 2>/dev/null; then
      echo "TRIGGER fcitx5: dpkg trigger on fcitx5 path present"
    else
      echo "TRIGGER fcitx5: no dpkg trigger on fcitx5 path"
    fi ;;
  rpm)
    if rpm -q --filetriggers ibus 2>/dev/null | grep -q /usr/share/ibus/component; then
      echo "TRIGGER ibus: rpm file trigger on /usr/share/ibus/component present"
    else
      echo "TRIGGER ibus: no rpm file trigger on /usr/share/ibus/component"
    fi
    if rpm -q --filetriggers fcitx5 fcitx5-data 2>/dev/null | grep -q fcitx5; then
      echo "TRIGGER fcitx5: rpm file trigger on fcitx5 path present"
    else
      echo "TRIGGER fcitx5: no rpm file trigger on fcitx5 path"
    fi ;;
  pkg)
    if grep -rq '/usr/share/ibus/component' /usr/share/libalpm/hooks 2>/dev/null; then
      echo "TRIGGER ibus: libalpm hook on /usr/share/ibus/component present"
    else
      echo "TRIGGER ibus: no libalpm hook on /usr/share/ibus/component"
    fi
    if grep -rq 'fcitx5' /usr/share/libalpm/hooks 2>/dev/null; then
      echo "TRIGGER fcitx5: libalpm hook on fcitx5 path present"
    else
      echo "TRIGGER fcitx5: no libalpm hook on fcitx5 path"
    fi ;;
esac

# ---- removal snapshot (§2.4 item 6) ----
# Excluded: only the package databases (/var/lib/pacman on Arch; /var/lib/{dpkg,apt,rpm,dnf} and their targets on deb/rpm).
if [ "$fmt" = pkg ]; then
  EXCLUDE=(/var/lib/pacman)
else
  EXCLUDE=(/var/lib/dpkg /var/lib/apt /var/lib/rpm /var/lib/dnf)
  if [ -L /var/lib/rpm ]; then EXCLUDE+=("$(readlink -f /var/lib/rpm)"); fi
  if [ -d /usr/lib/sysimage/libdnf5 ]; then EXCLUDE+=(/usr/lib/sysimage/libdnf5); fi
fi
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

# ---- dependency refusals (§2.4 item 5, LINUX-C9a2 §3.4 item 3) ----
refuse_alone() {
  local name="$1" pkg="$2" why="$3"
  case "$fmt" in
    deb)
      if apt-get install -yq "$pkg"; then fail "apt installed $name $why"; fi
      if dpkg-query -W -f='${Status}' "$name" 2>/dev/null | grep -Eq 'installed|unpacked|half-'; then
        fail "$name left in dpkg state after refusal"
      fi ;;
    rpm)
      if dnf install -y "$pkg"; then fail "dnf installed $name $why"; fi
      if rpm -q "$name" >/dev/null 2>&1; then fail "$name is installed after refusal"; fi ;;
    pkg)
      if pacman -U --noconfirm "$pkg"; then fail "pacman installed $name $why"; fi
      if pacman -Q "$name" >/dev/null 2>&1; then fail "$name is installed after refusal"; fi ;;
  esac
  pass "$name alone ($why) is refused with no residue"
}
refuse_alone bopomola-engine "$ENGINE_PKG" "without bopomola-data"
refuse_alone bopomola-fcitx5 "$FCITX5_PKG" "without bopomola-engine"
refuse_alone bopomola-settings "$SETTINGS_PKG" "without bopomola-engine"

# ---- install all four packages (§2.4 item 1) ----
case "$fmt" in
  deb) apt-get install -yq "$DATA_PKG" "$ENGINE_PKG" "$SETTINGS_PKG" "$FCITX5_PKG" ;;
  rpm) dnf install -y "$DATA_PKG" "$ENGINE_PKG" "$SETTINGS_PKG" "$FCITX5_PKG" ;;
  pkg) pacman -U --noconfirm "$DATA_PKG" "$ENGINE_PKG" "$SETTINGS_PKG" "$FCITX5_PKG" ;;
esac

# File list, owners and modes of all four installed packages, in the form of the expected lists.
installed_list() {
  local p
  case "$fmt" in
    deb)
      dpkg -L "$1" | while IFS= read -r p; do
        if [ "$p" = /. ]; then echo ./; elif [ -d "$p" ] && [ ! -L "$p" ]; then echo ".$p/"; else echo ".$p"; fi
      done ;;
    rpm) rpm -ql "$1" ;;
    pkg) pacman -Ql "$1" | awk '{print $2}' ;;
  esac
}
for name in bopomola-engine bopomola-settings bopomola-fcitx5 bopomola-data; do
  installed_list "$name" | LC_ALL=C sort > "/tmp/inst-$name"
  sed -E 's/ elf(-so)?$//' "$T/expected-$name.txt" | LC_ALL=C sort > "/tmp/exp-$name"
  [ -s "/tmp/exp-$name" ] || fail "$name: empty expected list"
  diff -u "/tmp/exp-$name" "/tmp/inst-$name" || fail "$name: installed files differ from the expected list"
  while IFS= read -r e; do
    p="${e#.}"; p="${p%/}"; [ -n "$p" ] || p=/
    st="$(stat -c '%A %U:%G' "$p")"
    if [ -d "$p" ]; then want="drwxr-xr-x root:root"
    elif grep -qxF "$e elf" "$T/expected-$name.txt"; then want="-rwxr-xr-x root:root"
    elif grep -qxF "$e elf-so" "$T/expected-$name.txt"; then
      if [ "$fmt" = deb ]; then want="-rw-r--r-- root:root"; else want="-rwxr-xr-x root:root"; fi
    else want="-rw-r--r-- root:root"
    fi
    [ "$st" = "$want" ] || fail "$name: $p is $st, expected $want"
  done < "/tmp/exp-$name"
  pass "$name: installed files, owners and modes"
done

# ---- dynamic library resolution & entry-point paths (LINUX-C9a2 §3.4 item 3) ----
FCITX5_SO="$(find /usr/lib /usr/lib64 -path '*/fcitx5/libbopomola.so' -print -quit 2>/dev/null || true)"
[ -n "$FCITX5_SO" ] || fail "installed libbopomola.so not found"
for bin in "$LIBEXEC_DIR/bopomola-settings" "$FCITX5_SO"; do
  ldd_out="$(ldd "$bin" 2>&1)"
  if grep -q 'not found' <<< "$ldd_out"; then
    printf '%s\n' "$ldd_out" >&2
    fail "ldd reported missing shared library for $bin"
  fi
done
pass "ldd resolves all shared libraries for bopomola-settings and libbopomola.so"

SETUP_TARGET="$LIBEXEC_DIR/bopomola-settings"
xml_setup="$(sed -n 's|.*<setup>\(.*\)</setup>.*|\1|p' /usr/share/ibus/component/bopomola.xml)"
[ "$xml_setup" = "$SETUP_TARGET" ] || fail "bopomola.xml <setup> is '$xml_setup', expected '$SETUP_TARGET'"
for df in /usr/share/applications/dev.bopomola.Settings.desktop /usr/share/applications/ibus-setup-bopomola.desktop; do
  exec_line="$(grep '^Exec=' "$df" || true)"
  [ "$exec_line" = "Exec=$SETUP_TARGET" ] || fail "$df has '$exec_line', expected 'Exec=$SETUP_TARGET'"
done
pass "bopomola.xml <setup> and both .desktop Exec= point to $SETUP_TARGET"

# Every entry point names an icon that is installed (docs/spec/linux.md §9): a name with no file falls back to a generic picture silently.
xml_icon="$(sed -n 's|.*<icon>\(.*\)</icon>.*|\1|p' /usr/share/ibus/component/bopomola.xml)"
[ "$xml_icon" = bopomola ] || fail "bopomola.xml <icon> is '$xml_icon', expected 'bopomola'"
for f in /usr/share/fcitx5/inputmethod/bopomola.conf /usr/share/applications/dev.bopomola.Settings.desktop /usr/share/applications/ibus-setup-bopomola.desktop; do
  icon_line="$(grep '^Icon=' "$f" || true)"
  [ "$icon_line" = "Icon=bopomola" ] || fail "$f has '$icon_line', expected 'Icon=bopomola'"
done
for n in 16 22 24 32 48 64 128 256; do
  png="/usr/share/icons/hicolor/${n}x${n}/apps/bopomola.png"
  dims="$(python3 -c 'import struct, sys; d = open(sys.argv[1], "rb").read(24); print(*struct.unpack(">II", d[16:24]) if d[:8] == b"\x89PNG\r\n\x1a\n" else ["not a PNG"])' "$png")"
  [ "$dims" = "$n $n" ] || fail "$png is '$dims', expected '$n $n'"
done
pass "IBus, fcitx5 and both .desktop files name the installed icon bopomola (8 sizes)"

# ---- everything else runs as tester (§2.4 item 2) ----
as_tester() { runuser -u tester -- env -i HOME=/home/tester USER=tester PATH=/usr/sbin:/usr/bin:/sbin:/bin LANG=C.UTF-8 \
  BOPOMOLA_LIBEXEC_DIR="$LIBEXEC_DIR" \
  XDG_DATA_HOME=/home/tester/.local/share XDG_CONFIG_HOME=/home/tester/.config XDG_CACHE_HOME=/home/tester/.cache "$@"; }
as_tester find /usr/share/bopomola -type f -exec cat {} + > /dev/null || fail "tester cannot read every file under /usr/share/bopomola"
pass "tester reads every file under /usr/share/bopomola"

# ---- 6-way version agreement (LINUX-C9a2 §3.4 item 3) ----
v_engine="$(as_tester "$LIBEXEC_DIR/bopomola-engine" --version)"
v_settings="$(as_tester "$LIBEXEC_DIR/bopomola-settings" --version)"
case "$fmt" in
  deb)
    v_pkg_engine="$(dpkg-query -W -f='${Version}' bopomola-engine)"
    v_pkg_settings="$(dpkg-query -W -f='${Version}' bopomola-settings)"
    v_pkg_fcitx5="$(dpkg-query -W -f='${Version}' bopomola-fcitx5)" ;;
  rpm)
    v_pkg_engine="$(rpm -q --qf '%{VERSION}' bopomola-engine)"
    v_pkg_settings="$(rpm -q --qf '%{VERSION}' bopomola-settings)"
    v_pkg_fcitx5="$(rpm -q --qf '%{VERSION}' bopomola-fcitx5)" ;;
  pkg)
    v_pkg_engine="$(pacman -Q bopomola-engine | awk '{sub(/-[^-]*$/, "", $2); print $2}')"
    v_pkg_settings="$(pacman -Q bopomola-settings | awk '{sub(/-[^-]*$/, "", $2); print $2}')"
    v_pkg_fcitx5="$(pacman -Q bopomola-fcitx5 | awk '{sub(/-[^-]*$/, "", $2); print $2}')" ;;
esac
v_xml="$(sed -n 's|.*<version>\(.*\)</version>.*|\1|p' /usr/share/ibus/component/bopomola.xml)"
v_fcitx_conf="$(sed -n 's|^Version=||p' /usr/share/fcitx5/addon/bopomola.conf)"
echo "versions: engine='$v_engine' settings='$v_settings' pkgs=('$v_pkg_engine','$v_pkg_settings','$v_pkg_fcitx5') xml='$v_xml' fcitx='$v_fcitx_conf' want='$want_version'"
[ "$v_engine" = "$want_version" ] \
  && [ "$v_settings" = "$want_version" ] \
  && [ "$v_pkg_engine" = "$want_version" ] \
  && [ "$v_pkg_settings" = "$want_version" ] \
  && [ "$v_pkg_fcitx5" = "$want_version" ] \
  && [ "$v_xml" = "$want_version" ] \
  && [ "$v_fcitx_conf" = "$want_version" ] \
  || fail "6-way version mismatch"
pass "6-way versions agree (engine, settings, 3 packages, bopomola.xml, bopomola-addon.conf, want_version)"

# ---- bopomola-settings CLI and root-refusal checks (LINUX-C9a2 §3.4 item 3) ----
rc=0; as_tester "$SETUP_TARGET" --version >/dev/null || rc=$?
[ "$rc" -eq 0 ] || fail "bopomola-settings --version as tester exited $rc, expected 0"
for bad_args in "--unknown" "--version extra"; do
  rc=0
  # shellcheck disable=SC2086
  as_tester "$SETUP_TARGET" $bad_args >/dev/null 2>&1 || rc=$?
  [ "$rc" -eq 2 ] || fail "bopomola-settings $bad_args as tester exited $rc, expected 2"
done
rc=0; root_err="$("$SETUP_TARGET" 2>&1)" || rc=$?
[ "$rc" -ne 0 ] && grep -qF 'refusing to run as root' <<< "$root_err" || fail "bopomola-settings as root (no args) did not refuse cleanly (rc=$rc, out=$root_err)"
rc=0; root_ver_err="$("$SETUP_TARGET" --version 2>&1)" || rc=$?
[ "$rc" -ne 0 ] && grep -qF 'refusing to run as root' <<< "$root_ver_err" || fail "bopomola-settings --version as root did not refuse cleanly (rc=$rc, out=$root_ver_err)"
pass "bopomola-settings CLI (--version=0, bad args=2) and root refusal (no args & --version)"

# ---- E2Es on the installed paths BEFORE deleting bigram.sjlm ----
as_tester bash "$T/fcitx5-e2e-installed.sh" "$want_version" || fail "the installed fcitx5 E2E failed"
pass "installed fcitx5 E2E"

as_tester bash "$T/e2e-installed.sh" "$T/ibus_e2e.py" || fail "the installed IBus E2E failed"
pass "installed IBus E2E"

# Without the bigram model the same test must fail: the engine reads only /usr/share/bopomola/data.
rm /usr/share/bopomola/data/lm/bigram.sjlm
neg_rc=0
neg_out="$(as_tester bash "$T/e2e-installed.sh" "$T/ibus_e2e.py" 2>&1)" || neg_rc=$?
printf '%s\n' "$neg_out"
[ "$neg_rc" -ne 0 ] || fail "the installed E2E passed without bigram.sjlm"
grep -qF 'engine never handled a key' <<< "$neg_out" || fail "negative E2E failed for an unexpected reason (missing 'engine never handled a key')"
! grep -qF 'FAIL ibus-daemon CRITICAL:' <<< "$neg_out" || fail "negative E2E hit an ibus-daemon CRITICAL error"
pass "installed E2E fails without bigram.sjlm"

# ---- purge all four packages and compare (§2.4 item 6) ----
case "$fmt" in
  deb) apt-get purge -yq bopomola-fcitx5 bopomola-settings bopomola-engine bopomola-data ;;
  rpm) dnf remove -y bopomola-fcitx5 bopomola-settings bopomola-engine bopomola-data ;;
  pkg) pacman -Rns --noconfirm bopomola-fcitx5 bopomola-settings bopomola-engine bopomola-data ;;
esac
snapshot > /tmp/snap-after
diff -u /tmp/snap-before /tmp/snap-after || fail "files under /usr /etc /var/lib differ after purge"
pass "purge leaves /usr /etc /var/lib as before the install"
echo "INSTALL TEST PASSED ($fmt, $want_version)"
