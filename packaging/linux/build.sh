#!/bin/bash
# The Linux package builds of .github/workflows/linux-packages.yml (LINUX-C9a / LINUX-C9a2; docs/spec/linux.md §9). Build only: nothing is
# published. Each subcommand runs either on the runner ("host") or inside the distribution's container, mounted at /w:
#
#   host-env                       (host) prints VERSION, DATA_VERSION, SOURCE_DATE_EPOCH, RUST_VERSION, RUSTUP_VERSION, RUSTUP_SHA256 lines for $GITHUB_ENV
#   ext-of deb|rpm|pkg             (host/container) prints package extension (deb, rpm, pkg.tar.zst)
#   data-floor                     (host/container) prints the engine bound bopomola-data carries for $VERSION (data_floor)
#   check-os-release <distro> [f] [arch]
#                                  (container/host) asserts /etc/os-release matches distros.json / arch-distro.json (pure POSIX awk, no python3)
#   host-source <w>                (host) git archive HEAD (without eval/, macos/, site/) to <w>/bopomola-src.tar.gz, extracted to <w>/src
#   host-lock <w>                  (host) after vendoring: both Cargo.lock files unchanged, crates.io with checksum, local crates repo-internal only
#   phase1 deb|rpm|pkg|data-rpm|data-pkg
#                                  (container, network) build dependencies, rustup-init (hash from rustup-init.sha256), the toolchain,
#                                  `cargo vendor --versioned-dirs --sync linux/settings/Cargo.toml` into /w/src/vendor and /w/vendor.tar.gz.
#                                  data-rpm and data-pkg install no Rust.
#   engine deb|rpm|pkg <root> <out> (container, --network=none) builds bopomola-engine, bopomola-settings, bopomola-fcitx5 into <out>
#   repro-check-pkg <dir-a> <dir-b> (container, --network=none) cross-path reproducibility check for Arch .pkg.tar.zst builds
#   data-tree                      (container, --network=none) shanjie-eval, then the data stage /w/stage: data/{lexicon,packs,lm}, LICENSES/
#   data-deb <out> | data-rpm <out> | data-pkg <out> (container, --network=none) the data package from /w/stage
#   check deb|rpm|pkg <pkg> <expected> (container) file list, owners and modes, ELF hardening, maintainer scripts, relationship fields
#   expected deb|rpm|pkg <name>    (host) the full expected file list of a package (expanding @MULTIARCH@ for deb; bopomola-data's data part
#                                  from scripts/bundled-data.txt and data/models.tsv)
#   lint deb|rpm|pkg <pkg>         (container, --network=none) lintian --fail-on error / rpmlint / namcap
#   probe ok|none                  (container) the network probe: must connect (phase 1) or must fail with a connection error (phase 2)
#   self-test deb|rpm|pkg <pkg> <expected>
#                                  (container) the comparison of `check` must fail when the package carries one more file, and an
#                                  empty expected list must fail
#
# Environment of the container steps: VERSION, SOURCE_DATE_EPOCH, RUST_VERSION, RUSTUP_VERSION, RUSTUP_SHA256 (from host-env).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
export LC_ALL=C.UTF-8
fail() { echo "error: $*" >&2; exit 1; }
rust_env() { export RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH="/opt/cargo/bin:$PATH"; }

ext_of() {
  case "${1:-}" in
    deb) echo deb ;;
    rpm) echo rpm ;;
    pkg) echo pkg.tar.zst ;;
    *) fail "ext_of: unsupported format '${1:-}'" ;;
  esac
}

# The data ABI (§2.2 item 6): N, and for N >= 2 the engine version below which an engine is refused ("X~").
abi() { awk '!/^#/ && NF {print $1; exit}' "$HERE/data-abi"; }
abi_floor() { awk '!/^#/ && NF {print $2; exit}' "$HERE/data-abi"; }
# The engine bound bopomola-data carries (Breaks/Conflicts and its expected fields). The release dry run builds the literal 0.0.0,
# which sorts below every release (so a leaked dry-run repo is never an upgrade); its data package therefore uses 0.0.0~, which the
# 0.0.0 engine clears. Every other build, tags included, uses data-abi's bound. host_env refuses a 0.0.0 tag (LINUX-DRYRUN-ABI2).
# Callers capture it first (`f="$(data_floor)" || exit 1`): a failure inside $(...) in a command's argument would be ignored.
data_floor() {
  [ -n "${VERSION:-}" ] || fail "VERSION must be set for the bopomola-data engine bound (pass -e VERSION to the container)"
  if [ "$VERSION" = 0.0.0 ]; then echo '0.0.0~'; else abi_floor; fi
}
check_abi() {
  local n floor; n="$(abi)"; floor="$(abi_floor)"
  [[ "$n" =~ ^[1-9][0-9]*$ ]] || fail "packaging/linux/data-abi: the first field is not a positive integer"
  if [ "$n" -ge 2 ]; then [[ "$floor" =~ ^[0-9][0-9.]*~$ ]] || fail "data-abi $n needs a lower engine bound X~ in the second field"; fi
}
data_version() { local v; v="$(awk '!/^#/ && NF {print $1; exit}' "$HERE/data-version")"; [[ "$v" =~ ^[0-9]{4}\.[0-9]{2}\.[0-9]{2}$ ]] || fail "packaging/linux/data-version is not YYYY.MM.DD"; echo "$v"; }

probe() {
  local err
  if [ "$1" = ok ]; then
    timeout 5 bash -c 'exec 3<>/dev/tcp/1.1.1.1/443' || fail "probe: no connection in the networked phase (the positive control)"
    echo "probe: connected (networked phase, as expected)"
  else
    if err="$(timeout 5 bash -c 'exec 3<>/dev/tcp/1.1.1.1/443' 2>&1)"; then fail "probe: connected from the offline phase"; fi
    case "$err" in *"Network is unreachable"* | *"Connection refused"*) ;; *) fail "probe: the offline connection failed for another reason: $err" ;; esac
    if getent hosts github.com >/dev/null 2>&1; then fail "probe: github.com resolves in the offline phase"; fi
    echo "probe: no network (offline phase, as expected): $err"
  fi
}

utc_ymd() {
  date -u -d "@$1" +%Y%m%d 2>/dev/null || date -u -r "$1" +%Y%m%d
}

check_os_release() {
  local distro="${1:-}" osr="${2:-/etc/os-release}" arch="${3:-${TARGET_ARCH:-$(uname -m)}}"
  [ -n "$distro" ] || fail "check-os-release: distro name is required"
  [ -f "$osr" ] || fail "check-os-release: $osr is missing"
  case "$arch" in
    arm64) arch=aarch64 ;;
  esac
  local json_files=()
  if [ -n "${DISTROS_JSON:-}" ]; then
    [ -f "$DISTROS_JSON" ] || fail "check-os-release: DISTROS_JSON '$DISTROS_JSON' is missing"
    json_files=("$DISTROS_JSON")
  else
    json_files=("$HERE/distros.json")
    if [ -f "$HERE/arch-distro.json" ]; then
      json_files+=("$HERE/arch-distro.json")
    fi
  fi
  local parsed fmt suite relver want_key want_val actual
  parsed="$(awk -v target="$distro" '
    function parse_obj(s,    n, i, ch, k, v) {
      delete kv
      n = length(s)
      i = 1
      while (i <= n) {
        while (i <= n && substr(s, i, 1) != "\"") i++
        if (i > n) break
        i++
        k = ""
        while (i <= n) {
          ch = substr(s, i, 1)
          if (ch == "\\") { i++; if (i <= n) k = k substr(s, i, 1); i++; continue }
          if (ch == "\"") { i++; break }
          k = k ch
          i++
        }
        while (i <= n && substr(s, i, 1) ~ /[ \t\r\n]/) i++
        if (i > n || substr(s, i, 1) != ":") break
        i++
        while (i <= n && substr(s, i, 1) ~ /[ \t\r\n]/) i++
        if (i > n) break
        ch = substr(s, i, 1)
        v = ""
        if (ch == "\"") {
          i++
          while (i <= n) {
            ch = substr(s, i, 1)
            if (ch == "\\") { i++; if (i <= n) v = v substr(s, i, 1); i++; continue }
            if (ch == "\"") { i++; break }
            v = v ch
            i++
          }
          kv[k] = v
        } else {
          while (i <= n && substr(s, i, 1) !~ /[,}]/) {
            v = v substr(s, i, 1)
            i++
          }
          gsub(/^[ \t\r\n]+|[ \t\r\n]+$/, "", v)
          kv[k] = v
        }
      }
      if (kv["distro"] == target) {
        found++
        out_fmt = kv["fmt"]
        out_suite = kv["suite"]
        out_relver = kv["releasever"]
      }
    }
    {
      line = $0
      n = length(line)
      for (i = 1; i <= n; i++) {
        c = substr(line, i, 1)
        if (in_str) {
          if (depth > 0) obj = obj c
          if (esc) { esc = 0 }
          else if (c == "\\") { esc = 1 }
          else if (c == "\"") { in_str = 0 }
        } else {
          if (c == "\"") {
            in_str = 1
            if (depth > 0) obj = obj c
          } else if (c == "{") {
            depth++
            if (depth == 1) obj = "{"
            else obj = obj c
          } else if (c == "}") {
            if (depth > 0) {
              obj = obj "}"
              depth--
              if (depth == 0) {
                parse_obj(obj)
                obj = ""
              }
            }
          } else if (depth > 0) {
            obj = obj c
          }
        }
      }
      if (depth > 0 && !in_str) obj = obj " "
    }
    END {
      if (found != 1) exit 2
      printf "%s|%s|%s\n", out_fmt, out_suite, out_relver
    }
  ' "${json_files[@]}")" || fail "check-os-release: distro '$distro' not found uniquely in ${json_files[*]}"
  IFS='|' read -r fmt suite relver <<< "$parsed"
  case "$fmt" in
    deb)
      want_key="VERSION_CODENAME"
      want_val="$suite" ;;
    rpm)
      want_key="VERSION_ID"
      want_val="$relver" ;;
    pkg)
      want_key="ID"
      case "$arch" in
        x86_64) want_val="arch" ;;
        aarch64) want_val="archarm" ;;
        *) fail "check-os-release ($distro): unsupported arch '$arch' for fmt=pkg" ;;
      esac ;;
    *) fail "check-os-release: unsupported fmt '$fmt' for distro '$distro'" ;;
  esac
  [ -n "$want_val" ] || fail "check-os-release: missing expected value for '$distro' (fmt=$fmt)"
  actual="$(awk -F= -v k="$want_key" '$1 == k { v = substr($0, index($0, "=") + 1); gsub(/^["'"'"']|["'"'"']$/, "", v); print v; exit }' "$osr")"
  [ "$actual" = "$want_val" ] || fail "check-os-release ($distro, arch=$arch): $osr $want_key='$actual', expected '$want_val'"
  echo "os-release ok: $distro ($want_key=$actual, arch=$arch)"
}

