#!/bin/bash
# GPG-signed APT + DNF repository & GitHub Release asset builder (LINUX-C9b; docs/spec/linux.md §9).
# Subcommands match sign-linux step isolation (S0 -> S1 -> B1 -> S2 -> manifests):
#   s0        (zero secrets) validate unsigned-sums.sha256 & inputs; stage APT pool/, Packages*, by-hash/{SHA256,SHA512}, unsigned Release
#   s1        (LINUX_GPG_* in env) verify sec#/Ed25519/FPR; rpmsign bopomola-data once + 12 Fedora binary RPMs (RAM-only passphrase fd)
#   b1        (zero secrets) stage signed RPMs under <sha256-16>/, createrepo_c --no-database --unique-md-filenames, 14 deterministic tarballs, SHA256SUMS
#   s2        (LINUX_GPG_* in env) verify sec#/Ed25519/FPR; sign InRelease, Release.gpg, repomd.xml.asc, SHA256SUMS.asc; stage gpg.asc + release-version.txt
#   manifests (zero secrets) emit canonical repo-sums.sha256 & release-assets-sums.sha256 + their SHA-256 digests
#   check-key (LINUX_GPG_* in env) verify key/passphrase policy only (used by offline tests and PR smoke checks)
set -euo pipefail
umask 077
HERE="$(cd "$(dirname "$0")" && pwd)"
exec python3 -I - "$HERE" "$@" <<'PY'
import argparse
import datetime
import fcntl
import gzip
import hashlib
import json
import lzma
import os
import pathlib
import re
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import time


