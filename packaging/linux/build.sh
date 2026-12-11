#!/bin/bash
# The Linux package builds of .github/workflows/linux-packages.yml (LINUX-C9a §2.2, §2.3; docs/spec/linux.md §9). Build only: nothing is
# published. Each subcommand runs either on the runner ("host") or inside the distribution's container, mounted at /w:
#
#   host-env                       (host) prints VERSION, SOURCE_DATE_EPOCH, RUST_VERSION, RUSTUP_VERSION, RUSTUP_SHA256 lines for $GITHUB_ENV
#   host-source <w>                (host) git archive HEAD (without eval/, macos/, site/) to <w>/bopomola-src.tar.gz, extracted to <w>/src
#   host-lock <w>                  (host) after vendoring: Cargo.lock unchanged, and every locked package from crates.io with a checksum
#   phase1 deb|rpm|data-rpm        (container, network) build dependencies, rustup-init (hash from rustup-init.sha256), the toolchain,
#                                  `cargo vendor` into /w/src/vendor and /w/vendor.tar.gz. data-rpm installs no Rust.
#   engine deb|rpm <root> <out>    (container, --network=none) the engine package from a fresh build copy under <root>, into <out>
#   data-tree                      (container, --network=none) shanjie-eval, then the data stage /w/stage: data/{lexicon,packs,lm}, LICENSES/
#   data-deb <out> | data-rpm <out> (container, --network=none) the data package from /w/stage
#   check deb|rpm <pkg> <expected> (container) file list, owners and modes, ELF hardening, maintainer scripts, relationship fields
#   expected deb|rpm <name>        (host) the full expected file list of a package (bopomola-data's data part from scripts/bundled-data.txt
#                                  and data/models.tsv)
#   lint deb|rpm <pkg>             (container, --network=none) lintian --fail-on error / rpmlint
#   probe ok|none                  (container) the network probe: must connect (phase 1) or must fail with a connection error (phase 2)
#   self-test deb|rpm <pkg> <expected>
#                                  (container) the comparison of `check` must fail when the package carries one more file, and an
#                                  empty expected list must fail
#
# Environment of the container steps: VERSION, SOURCE_DATE_EPOCH, RUST_VERSION, RUSTUP_VERSION, RUSTUP_SHA256 (from host-env).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
export LC_ALL=C.UTF-8
fail() { echo "error: $*" >&2; exit 1; }
CARGO_CONFIG=(--config 'source.crates-io.replace-with="vendored-sources"' --config 'source.vendored-sources.directory="vendor"')
rust_env() { export RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH="/opt/cargo/bin:$PATH"; }

# The data ABI (§2.2 item 6): N, and for N >= 2 the engine version below which an engine is refused ("X~").
abi() { awk '!/^#/ && NF {print $1; exit}' "$HERE/data-abi"; }
abi_floor() { awk '!/^#/ && NF {print $2; exit}' "$HERE/data-abi"; }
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