host_env() {
  cd "$REPO"
  check_abi
  local sde sha v dv rv arch triple line dry_run
  sde="$(git log -1 --format=%ct HEAD)"
  sha="$(git rev-parse --short=7 HEAD)"
  dv="$(data_version)"
  dry_run="${BOPOMOLA_RELEASE_DRY_RUN:-0}"
  case "$dry_run" in
    0 | 1) ;;
    *) fail "BOPOMOLA_RELEASE_DRY_RUN must be 0 or 1, got '$dry_run'" ;;
  esac
  if [ "$dry_run" = "1" ]; then
    if [ "${GITHUB_EVENT_NAME:-}" != "workflow_dispatch" ] || [ "${GITHUB_REF:-}" != "refs/heads/main" ]; then
      fail "BOPOMOLA_RELEASE_DRY_RUN=1 is strictly restricted to workflow_dispatch on refs/heads/main (got ${GITHUB_EVENT_NAME:-<unset>}:${GITHUB_REF:-<unset>})"
    fi
    v="0.0.0"
  elif [[ "${GITHUB_REF:-}" == refs/tags/v* ]]; then
    v="${GITHUB_REF#refs/tags/v}"
    [[ "$v" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "tag v$v is not vMAJOR.MINOR.PATCH"
    # 0.0.0 is the dry run's sentinel (data_floor relaxes the data package's bound for it), and dpkg/rpm compare 0.0.00 or 00.0.0
    # equal to it while every guard compares the string: a tag may not be all zeros or carry a leading zero.
    if [[ "$v" =~ ^0+\.0+\.0+$ || ".$v" =~ \.0[0-9] ]]; then fail "tag v$v: all-zero or leading-zero versions are refused"; fi
  elif [ "$(abi)" -ge 2 ]; then
    v="$(abi_floor)git$(utc_ymd "$sde").$sha"
  else
    v="0~git$(utc_ymd "$sde").$sha"
  fi
  # One Rust version: the `toolchain:` constant ci.yml already pins in every job (§2.2 item 3); more than one value fails.
  rv="$(grep -oE 'toolchain: [0-9]+\.[0-9]+\.[0-9]+' .github/workflows/ci.yml | awk '{print $2}' | sort -u)"
  [ -n "$rv" ] && [ "$(printf '%s\n' "$rv" | wc -l)" -eq 1 ] || fail "ci.yml pins no single Rust toolchain: $(echo $rv)"
  arch="$(uname -m)"
  case "$arch" in
    arm64) arch=aarch64 ;;
  esac
  triple="$arch-unknown-linux-gnu"
  line="$(awk -v t="$triple" '!/^#/ && $2 == t' "$HERE/rustup-init.sha256")"
  [ "$(printf '%s\n' "$line" | grep -c .)" -eq 1 ] || fail "rustup-init.sha256 has no single line for $triple"
  echo "VERSION=$v"
  echo "DATA_VERSION=$dv"
  echo "SOURCE_DATE_EPOCH=$sde"
  echo "RUST_VERSION=$rv"
  echo "RUSTUP_VERSION=$(echo "$line" | awk '{print $1}')"
  echo "RUSTUP_SHA256=$(echo "$line" | awk '{print $3}')"
}

host_source() {
  local w="$1"
  cd "$REPO"
  mkdir -p "$w/src"
  # Never the work tree: eval/ (with eval/holdout), macos/ and site/ are never in a tarball or a package (§2.1).
  git archive --format=tar.gz --prefix=bopomola/ -o "$w/bopomola-src.tar.gz" HEAD -- . ':!eval' ':!macos' ':!site'
  tar -xzf "$w/bopomola-src.tar.gz" -C "$w/src" --strip-components=1
  [ ! -e "$w/src/eval" ] || fail "eval/ is in the source tarball"
}

host_lock() {
  local w="$1"
  cd "$REPO"
  cmp Cargo.lock "$w/src/Cargo.lock" || fail "cargo vendor changed Cargo.lock"
  cmp linux/settings/Cargo.lock "$w/src/linux/settings/Cargo.lock" || fail "cargo vendor changed linux/settings/Cargo.lock"
  git diff --exit-code Cargo.lock linux/settings/Cargo.lock
  # Every locked package in both lockfiles is either a crates.io registry package with a checksum,
  # or an expected repo-internal crate (no source); no git or other external source is allowed (§2.1, §3.2).
  python3 - Cargo.toml Cargo.lock linux/settings/Cargo.toml linux/settings/Cargo.lock <<'EOF'
import os, sys, tomllib

root_toml, root_lock, settings_toml, settings_lock = sys.argv[1:5]
reg = "registry+https://github.com/rust-lang/crates.io-index"

ws = tomllib.load(open(root_toml, "rb"))
ws_crates = set()
for m in ws["workspace"]["members"]:
    pkg = tomllib.load(open(os.path.join(m, "Cargo.toml"), "rb"))
    ws_crates.add(pkg["package"]["name"])
settings_name = tomllib.load(open(settings_toml, "rb"))["package"]["name"]
allowed_settings_local = ws_crates | {settings_name}

for path, allowed_local in ((root_lock, ws_crates), (settings_lock, allowed_settings_local)):
    lock = tomllib.load(open(path, "rb"))
    bad = [p["name"] for p in lock["package"] if "source" in p and (p["source"] != reg or not p.get("checksum"))]
    local = [p["name"] for p in lock["package"] if "source" not in p]
    unexpected_local = sorted(set(local) - allowed_local)
    assert not bad, f"{path}: packages not from crates.io with a checksum: {bad}"
    assert not unexpected_local, f"{path}: unexpected sourceless packages outside repo: {unexpected_local}"
    print(f"{path}: {len(lock['package']) - len(local)} crates.io packages with checksums, {len(local)} repo-internal crates")
EOF
}

arch_pacman_setup() {
  local arch keyring repo sig_out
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
      # Official Arch Docker images set DisableSandbox because Docker's default seccomp profile blocks
      # pacman 7's Landlock ruleset; ALARM's rootfs tarball omits it. SigLevel stays strictly enforced below.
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
    *) fail "arch_pacman_setup: unsupported arch '$arch'" ;;
  esac
  pacman-key --init
  pacman-key --populate "$keyring"
  # Fail-closed check: /etc/pacman.conf and effective pacman-conf SigLevel must never allow Never/TrustAll
  # and must enforce PackageRequired + PackageTrustedOnly (F-ARM-02).
  if awk '!/^[[:space:]]*#/ && /(^|[^A-Za-z0-9_])(Never|TrustAll)([^A-Za-z0-9_]|$)/' /etc/pacman.conf | grep -q .; then
    fail "arch_pacman_setup: /etc/pacman.conf contains forbidden Never or TrustAll"
  fi
  sig_out="$(pacman-conf SigLevel)"
  if grep -Eq 'Never|TrustAll' <<< "$sig_out"; then
    fail "arch_pacman_setup: global pacman-conf SigLevel contains Never or TrustAll: $sig_out"
  fi
  grep -qxF 'PackageRequired' <<< "$sig_out" || fail "arch_pacman_setup: global pacman-conf SigLevel missing PackageRequired"
  grep -qxF 'PackageTrustedOnly' <<< "$sig_out" || fail "arch_pacman_setup: global pacman-conf SigLevel missing PackageTrustedOnly"
  while IFS= read -r repo; do
    [ -n "$repo" ] || continue
    sig_out="$(pacman-conf --repo="$repo" SigLevel)"
    [ -n "$sig_out" ] || continue
    if grep -Eq 'Never|TrustAll' <<< "$sig_out"; then
      fail "arch_pacman_setup: repo '$repo' SigLevel contains Never or TrustAll: $sig_out"
    fi
    grep -qxF 'PackageRequired' <<< "$sig_out" || fail "arch_pacman_setup: repo '$repo' SigLevel missing PackageRequired"
    grep -qxF 'PackageTrustedOnly' <<< "$sig_out" || fail "arch_pacman_setup: repo '$repo' SigLevel missing PackageTrustedOnly"
  done < <(pacman-conf --repo-list)
}