PROD_VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
TEST_VERSION_RE = re.compile(
    r"^(?:[0-9]+\.[0-9]+\.[0-9]+|0~git[0-9]{8}\.[0-9a-f]{7,}|[0-9][0-9.]*~git[0-9]{8}\.[0-9a-f]{7,})$"
)
DATA_VERSION_RE = re.compile(r"^[0-9]{4}\.[0-9]{2}\.[0-9]{2}$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
FPR40_RE = re.compile(r"^[0-9A-F]{40}$")
PROD_PATH_RE = re.compile(r"^[A-Za-z0-9._/-]+$")
TEST_PATH_RE = re.compile(r"^[A-Za-z0-9._~/-]+$")
SUM_LINE_RE = re.compile(r"^([0-9a-f]{64})  (.+)$")
ARCHES = ("x86_64", "aarch64")
DEB_ARCH_MAP = {"x86_64": "amd64", "aarch64": "arm64"}
BINARY_PKGS = ("bopomola-engine", "bopomola-fcitx5", "bopomola-settings")
MAX_FALLBACK_PASSPHRASE_BYTES = 4096


def fail(msg: str) -> None:
    sys.stderr.write(f"error: {msg}\n")
    sys.exit(1)


def load_distros(here: pathlib.Path) -> list[dict]:
    data = json.loads((here / "distros.json").read_text(encoding="utf-8"))
    if not isinstance(data, list) or not data:
        fail("distros.json must be a non-empty list")
    for cell in data:
        if cell.get("fmt") == "deb" and not cell.get("suite"):
            fail(f"distros.json deb entry missing suite: {cell}")
        if cell.get("fmt") == "rpm" and not cell.get("releasever"):
            fail(f"distros.json rpm entry missing releasever: {cell}")
    return data


def read_repo_data_version(here: pathlib.Path) -> str:
    for line in (here / "data-version").read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if s and not s.startswith("#"):
            v = s.split()[0]
            if not DATA_VERSION_RE.fullmatch(v):
                fail(f"packaging/linux/data-version is not YYYY.MM.DD: {v!r}")
            return v
    fail("packaging/linux/data-version is empty")


def validate_version(version: str, test_keyring: bool) -> None:
    rx = TEST_VERSION_RE if test_keyring else PROD_VERSION_RE
    if not rx.fullmatch(version):
        mode = "test-keyring" if test_keyring else "production"
        fail(f"invalid version {version!r} for {mode} mode")


def validate_data_version(here: pathlib.Path, data_version: str) -> None:
    if not DATA_VERSION_RE.fullmatch(data_version):
        fail(f"invalid data-version {data_version!r}")
    want = read_repo_data_version(here)
    if data_version != want:
        fail(f"data-version {data_version!r} does not match packaging/linux/data-version ({want!r})")


def validate_relpath(rel: str, test_keyring: bool) -> None:
    if not rel or rel.startswith("/") or rel.endswith("/") or "//" in rel:
        fail(f"disallowed relative path: {rel!r}")
    parts = rel.split("/")
    if any(p in ("", ".", "..") for p in parts):
        fail(f"traversal or empty segment in path: {rel!r}")
    rx = TEST_PATH_RE if test_keyring else PROD_PATH_RE
    if not rx.fullmatch(rel):
        mode = "test-keyring" if test_keyring else "production"
        fail(f"path {rel!r} violates {mode} allowlist")


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def sha256_sha512_bytes(data: bytes) -> tuple[str, str]:
    return hashlib.sha256(data).hexdigest(), hashlib.sha512(data).hexdigest()


def walk_regular_tree(root: pathlib.Path, test_keyring: bool) -> list[str]:
    if not root.exists() or root.is_symlink() or not root.is_dir():
        fail(f"directory {root} is missing, not a directory, or a symlink")
    files: list[str] = []
    for cur, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        cur_p = pathlib.Path(cur)
        for d in dirnames:
            dp = cur_p / d
            st = os.lstat(dp)
            if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
                fail(f"symlink or non-directory forbidden: {dp}")
            rel = dp.relative_to(root).as_posix()
            validate_relpath(rel, test_keyring)
        for f in filenames:
            fp = cur_p / f
            st = os.lstat(fp)
            if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
                fail(f"symlink or non-regular file forbidden: {fp}")
            rel = fp.relative_to(root).as_posix()
            validate_relpath(rel, test_keyring)
            files.append(rel)
    files.sort()
    return files


def copy_regular_0644(src: pathlib.Path, dst: pathlib.Path) -> None:
    st = os.lstat(src)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        fail(f"refusing to copy non-regular or symlink source: {src}")
    dst.parent.mkdir(parents=True, exist_ok=True)
    for p in dst.parent.parents:
        pass
    shutil.copyfile(src, dst)
    os.chmod(dst, 0o644)


def write_bytes_0644(dst: pathlib.Path, data: bytes) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    with dst.open("wb") as fh:
        fh.write(data)
    os.chmod(dst, 0o644)


def ensure_world_readable_dirs(root: pathlib.Path) -> None:
    os.chmod(root, 0o755)
    for cur, dirnames, _ in os.walk(root, followlinks=False):
        for d in dirnames:
            os.chmod(pathlib.Path(cur) / d, 0o755)


def expected_input_packages(distros: list[dict], version: str, data_version: str) -> list[str]:
    want = [
        f"data-deb/bopomola-data_{data_version}_all.deb",
        f"data-rpm/bopomola-data-{data_version}-1.noarch.rpm",
    ]
    for cell in distros:
        distro = cell["distro"]
        fmt = cell["fmt"]
        for arch in ARCHES:
            prefix = f"engine-{distro}-{arch}"
            if fmt == "deb":
                da = DEB_ARCH_MAP[arch]
                for pkg in BINARY_PKGS:
                    want.append(f"{prefix}/{pkg}_{version}_{da}.deb")
            else:
                for pkg in BINARY_PKGS:
                    want.append(f"{prefix}/{pkg}-{version}-1.{arch}.rpm")
    want.sort()
    return want


def parse_sums_file(path: pathlib.Path, expected_sha256: str, test_keyring: bool) -> dict[str, str]:
    if not HEX64_RE.fullmatch(expected_sha256):
        fail(f"expected manifest SHA-256 is not 64 lowercase hex: {expected_sha256!r}")
    if not path.exists() or path.is_symlink() or not path.is_file():
        fail(f"manifest file {path} is missing or not a regular file")
    raw = path.read_bytes()
    actual = hashlib.sha256(raw).hexdigest()
    if actual != expected_sha256:
        fail(f"{path.name} SHA-256 mismatch: got {actual}, expected {expected_sha256}")
    if b"\r" in raw or b"\x00" in raw:
        fail(f"{path.name} must be LF-only without CR or NUL")
    try:
        text = raw.decode("ascii")
    except UnicodeDecodeError:
        fail(f"{path.name} must be pure ASCII")
    if not text.endswith("\n"):
        fail(f"{path.name} must end with LF")
    entries: dict[str, str] = {}
    lines = text[:-1].split("\n")
    for line in lines:
        m = SUM_LINE_RE.fullmatch(line)
        if not m:
            fail(f"malformed line in {path.name}: {line!r}")
        digest, rel = m.group(1), m.group(2)
        validate_relpath(rel, test_keyring)
        if rel in entries:
            fail(f"duplicate path in {path.name}: {rel!r}")
        entries[rel] = digest
    return entries


def format_rfc2822_utc(dt: datetime.datetime) -> str:
    days = ("Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun")
    months = ("Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec")
    return (
        f"{days[dt.weekday()]}, {dt.day:02d} {months[dt.month - 1]} {dt.year:04d} "
        f"{dt.hour:02d}:{dt.minute:02d}:{dt.second:02d} +0000"
    )


def build_deb_stanza(deb_path: pathlib.Path, pool_rel: str) -> tuple[tuple[str, str, str], str]:
    proc = subprocess.run(
        ["dpkg-deb", "--field", str(deb_path)],
        capture_output=True,
        check=True,
    )
    ctrl = proc.stdout.decode("utf-8").strip("\r\n")
    pkg_name = ""
    pkg_arch = ""
    pkg_ver = ""
    for line in ctrl.splitlines():
        if line.startswith("Package:"):
            pkg_name = line.split(":", 1)[1].strip()
        elif line.startswith("Architecture:"):
            pkg_arch = line.split(":", 1)[1].strip()
        elif line.startswith("Version:"):
            pkg_ver = line.split(":", 1)[1].strip()
    if not pkg_name or not pkg_arch or not pkg_ver:
        fail(f"dpkg-deb --field missing Package/Architecture/Version for {deb_path}")
    raw = deb_path.read_bytes()
    s256, s512 = sha256_sha512_bytes(raw)
    stanza = (
        f"{ctrl}\n"
        f"Filename: {pool_rel}\n"
        f"Size: {len(raw)}\n"
        f"SHA256: {s256}\n"
        f"SHA512: {s512}\n"
    )
    return (pkg_name, pkg_arch, pkg_ver), stanza


def cmd_s0(here: pathlib.Path, args: argparse.Namespace) -> None:
    distros = load_distros(here)
    validate_version(args.version, args.test_keyring)
    validate_data_version(here, args.data_version)
    if not re.fullmatch(r"^[0-9]+$", str(args.source_date_epoch)):
        fail(f"invalid source-date-epoch: {args.source_date_epoch!r}")

    in_dir = pathlib.Path(args.in_dir)
    repo_out = pathlib.Path(args.repo_out)
    sums_path = pathlib.Path(args.unsigned_sums)

    actual_files = walk_regular_tree(in_dir, args.test_keyring)
    expected_map = parse_sums_file(sums_path, args.expected_unsigned_sums_sha256, args.test_keyring)
    want_pkgs = expected_input_packages(distros, args.version, args.data_version)

    if sorted(expected_map.keys()) != want_pkgs:
        missing = sorted(set(want_pkgs) - set(expected_map.keys()))
        extra = sorted(set(expected_map.keys()) - set(want_pkgs))
        fail(f"unsigned-sums.sha256 package set mismatch (missing={missing[:5]}, extra={extra[:5]})")

    allowed_sidecars = {
        "data-deb/SHA256SUMS",
        "data-rpm/SHA256SUMS",
        "unsigned-sums.sha256",
        "linux-unsigned-sums/unsigned-sums.sha256",
    }
    for cell in distros:
        for arch in ARCHES:
            allowed_sidecars.add(f"engine-{cell['distro']}-{arch}/SHA256SUMS")

    unexpected_in = [f for f in actual_files if f not in expected_map and f not in allowed_sidecars]
    if unexpected_in:
        fail(f"unexpected files in input directory: {unexpected_in[:5]}")

    for rel, want_hash in expected_map.items():
        fp = in_dir / rel
        if not fp.exists():
            fail(f"missing package file in input dir: {rel}")
        got = sha256_file(fp)
        if got != want_hash:
            fail(f"SHA-256 mismatch for {rel}: got {got}, expected {want_hash}")

    if repo_out.exists():
        shutil.rmtree(repo_out)
    repo_out.mkdir(parents=True, mode=0o755)

    # Stage content-addressed bopomola-data .deb once (SEC-01)
    data_deb_src = in_dir / f"data-deb/bopomola-data_{args.data_version}_all.deb"
    data_deb_sha = expected_map[f"data-deb/bopomola-data_{args.data_version}_all.deb"]
    data_deb_sha16 = data_deb_sha[:16]
    data_deb_pool_rel = f"pool/main/b/bopomola-data/{data_deb_sha16}/bopomola-data_{args.data_version}_all.deb"
    copy_regular_0644(data_deb_src, repo_out / "apt" / data_deb_pool_rel)

    now_utc = datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)
    date_str = format_rfc2822_utc(now_utc)
    valid_until_str = (
        format_rfc2822_utc(now_utc + datetime.timedelta(hours=24))
        if args.version == "0.0.0"
        else None
    )

    deb_distros = [c for c in distros if c["fmt"] == "deb"]
    for cell in deb_distros:
        distro = cell["distro"]
        suite = cell["suite"]
        suite_pool_dir = repo_out / "apt" / "pool" / suite / "main" / "b" / "bopomola"
        suite_pool_dir.mkdir(parents=True, exist_ok=True)

        release_sha256_lines: list[str] = []
        release_sha512_lines: list[str] = []

        for arch in ARCHES:
            da = DEB_ARCH_MAP[arch]
            stanzas: list[tuple[tuple[str, str, str], str]] = [
                build_deb_stanza(repo_out / "apt" / data_deb_pool_rel, data_deb_pool_rel)
            ]
            for pkg in BINARY_PKGS:
                fname = f"{pkg}_{args.version}_{da}.deb"
                src = in_dir / f"engine-{distro}-{arch}" / fname
                dst = suite_pool_dir / fname
                copy_regular_0644(src, dst)
                pool_rel = f"pool/{suite}/main/b/bopomola/{fname}"
                stanzas.append(build_deb_stanza(dst, pool_rel))

            stanzas.sort(key=lambda item: item[0])
            packages_bytes = "\n".join(s for _, s in stanzas).encode("utf-8")
            packages_gz = gzip.compress(packages_bytes, compresslevel=9, mtime=0)
            packages_xz = lzma.compress(packages_bytes, format=lzma.FORMAT_XZ)

            bin_dir = repo_out / "apt" / "dists" / suite / "main" / f"binary-{da}"
            by_hash_256 = bin_dir / "by-hash" / "SHA256"
            by_hash_512 = bin_dir / "by-hash" / "SHA512"
            by_hash_256.mkdir(parents=True, exist_ok=True)
            by_hash_512.mkdir(parents=True, exist_ok=True)

            for name, payload in (
                ("Packages", packages_bytes),
                ("Packages.gz", packages_gz),
                ("Packages.xz", packages_xz),
            ):
                write_bytes_0644(bin_dir / name, payload)
                h256, h512 = sha256_sha512_bytes(payload)
                write_bytes_0644(by_hash_256 / h256, payload)
                write_bytes_0644(by_hash_512 / h512, payload)
                rel_idx = f"main/binary-{da}/{name}"
                release_sha256_lines.append(f" {h256} {len(payload):16d} {rel_idx}")
                release_sha512_lines.append(f" {h512} {len(payload):16d} {rel_idx}")

        hdr_lines = [
            "Origin: BopoMola",
            "Label: BopoMola",
            f"Suite: {suite}",
            f"Codename: {suite}",
            f"Date: {date_str}",
        ]
        if valid_until_str is not None:
            hdr_lines.append(f"Valid-Until: {valid_until_str}")
        hdr_lines.extend(
            [
                "Acquire-By-Hash: yes",
                "Architectures: amd64 arm64",
                "Components: main",
                "Description: BopoMola official APT repository",
                "SHA256:",
                *release_sha256_lines,
                "SHA512:",
                *release_sha512_lines,
            ]
        )
        release_bytes = ("\n".join(hdr_lines) + "\n").encode("utf-8")
        write_bytes_0644(repo_out / "apt" / "dists" / suite / "Release", release_bytes)

    ensure_world_readable_dirs(repo_out)
    if args.github_output:
        with open(args.github_output, "a", encoding="ascii") as fh:
            fh.write(f"version={args.version}\n")
            fh.write(f"data-version={args.data_version}\n")
    print(f"s0 ok: verified 44 unsigned packages and staged {len(deb_distros)} APT suites (version={args.version}, data={args.data_version})")