host_env() {
  cd "$REPO"
  check_abi
  local sde sha v rv triple line
  sde="$(git log -1 --format=%ct HEAD)"
  sha="$(git rev-parse --short=7 HEAD)"
  if [[ "${GITHUB_REF:-}" == refs/tags/v* ]]; then
    v="${GITHUB_REF#refs/tags/v}"
    [[ "$v" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "tag v$v is not vMAJOR.MINOR.PATCH"
  elif [ "$(abi)" -ge 2 ]; then
    v="$(abi_floor)git$(date -u -d "@$sde" +%Y%m%d).$sha"
  else
    v="0~git$(date -u -d "@$sde" +%Y%m%d).$sha"
  fi
  # One Rust version: the `toolchain:` constant ci.yml already pins in every job (§2.2 item 3); more than one value fails.
  rv="$(grep -oE 'toolchain: [0-9]+\.[0-9]+\.[0-9]+' .github/workflows/ci.yml | awk '{print $2}' | sort -u)"
  [ -n "$rv" ] && [ "$(printf '%s\n' "$rv" | wc -l)" -eq 1 ] || fail "ci.yml pins no single Rust toolchain: $(echo $rv)"
  triple="$(uname -m)-unknown-linux-gnu"
  line="$(awk -v t="$triple" '!/^#/ && $2 == t' "$HERE/rustup-init.sha256")"
  [ "$(printf '%s\n' "$line" | grep -c .)" -eq 1 ] || fail "rustup-init.sha256 has no single line for $triple"
  echo "VERSION=$v"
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
  git diff --exit-code Cargo.lock
  # Every locked package is a crates.io registry package with a checksum, or a workspace crate (no source); no git or other source (§2.2 item 4).
  python3 - Cargo.lock <<'EOF'
import sys, tomllib
lock = tomllib.load(open(sys.argv[1], "rb"))
reg = "registry+https://github.com/rust-lang/crates.io-index"
bad = [p["name"] for p in lock["package"] if "source" in p and (p["source"] != reg or not p.get("checksum"))]
local = [p["name"] for p in lock["package"] if "source" not in p]
assert not bad, f"packages not from crates.io with a checksum: {bad}"
print(f"Cargo.lock: {len(lock['package']) - len(local)} crates.io packages with checksums, {len(local)} workspace crates")
EOF
}

phase1() {
  probe ok
  case "$1" in
    deb)
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -q
      apt-get install -yq --no-install-recommends build-essential debhelper dpkg-dev lintian ca-certificates curl binutils xz-utils ;;
    rpm) dnf install -y rpm-build rpmlint gcc curl binutils cpio tar gzip findutils diffutils gawk ;;
    data-rpm) dnf install -y rpm-build rpmlint binutils cpio tar gzip findutils diffutils gawk; return 0 ;;
    *) fail "phase1: deb, rpm or data-rpm" ;;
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
  rm -f /tmp/rustup-init
  cd /w/src
  cargo vendor --locked vendor > /dev/null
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
  local fmt="$1" root="$2" out="$3"
  probe none
  rust_env
  check_abi
  [ -n "${VERSION:-}" ] && [ -n "${SOURCE_DATE_EPOCH:-}" ] || fail "VERSION and SOURCE_DATE_EPOCH must be set"
  mkdir -p "$out"
  case "$fmt" in
    deb)
      local b="$root/bopomola-$VERSION"
      build_copy "$b"
      cp -R "$b/packaging/linux/debian" "$b/debian"
      deb_changelog bopomola "$VERSION" > "$b/debian/changelog"
      sed -i "s/@DATA_ABI@/$(abi)/" "$b/debian/control"
      ! grep -q '@[A-Z_]*@' "$b/debian/control" || fail "a placeholder is left in debian/control"
      (cd "$b" && dpkg-buildpackage -b -uc -us)
      cp "$root"/bopomola-engine_*.deb "$out/"
      chmod 0644 "$out"/*.deb ;;
    rpm)
      local t="$root/rpmbuild"
      mkdir -p "$t/SOURCES" "$t/SPECS"
      cp /w/bopomola-src.tar.gz /w/vendor.tar.gz "$t/SOURCES/"
      spec_fill "$REPO/packaging/linux/bopomola.spec" "$VERSION" > "$t/SPECS/bopomola.spec"
      rpmbuild -bb --define "_topdir $t" "$t/SPECS/bopomola.spec"
      cp "$t"/RPMS/*/bopomola-engine-*.rpm "$out/"
      chmod 0644 "$out"/*.rpm ;;
    *) fail "engine: deb or rpm" ;;
  esac
  ls -l "$out"
}

spec_fill() {  # spec_fill <spec> <version>
  local conflicts=""
  if [ "$(abi)" -ge 2 ]; then conflicts="Conflicts:      bopomola-engine < $(abi_floor)"; fi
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
  cargo build --release --locked --offline -p cli --bin shanjie-eval "${CARGO_CONFIG[@]}"
  local s=/w/stage
  rm -rf "$s"
  mkdir -p "$s/data/lexicon" "$s/data/packs" "$s/data/lm" "$s/LICENSES"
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
  target/release/shanjie-eval predidx build --lexicon "$s/data/lexicon" --lm data/lm/bigram.sjlm --out "$s/data/lexicon/predidx-core.sjpi"
  # data/models.tsv is the one list of models; each is checked against its data/<name>.sha256 (the hashes recorded in git).
  local mf
  while IFS=$'\t' read -r mf _; do
    sha256sum -c "data/$mf.sha256" >/dev/null || fail "data/lm/$mf does not match data/$mf.sha256"
    cp -L "data/lm/$mf" "$s/data/lm/"
  done < data/models.tsv
  # Built after the models.tsv loop so data/lm/bigram.sjlm is verified against data/bigram.sjlm.sha256 first.
  target/release/shanjie-eval lmidx build --lm "$s/data/lm/bigram.sjlm" --out "$s/data/lm/bigram.sjli"
  sha256sum -c data/colloquial-attribution.tsv.sha256 >/dev/null || fail "data/lm/colloquial-attribution.tsv does not match its hash"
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
  if [ "$(abi)" -ge 2 ]; then sed -i "/^Provides:/a Breaks: bopomola-engine (<< $(abi_floor))" "$b/debian/control"; fi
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

# ---- checks ----

# The expected list of a package, in the form `check` lists it: deb `./path` with a trailing / on folders, rpm `/path`; " elf" marks
# the ELF files. bopomola-data's data and licence entries come from scripts/bundled-data.txt and data/models.tsv, never written by hand.
expected() {
  local fmt="$1" name="$2" f="$HERE/expected/$1/$2.txt"
  [ -f "$f" ] || fail "no expected list $f"
  {
    grep -v '^#' "$f" | sed '/^$/d'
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
      echo "$d/lexicon/predidx-core.sjpi"
      echo "$d/lm/bigram.sjli"
      while IFS=$'\t' read -r mf _; do echo "$d/lm/$mf"; done < "$REPO/data/models.tsv"
    fi
  } | LC_ALL=C sort
}

# `<mode> <owner> <path>` for every entry of a package.
list_pkg() {
  case "$1" in
    deb) dpkg-deb -c "$2" | awk '{print $1, $2, $6, (NF > 6 ? "SYMLINK" : "")}' ;;
    rpm) rpm -qplv "$2" | awk '{print $1, $3 "/" $4, $NF}' ;;
  esac
}

# Exact comparison; an empty list fails. Prints the difference.
compare_lists() {  # compare_lists <actual> <expected>
  [ -s "$2" ] || { echo "the expected list is empty" >&2; return 1; }
  [ -s "$1" ] || { echo "the package lists no file" >&2; return 1; }
  diff -u "$2" "$1" >&2 || return 1
}

elf_checks() {  # elf_checks <file>
  local f="$1" ph dyn hdr
  ph="$(readelf -lW "$f")"; dyn="$(readelf -dW "$f")"; hdr="$(readelf -hW "$f")"
  grep -q 'GNU_RELRO' <<< "$ph" || fail "$f: no GNU_RELRO"
  grep -Eq '\(BIND_NOW\)|\(FLAGS_1\).*NOW' <<< "$dyn" || fail "$f: no BIND_NOW"
  # GNU_STACK's flags (the 7th column of readelf -lW) must be exactly RW: present and not executable.
  local stack; stack="$(awk '$1 == "GNU_STACK" {print $7}' <<< "$ph")"
  [ "$stack" = RW ] || fail "$f: GNU_STACK flags are '$stack', expected RW"
  ! grep -q '(TEXTREL)' <<< "$dyn" || fail "$f: TEXTREL"
  ! grep -Eq '\((RPATH|RUNPATH)\)' <<< "$dyn" || fail "$f: RPATH or RUNPATH"
  grep -Eq 'Type:[[:space:]]+DYN' <<< "$hdr" || fail "$f: not DYN (not position independent)"
  grep -Eq '\(FLAGS_1\).*PIE' <<< "$dyn" || fail "$f: no PIE flag"
  # Read into variables first: `big | grep -q` under pipefail turns a match into a SIGPIPE failure.
  local sections paths
  sections="$(readelf -SW "$f")"
  ! grep -q ' \.symtab ' <<< "$sections" || fail "$f: not stripped (.symtab)"
  # No build path of the runner or of a home folder (§2.2 item 8).
  paths="$(strings -a "$f" | grep -E '/home/|/__w/|/root/\.cargo' || true)"
  [ -z "$paths" ] || fail "$f: carries a build path: $(head -3 <<< "$paths")"
  echo "ELF ok: $f"
}

check() {
  local fmt="$1" pkg="$2" exp="$3" tmp
  tmp="$(mktemp -d)"
  local name
  if [ "$fmt" = deb ]; then name="$(dpkg-deb -f "$pkg" Package)"; else name="$(rpm -qp --qf '%{NAME}' "$pkg")"; fi
  echo "== check $name ($pkg)"
  list_pkg "$fmt" "$pkg" > "$tmp/entries"
  awk '{print $3}' "$tmp/entries" | LC_ALL=C sort > "$tmp/actual"
  sed 's/ elf$//' "$exp" | LC_ALL=C sort > "$tmp/expected"
  compare_lists "$tmp/actual" "$tmp/expected" || fail "$name: the file list differs from the expected list (above)"
  # Owners and modes (§2.3 item 1): root, folders and executables 0755, every other file 0644; nothing else (no setuid, setgid,
  # sticky bit, link or world-writable entry).
  local mode owner path link want
  while read -r mode owner path link; do
    [ -z "$link" ] || fail "$name: $path is a link"
    [ "$owner" = root/root ] || fail "$name: $path is owned by $owner"
    case "$mode" in
      d*) want=drwxr-xr-x ;;
      *) if grep -qxF "$path elf" "$exp"; then want=-rwxr-xr-x; else want=-rw-r--r--; fi ;;
    esac
    [ "$mode" = "$want" ] || fail "$name: $path has mode $mode, expected $want"
  done < "$tmp/entries"
  # ELF (§2.3 item 2): the ELF files found equal the ones the expected list marks.
  mkdir "$tmp/x"
  if [ "$fmt" = deb ]; then dpkg-deb -x "$pkg" "$tmp/x"; else (cd "$tmp/x" && rpm2cpio "$pkg" | cpio -idm --quiet); fi
  local e
  : > "$tmp/elf-found"
  while IFS= read -r -d '' e; do
    if readelf -h "$e" >/dev/null 2>&1; then
      local rel="${e#"$tmp/x"}"
      if [ "$fmt" = deb ]; then echo ".$rel"; else echo "$rel"; fi >> "$tmp/elf-found"
    fi
  done < <(find "$tmp/x" -type f -print0)
  LC_ALL=C sort -o "$tmp/elf-found" "$tmp/elf-found"
  grep ' elf$' "$exp" | sed 's/ elf$//' | LC_ALL=C sort > "$tmp/elf-expected" || true
  diff -u "$tmp/elf-expected" "$tmp/elf-found" >&2 || fail "$name: the ELF files differ from the expected list"
  while read -r e; do elf_checks "$tmp/x/${e#./}"; done < "$tmp/elf-found"
  # Maintainer scripts and triggers (§2.3 item 3): exactly the whitelisted ones (none in this slice).
  if [ "$fmt" = deb ]; then
    mkdir "$tmp/ctl"; dpkg-deb -e "$pkg" "$tmp/ctl"
    (cd "$tmp/ctl" && ls -1A | LC_ALL=C sort) > "$tmp/ctl-actual"
    diff -u "$HERE/expected/deb/$name.control" "$tmp/ctl-actual" >&2 || fail "$name: control members differ from expected/deb/$name.control"
  else
    rpm -qp --scripts --triggers --filetriggers "$pkg" > "$tmp/scripts-actual"
    diff -u "$HERE/expected/rpm/$name.scripts" "$tmp/scripts-actual" >&2 || fail "$name: scriptlets or triggers differ from expected/rpm/$name.scripts"
  fi
  # Relationship fields (§2.4 item 5): ours exactly; the C library dependencies the build tools add are matched by name only.
  fields "$fmt" "$pkg" > "$tmp/fields-actual"
  expected_fields "$fmt" "$name" > "$tmp/fields-expected"
  diff -u "$tmp/fields-expected" "$tmp/fields-actual" >&2 || fail "$name: relationship fields differ from expected/$fmt/$name.fields"
  rm -rf "$tmp"
  echo "check ok: $name"
}

# Expected relationship fields for a package; for bopomola-data with data-abi >= 2, include Breaks/conflicts before Provides/provides
# (matching fields() loop order), while abi == 1 keeps the base whitelist without Breaks/conflicts.
expected_fields() {
  local fmt="$1" name="$2"
  check_abi
  if [ "$name" = bopomola-data ] && [ "$(abi)" -ge 2 ]; then
    if [ "$fmt" = deb ]; then
      echo "Breaks: bopomola-engine (<< $(abi_floor))"
    else
      echo "conflicts: bopomola-engine < $(abi_floor)"
    fi
  fi
  sed "s/@DATA_ABI@/$(abi)/; s/@ABI_FLOOR@/$(abi_floor)/" "$HERE/expected/$fmt/$name.fields"
}

# Relationship fields, normalised: library version constraints become (>= *), rpm's own and library capabilities are kept by name only,
# the version-release and the architecture tag of the package's own provides become @EVR@ and (@ARCH@).
fields() {
  local fmt="$1" pkg="$2"
  if [ "$fmt" = deb ]; then
    local k v
    for k in Pre-Depends Depends Recommends Suggests Enhances Breaks Conflicts Replaces Provides; do
      v="$(dpkg-deb -f "$pkg" "$k")"
      [ -z "$v" ] || echo "$k: $(sed -E 's/\(>= [^)]+\)/(>= *)/g' <<< "$v")"
    done
  else
    local evr q; evr="$(rpm -qp --qf '%{VERSION}-%{RELEASE}' "$pkg")"
    for q in requires recommends suggests supplements enhances conflicts obsoletes provides; do
      rpm -qp --"$q" "$pkg" | sed -E "s/= ${evr//./\\.}\$/= @EVR@/; s/\((x86-64|aarch-64)\)/(@ARCH@)/" \
        | sed -E '/^(rpmlib\(|rtld\(|ld-linux)/d' \
        | sed -E 's/^(lib(c|m|gcc_s|pthread|dl|rt|util)\.so\.[0-9]+)\(.*$/\1/' \
        | LC_ALL=C sort -u | sed "s/^/$q: /"
    done
  fi
}

# The comparison of `check` must fail when the package carries one more file (§2.3 item 1, white-list self-test).
self_test() {
  local fmt="$1" pkg="$2" exp="$3" tmp
  tmp="$(mktemp -d)"
  list_pkg "$fmt" "$pkg" | awk '{print $3}' > "$tmp/actual"
  if [ "$fmt" = deb ]; then echo ./usr/share/bopomola-extra-file >> "$tmp/actual"; else echo /usr/share/bopomola-extra-file >> "$tmp/actual"; fi
  LC_ALL=C sort -o "$tmp/actual" "$tmp/actual"
  sed 's/ elf$//' "$exp" | LC_ALL=C sort > "$tmp/expected"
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
  esac
}

cmd="${1:-}"; shift || true
case "$cmd" in
  host-env) host_env ;;
  host-source) host_source "$@" ;;
  host-lock) host_lock "$@" ;;
  phase1) phase1 "$@" ;;
  engine) engine "$@" ;;
  data-tree) data_tree ;;
  data-deb) data_deb "$@" ;;
  data-rpm) data_rpm "$@" ;;
  expected) expected "$@" ;;
  check) check "$@" ;;
  self-test) self_test "$@" ;;
  lint) lint "$@" ;;
  probe) probe "$@" ;;
  *) fail "unknown subcommand '$cmd' (see the head of this file)" ;;
esac