arch_builder_setup() {
  id builder >/dev/null 2>&1 || useradd -m -s /bin/bash builder
  rm -f /etc/sudoers.d/builder /etc/sudoers.d/99-builder
  if [ -f /etc/sudoers ] && grep -Eq '^[[:space:]]*builder[[:space:]]' /etc/sudoers; then
    fail "arch_builder_setup: builder must not have sudoers privileges"
  fi
  if [ -d /etc/sudoers.d ] && grep -rqE '^[[:space:]]*builder[[:space:]]' /etc/sudoers.d 2>/dev/null; then
    fail "arch_builder_setup: builder must not appear in /etc/sudoers.d"
  fi
}

arch_write_makepkg_conf() {
  local dest="$1"
  cp /etc/makepkg.conf "$dest"
  cat >> "$dest" <<'EOF'

# BopoMola deterministic Arch build overrides (F-ARM-03)
PACKAGER="BopoMola CI <noreply@bopomola.dev>"
PKGEXT='.pkg.tar.zst'
OPTIONS=(strip !docs !libtool !staticlibs emptydirs zipman purge !debug !lto)
BUILDENV=(!distcc !color !ccache !check !sign)
COMPRESSZST=(zstd -c -T1 -)
EOF
  chmod 0644 "$dest"
}

phase1() {
  probe ok
  [ -z "${DISTRO:-}" ] || check_os_release "$DISTRO"
  case "$1" in
    deb)
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -q
      apt-get install -yq --no-install-recommends build-essential debhelper dpkg-dev lintian ca-certificates curl binutils xz-utils \
        pkg-config libgtk-4-dev libadwaita-1-dev cmake g++ libfcitx5core-dev libfcitx5config-dev libfcitx5utils-dev devscripts ;;
    rpm)
      . "$(dirname "${BASH_SOURCE[0]}")/fedora-mirrors.sh"
      fedora_mirrors
      dnf install -y rpm-build rpmlint gcc curl binutils cpio tar gzip findutils diffutils gawk \
        pkgconf-pkg-config gtk4-devel libadwaita-devel cmake gcc-c++ fcitx5-devel make ;;
    pkg)
      arch_pacman_setup
      pacman -Syu --noconfirm --needed base-devel cmake pkgconf gtk4 libadwaita fcitx5 namcap fakeroot zstd \
        curl binutils diffutils findutils gawk tar
      ! pacman -Q rust >/dev/null 2>&1 || fail "phase1 (pkg): Arch rust package must not be installed"
      ! pacman -Q rustup >/dev/null 2>&1 || fail "phase1 (pkg): Arch rustup package must not be installed"
      arch_builder_setup ;;
    data-rpm)
      . "$(dirname "${BASH_SOURCE[0]}")/fedora-mirrors.sh"
      fedora_mirrors
      dnf install -y rpm-build rpmlint binutils cpio tar gzip findutils diffutils gawk; return 0 ;;
    data-pkg)
      arch_pacman_setup
      pacman -Syu --noconfirm --needed fakeroot binutils zstd namcap diffutils findutils gawk tar
      arch_builder_setup
      return 0 ;;
    *) fail "phase1: deb, rpm, pkg, data-rpm or data-pkg" ;;
  esac
  # rustup-init at a versioned URL, checked against the hash kept in the repository (§2.2 item 3); the toolchain's own integrity rests on
  # TLS and rustup's manifest hashes, the trust level of ci.yml's dtolnay/rust-toolchain.
  local triple; triple="$(uname -m)-unknown-linux-gnu"
  curl --proto '=https' --tlsv1.2 -fsSL -o /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/$RUSTUP_VERSION/$triple/rustup-init"
  echo "$RUSTUP_SHA256  /tmp/rustup-init" | sha256sum -c -
  chmod 0755 /tmp/rustup-init
  RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo /tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain none
  rust_env
  rustup toolchain install "$RUST_VERSION" --profile minimal
  rustup default "$RUST_VERSION"
  chmod -R a+rX /opt/rustup /opt/cargo
  rm -f /tmp/rustup-init
  cd /w/src
  cargo vendor --locked --versioned-dirs --sync linux/settings/Cargo.toml vendor > /dev/null
  tar -czf /w/vendor.tar.gz vendor
}

# A fresh build copy: the git archive plus the vendored crates.
build_copy() {
  local dir="$1"
  mkdir -p "$dir"
  tar -xzf /w/bopomola-src.tar.gz -C "$dir" --strip-components=1
  tar -xzf /w/vendor.tar.gz -C "$dir"
}

changelog_date() { date -u -R -d "@$SOURCE_DATE_EPOCH"; }

deb_changelog() {  # deb_changelog <source> <version>
  printf '%s (%s) unstable; urgency=medium\n\n  * Build of the BopoMola repository (packaging/linux).\n\n -- BopoMola maintainers <noreply@bopomola.dev>  %s\n' \
    "$1" "$2" "$(changelog_date)"
}

rpm_changelog() {  # rpm_changelog <version>
  printf '* %s BopoMola maintainers <noreply@bopomola.dev> - %s-1\n- Build of the BopoMola repository (packaging/linux).\n' \
    "$(date -u -d "@$SOURCE_DATE_EPOCH" '+%a %b %d %Y')" "$1"
}