def parse_gpg_colons_for_keyring(keyring_path: pathlib.Path, expected_fpr: str) -> None:
    if not FPR40_RE.fullmatch(expected_fpr):
        fail(f"EXPECTED_LINUX_GPG_PRIMARY_FPR is not 40 uppercase hex digits: {expected_fpr!r}")
    if not keyring_path.exists() or keyring_path.is_symlink() or not keyring_path.is_file():
        fail(f"expected keyring {keyring_path} is missing or not a regular file")
    proc = subprocess.run(
        ["gpg", "--batch", "--no-tty", "--with-colons", "--show-keys", "--with-fingerprint", str(keyring_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        fail(f"gpg --show-keys failed for {keyring_path}: {proc.stderr.strip()}")
    pubs = []
    cur_pub = None
    for line in proc.stdout.splitlines():
        fields = line.split(":")
        rtype = fields[0]
        if rtype == "pub":
            cur_pub = {"fields": fields, "fpr": None}
            pubs.append(cur_pub)
        elif rtype == "fpr" and cur_pub is not None and cur_pub["fpr"] is None:
            cur_pub["fpr"] = fields[9].upper()
        elif rtype == "sub":
            cur_pub = None
    if len(pubs) != 1 or not pubs[0]["fpr"]:
        fail(f"expected keyring {keyring_path} must contain exactly 1 primary key (found {len(pubs)})")
    if pubs[0]["fpr"] != expected_fpr:
        fail(f"expected keyring primary FPR {pubs[0]['fpr']} != expected {expected_fpr}")
    if pubs[0]["fields"][3] != "22":
        fail(f"expected keyring primary key algo is {pubs[0]['fields'][3]!r}, expected '22' (EdDSA/Ed25519)")


def verify_imported_secret_key_policy(colons_text: str, expected_fpr: str, now_ts: int | None = None) -> str:
    if not FPR40_RE.fullmatch(expected_fpr):
        fail(f"expected primary fingerprint must be 40 uppercase hex digits: {expected_fpr!r}")
    now = int(time.time()) if now_ts is None else now_ts
    secs: list[dict] = []
    ssbs: list[dict] = []
    current: dict | None = None

    for line in colons_text.splitlines():
        fields = line.split(":")
        if not fields:
            continue
        rtype = fields[0]
        if rtype == "sec":
            if len(fields) < 15:
                fail(f"malformed sec record in gpg --with-colons: {line!r}")
            current = {"type": "sec", "fields": fields, "fpr": None}
            secs.append(current)
        elif rtype == "ssb":
            if len(fields) < 15:
                fail(f"malformed ssb record in gpg --with-colons: {line!r}")
            current = {"type": "ssb", "fields": fields, "fpr": None}
            ssbs.append(current)
        elif rtype == "fpr" and current is not None and current["fpr"] is None:
            if len(fields) < 10:
                fail(f"malformed fpr record in gpg --with-colons: {line!r}")
            current["fpr"] = fields[9].upper()

    if len(secs) != 1:
        fail(f"secret keyring must contain exactly 1 primary secret stub (found {len(secs)})")
    sec = secs[0]
    sf = sec["fields"]
    if sf[14] != "#":
        fail(f"primary secret key must be offline stub sec# (field 15 == '#'), got {sf[14]!r}; refusing full primary key in CI")
    if sec["fpr"] != expected_fpr:
        fail(f"primary secret key fingerprint {sec['fpr']!r} != expected {expected_fpr!r}")
    if sf[1] in ("e", "r", "d", "i"):
        fail(f"primary key is expired/revoked/disabled/invalid (validity={sf[1]!r})")
    if sf[3] != "22":
        fail(f"primary key algo must be EdDSA (22), got {sf[3]!r}")
    if len(sf) > 16 and sf[16] and sf[16].lower() != "ed25519":
        fail(f"primary key curve must be ed25519, got {sf[16]!r}")
    if sf[6]:
        if not sf[6].isdigit() or int(sf[6]) <= now:
            fail(f"primary key expiration timestamp {sf[6]!r} is not in the future")

    active_sign_subkeys: list[str] = []
    for ssb in ssbs:
        f = ssb["fields"]
        if f[14] != "+":
            continue
        if f[1] in ("e", "r", "d", "i"):
            fail(f"present signing subkey {ssb['fpr']} is expired/revoked/disabled/invalid (validity={f[1]!r})")
        if f[3] != "22":
            fail(f"present subkey {ssb['fpr']} algo must be EdDSA (22), got {f[3]!r}")
        if len(f) > 16 and f[16] and f[16].lower() != "ed25519":
            fail(f"present subkey {ssb['fpr']} curve must be ed25519, got {f[16]!r}")
        if f[11] != "s":
            fail(f"present subkey {ssb['fpr']} capabilities must be strictly sign-only ('s'), got {f[11]!r}")
        if f[6]:
            if not f[6].isdigit() or int(f[6]) <= now:
                fail(f"present subkey {ssb['fpr']} is expired (exp={f[6]!r})")
        if not ssb["fpr"] or not FPR40_RE.fullmatch(ssb["fpr"]):
            fail(f"present subkey missing valid 40-hex fingerprint: {ssb['fpr']!r}")
        active_sign_subkeys.append(ssb["fpr"])

    if len(active_sign_subkeys) != 1:
        fail(f"expected exactly 1 active Ed25519 sign-only subkey, found {len(active_sign_subkeys)}")
    return active_sign_subkeys[0]


class EphemeralGpgSession:
    def __init__(self, expected_fpr: str, expected_keyring: pathlib.Path) -> None:
        self.expected_fpr = expected_fpr
        self.expected_keyring = expected_keyring
        self.gnupghome: pathlib.Path | None = None
        self.memfd: int | None = None
        self.pass_bytes: bytes = b""
        self.subkey_fpr: str = ""
        self.gpg_bin = shutil.which("gpg") or "/usr/bin/gpg"

    def __enter__(self) -> "EphemeralGpgSession":
        # Immediately pop secrets from os.environ so child processes never inherit them.
        raw_key = os.environ.pop("LINUX_GPG_PRIVATE_KEY", "")
        raw_pass = os.environ.pop("LINUX_GPG_PASSPHRASE", "")
        if not raw_key.strip():
            fail("LINUX_GPG_PRIVATE_KEY is empty")
        if not raw_pass:
            fail("LINUX_GPG_PASSPHRASE is empty")
        if "\n" in raw_pass or "\r" in raw_pass or "\x00" in raw_pass:
            fail("LINUX_GPG_PASSPHRASE must not contain CR, LF, or NUL")
        self.pass_bytes = raw_pass.encode("utf-8")
        raw_pass = ""

        parse_gpg_colons_for_keyring(self.expected_keyring, self.expected_fpr)

        self.gnupghome = pathlib.Path(tempfile.mkdtemp(prefix="gpg-sign-"))
        os.chmod(self.gnupghome, 0o700)
        (self.gnupghome / "gpg-agent.conf").write_text(
            "default-cache-ttl 0\nmax-cache-ttl 0\nallow-loopback-pinentry\nno-grab\n",
            encoding="ascii",
        )
        os.chmod(self.gnupghome / "gpg-agent.conf", 0o600)
        (self.gnupghome / "gpg.conf").write_text(
            "personal-digest-preferences SHA256\ncert-digest-algo SHA256\ndigest-algo SHA256\n",
            encoding="ascii",
        )
        os.chmod(self.gnupghome / "gpg.conf", 0o600)

        if hasattr(os, "memfd_create"):
            raw_fd = os.memfd_create("bopomola-gpg-pass", os.MFD_CLOEXEC)
            try:
                written = 0
                while written < len(self.pass_bytes):
                    n = os.write(raw_fd, self.pass_bytes[written:])
                    if n <= 0:
                        fail("failed writing passphrase to memfd")
                    written += n
                os.lseek(raw_fd, 0, os.SEEK_SET)
                # Dup to fd >= 9 so rpmsign's internal fd 3 pipe can never clobber it.
                self.memfd = fcntl.fcntl(raw_fd, fcntl.F_DUPFD, 9)
                fcntl.fcntl(self.memfd, fcntl.F_SETFD, fcntl.FD_CLOEXEC)
            finally:
                os.close(raw_fd)

        try:
            imp = self.run_gpg(["--import"], input_bytes=raw_key.encode("utf-8"))
            if imp.returncode != 0:
                fail("gpg --import of LINUX_GPG_PRIVATE_KEY failed")
            raw_key = ""

            ls = subprocess.run(
                [self.gpg_bin, "--batch", "--no-tty", "--with-colons", "--list-secret-keys", "--with-fingerprint"],
                env=self._env(),
                capture_output=True,
                text=True,
                check=False,
            )
            if ls.returncode != 0:
                fail("gpg --list-secret-keys failed")
            self.subkey_fpr = verify_imported_secret_key_policy(ls.stdout, self.expected_fpr)
        except BaseException:
            self.__exit__(*sys.exc_info())
            raise
        return self

    def _env(self) -> dict[str, str]:
        assert self.gnupghome is not None
        return {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(self.gnupghome),
            "GNUPGHOME": str(self.gnupghome),
            "LC_ALL": "C.UTF-8",
        }

    def run_gpg(self, extra_args: list[str], input_bytes: bytes | None = None) -> subprocess.CompletedProcess:
        if self.memfd is not None:
            os.lseek(self.memfd, 0, os.SEEK_SET)
            cmd = [
                self.gpg_bin,
                "--batch",
                "--no-tty",
                "--pinentry-mode",
                "loopback",
                "--digest-algo",
                "SHA256",
                "--cert-digest-algo",
                "SHA256",
                "--passphrase-fd",
                str(self.memfd),
                *extra_args,
            ]
            return subprocess.run(
                cmd,
                input=input_bytes,
                env=self._env(),
                pass_fds=(self.memfd,),
                capture_output=True,
                check=False,
            )
        # Fallback for platforms without os.memfd_create (e.g. macOS local unit tests): RAM-only pipe.
        if len(self.pass_bytes) > MAX_FALLBACK_PASSPHRASE_BYTES:
            fail(
                f"passphrase length {len(self.pass_bytes)} bytes exceeds non-memfd pipe fallback limit "
                f"({MAX_FALLBACK_PASSPHRASE_BYTES} bytes)"
            )
        r_fd, w_fd = os.pipe()
        try:
            written = 0
            while written < len(self.pass_bytes):
                n = os.write(w_fd, self.pass_bytes[written:])
                if n <= 0:
                    fail("failed writing passphrase to pipe")
                written += n
            os.close(w_fd)
            w_fd = -1
            cmd = [
                self.gpg_bin,
                "--batch",
                "--no-tty",
                "--pinentry-mode",
                "loopback",
                "--digest-algo",
                "SHA256",
                "--cert-digest-algo",
                "SHA256",
                "--passphrase-fd",
                str(r_fd),
                *extra_args,
            ]
            return subprocess.run(
                cmd,
                input=input_bytes,
                env=self._env(),
                pass_fds=(r_fd,),
                capture_output=True,
                check=False,
            )
        finally:
            if w_fd >= 0:
                os.close(w_fd)
            os.close(r_fd)

    def __exit__(self, exc_type, exc, tb) -> None:
        if self.gnupghome is not None:
            try:
                subprocess.run(
                    ["gpgconf", "--kill", "gpg-agent"],
                    env=self._env(),
                    capture_output=True,
                    check=False,
                )
            except OSError:
                pass
            shutil.rmtree(self.gnupghome, ignore_errors=True)
            self.gnupghome = None
        if self.memfd is not None:
            try:
                os.lseek(self.memfd, 0, os.SEEK_SET)
                os.write(self.memfd, b"\x00" * max(len(self.pass_bytes), 64))
            except OSError:
                pass
            try:
                os.close(self.memfd)
            except OSError:
                pass
            self.memfd = None
        self.pass_bytes = b""


def verify_probe_sig_with_expected_keyring(
    probe_msg: bytes,
    probe_sig: bytes,
    expected_keyring: pathlib.Path,
    expected_primary_fpr: str,
    expected_subkey_fpr: str,
    gpg_bin: str,
) -> None:
    gpgv_bin = shutil.which("gpgv")
    if not gpgv_bin:
        fail("gpgv is required to verify check-key probe signature against --expected-keyring")
    with tempfile.TemporaryDirectory(prefix="gpg-probe-verify-") as vtmp:
        vp = pathlib.Path(vtmp)
        os.chmod(vp, 0o700)
        msg_path = vp / "probe.msg"
        sig_path = vp / "probe.sig"
        keyring_gpg = vp / "expected-keyring.gpg"
        msg_path.write_bytes(probe_msg)
        sig_path.write_bytes(probe_sig)
        v_env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(vp),
            "GNUPGHOME": str(vp),
            "LC_ALL": "C.UTF-8",
        }
        dearmor = subprocess.run(
            [gpg_bin, "--batch", "--no-tty", "--dearmor", "--output", str(keyring_gpg), str(expected_keyring)],
            env=v_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if dearmor.returncode != 0:
            fail(f"gpg --dearmor failed for expected keyring {expected_keyring}: {dearmor.stderr.strip()}")
        gv = subprocess.run(
            [gpgv_bin, "--status-fd", "1", "--keyring", str(keyring_gpg.resolve()), str(sig_path), str(msg_path)],
            env=v_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if gv.returncode != 0:
            fail(
                f"probe signature from subkey {expected_subkey_fpr} failed gpgv verification against "
                f"expected keyring {expected_keyring}: {gv.stderr.strip()}"
            )
        validsigs = [line for line in gv.stdout.splitlines() if line.startswith("[GNUPG:] VALIDSIG ")]
        if len(validsigs) != 1:
            fail(f"expected exactly 1 [GNUPG:] VALIDSIG for check-key probe, found {len(validsigs)}")
        fields = validsigs[0].split("VALIDSIG ", 1)[1].split()
        if len(fields) < 10:
            fail(f"malformed [GNUPG:] VALIDSIG for check-key probe: {validsigs[0]!r}")
        sig_fpr = fields[0].upper()
        pubkey_algo = fields[6]
        hash_algo = fields[7]
        primary_fpr = fields[9].upper()
        if pubkey_algo != "22":
            fail(f"unexpected check-key probe VALIDSIG pubkey algo {pubkey_algo!r} (expected '22' = EdDSA)")
        if hash_algo != "8":
            fail(f"unexpected check-key probe VALIDSIG hash algo {hash_algo!r} (expected '8' = SHA256)")
        if primary_fpr != expected_primary_fpr.upper():
            fail(f"check-key probe VALIDSIG primary FPR {primary_fpr} != expected {expected_primary_fpr.upper()}")
        if sig_fpr != expected_subkey_fpr.upper():
            fail(f"check-key probe VALIDSIG signing subkey FPR {sig_fpr} != expected {expected_subkey_fpr.upper()}")


def cmd_check_key(here: pathlib.Path, args: argparse.Namespace) -> None:
    expected_keyring = pathlib.Path(args.expected_keyring)
    with EphemeralGpgSession(args.expected_primary_fpr, expected_keyring) as sess:
        # Exercise an actual sign+verify probe in RAM to confirm the passphrase unlocks the subkey
        # and that --expected-keyring actually contains the active signing subkey.
        probe_msg = b"bopomola-key-policy-probe\n"
        sig = sess.run_gpg(["--armor", "--detach-sign", "-u", f"{sess.subkey_fpr}!"], input_bytes=probe_msg)
        if sig.returncode != 0:
            fail(f"test signing with subkey {sess.subkey_fpr} failed (wrong passphrase or unusable subkey)")
        if args.expected_keyring:
            verify_probe_sig_with_expected_keyring(
                probe_msg,
                sig.stdout,
                expected_keyring,
                args.expected_primary_fpr,
                sess.subkey_fpr,
                sess.gpg_bin,
            )
        print(f"check-key ok: sec# primary={args.expected_primary_fpr} ed25519 sign-only subkey={sess.subkey_fpr}")


def rpm_needs_repeat_argv0(eval_stdout: str) -> bool:
    tokens = shlex.split(eval_stdout.strip())
    return (
        len(tokens) >= 2
        and bool(tokens[0])
        and bool(tokens[1])
        and not tokens[0].startswith("-")
        and not tokens[1].startswith("-")
    )


def cmd_s1(here: pathlib.Path, args: argparse.Namespace) -> None:
    distros = load_distros(here)
    validate_version(args.version, args.test_keyring)
    validate_data_version(here, args.data_version)

    in_dir = pathlib.Path(args.in_dir)
    out_dir = pathlib.Path(args.signed_rpms_out)
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, mode=0o755)

    rpm_rels = [f"data-rpm/bopomola-data-{args.data_version}-1.noarch.rpm"]
    for cell in distros:
        if cell["fmt"] != "rpm":
            continue
        for arch in ARCHES:
            for pkg in BINARY_PKGS:
                rpm_rels.append(f"engine-{cell['distro']}-{arch}/{pkg}-{args.version}-1.{arch}.rpm")

    to_sign: list[pathlib.Path] = []
    for rel in rpm_rels:
        validate_relpath(rel, args.test_keyring)
        src = in_dir / rel
        if not src.exists():
            fail(f"s1 missing RPM input: {rel}")
        dst = out_dir / rel
        copy_regular_0644(src, dst)
        to_sign.append(dst)

    with EphemeralGpgSession(args.expected_primary_fpr, pathlib.Path(args.expected_keyring)) as sess:
        if sess.memfd is None:
            fail("s1 requires Linux os.memfd_create for RAM-only rpmsign passphrase fd")
        assert sess.gnupghome is not None
        # Detect whether system rpm expects argv[0] repeated in %__gpg_sign_cmd (RPM 4.18 execve(argv[0], argv+1)).
        # Runs after EphemeralGpgSession has popped LINUX_GPG_* and additionally strips any LINUX_GPG_* prefix.
        rpm_eval_env = {k: v for k, v in os.environ.items() if not k.startswith("LINUX_GPG_")}
        eval_proc = subprocess.run(
            ["rpm", "--eval", "%{__gpg_sign_cmd}"],
            env=rpm_eval_env,
            capture_output=True,
            text=True,
            check=True,
        )
        repeat_argv0 = rpm_needs_repeat_argv0(eval_proc.stdout)
        wrapper = sess.gnupghome / "gpg-sign-wrapper.py"
        wrapper.write_text(
            "#!/usr/bin/env python3\n"
            "import os, sys\n"
            "fd = int(sys.argv[1])\n"
            "os.lseek(fd, 0, os.SEEK_SET)\n"
            "os.execv(sys.argv[2], sys.argv[2:])\n",
            encoding="ascii",
        )
        os.chmod(wrapper, 0o700)

        prefix = f"{wrapper} {wrapper}" if repeat_argv0 else f"{wrapper}"
        sign_cmd_macro = (
            f"{prefix} {sess.memfd} {sess.gpg_bin} "
            f"--batch --no-tty --no-verbose --no-armor --pinentry-mode loopback "
            f"--digest-algo sha256 --passphrase-fd {sess.memfd} "
            f"-u %{{_gpg_name}} -sbo %{{__signature_filename}} %{{__plaintext_filename}}"
        )

        for rpm_file in to_sign:
            os.lseek(sess.memfd, 0, os.SEEK_SET)
            cmd = [
                "rpmsign",
                "--addsign",
                "--define",
                "_signature gpg",
                "--define",
                f"_gpg_path {sess.gnupghome}",
                "--define",
                f"_gpg_name {sess.subkey_fpr}!",
                "--define",
                "_gpg_digest_algo sha256",
                "--define",
                f"__gpg {sess.gpg_bin}",
                "--define",
                f"__gpg_sign_cmd {sign_cmd_macro}",
                str(rpm_file),
            ]
            proc = subprocess.run(cmd, env=sess._env(), pass_fds=(sess.memfd,), capture_output=True, text=True, check=False)
            if proc.returncode != 0:
                fail(f"rpmsign failed for {rpm_file.name}: {proc.stderr.strip() or proc.stdout.strip()}")
            os.chmod(rpm_file, 0o644)

    ensure_world_readable_dirs(out_dir)
    print(f"s1 ok: signed {len(to_sign)} RPMs (1 bopomola-data + 12 Fedora binary RPMs) with Ed25519/SHA-256")


def build_deterministic_tarball(
    dst_tgz: pathlib.Path,
    bundle_name: str,
    pkg_files: list[pathlib.Path],
    sde: int,
) -> None:
    pkg_files = sorted(pkg_files, key=lambda p: p.name)
    sum_lines = [f"{sha256_file(p)}  {p.name}\n" for p in pkg_files]
    sums_bytes = "".join(sum_lines).encode("ascii")

    entries: list[tuple[str, bytes]] = [("SHA256SUMS", sums_bytes)]
    for p in pkg_files:
        entries.append((p.name, p.read_bytes()))
    entries.sort(key=lambda item: item[0])

    dst_tgz.parent.mkdir(parents=True, exist_ok=True)
    with dst_tgz.open("wb") as raw_fh:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw_fh, compresslevel=9, mtime=0) as gz_fh:
            with tarfile.open(fileobj=gz_fh, mode="w", format=tarfile.USTAR_FORMAT) as tf:
                d_info = tarfile.TarInfo(name=bundle_name)
                d_info.type = tarfile.DIRTYPE
                d_info.mode = 0o755
                d_info.uid = 0
                d_info.gid = 0
                d_info.uname = ""
                d_info.gname = ""
                d_info.mtime = sde
                tf.addfile(d_info)

                for fname, payload in entries:
                    f_info = tarfile.TarInfo(name=f"{bundle_name}/{fname}")
                    f_info.type = tarfile.REGTYPE
                    f_info.size = len(payload)
                    f_info.mode = 0o644
                    f_info.uid = 0
                    f_info.gid = 0
                    f_info.uname = ""
                    f_info.gname = ""
                    f_info.mtime = sde
                    import io

                    tf.addfile(f_info, io.BytesIO(payload))
    os.chmod(dst_tgz, 0o644)


def cmd_b1(here: pathlib.Path, args: argparse.Namespace) -> None:
    distros = load_distros(here)
    validate_version(args.version, args.test_keyring)
    validate_data_version(here, args.data_version)
    if not re.fullmatch(r"^[0-9]+$", str(args.source_date_epoch)):
        fail(f"invalid source-date-epoch: {args.source_date_epoch!r}")
    sde = int(args.source_date_epoch)

    in_dir = pathlib.Path(args.in_dir)
    signed_rpms = pathlib.Path(args.signed_rpms)
    repo_out = pathlib.Path(args.repo_out)
    release_out = pathlib.Path(args.release_out)

    walk_regular_tree(in_dir, args.test_keyring)
    walk_regular_tree(signed_rpms, args.test_keyring)
    if not repo_out.is_dir():
        fail(f"repo-out {repo_out} must already exist from s0")

    if release_out.exists():
        shutil.rmtree(release_out)
    release_out.mkdir(parents=True, mode=0o755)

    signed_data_rpm = signed_rpms / f"data-rpm/bopomola-data-{args.data_version}-1.noarch.rpm"
    if not signed_data_rpm.exists():
        fail(f"signed bopomola-data RPM missing: {signed_data_rpm}")
    data_rpm_sha16 = sha256_file(signed_data_rpm)[:16]

    createrepo_bin = shutil.which("createrepo_c")
    if not createrepo_bin:
        fail("createrepo_c is required in B1")

    rpm_distros = [c for c in distros if c["fmt"] == "rpm"]
    for cell in rpm_distros:
        distro = cell["distro"]
        relver = cell["releasever"]
        for arch in ARCHES:
            repo_dir = repo_out / "rpm" / "fedora" / relver / arch
            pkg_dir = repo_dir / "packages"
            if repo_dir.exists():
                shutil.rmtree(repo_dir)
            pkg_dir.mkdir(parents=True, exist_ok=True)
            copy_regular_0644(signed_data_rpm, pkg_dir / data_rpm_sha16 / signed_data_rpm.name)
            for pkg in BINARY_PKGS:
                fname = f"{pkg}-{args.version}-1.{arch}.rpm"
                copy_regular_0644(signed_rpms / f"engine-{distro}-{arch}" / fname, pkg_dir / fname)

            proc = subprocess.run(
                [createrepo_bin, "--no-database", "--unique-md-filenames", str(repo_dir)],
                capture_output=True,
                text=True,
                check=False,
            )
            if proc.returncode != 0:
                fail(f"createrepo_c failed for fedora/{relver}/{arch}: {proc.stderr.strip() or proc.stdout.strip()}")

            repodata = repo_dir / "repodata"
            if not (repodata / "repomd.xml").is_file():
                fail(f"createrepo_c did not produce repomd.xml in {repodata}")
            for item in repodata.iterdir():
                os.chmod(item, 0o644)
                if item.name == "repomd.xml":
                    continue
                if ".sqlite" in item.name:
                    fail(f"unexpected sqlite file in {repodata}: {item.name}")
                if not re.match(r"^[0-9a-f]{64}-", item.name):
                    fail(f"repodata blob lacks 64-hex content hash prefix: {item.name}")

    # Build 14 deterministic tarballs (SEC-11)
    release_files: list[str] = []
    for cell in distros:
        distro = cell["distro"]
        fmt = cell["fmt"]
        for arch in ARCHES:
            bundle_name = f"bopomola-{args.version}-linux-{distro}-{arch}"
            tgz_name = f"{bundle_name}.tar.gz"
            validate_relpath(tgz_name, args.test_keyring)
            if fmt == "deb":
                da = DEB_ARCH_MAP[arch]
                pkgs = [
                    in_dir / f"engine-{distro}-{arch}" / f"{pkg}_{args.version}_{da}.deb"
                    for pkg in BINARY_PKGS
                ]
            else:
                pkgs = [
                    signed_rpms / f"engine-{distro}-{arch}" / f"{pkg}-{args.version}-1.{arch}.rpm"
                    for pkg in BINARY_PKGS
                ]
            build_deterministic_tarball(release_out / tgz_name, bundle_name, pkgs, sde)
            release_files.append(tgz_name)

    data_deb_name = f"bopomola-data_{args.data_version}_all.deb"
    data_rpm_name = f"bopomola-data-{args.data_version}-1.noarch.rpm"
    copy_regular_0644(in_dir / "data-deb" / data_deb_name, release_out / data_deb_name)
    copy_regular_0644(signed_data_rpm, release_out / data_rpm_name)
    release_files.extend([data_deb_name, data_rpm_name])
    release_files.sort()

    sums_name = f"bopomola-linux-{args.version}-SHA256SUMS"
    sums_lines = [f"{sha256_file(release_out / fn)}  {fn}\n" for fn in release_files]
    write_bytes_0644(release_out / sums_name, "".join(sums_lines).encode("ascii"))

    ensure_world_readable_dirs(repo_out)
    ensure_world_readable_dirs(release_out)
    print(f"b1 ok: staged 4 Fedora DNF repos and {len(release_files)} GitHub Release files + {sums_name}")


def cmd_s2(here: pathlib.Path, args: argparse.Namespace) -> None:
    distros = load_distros(here)
    validate_version(args.version, args.test_keyring)

    repo_out = pathlib.Path(args.repo_out)
    release_out = pathlib.Path(args.release_out)
    expected_keyring = pathlib.Path(args.expected_keyring)

    with EphemeralGpgSession(args.expected_primary_fpr, expected_keyring) as sess:
        def detach_sign(src: pathlib.Path, dst: pathlib.Path) -> None:
            if not src.is_file() or src.is_symlink():
                fail(f"s2 signing source missing or not regular: {src}")
            if dst.exists():
                dst.unlink()
            res = sess.run_gpg(
                ["--armor", "--detach-sign", "-u", f"{sess.subkey_fpr}!", "--output", str(dst), str(src)]
            )
            if res.returncode != 0:
                fail(f"gpg --detach-sign failed for {src}: {res.stderr.decode('utf-8', 'replace').strip()}")
            os.chmod(dst, 0o644)

        def clear_sign(src: pathlib.Path, dst: pathlib.Path) -> None:
            if not src.is_file() or src.is_symlink():
                fail(f"s2 clearsign source missing or not regular: {src}")
            if dst.exists():
                dst.unlink()
            res = sess.run_gpg(
                ["--clearsign", "-u", f"{sess.subkey_fpr}!", "--output", str(dst), str(src)]
            )
            if res.returncode != 0:
                fail(f"gpg --clearsign failed for {src}: {res.stderr.decode('utf-8', 'replace').strip()}")
            os.chmod(dst, 0o644)

        for cell in distros:
            if cell["fmt"] == "deb":
                suite_dir = repo_out / "apt" / "dists" / cell["suite"]
                detach_sign(suite_dir / "Release", suite_dir / "Release.gpg")
                clear_sign(suite_dir / "Release", suite_dir / "InRelease")
            else:
                relver = cell["releasever"]
                for arch in ARCHES:
                    rd = repo_out / "rpm" / "fedora" / relver / arch / "repodata"
                    detach_sign(rd / "repomd.xml", rd / "repomd.xml.asc")

        sums_file = release_out / f"bopomola-linux-{args.version}-SHA256SUMS"
        detach_sign(sums_file, release_out / f"bopomola-linux-{args.version}-SHA256SUMS.asc")

    copy_regular_0644(expected_keyring, repo_out / "gpg.asc")
    write_bytes_0644(repo_out / "release-version.txt", f"{args.version}\n".encode("ascii"))
    ensure_world_readable_dirs(repo_out)
    ensure_world_readable_dirs(release_out)
    print("s2 ok: signed 5 APT suites, 4 DNF repomd.xml, and GitHub Release SHA256SUMS.asc")


def cmd_manifests(here: pathlib.Path, args: argparse.Namespace) -> None:
    distros = load_distros(here)
    validate_version(args.version, args.test_keyring)
    validate_data_version(here, args.data_version)

    repo_out = pathlib.Path(args.repo_out)
    release_out = pathlib.Path(args.release_out)

    for mf in (repo_out / "repo-sums.sha256", release_out / "release-assets-sums.sha256"):
        if mf.exists():
            mf.unlink()

    repo_files = walk_regular_tree(repo_out, args.test_keyring)
    repo_lines = [f"{sha256_file(repo_out / rel)}  {rel}\n" for rel in repo_files]
    repo_manifest_bytes = "".join(repo_lines).encode("ascii")
    write_bytes_0644(repo_out / "repo-sums.sha256", repo_manifest_bytes)
    repo_sums_sha = hashlib.sha256(repo_manifest_bytes).hexdigest()

    release_files = walk_regular_tree(release_out, args.test_keyring)
    want_release = [
        f"bopomola-data_{args.data_version}_all.deb",
        f"bopomola-data-{args.data_version}-1.noarch.rpm",
        f"bopomola-linux-{args.version}-SHA256SUMS",
        f"bopomola-linux-{args.version}-SHA256SUMS.asc",
    ]
    for cell in distros:
        for arch in ARCHES:
            want_release.append(f"bopomola-{args.version}-linux-{cell['distro']}-{arch}.tar.gz")
    want_release.sort()
    if release_files != want_release:
        fail(f"release-out file set mismatch: got {len(release_files)} files, expected {len(want_release)}")

    rel_lines = [f"{sha256_file(release_out / rel)}  {rel}\n" for rel in release_files]
    rel_manifest_bytes = "".join(rel_lines).encode("ascii")
    write_bytes_0644(release_out / "release-assets-sums.sha256", rel_manifest_bytes)
    rel_sums_sha = hashlib.sha256(rel_manifest_bytes).hexdigest()

    print(f"repo-sums-sha256={repo_sums_sha}")
    print(f"release-assets-sums-sha256={rel_sums_sha}")
    if args.github_output:
        with open(args.github_output, "a", encoding="ascii") as fh:
            fh.write(f"repo-sums-sha256={repo_sums_sha}\n")
            fh.write(f"release-assets-sums-sha256={rel_sums_sha}\n")


def main() -> None:
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    here = pathlib.Path(sys.argv[1])
    raw_argv = sys.argv[2:]
    # Accept --test-keyring either before or after subcommand.
    test_keyring = False
    filtered_argv: list[str] = []
    for tok in raw_argv:
        if tok == "--test-keyring":
            test_keyring = True
        else:
            filtered_argv.append(tok)

    parser = argparse.ArgumentParser(prog="repo-build.sh")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_s0 = sub.add_parser("s0")
    p_s0.add_argument("--in", dest="in_dir", required=True)
    p_s0.add_argument("--unsigned-sums", required=True)
    p_s0.add_argument("--expected-unsigned-sums-sha256", required=True)
    p_s0.add_argument("--version", required=True)
    p_s0.add_argument("--data-version", required=True)
    p_s0.add_argument("--source-date-epoch", required=True)
    p_s0.add_argument("--repo-out", required=True)
    p_s0.add_argument("--github-output", default="")

    p_s1 = sub.add_parser("s1")
    p_s1.add_argument("--in", dest="in_dir", required=True)
    p_s1.add_argument("--signed-rpms-out", required=True)
    p_s1.add_argument("--version", required=True)
    p_s1.add_argument("--data-version", required=True)
    p_s1.add_argument("--expected-primary-fpr", required=True)
    p_s1.add_argument("--expected-keyring", required=True)

    p_b1 = sub.add_parser("b1")
    p_b1.add_argument("--in", dest="in_dir", required=True)
    p_b1.add_argument("--signed-rpms", required=True)
    p_b1.add_argument("--repo-out", required=True)
    p_b1.add_argument("--release-out", required=True)
    p_b1.add_argument("--version", required=True)
    p_b1.add_argument("--data-version", required=True)
    p_b1.add_argument("--source-date-epoch", required=True)

    p_s2 = sub.add_parser("s2")
    p_s2.add_argument("--repo-out", required=True)
    p_s2.add_argument("--release-out", required=True)
    p_s2.add_argument("--version", required=True)
    p_s2.add_argument("--expected-primary-fpr", required=True)
    p_s2.add_argument("--expected-keyring", required=True)

    p_mf = sub.add_parser("manifests")
    p_mf.add_argument("--repo-out", required=True)
    p_mf.add_argument("--release-out", required=True)
    p_mf.add_argument("--version", required=True)
    p_mf.add_argument("--data-version", required=True)
    p_mf.add_argument("--github-output", default="")

    p_ck = sub.add_parser("check-key")
    p_ck.add_argument("--expected-primary-fpr", required=True)
    p_ck.add_argument("--expected-keyring", required=True)

    args = parser.parse_args(filtered_argv)
    args.test_keyring = test_keyring

    dispatch = {
        "s0": cmd_s0,
        "s1": cmd_s1,
        "b1": cmd_b1,
        "s2": cmd_s2,
        "manifests": cmd_manifests,
        "check-key": cmd_check_key,
    }
    dispatch[args.cmd](here, args)


if __name__ == "__main__":
    main()
PY