engine() {
  local fmt="$1" root="$2" out="$3" ext
  ext="$(ext_of "$fmt")"
  probe none
  [ -z "${DISTRO:-}" ] || check_os_release "$DISTRO"
  rust_env
  check_abi
  [ -n "${VERSION:-}" ] && [ -n "${SOURCE_DATE_EPOCH:-}" ] || fail "VERSION and SOURCE_DATE_EPOCH must be set"
  mkdir -p "$out"
  chmod 0755 "$out"
  rm -f "$out"/*."$ext"
  case "$fmt" in
    deb)
      local b="$root/bopomola-$VERSION"
      build_copy "$b"
      cp -R "$b/packaging/linux/debian" "$b/debian"
      deb_changelog bopomola "$VERSION" > "$b/debian/changelog"
      sed -i "s/@DATA_ABI@/$(abi)/" "$b/debian/control"
      ! grep -q '@[A-Z_]*@' "$b/debian/control" || fail "a placeholder is left in debian/control"
      (cd "$b" && dpkg-buildpackage -b -uc -us)
      cp "$root"/*.deb "$out/"
      chmod 0644 "$out"/*.deb ;;
    rpm)
      local t="$root/rpmbuild"
      mkdir -p "$t/SOURCES" "$t/SPECS"
      cp /w/bopomola-src.tar.gz /w/vendor.tar.gz "$t/SOURCES/"
      spec_fill "$REPO/packaging/linux/bopomola.spec" "$VERSION" > "$t/SPECS/bopomola.spec"
      rpmbuild -bb --define "_topdir $t" "$t/SPECS/bopomola.spec"
      cp "$t"/RPMS/*/*.rpm "$out/"
      chmod 0644 "$out"/*.rpm ;;
    pkg)
      [[ "$VERSION" =~ ^[0-9][0-9A-Za-z._~]*$ ]] || fail "engine (pkg): invalid VERSION '$VERSION' for PKGBUILD pkgver"
      local b="$root/bopomola-pkg" data_abi
      data_abi="$(abi)"
      rm -rf "$b"
      mkdir -p "$root"
      chmod 0755 "$root"
      mkdir -p "$b/src/bopomola" "$b/pkgdest"
      tar -xzf /w/bopomola-src.tar.gz -C "$b/src/bopomola" --strip-components=1
      tar -xzf /w/vendor.tar.gz -C "$b/src/bopomola"
      arch_write_makepkg_conf "$b/makepkg.conf"
      cat > "$b/PKGBUILD" <<'PKGBUILD_EOF'
pkgbase=bopomola
pkgname=('bopomola-engine' 'bopomola-settings' 'bopomola-fcitx5')
pkgver=@VERSION@
pkgrel=1
arch=('x86_64' 'aarch64')
url='https://bopomola.dev'
options=(strip !docs !libtool !staticlibs emptydirs zipman purge !debug !lto)
_data_abi=@DATA_ABI@

build() {
  umask 022
  cd "$srcdir/bopomola"
  export BOPOMOLA_VERSION="$pkgver"
  export BOPOMOLA_ENGINE_PATH="/usr/lib/bopomola/bopomola-engine"
  export CARGO_NET_OFFLINE=true
  export CARGO_PROFILE_RELEASE_STRIP=symbols
  export RUSTFLAGS="--remap-path-prefix=$PWD=/build"
  local cargo_config=(
    --config 'source.crates-io.replace-with="vendored-sources"'
    --config "source.vendored-sources.directory=\"$PWD/vendor\""
  )

  cargo build --release --locked --offline -p bopomola-engine "${cargo_config[@]}"
  cargo build --release --locked --offline -p bopomola-fcitx5-client "${cargo_config[@]}"

  rm -rf "$PWD/settings-ws"
  mkdir -p "$PWD/settings-ws/windows" "$PWD/settings-ws/linux"
  cp -a core data "$PWD/settings-ws/"
  cp -a windows/proto "$PWD/settings-ws/windows/"
  cp -a linux/settings-file linux/settings "$PWD/settings-ws/linux/"
  cp linux/settings/Cargo.lock "$PWD/settings-ws/Cargo.lock"
  printf '[workspace]\nmembers = ["linux/settings"]\nresolver = "2"\n' > "$PWD/settings-ws/Cargo.toml"

  local gcc_ld
  gcc_ld="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | awk '/^host:/ {print $2}')/bin/gcc-ld"
  test -x "$gcc_ld/ld.lld"
  RUSTFLAGS="--remap-path-prefix=$PWD/settings-ws=/build --remap-path-prefix=$PWD=/build -C link-arg=-B$gcc_ld -C link-arg=-fuse-ld=lld" \
    cargo build --release --locked --offline --manifest-path "$PWD/settings-ws/Cargo.toml" -p bopomola-settings "${cargo_config[@]}"

  rm -rf "$PWD/fcitx5-build"
  cmake -S linux/fcitx5 -B "$PWD/fcitx5-build" \
    -DCMAKE_BUILD_TYPE=None \
    -DCMAKE_SKIP_RPATH=ON \
    -DBOPOMOLA_CLIENT_LIB="$PWD/target/release/libbopomola_fcitx5_client.a" \
    -DBOPOMOLA_SETTINGS_PATH="/usr/lib/bopomola/bopomola-settings" \
    -DCMAKE_CXX_FLAGS="-O2 -DNDEBUG -fPIC -fstack-protector-strong -fstack-clash-protection -D_FORTIFY_SOURCE=2 -Wformat -Werror=format-security -ffile-prefix-map=$PWD=/build" \
    -DCMAKE_MODULE_LINKER_FLAGS="-Wl,-z,relro -Wl,-z,now -Wl,-z,noexecstack"
  cmake --build "$PWD/fcitx5-build" --parallel
  strip --strip-unneeded "$PWD/fcitx5-build/libbopomola.so"

  bash packaging/linux/vendored-licenses.sh --package bopomola-engine "$PWD/vendored-crates-engine.txt"
  test -s "$PWD/vendored-crates-engine.txt" && grep -q '^zbus ' "$PWD/vendored-crates-engine.txt"
  bash packaging/linux/vendored-licenses.sh --manifest-path linux/settings/Cargo.toml "$PWD/vendored-crates-settings.txt"
  test -s "$PWD/vendored-crates-settings.txt" && grep -q '^libadwaita ' "$PWD/vendored-crates-settings.txt"
  bash packaging/linux/vendored-licenses.sh --package bopomola-fcitx5-client "$PWD/vendored-crates-fcitx5.txt"
  test -s "$PWD/vendored-crates-fcitx5.txt" && grep -q '^libc ' "$PWD/vendored-crates-fcitx5.txt"
  ! grep -q '^libadwaita ' "$PWD/vendored-crates-fcitx5.txt"

  sed -e 's|@ENGINE@|/usr/lib/bopomola/bopomola-engine|g' \
      -e 's|@SETTINGS@|/usr/lib/bopomola/bopomola-settings|g' \
      -e "s|<version>0.0.0</version>|<version>${pkgver}</version>|" \
    linux/engine/data/bopomola.xml.in > "$PWD/bopomola.xml"
  grep -qF "<version>${pkgver}</version>" "$PWD/bopomola.xml"
  grep -qF '<setup>/usr/lib/bopomola/bopomola-settings</setup>' "$PWD/bopomola.xml"
  ! grep -q '@[A-Za-z_]*@' "$PWD/bopomola.xml"

  sed "s|^Version=0\.0\.0\$|Version=${pkgver}|" linux/fcitx5/data/bopomola-addon.conf > "$PWD/bopomola-addon.conf"
  grep -qxF "Version=${pkgver}" "$PWD/bopomola-addon.conf"
  ! grep -q '@[A-Za-z_]*@' "$PWD/bopomola-addon.conf"

  local df
  for df in dev.bopomola.Settings.desktop ibus-setup-bopomola.desktop; do
    sed 's|^Exec=/usr/libexec/bopomola/bopomola-settings$|Exec=/usr/lib/bopomola/bopomola-settings|' \
      "linux/settings/data/$df" > "$PWD/$df"
    grep -qxF 'Exec=/usr/lib/bopomola/bopomola-settings' "$PWD/$df"
  done
}

package_bopomola-engine() {
  umask 022
  pkgdesc='BopoMola Zhuyin input method engine for IBus'
  license=('Apache-2.0 AND MIT AND Unicode-3.0')
  depends=("bopomola-data-abi-${_data_abi}" 'glibc' 'gcc-libs' 'hicolor-icon-theme')
  optdepends=(
    'ibus: IBus input method integration'
    'bopomola-settings: graphical settings application'
  )
  cd "$srcdir/bopomola"
  install -Dm0755 target/release/bopomola-engine "$pkgdir/usr/lib/bopomola/bopomola-engine"
  install -Dm0644 bopomola.xml "$pkgdir/usr/share/ibus/component/bopomola.xml"
  local n
  for n in 16 22 24 32 48 64 128 256; do
    install -Dm0644 "packaging/linux/icons/hicolor/${n}x${n}/apps/bopomola.png" "$pkgdir/usr/share/icons/hicolor/${n}x${n}/apps/bopomola.png"
  done
  install -Dm0644 LICENSE "$pkgdir/usr/share/licenses/bopomola-engine/LICENSE"
  install -Dm0644 vendored-crates-engine.txt "$pkgdir/usr/share/licenses/bopomola-engine/vendored-crates.txt"
  find "$pkgdir" -type d -exec chmod 0755 {} +
}

package_bopomola-settings() {
  umask 022
  pkgdesc='Settings application for the BopoMola Zhuyin input method'
  license=('Apache-2.0 AND MIT AND Unicode-3.0')
  depends=("bopomola-engine=${pkgver}-${pkgrel}" 'glibc' 'gcc-libs' 'glib2' 'gtk4' 'libadwaita')
  cd "$srcdir/bopomola"
  install -Dm0755 settings-ws/target/release/bopomola-settings "$pkgdir/usr/lib/bopomola/bopomola-settings"
  install -Dm0644 dev.bopomola.Settings.desktop "$pkgdir/usr/share/applications/dev.bopomola.Settings.desktop"
  install -Dm0644 ibus-setup-bopomola.desktop "$pkgdir/usr/share/applications/ibus-setup-bopomola.desktop"
  install -Dm0644 LICENSE "$pkgdir/usr/share/licenses/bopomola-settings/LICENSE"
  install -Dm0644 vendored-crates-settings.txt "$pkgdir/usr/share/licenses/bopomola-settings/vendored-crates.txt"
  find "$pkgdir" -type d -exec chmod 0755 {} +
}

package_bopomola-fcitx5() {
  umask 022
  pkgdesc='Fcitx5 addon for the BopoMola Zhuyin input method'
  license=('Apache-2.0 AND (MIT OR Apache-2.0)')
  depends=("bopomola-engine=${pkgver}-${pkgrel}" 'fcitx5' 'glibc' 'gcc-libs')
  cd "$srcdir/bopomola"
  install -Dm0755 fcitx5-build/libbopomola.so "$pkgdir/usr/lib/fcitx5/libbopomola.so"
  install -Dm0644 bopomola-addon.conf "$pkgdir/usr/share/fcitx5/addon/bopomola.conf"
  install -Dm0644 linux/fcitx5/data/bopomola-im.conf "$pkgdir/usr/share/fcitx5/inputmethod/bopomola.conf"
  install -Dm0644 LICENSE "$pkgdir/usr/share/licenses/bopomola-fcitx5/LICENSE"
  install -Dm0644 vendored-crates-fcitx5.txt "$pkgdir/usr/share/licenses/bopomola-fcitx5/vendored-crates.txt"
  find "$pkgdir" -type d -exec chmod 0755 {} +
}
PKGBUILD_EOF
      sed -i -e "s|@VERSION@|$VERSION|g" -e "s|@DATA_ABI@|$data_abi|g" "$b/PKGBUILD"
      ! grep -q '@\(VERSION\|DATA_ABI\)@' "$b/PKGBUILD" || fail "engine (pkg): placeholder left in PKGBUILD"
      chmod 0755 "$b" "$b/src" "$b/src/bopomola" "$b/pkgdest"
      chmod 0644 "$b/PKGBUILD"
      chown -R builder:builder "$b"
      runuser -u builder -- env -i \
        HOME=/home/builder USER=builder LOGNAME=builder \
        PATH="/opt/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" \
        RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo \
        CARGO_NET_OFFLINE=true \
        LC_ALL=C.UTF-8 TZ=UTC \
        SOURCE_DATE_EPOCH="$SOURCE_DATE_EPOCH" \
        PKGDEST="$b/pkgdest" \
        bash -c 'umask 022 && cd "$1" && makepkg --config "$1/makepkg.conf" --nodeps --noextract' _ "$b"
      cp "$b/pkgdest"/*.pkg.tar.zst "$out/"
      chmod 0644 "$out"/*.pkg.tar.zst ;;
    *) fail "engine: deb, rpm or pkg" ;;
  esac
  # Assert the exact 3-package set (catches missing subpackages or stray -dbgsym/-debuginfo/-debugsource/-debug).
  local f pkgs_actual pkgs_expected
  pkgs_expected="$(printf '%s\n' bopomola-engine bopomola-fcitx5 bopomola-settings)"
  pkgs_actual="$(
    for f in "$out"/*."$ext"; do
      [ -e "$f" ] || fail "engine ($fmt): no .$ext packages produced in $out"
      case "$fmt" in
        deb) dpkg-deb -f "$f" Package ;;
        rpm) rpm -qp --qf '%{NAME}\n' "$f" ;;
        pkg) bsdtar -xOf "$f" .PKGINFO | awk -F' = ' '$1 == "pkgname" && !n++ {print $2}' ;;
      esac
    done | LC_ALL=C sort
  )"
  if [ "$(printf '%s\n' "$pkgs_actual" | wc -l)" -ne 3 ] || [ "$pkgs_actual" != "$pkgs_expected" ]; then
    fail "engine ($fmt): expected exact package set {bopomola-engine, bopomola-fcitx5, bopomola-settings}, got: $(tr '\n' ' ' <<< "$pkgs_actual")"
  fi
  ls -l "$out"
}

repro_check_pkg() (
  local dir_a="$1" dir_b="$2" name pkg_a pkg_b tmp rel
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  for name in bopomola-engine bopomola-settings bopomola-fcitx5; do
    pkg_a="$(ls "$dir_a"/"$name"-[0-9]*.pkg.tar.zst)"
    pkg_b="$(ls "$dir_b"/"$name"-[0-9]*.pkg.tar.zst)"
    [ "$(basename "$pkg_a")" = "$(basename "$pkg_b")" ] || fail "repro-check-pkg ($name): filename mismatch $(basename "$pkg_a") vs $(basename "$pkg_b")"
    rm -rf "$tmp/a" "$tmp/b"
    mkdir -p "$tmp/a" "$tmp/b"
    bsdtar -xpf "$pkg_a" -C "$tmp/a"
    bsdtar -xpf "$pkg_b" -C "$tmp/b"
    # Verify tar ownership/mode listing for every entry except .BUILDINFO and .MTREE.
    bsdtar --numeric-owner -tvf "$pkg_a" | awk '$9 != ".BUILDINFO" && $9 != ".MTREE" {print $1, $3 "/" $4, $5, $9}' | LC_ALL=C sort > "$tmp/list-a"
    bsdtar --numeric-owner -tvf "$pkg_b" | awk '$9 != ".BUILDINFO" && $9 != ".MTREE" {print $1, $3 "/" $4, $5, $9}' | LC_ALL=C sort > "$tmp/list-b"
    diff -u "$tmp/list-a" "$tmp/list-b" >&2 || fail "repro-check-pkg ($name): tar metadata differs outside .BUILDINFO/.MTREE"
    # Verify extracted tree types, octal modes, sub-second mtimes, and sizes for everything except .BUILDINFO and .MTREE.
    (cd "$tmp/a" && find . ! -path . ! -path ./.BUILDINFO ! -path ./.MTREE -printf '%P\t%y\t%m\t%T@\t%s\n' | LC_ALL=C sort) > "$tmp/meta-a"
    (cd "$tmp/b" && find . ! -path . ! -path ./.BUILDINFO ! -path ./.MTREE -printf '%P\t%y\t%m\t%T@\t%s\n' | LC_ALL=C sort) > "$tmp/meta-b"
    diff -u "$tmp/meta-a" "$tmp/meta-b" >&2 || fail "repro-check-pkg ($name): extracted modes/mtimes/sizes differ outside .BUILDINFO/.MTREE"
    # Verify every regular file except .BUILDINFO and .MTREE is byte-for-byte identical.
    while IFS= read -r rel; do
      cmp "$tmp/a/$rel" "$tmp/b/$rel" || fail "repro-check-pkg ($name): file '$rel' differs between /build and /var/tmp/second-build-root"
    done < <(cd "$tmp/a" && find . -type f ! -path ./.BUILDINFO ! -path ./.MTREE -printf '%P\n' | LC_ALL=C sort)
    # Verify .BUILDINFO exists in both, actually recorded different paths, and differs ONLY in builddir/startdir.
    [ -f "$tmp/a/.BUILDINFO" ] && [ -f "$tmp/b/.BUILDINFO" ] || fail "repro-check-pkg ($name): missing .BUILDINFO"
    if cmp -s "$tmp/a/.BUILDINFO" "$tmp/b/.BUILDINFO"; then
      fail "repro-check-pkg ($name): .BUILDINFO identical across two paths (positive control failed)"
    fi
    grep -Ev '^(builddir|startdir) = ' "$tmp/a/.BUILDINFO" > "$tmp/bi-a"
    grep -Ev '^(builddir|startdir) = ' "$tmp/b/.BUILDINFO" > "$tmp/bi-b"
    diff -u "$tmp/bi-a" "$tmp/bi-b" >&2 || fail "repro-check-pkg ($name): .BUILDINFO differs outside builddir/startdir"
    echo "repro-check-pkg ok: $name (all non-.BUILDINFO/.MTREE files byte-identical; .BUILDINFO diff strictly builddir/startdir)"
  done
)

spec_fill() {  # spec_fill <spec> <version>
  local conflicts="" floor
  if [ "$(abi)" -ge 2 ]; then floor="$(data_floor)" || exit 1; conflicts="Conflicts:      bopomola-engine < $floor"; fi
  # Values through the environment: awk -v would interpret backslashes and some awks refuse a newline in it.
  V="$2" A="$(abi)" C="$conflicts" CL="$(rpm_changelog "$2")" awk '
    { gsub(/@VERSION@/, ENVIRON["V"]); gsub(/@DATA_ABI@/, ENVIRON["A"]) }
    /^@DATA_CONFLICTS@$/ { if (ENVIRON["C"] != "") print ENVIRON["C"]; next }
    /^@CHANGELOG@$/ { print ENVIRON["CL"]; next }
    { print }' "$1"
}

data_tree() {
  probe none
  rust_env
  cd /w/src
  local cargo_config=(
    --config 'source.crates-io.replace-with="vendored-sources"'
    --config "source.vendored-sources.directory=\"$PWD/vendor\""
  )
  cargo build --release --locked --offline -p cli --bin shanjie-eval "${cargo_config[@]}"
  local s=/w/stage
  rm -rf "$s"
  mkdir -p "$s/data/lexicon" "$s/data/packs" "$s/data/lm" "$s/data/opencc" "$s/LICENSES"
  local kind f n=0
  while IFS=$'\t' read -r kind f; do
    case "$kind" in '' | '#'*) continue ;; esac
    [ -f "$f" ] || fail "$f (scripts/bundled-data.txt) is missing"
    case "$kind" in
      lexicon) cp "$f" "$s/data/lexicon/" ;;
      pack) cp "$f" "$s/data/packs/" ;;
      license) cp -L "$f" "$s/LICENSES/" ;;
      *) fail "scripts/bundled-data.txt: unknown kind $kind" ;;
    esac
    n=$((n + 1))
  done < scripts/bundled-data.txt
  [ "$n" -gt 0 ] || fail "scripts/bundled-data.txt lists no file"
  # As scripts/build-app.sh builds them for the app (docs/spec/lexicon-binary.md §7, docs/spec/prediction-index-binary.md §5).
  target/release/shanjie-eval lexbin build --lexicon "$s/data/lexicon" --out "$s/data/lexicon/lexicon-core.sjlx"
  target/release/shanjie-eval engauto build --lexicon "$s/data/lexicon" --out "$s/data/lexicon/english-auto.sjea"
  # data/models.tsv is the one list of models; each is checked against its data/<name>.sha256 (the hashes recorded in git).
  local mf
  while IFS=$'\t' read -r mf _; do
    sha256sum -c "data/$mf.sha256" >/dev/null || fail "data/lm/$mf does not match data/$mf.sha256"
    cp -L "data/lm/$mf" "$s/data/lm/"
  done < data/models.tsv
  # Bound to the model and to its two side files (kn.sjkn, classes.sjc), read from the model's folder: built after all three were checked above.
  target/release/shanjie-eval predidx build --lexicon "$s/data/lexicon" --lm data/lm/bigram.sjlm --out "$s/data/lexicon/predidx-core.sjpi"
  # The layer of the default packs (docs/spec/pack-layer-binary.md §6). An engine that refuses it builds the layer itself without a word: the check loads the
  # tree as it is installed and fails unless the engine uses all of the file.
  target/release/shanjie-eval packimg build --lexicon "$s/data/lexicon" --packs "$s/data/packs" --lm data/lm/bigram.sjlm --out "$s/data/lexicon/packs-default.sjpk"
  target/release/shanjie-eval packimg check --lexicon "$s/data/lexicon" --packs "$s/data/packs" --lm "$s/data/lm/bigram.sjlm" || fail "an engine does not use packs-default.sjpk"
  # The reading table and the checks of the word-boost tables (docs/spec/load-derived-binary.md §5), then loaded and worked out again from the tree's texts.
  target/release/shanjie-eval loadderived build --lexicon "$s/data/lexicon" --packs "$s/data/packs" --out "$s/data/lexicon/load-derived.sjld"
  target/release/shanjie-eval loadderived check --exact --lexicon "$s/data/lexicon" --packs "$s/data/packs" --lm "$s/data/lm/bigram.sjlm" || fail "an engine does not use load-derived.sjld, or it is not what the texts give"
  # OpenCC Traditional->Simplified tables (verified offline against data/opencc/SHA256SUMS; SEC-06).
  local opencc_f opencc_expected opencc_list
  for opencc_f in TSCharacters.txt TSPhrases.txt; do
    [ -f "data/opencc/$opencc_f" ] && [ ! -L "data/opencc/$opencc_f" ] || fail "data/opencc/$opencc_f must be a regular non-symlink file"
  done
  [ -f data/opencc/SHA256SUMS ] && [ ! -L data/opencc/SHA256SUMS ] || fail "data/opencc/SHA256SUMS must be a regular non-symlink file"
  opencc_expected="$(printf '%s\n' TSCharacters.txt TSPhrases.txt)"
  opencc_list="$(awk '{print $2}' data/opencc/SHA256SUMS | LC_ALL=C sort)"
  [ "$opencc_list" = "$opencc_expected" ] || fail "data/opencc/SHA256SUMS file list differs from expected {TSCharacters.txt, TSPhrases.txt}"
  (cd data/opencc && sha256sum -c --strict SHA256SUMS >/dev/null) || fail "data/opencc/SHA256SUMS verification failed"
  [ -f LICENSES/OpenCC-Apache-2.0.txt ] && [ ! -L LICENSES/OpenCC-Apache-2.0.txt ] || fail "LICENSES/OpenCC-Apache-2.0.txt must be a regular non-symlink file"
  cp data/opencc/TSCharacters.txt data/opencc/TSPhrases.txt "$s/data/opencc/"
  cp LICENSES/OpenCC-Apache-2.0.txt "$s/LICENSES/"
  scripts/attribution.sh > "$s/LICENSES/CC-BY-SA-4.0-attribution.txt"
  find "$s" -type d -exec chmod 0755 {} +
  find "$s" -type f -exec chmod 0644 {} +
  bash "$HERE/data-tree.sh" manifest "$s/data" > /w/data-tree.computed
  echo "data tree: $(wc -l < /w/data-tree.computed) files"
}

data_deb() {
  local out="$1"
  probe none
  check_abi
  local v; v="$(data_version)"
  local b=/build/bopomola-data-$v
  rm -rf "$b"; mkdir -p "$b" "$out"
  cp -R /w/stage/data /w/stage/LICENSES "$b/"
  cp -R "$REPO/packaging/linux/debian-data" "$b/debian"
  deb_changelog bopomola-data "$v" > "$b/debian/changelog"
  sed -i "s/@DATA_ABI@/$(abi)/" "$b/debian/control"
  if [ "$(abi)" -ge 2 ]; then
    local floor; floor="$(data_floor)" || exit 1
    sed -i "/^Provides:/a Breaks: bopomola-engine (<< $floor)" "$b/debian/control"
  fi
  ! grep -q '@[A-Z_]*@' "$b/debian/control" || fail "a placeholder is left in debian/control"
  (cd "$b" && dpkg-buildpackage -A -uc -us)
  cp /build/bopomola-data_*.deb "$out/"
  chmod 0644 "$out"/*.deb
  ls -l "$out"
}

data_rpm() {
  local out="$1"
  probe none
  check_abi
  local v; v="$(data_version)"
  local t=/build/rpmbuild
  rm -rf "$t"; mkdir -p "$t/SOURCES" "$t/SPECS" "$out"
  tar -C /w -czf "$t/SOURCES/bopomola-data-stage.tar.gz" --transform 's|^stage|bopomola-data|' stage
  spec_fill "$REPO/packaging/linux/bopomola-data.spec" "$v" > "$t/SPECS/bopomola-data.spec"
  rpmbuild -bb --define "_topdir $t" "$t/SPECS/bopomola-data.spec"
  cp "$t"/RPMS/noarch/bopomola-data-*.rpm "$out/"
  chmod 0644 "$out"/*.rpm
  ls -l "$out"
}

data_pkg() {
  local out="$1"
  probe none
  [ -z "${DISTRO:-}" ] || check_os_release "$DISTRO"
  check_abi
  [ -n "${VERSION:-}" ] && [ -n "${SOURCE_DATE_EPOCH:-}" ] || fail "VERSION and SOURCE_DATE_EPOCH must be set"
  local v data_abi conflicts_line="" floor floor_no_tilde
  v="$(data_version)"
  data_abi="$(abi)"
  if [ "$data_abi" -ge 2 ]; then
    floor="$(data_floor)" || exit 1
    floor_no_tilde="${floor%\~}"
    [[ "$floor_no_tilde" =~ ^[0-9]+(\.[0-9]+)*$ ]] || fail "data-pkg: unexpected stripped floor '$floor_no_tilde' from '$floor'"
    # Verify ALPM vercmp semantics inside the Arch container (F-PAC-05): stripping trailing ~ makes
    # both exact floor and >= floor engines clear the conflict, while < floor engines are rejected.
    [ "$(vercmp "$floor_no_tilde" "$floor_no_tilde")" -eq 0 ] || fail "vercmp($floor_no_tilde, $floor_no_tilde) != 0"
    [ "$(vercmp "$VERSION" "$floor_no_tilde")" -ge 0 ] || fail "vercmp($VERSION, $floor_no_tilde) < 0"
    if [ "$floor_no_tilde" != "0.0.0" ]; then
      [ "$(vercmp 0.0.0 "$floor_no_tilde")" -lt 0 ] || fail "vercmp(0.0.0, $floor_no_tilde) >= 0"
      [ "$(vercmp "$floor_no_tilde" "${floor_no_tilde}~")" -lt 0 ] || fail "vercmp($floor_no_tilde, ${floor_no_tilde}~) expected < 0"
    fi
    conflicts_line="conflicts=('bopomola-engine<${floor_no_tilde}')"
  fi
  local b=/build/bopomola-data-pkg
  rm -rf "$b"
  mkdir -p /build "$b/src/stage" "$b/pkgdest" "$out"
  chmod 0755 /build "$b" "$b/src" "$b/src/stage" "$b/pkgdest" "$out"
  cp -R /w/stage/data /w/stage/LICENSES "$b/src/stage/"
  arch_write_makepkg_conf "$b/makepkg.conf"
  cat > "$b/PKGBUILD" <<EOF
pkgname=bopomola-data
pkgver=${v}
pkgrel=1
pkgdesc='BopoMola Zhuyin input method data (language models and lexicon)'
arch=('any')
url='https://bopomola.dev'
license=('CC-BY-SA-4.0 AND MIT AND BSD-3-Clause AND CC0-1.0 AND CC-BY-3.0 AND CC-BY-4.0 AND CC-BY-ND-3.0 AND Apache-2.0')
depends=()
provides=('bopomola-data-abi-${data_abi}')
${conflicts_line}
options=(!strip !docs !libtool !staticlibs emptydirs !zipman purge !debug !lto)

package() {
  umask 022
  mkdir -p "\$pkgdir/usr/share/bopomola" "\$pkgdir/usr/share/licenses/bopomola-data"
  cp -R "\$srcdir/stage/data" "\$pkgdir/usr/share/bopomola/"
  cp -R "\$srcdir/stage/LICENSES/." "\$pkgdir/usr/share/licenses/bopomola-data/"
  find "\$pkgdir" -type d -exec chmod 0755 {} +
  find "\$pkgdir" -type f -exec chmod 0644 {} +
}
EOF
  chmod 0644 "$b/PKGBUILD"
  chown -R builder:builder "$b"
  runuser -u builder -- env -i \
    HOME=/home/builder USER=builder LOGNAME=builder \
    PATH="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" \
    LC_ALL=C.UTF-8 TZ=UTC \
    SOURCE_DATE_EPOCH="$SOURCE_DATE_EPOCH" \
    PKGDEST="$b/pkgdest" \
    bash -c 'umask 022 && cd "$1" && makepkg --config "$1/makepkg.conf" --nodeps --noextract' _ "$b"
  cp "$b/pkgdest"/bopomola-data-*.pkg.tar.zst "$out/"
  chmod 0644 "$out"/*.pkg.tar.zst
  ls -l "$out"
}

# ---- checks ----

# The expected list of a package, in the form `check` lists it: deb `./path` with a trailing / on folders, rpm `/path`; " elf" marks
# ELF executables and " elf-so" marks ELF shared modules. bopomola-data's data and licence entries come from scripts/bundled-data.txt
# and data/models.tsv, never written by hand.
expected() {
  local fmt="$1" name="$2" f="$HERE/expected/$1/$2.txt" multiarch="" out
  [ -f "$f" ] || fail "no expected list $f"
  if [ "$fmt" = deb ]; then
    case "$(uname -m)" in
      x86_64) multiarch="x86_64-linux-gnu" ;;
      aarch64 | arm64) multiarch="aarch64-linux-gnu" ;;
      *) fail "expected: unknown architecture $(uname -m) for @MULTIARCH@" ;;
    esac
  fi
  out="$({
    if [ -n "$multiarch" ]; then
      grep -v '^#' "$f" | sed '/^$/d' | sed "s|@MULTIARCH@|$multiarch|g"
    else
      grep -v '^#' "$f" | sed '/^$/d'
    fi
    if [ "$name" = bopomola-data ]; then
      local d l
      if [ "$fmt" = deb ]; then d=./usr/share/bopomola/data l=./usr/share/doc/bopomola-data/LICENSES
      else d=/usr/share/bopomola/data l=/usr/share/licenses/bopomola-data; fi
      local kind p mf
      while IFS=$'\t' read -r kind p; do
        case "$kind" in
          lexicon) echo "$d/lexicon/${p##*/}" ;;
          pack) echo "$d/packs/${p##*/}" ;;
          license) echo "$l/${p##*/}" ;;
        esac
      done < "$REPO/scripts/bundled-data.txt"
      echo "$d/lexicon/lexicon-core.sjlx"
      echo "$d/lexicon/english-auto.sjea"
      echo "$d/lexicon/predidx-core.sjpi"
      echo "$d/lexicon/packs-default.sjpk"
      echo "$d/lexicon/load-derived.sjld"
      echo "$d/opencc/TSCharacters.txt"
      echo "$d/opencc/TSPhrases.txt"
      echo "$l/OpenCC-Apache-2.0.txt"
      while IFS=$'\t' read -r mf _; do echo "$d/lm/$mf"; done < "$REPO/data/models.tsv"
    fi
  } | LC_ALL=C sort)"
  if grep -qE '@[A-Z_]+@' <<< "$out"; then
    fail "expected ($fmt $name): unexpanded placeholder left: $(grep -E '@[A-Z_]+@' <<< "$out" | head -3)"
  fi
  printf '%s\n' "$out"
}

# `<mode> <owner> <path>` for every entry of a package.
list_pkg() {
  case "$1" in
    deb) dpkg-deb -c "$2" | awk '{print $1, $2, $6, (NF > 6 ? "SYMLINK" : "")}' ;;
    rpm) rpm -qplv "$2" | awk '{print $1, $3 "/" $4, $NF}' ;;
    pkg)
      bsdtar --numeric-owner -tvf "$2" | awk '
        {
          p = $9
          if (p ~ /^\./) next
          if (p ~ /^\// || p ~ /(^|\/)\.\.(\/|$)/) { print "error: unsafe path in pkg archive: " p > "/dev/stderr"; exit 1 }
          print $1, $3 "/" $4, "/" p, (NF > 9 ? "LINK" : "")
        }
      ' ;;
    *) fail "list_pkg: unsupported fmt '$1'" ;;
  esac
}

# Exact comparison; an empty list fails. Prints the difference.
compare_lists() {  # compare_lists <actual> <expected>
  [ -s "$2" ] || { echo "the expected list is empty" >&2; return 1; }
  [ -s "$1" ] || { echo "the package lists no file" >&2; return 1; }
  diff -u "$2" "$1" >&2 || return 1
}

elf_checks() {  # elf_checks <fmt> <kind:elf|elf-so> <file>
  local fmt="$1" kind="$2" f="$3" ph dyn hdr
  ph="$(readelf -lW "$f")"; dyn="$(readelf -dW "$f")"; hdr="$(readelf -hW "$f")"
  grep -q 'GNU_RELRO' <<< "$ph" || fail "$f: no GNU_RELRO"
  grep -Eq '\(BIND_NOW\)|\(FLAGS_1\).*NOW' <<< "$dyn" || fail "$f: no BIND_NOW"
  # GNU_STACK's flags (the 7th column of readelf -lW) must be exactly RW: present and not executable.
  local stack; stack="$(awk '$1 == "GNU_STACK" {print $7}' <<< "$ph")"
  [ "$stack" = RW ] || fail "$f: GNU_STACK flags are '$stack', expected RW"
  ! grep -q '(TEXTREL)' <<< "$dyn" || fail "$f: TEXTREL"
  ! grep -Eq '\((RPATH|RUNPATH)\)' <<< "$dyn" || fail "$f: RPATH or RUNPATH"
  grep -Eq 'Type:[[:space:]]+DYN' <<< "$hdr" || fail "$f: not DYN (not position independent)"
  if [ "$kind" = elf ]; then
    grep -Eq '\(FLAGS_1\).*PIE' <<< "$dyn" || fail "$f: no PIE flag"
  elif [ "$kind" = elf-so ]; then
    local exports undef
    exports="$(nm -D --defined-only "$f" | awk '{print $NF}' | LC_ALL=C sort)"
    [ "$exports" = "fcitx_addon_factory_instance" ] || fail "$f: dynamic exports are '$exports', expected only 'fcitx_addon_factory_instance'"
    undef="$(nm -D -u "$f" | awk '{print $NF}')"
    grep -Eq '^__stack_chk_fail(@.*)?$' <<< "$undef" || fail "$f: missing __stack_chk_fail in dynamic undefined symbols"
    if [ "$fmt" = deb ]; then
      # Mixed Rust staticlib + C++ triggers Fortify false positives (Rust std calls libc directly) and lacks GNU Property
      # BTI/CET/PAC notes; keep RELRO, BIND_NOW, and stack-protector strictly enforced (never --nobindnow).
      local hc_args=(--nopie --nofortify --nocfprotection)
      local hc_help
      hc_help="$(hardening-check --help 2>&1 || true)"
      if grep -qF -- '--nobranchprotection' <<< "$hc_help"; then
        hc_args+=(--nobranchprotection)
      fi
      hardening-check "${hc_args[@]}" "$f" || fail "$f: hardening-check failed"
    fi
  else
    fail "$f: unknown ELF kind '$kind'"
  fi
  # Read into variables first: `big | grep -q` under pipefail turns a match into a SIGPIPE failure.
  local sections paths
  sections="$(readelf -SW "$f")"
  ! grep -q ' \.symtab ' <<< "$sections" || fail "$f: not stripped (.symtab)"
  ! grep -q ' \.debug_' <<< "$sections" || fail "$f: not stripped (.debug_*)"
  # No build path of the runner, toolchain, tmp build dir, or home folder (§2.2 item 8, §3.3 item 3).
  paths="$(strings -a "$f" | grep -E '/home/|/__w/|/root/\.cargo|/opt/cargo|/opt/rustup|/var/tmp/' || true)"
  [ -z "$paths" ] || fail "$f: carries a build path: $(head -3 <<< "$paths")"
  echo "ELF ok ($kind): $f"
}

check() {
  local fmt="$1" pkg="$2" exp="$3" tmp
  [ -z "${DISTRO:-}" ] || check_os_release "$DISTRO"
  tmp="$(mktemp -d)"
  local name pkgarch want_owner
  case "$fmt" in
    deb)
      name="$(dpkg-deb -f "$pkg" Package)"
      want_owner="root/root" ;;
    rpm)
      name="$(rpm -qp --qf '%{NAME}' "$pkg")"
      want_owner="root/root" ;;
    pkg)
      name="$(bsdtar -xOf "$pkg" .PKGINFO | awk -F' = ' '$1 == "pkgname" && !n++ {print $2}')"
      pkgarch="$(bsdtar -xOf "$pkg" .PKGINFO | awk -F' = ' '$1 == "arch" && !n++ {print $2}')"
      if [ "$name" = bopomola-data ]; then
        [ "$pkgarch" = any ] || fail "$name: .PKGINFO arch is '$pkgarch', expected 'any'"
      else
        [ "$pkgarch" = "$(uname -m)" ] || fail "$name: .PKGINFO arch is '$pkgarch', expected '$(uname -m)'"
      fi
      want_owner="0/0" ;;
    *) fail "check: unsupported fmt '$fmt'" ;;
  esac
  echo "== check $name ($pkg)"
  list_pkg "$fmt" "$pkg" > "$tmp/entries"
  awk '{print $3}' "$tmp/entries" | LC_ALL=C sort > "$tmp/actual"
  sed -E 's/ elf(-so)?$//' "$exp" | LC_ALL=C sort > "$tmp/expected"
  compare_lists "$tmp/actual" "$tmp/expected" || fail "$name: the file list differs from the expected list (above)"
  # Owners and modes (§2.3 item 1, LINUX-C9a2 §2.3): root (0/0 on pkg), folders and executables 0755, elf-so 0644 on deb and 0755 on rpm/pkg,
  # every other file 0644; nothing else (no setuid, setgid, sticky bit, link or world-writable entry).
  local mode owner path link want
  while read -r mode owner path link; do
    [ -z "$link" ] || fail "$name: $path is a link"
    [ "$owner" = "$want_owner" ] || fail "$name: $path is owned by $owner (expected $want_owner)"
    case "$mode" in
      d*) want=drwxr-xr-x ;;
      *)
        if grep -qxF "$path elf" "$exp"; then want=-rwxr-xr-x
        elif grep -qxF "$path elf-so" "$exp"; then
          if [ "$fmt" = deb ]; then want=-rw-r--r--; else want=-rwxr-xr-x; fi
        else want=-rw-r--r--
        fi ;;
    esac
    [ "$mode" = "$want" ] || fail "$name: $path has mode $mode, expected $want"
  done < "$tmp/entries"
  # ELF (§2.3 item 2): the ELF files found equal the ones the expected list marks (elf or elf-so).
  mkdir "$tmp/x"
  case "$fmt" in
    deb) dpkg-deb -x "$pkg" "$tmp/x" ;;
    # cpio stops at the end of the archive; rpm2cpio may still have padding to write and then dies of SIGPIPE (141 under pipefail).
    rpm) (cd "$tmp/x" && rpm2cpio "$pkg" | { cpio -idm --quiet && cat > /dev/null; }) ;;
    pkg) bsdtar -xf "$pkg" -C "$tmp/x" ;;
  esac
  local e
  : > "$tmp/elf-found"
  while IFS= read -r -d '' e; do
    local rel="${e#"$tmp/x"}"
    if [ "$fmt" = pkg ] && [[ "$rel" == /.* ]]; then continue; fi
    if readelf -h "$e" >/dev/null 2>&1; then
      if [ "$fmt" = deb ]; then echo ".$rel"; else echo "$rel"; fi >> "$tmp/elf-found"
    fi
  done < <(find "$tmp/x" -type f -print0)
  LC_ALL=C sort -o "$tmp/elf-found" "$tmp/elf-found"
  grep -E ' elf(-so)?$' "$exp" | sed -E 's/ elf(-so)?$//' | LC_ALL=C sort > "$tmp/elf-expected" || true
  diff -u "$tmp/elf-expected" "$tmp/elf-found" >&2 || fail "$name: the ELF files differ from the expected list"
  while read -r e; do
    local kind
    if grep -qxF "$e elf" "$exp"; then kind=elf
    elif grep -qxF "$e elf-so" "$exp"; then kind=elf-so
    else fail "$name: $e is ELF but not marked elf or elf-so in $exp"
    fi
    elf_checks "$fmt" "$kind" "$tmp/x/${e#./}"
  done < "$tmp/elf-found"
  # Maintainer scripts and triggers (§2.3 item 3): exactly the whitelisted ones (none; zero .INSTALL on pkg).
  case "$fmt" in
    deb)
      mkdir "$tmp/ctl"; dpkg-deb -e "$pkg" "$tmp/ctl"
      (cd "$tmp/ctl" && ls -1A | LC_ALL=C sort) > "$tmp/ctl-actual"
      diff -u "$HERE/expected/deb/$name.control" "$tmp/ctl-actual" >&2 || fail "$name: control members differ from expected/deb/$name.control" ;;
    rpm)
      rpm -qp --scripts --triggers --filetriggers "$pkg" > "$tmp/scripts-actual"
      diff -u "$HERE/expected/rpm/$name.scripts" "$tmp/scripts-actual" >&2 || fail "$name: scriptlets or triggers differ from expected/rpm/$name.scripts" ;;
    pkg)
      bsdtar -tf "$pkg" | grep '^\.' | LC_ALL=C sort > "$tmp/meta-actual"
      diff -u "$HERE/expected/pkg/$name.meta" "$tmp/meta-actual" >&2 || fail "$name: pkg metadata dotfiles differ from expected/pkg/$name.meta" ;;
  esac
  # Relationship fields (§2.4 item 5, LINUX-C9a2 §3.3 item 4): ours strictly; shlib deps by name/SONAME only.
  fields "$fmt" "$pkg" > "$tmp/fields-actual"
  expected_fields "$fmt" "$name" > "$tmp/fields-expected"
  diff -u "$tmp/fields-expected" "$tmp/fields-actual" >&2 || fail "$name: relationship fields differ from expected/$fmt/$name.fields"
  rm -rf "$tmp"
  echo "check ok: $name"
}

# Expected relationship fields for a package; for bopomola-data with data-abi >= 2, include Breaks/conflicts/conflict before Provides/provides
# (matching fields() loop order), while abi == 1 keeps the base whitelist without Breaks/conflicts.
expected_fields() {
  local fmt="$1" name="$2"
  check_abi
  if [ "$name" = bopomola-data ] && [ "$(abi)" -ge 2 ]; then
    local floor; floor="$(data_floor)" || exit 1
    case "$fmt" in
      deb) echo "Breaks: bopomola-engine (<< $floor)" ;;
      rpm) echo "conflicts: bopomola-engine < $floor" ;;
      pkg) echo "conflict: bopomola-engine<${floor%\~}" ;;
    esac
  fi
  sed "s/@DATA_ABI@/$(abi)/; s/@ABI_FLOOR@/$(abi_floor)/" "$HERE/expected/$fmt/$name.fields"
}

# Relationship fields, minimally normalised:
# - deb: exact `(= ${Version})` -> `(= @VERSION@)`, `(>= *)` for shlib lower bounds, and explicitly enumerated t64 library renames.
# - rpm: exact `= ${EVR}` -> `= @EVR@`, arch tag `(@ARCH@)`, strip symbol-version & `(64bit)` suffixes while preserving every SONAME.
# - pkg: exact `=${pkgver}` -> `=@VER@` from .PKGINFO relationship keys.
fields() {
  local fmt="$1" pkg="$2"
  case "$fmt" in
    deb)
      local k v ver ver_re
      ver="$(dpkg-deb -f "$pkg" Version)"
      ver_re="$(printf '%s' "$ver" | sed -E 's/[][\.^$*+?(){}|\\/]/\\&/g')"
      for k in Pre-Depends Depends Recommends Suggests Enhances Breaks Conflicts Replaces Provides; do
        v="$(dpkg-deb -f "$pkg" "$k")"
        [ -z "$v" ] || echo "$k: $(sed -E \
          -e "s/\(= ${ver_re}\)/(= @VERSION@)/g" \
          -e 's/\(>= [^)]+\)/(>= *)/g' \
          -e 's/\blibglib2\.0-0t64\b/libglib2.0-0/g' \
          <<< "$v")"
      done ;;
    rpm)
      local evr evr_re q
      evr="$(rpm -qp --qf '%{VERSION}-%{RELEASE}' "$pkg")"
      evr_re="$(printf '%s' "$evr" | sed -E 's/[][\.^$*+?(){}|\\/]/\\&/g')"
      for q in requires recommends suggests supplements enhances conflicts obsoletes provides; do
        rpm -qp --"$q" "$pkg" | sed -E "s/= ${evr_re}\$/= @EVR@/; s/\((x86-64|aarch-64)\)/(@ARCH@)/" \
          | sed -E '/^(rpmlib\(|rtld\(|ld-linux)/d' \
          | sed -E 's/^([^[:space:]()]+\.so\.[0-9.]+)\(.*$/\1/' \
          | LC_ALL=C sort -u | sed "s/^/$q: /"
      done ;;
    pkg)
      local pkginfo ver ver_re k
      pkginfo="$(bsdtar -xOf "$pkg" .PKGINFO)"
      ver="$(awk -F' = ' '$1 == "pkgver" {print $2; exit}' <<< "$pkginfo")"
      ver_re="$(printf '%s' "$ver" | sed -E 's/[][\.^$*+?(){}|\\/]/\\&/g')"
      for k in depend optdepend conflict provides replaces; do
        awk -F' = ' -v key="$k" '$1 == key {print substr($0, length(key) + 4)}' <<< "$pkginfo" \
          | sed -E "s/=${ver_re}\$/=@VER@/" \
          | LC_ALL=C sort -u | sed "s/^/$k: /"
      done ;;
    *) fail "fields: unsupported fmt '$fmt'" ;;
  esac
}

# The comparison of `check` must fail when the package carries one more file (§2.3 item 1, white-list self-test).
self_test() {
  local fmt="$1" pkg="$2" exp="$3" tmp
  tmp="$(mktemp -d)"
  list_pkg "$fmt" "$pkg" | awk '{print $3}' > "$tmp/actual"
  if [ "$fmt" = deb ]; then echo ./usr/share/bopomola-extra-file >> "$tmp/actual"; else echo /usr/share/bopomola-extra-file >> "$tmp/actual"; fi
  LC_ALL=C sort -o "$tmp/actual" "$tmp/actual"
  sed -E 's/ elf(-so)?$//' "$exp" | LC_ALL=C sort > "$tmp/expected"
  if compare_lists "$tmp/actual" "$tmp/expected" 2>/dev/null; then fail "self-test: one more file in the package passed the white list"; fi
  : > "$tmp/empty"
  if compare_lists "$tmp/actual" "$tmp/empty" 2>/dev/null; then fail "self-test: an empty expected list passed"; fi
  rm -rf "$tmp"
  echo "self-test ok: the white list rejects one more file and an empty list"
}

lint() {
  probe none
  case "$1" in
    deb) lintian --fail-on error --display-info "$2" ;;
    rpm) rpmlint "$2" ;;
    pkg)
      local out rc=0
      out="$(namcap "$2" 2>&1)" || rc=$?
      printf '%s\n' "$out"
      [ "$rc" -eq 0 ] || fail "namcap exited $rc for $2"
      if grep -qE '^[^[:space:]]+ E: ' <<< "$out"; then
        fail "namcap reported error(s) for $2"
      fi ;;
    *) fail "lint: unsupported fmt '$1'" ;;
  esac
}

cmd="${1:-}"; shift || true
case "$cmd" in
  host-env) host_env ;;
  ext-of) ext_of "$@" ;;
  data-floor) check_abi; data_floor ;;
  check-os-release) check_os_release "$@" ;;
  host-source) host_source "$@" ;;
  host-lock) host_lock "$@" ;;
  phase1) phase1 "$@" ;;
  engine) engine "$@" ;;
  repro-check-pkg) repro_check_pkg "$@" ;;
  data-tree) data_tree ;;
  data-deb) data_deb "$@" ;;
  data-rpm) data_rpm "$@" ;;
  data-pkg) data_pkg "$@" ;;
  expected) expected "$@" ;;
  check) check "$@" ;;
  self-test) self_test "$@" ;;
  lint) lint "$@" ;;
  probe) probe "$@" ;;
  *) fail "unknown subcommand '$cmd' (see the head of this file)" ;;
esac
