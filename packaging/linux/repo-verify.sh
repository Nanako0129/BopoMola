#!/bin/bash
# Offline & container-isolated verification harness for GPG-signed APT/DNF repos and GitHub Release assets
# (LINUX-C9b; docs/spec/linux.md §9; SEC-05, SEC-08, SEC-10, SEC-11).
# Runs with ZERO signing/R2 secrets.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
exec python3 -I - "$HERE" "$@" <<'PY'
import argparse
import datetime
import email.utils
import functools
import hashlib
import http.server
import json
import os
import pathlib
import re
import shutil
import signal
import socketserver
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import xml.etree.ElementTree as ET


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


def fail(msg: str) -> None:
    sys.stderr.write(f"error: {msg}\n")
    sys.exit(1)


def load_distros(here: pathlib.Path) -> list[dict]:
    data = json.loads((here / "distros.json").read_text(encoding="utf-8"))
    if not isinstance(data, list) or not data:
        fail("distros.json must be a non-empty list")
    return data


def validate_relpath(rel: str, test_keyring: bool) -> None:
    if not rel or rel.startswith("/") or rel.endswith("/") or "//" in rel:
        fail(f"disallowed relative path: {rel!r}")
    parts = rel.split("/")
    if any(p in ("", ".", "..") for p in parts):
        fail(f"traversal segment in path: {rel!r}")
    rx = TEST_PATH_RE if test_keyring else PROD_PATH_RE
    if not rx.fullmatch(rel):
        fail(f"path {rel!r} violates allowlist (test_keyring={test_keyring})")


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def sha512_file(path: pathlib.Path) -> str:
    h = hashlib.sha512()
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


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
            validate_relpath(dp.relative_to(root).as_posix(), test_keyring)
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


def verify_manifest(root: pathlib.Path, manifest_name: str, expected_sha256: str, test_keyring: bool) -> list[str]:
    if not HEX64_RE.fullmatch(expected_sha256):
        fail(f"expected digest for {manifest_name} is not 64 lowercase hex: {expected_sha256!r}")
    all_files = walk_regular_tree(root, test_keyring)
    if manifest_name not in all_files:
        fail(f"{manifest_name} missing from {root}")
    mf_path = root / manifest_name
    raw = mf_path.read_bytes()
    got_sha = hashlib.sha256(raw).hexdigest()
    if got_sha != expected_sha256:
        fail(f"{manifest_name} SHA-256 mismatch: got {got_sha}, expected {expected_sha256}")
    if b"\r" in raw or b"\x00" in raw:
        fail(f"{manifest_name} contains CR or NUL")
    text = raw.decode("ascii")
    if not text.endswith("\n"):
        fail(f"{manifest_name} does not end with LF")
    entries: dict[str, str] = {}
    for line in text[:-1].split("\n"):
        m = SUM_LINE_RE.fullmatch(line)
        if not m:
            fail(f"malformed line in {manifest_name}: {line!r}")
        digest, rel = m.group(1), m.group(2)
        validate_relpath(rel, test_keyring)
        if rel in entries:
            fail(f"duplicate entry in {manifest_name}: {rel!r}")
        entries[rel] = digest
    data_files = [f for f in all_files if f != manifest_name]
    if sorted(entries.keys()) != data_files:
        missing = sorted(set(entries.keys()) - set(data_files))
        extra = sorted(set(data_files) - set(entries.keys()))
        fail(f"{manifest_name} file set mismatch (missing={missing[:5]}, extra={extra[:5]})")
    for rel, want in entries.items():
        got = sha256_file(root / rel)
        if got != want:
            fail(f"SHA-256 mismatch for {rel} in {root}: got {got}, expected {want}")
    return data_files


def verify_keyring_fpr(keyring_path: pathlib.Path, expected_fpr: str) -> None:
    if not FPR40_RE.fullmatch(expected_fpr):
        fail(f"EXPECTED_LINUX_GPG_PRIMARY_FPR invalid: {expected_fpr!r}")
    if not keyring_path.exists() or keyring_path.is_symlink() or not keyring_path.is_file():
        fail(f"expected keyring {keyring_path} missing or not regular")
    proc = subprocess.run(
        ["gpg", "--batch", "--no-tty", "--with-colons", "--show-keys", "--with-fingerprint", str(keyring_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        fail(f"gpg --show-keys failed on {keyring_path}: {proc.stderr.strip()}")
    pubs = []
    cur = None
    for line in proc.stdout.splitlines():
        f = line.split(":")
        if f[0] == "pub":
            cur = {"fields": f, "fpr": None}
            pubs.append(cur)
        elif f[0] == "fpr" and cur is not None and cur["fpr"] is None:
            cur["fpr"] = f[9].upper()
        elif f[0] == "sub":
            cur = None
    if len(pubs) != 1 or pubs[0]["fpr"] != expected_fpr or pubs[0]["fields"][3] != "22":
        fail(f"keyring {keyring_path} failed primary Ed25519 FPR check (expected {expected_fpr}, got {pubs})")


_SQV_CLEARTEXT_CACHE: dict[str, bool] = {}
_SQV_CLEARTEXT_NOTE_LOGGED = False
CLEARSIGN_HEADER_RE = re.compile(r"(?m)^-----BEGIN PGP SIGNED MESSAGE-----\r?$")
CLEARSIGN_SIG_BLOCK_RE = re.compile(
    r"(?m)^-----BEGIN PGP SIGNATURE-----\r?\n[\s\S]*?^-----END PGP SIGNATURE-----[ \t]*\r?$"
)


def sqv_supports_cleartext(sqv_bin: str) -> bool:
    cached = _SQV_CLEARTEXT_CACHE.get(sqv_bin)
    if cached is not None:
        return cached
    proc = subprocess.run([sqv_bin, "--help"], capture_output=True, text=True, check=False)
    help_text = proc.stdout + "\n" + proc.stderr
    supported = proc.returncode == 0 and "--cleartext" in help_text and "--output" in help_text
    _SQV_CLEARTEXT_CACHE[sqv_bin] = supported
    return supported


def extract_clearsign_sig_block(sig_path: pathlib.Path) -> str:
    try:
        raw_text = sig_path.read_text(encoding="utf-8")
    except UnicodeDecodeError as exc:
        fail(f"clearsigned file {sig_path} is not valid UTF-8: {exc}")
    headers = CLEARSIGN_HEADER_RE.findall(raw_text)
    if len(headers) != 1:
        fail(f"clearsigned file {sig_path} must contain exactly 1 PGP SIGNED MESSAGE header (found {len(headers)})")
    blocks = CLEARSIGN_SIG_BLOCK_RE.findall(raw_text)
    if len(blocks) != 1:
        fail(f"clearsigned file {sig_path} must contain exactly 1 PGP SIGNATURE block (found {len(blocks)})")
    return blocks[0]


def parse_and_check_validsig(
    status_out: str,
    sig_label: str,
    expected_primary_fpr: str | None = None,
) -> None:
    # GnuPG DETAILS VALIDSIG layout after `[GNUPG:] VALIDSIG `:
    #   [0]=sig_fpr [1]=date [2]=ts [3]=exp [4]=sig_ver [5]=reserved
    #   [6]=pubkey_algo [7]=hash_algo [8]=sig_class [9]=primary_fpr
    validsigs = [line for line in status_out.splitlines() if line.startswith("[GNUPG:] VALIDSIG ")]
    if len(validsigs) != 1:
        fail(f"expected exactly 1 [GNUPG:] VALIDSIG for {sig_label}, found {len(validsigs)}")
    fields = validsigs[0].split("VALIDSIG ", 1)[1].split()
    if len(fields) < 10:
        fail(f"malformed [GNUPG:] VALIDSIG for {sig_label}: {validsigs[0]!r}")
    pubkey_algo = fields[6]
    hash_algo = fields[7]
    primary_fpr = fields[9].upper()
    if pubkey_algo != "22":
        fail(f"unexpected VALIDSIG pubkey algo {pubkey_algo!r} (expected '22' = EdDSA) for {sig_label}")
    if hash_algo != "8":
        fail(f"unexpected VALIDSIG hash algo {hash_algo!r} (expected '8' = SHA256) for {sig_label}")
    if expected_primary_fpr is not None and primary_fpr != expected_primary_fpr.upper():
        fail(f"VALIDSIG primary FPR {primary_fpr} != expected {expected_primary_fpr.upper()} for {sig_label}")


def verify_openpgp_sig_sha256(
    sig_path: pathlib.Path,
    data_path: pathlib.Path | None,
    keyring_asc: pathlib.Path,
    gpgv_keyring: pathlib.Path,
    clearsigned: bool = False,
    expected_primary_fpr: str | None = None,
) -> None:
    global _SQV_CLEARTEXT_NOTE_LOGGED

    # 1. Packet digest-algo inspection: require SHA-256 (digest algo 8) and forbid MD5(1)/SHA1(2)/RIPEMD160(3).
    if clearsigned:
        sig_block = extract_clearsign_sig_block(sig_path)
        pkt = subprocess.run(
            ["gpg", "--batch", "--no-tty", "--list-packets"],
            input=sig_block,
            capture_output=True,
            text=True,
            check=False,
        )
    else:
        pkt = subprocess.run(
            ["gpg", "--batch", "--no-tty", "--list-packets", str(sig_path)],
            capture_output=True,
            text=True,
            check=False,
        )
    if pkt.returncode != 0:
        fail(f"gpg --list-packets failed for {sig_path}: {pkt.stderr.strip()}")
    pkt_out = pkt.stdout + "\n" + pkt.stderr
    digests = re.findall(r"digest algo (\d+)", pkt_out)
    if not digests:
        fail(f"no signature digest algo found in packets of {sig_path}")
    for d in digests:
        if d in ("1", "2", "3"):
            fail(f"forbidden weak digest algo {d} (MD5/SHA1/RIPEMD160) in {sig_path}")
        if d != "8":
            fail(f"unexpected digest algo {d} (expected 8 = SHA256) in {sig_path}")

    # 2. Verify with gpgv --status-fd 1 and enforce VALIDSIG EdDSA(22) + SHA-256(8) (+ primary FPR)
    resolved_keyring = str(gpgv_keyring.resolve())
    if clearsigned:
        gv = subprocess.run(
            ["gpgv", "--status-fd", "1", "--keyring", resolved_keyring, str(sig_path)],
            capture_output=True,
            text=True,
            check=False,
        )
    else:
        assert data_path is not None
        gv = subprocess.run(
            ["gpgv", "--status-fd", "1", "--keyring", resolved_keyring, str(sig_path), str(data_path)],
            capture_output=True,
            text=True,
            check=False,
        )
    if gv.returncode != 0:
        fail(f"gpgv verification failed for {sig_path}: {gv.stderr.strip()}")
    parse_and_check_validsig(gv.stdout, str(sig_path), expected_primary_fpr)

    # 3. Unconditional clearsigned payload parity via isolated gpg --decrypt --output
    if clearsigned and data_path is not None:
        with tempfile.TemporaryDirectory(prefix="verify-cleartext-") as dec_tmp:
            dec_p = pathlib.Path(dec_tmp)
            dec_gpg = dec_p / "gnupg"
            dec_gpg.mkdir(mode=0o700)
            dec_out = dec_p / "cleartext.body"
            dec_env = {
                "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                "HOME": str(dec_gpg),
                "GNUPGHOME": str(dec_gpg),
                "LC_ALL": "C.UTF-8",
            }
            try:
                dec = subprocess.run(
                    [
                        "gpg",
                        "--batch",
                        "--no-tty",
                        "--no-default-keyring",
                        "--keyring",
                        resolved_keyring,
                        "--status-fd",
                        "1",
                        "--decrypt",
                        "--output",
                        str(dec_out),
                        str(sig_path),
                    ],
                    env=dec_env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
            finally:
                subprocess.run(["gpgconf", "--kill", "gpg-agent"], env=dec_env, capture_output=True, check=False)
            if dec.returncode != 0:
                fail(f"gpg --decrypt clearsigned payload verification failed for {sig_path}: {dec.stderr.strip()}")
            parse_and_check_validsig(dec.stdout, f"{sig_path} (gpg --decrypt)", expected_primary_fpr)
            if dec_out.read_bytes() != data_path.read_bytes():
                fail(f"clearsigned verified payload of {sig_path} does not match {data_path}")

    # 4. Verify with sqv (Sequoia verifier — required on Linux)
    sqv_bin = shutil.which("sqv")
    if sqv_bin is None:
        if sys.platform == "linux":
            fail("sqv is required on Linux to verify Sequoia OpenPGP compatibility")
    else:
        if clearsigned:
            if sqv_supports_cleartext(sqv_bin):
                with tempfile.TemporaryDirectory(prefix="bopomola-sqv-") as sqv_tmp:
                    tmp_out = pathlib.Path(sqv_tmp) / "inrelease.body"
                    sv = subprocess.run(
                        [sqv_bin, "--keyring", str(keyring_asc), "--cleartext", "--output", str(tmp_out), str(sig_path)],
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    if sv.returncode != 0:
                        fail(f"sqv --cleartext verification failed for {sig_path}: {sv.stderr.strip()}")
                    if data_path is not None and tmp_out.read_bytes() != data_path.read_bytes():
                        fail(f"sqv clearsigned body of {sig_path} does not match {data_path}")
            elif not _SQV_CLEARTEXT_NOTE_LOGGED:
                _SQV_CLEARTEXT_NOTE_LOGGED = True
                print(
                    "note: host sqv lacks --cleartext/--output (sqv < 1.2); "
                    "InRelease verified via gpgv + isolated gpg --decrypt payload parity; "
                    "sqv still verifies detached Release.gpg, repomd.xml.asc, and SHA256SUMS.asc"
                )
        else:
            assert data_path is not None
            sv = subprocess.run(
                [sqv_bin, "--keyring", str(keyring_asc), str(sig_path), str(data_path)],
                capture_output=True,
                text=True,
                check=False,
            )
            if sv.returncode != 0:
                fail(f"sqv detached verification failed for {sig_path}: {sv.stderr.strip()}")


def verify_rpm_checksig(rpm_path: pathlib.Path, rpmdb_dir: pathlib.Path) -> None:
    proc = subprocess.run(
        ["rpm", "--dbpath", str(rpmdb_dir), "--checksig", "-v", str(rpm_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    out = proc.stdout + "\n" + proc.stderr
    if proc.returncode != 0:
        fail(f"rpm --checksig -v exited {proc.returncode} for {rpm_path}: {out.strip()}")
    # Run concise form too for `digests signatures OK` line as well as verbose Header V4 EdDSA/SHA256 line.
    concise = subprocess.run(
        ["rpm", "--dbpath", str(rpmdb_dir), "--checksig", str(rpm_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    cout = concise.stdout + "\n" + concise.stderr
    if concise.returncode != 0 or not re.search(r"digests signatures OK\b", cout):
        fail(f"rpm --checksig missing 'digests signatures OK' for {rpm_path}: {cout.strip()}")
    if not re.search(r"Header V4 EdDSA/SHA256 Signature,\s*key ID [0-9a-f]+:\s*OK", out):
        fail(f"rpm --checksig -v missing 'Header V4 EdDSA/SHA256 Signature ... OK' for {rpm_path}:\n{out}")
    if re.search(r"\b(NOKEY|NOT OK)\b", out) or re.search(r"Signature.*SHA1|SHA1.*Signature|MD5.*Signature", out):
        fail(f"rpm --checksig -v reported forbidden NOKEY/NOT OK/SHA1/MD5 for {rpm_path}:\n{out}")


def verify_apt_metadata(
    repo_dir: pathlib.Path,
    distros: list[dict],
    version: str,
    data_version: str,
    keyring_asc: pathlib.Path,
    gpgv_keyring: pathlib.Path,
    expected_primary_fpr: str,
) -> pathlib.Path:
    deb_distros = [c for c in distros if c["fmt"] == "deb"]
    data_deb_matches = list((repo_dir / "apt" / "pool" / "main" / "b" / "bopomola-data").glob(f"*/bopomola-data_{data_version}_all.deb"))
    if len(data_deb_matches) != 1:
        fail(f"expected exactly 1 content-addressed bopomola-data .deb in apt/pool, found {len(data_deb_matches)}")
    data_deb = data_deb_matches[0]
    data_deb_sha = sha256_file(data_deb)
    if data_deb.parent.name != data_deb_sha[:16]:
        fail(f"bopomola-data .deb dir {data_deb.parent.name!r} != sha256[:16] {data_deb_sha[:16]!r}")

    now_utc = datetime.datetime.now(datetime.timezone.utc)
    for cell in deb_distros:
        suite = cell["suite"]
        sdir = repo_dir / "apt" / "dists" / suite
        rel_path = sdir / "Release"
        gpg_path = sdir / "Release.gpg"
        inr_path = sdir / "InRelease"
        verify_openpgp_sig_sha256(
            gpg_path,
            rel_path,
            keyring_asc,
            gpgv_keyring,
            clearsigned=False,
            expected_primary_fpr=expected_primary_fpr,
        )
        verify_openpgp_sig_sha256(
            inr_path,
            rel_path,
            keyring_asc,
            gpgv_keyring,
            clearsigned=True,
            expected_primary_fpr=expected_primary_fpr,
        )

        rel_text = rel_path.read_text(encoding="utf-8")
        headers: dict[str, str] = {}
        sections: dict[str, list[tuple[str, int, str]]] = {}
        cur_sec: str | None = None
        for line in rel_text.splitlines():
            if not line.startswith(" "):
                if ":" not in line:
                    fail(f"malformed Release line in {suite}: {line!r}")
                k, v = line.split(":", 1)
                k = k.strip()
                v = v.strip()
                if k in ("MD5Sum", "SHA1"):
                    fail(f"forbidden {k} section in {suite} Release")
                if k in ("SHA256", "SHA512"):
                    cur_sec = k
                    sections[k] = []
                else:
                    cur_sec = None
                    headers[k] = v
            else:
                if cur_sec is None:
                    fail(f"unexpected indented line in {suite} Release: {line!r}")
                parts = line.strip().split()
                if len(parts) != 3:
                    fail(f"malformed hash entry in {suite} Release: {line!r}")
                sections[cur_sec].append((parts[0], int(parts[1]), parts[2]))

        want_hdrs = {
            "Origin": "BopoMola",
            "Label": "BopoMola",
            "Suite": suite,
            "Codename": suite,
            "Architectures": "amd64 arm64",
            "Components": "main",
            "Acquire-By-Hash": "yes",
        }
        for hk, hv in want_hdrs.items():
            if headers.get(hk) != hv:
                fail(f"{suite} Release header {hk}={headers.get(hk)!r}, expected {hv!r}")

        if "Date" not in headers:
            fail(f"{suite} Release missing Date header")
        date_dt = email.utils.parsedate_to_datetime(headers["Date"])
        if date_dt.tzinfo is None:
            fail(f"{suite} Release Date lacks timezone: {headers['Date']!r}")

        if version == "0.0.0":
            if "Valid-Until" not in headers:
                fail(f"{suite} 0.0.0 dry-run Release MUST include Valid-Until")
            vu_dt = email.utils.parsedate_to_datetime(headers["Valid-Until"])
            delta_h = (vu_dt - date_dt).total_seconds() / 3600.0
            if not (20.0 <= delta_h <= 28.0):
                fail(f"{suite} 0.0.0 Valid-Until delta is {delta_h:.2f}h, expected ~24h")
            if vu_dt <= now_utc:
                fail(f"{suite} 0.0.0 Valid-Until is already expired")
        else:
            if "Valid-Until" in headers:
                fail(f"{suite} production Release must omit Valid-Until (found {headers['Valid-Until']!r})")

        want_indices = sorted(
            f"main/binary-{da}/{name}"
            for da in ("amd64", "arm64")
            for name in ("Packages", "Packages.gz", "Packages.xz")
        )
        for fam, fn in (("SHA256", sha256_file), ("SHA512", sha512_file)):
            if fam not in sections:
                fail(f"{suite} Release missing {fam} section")
            listed = sorted(r for _, _, r in sections[fam])
            if listed != want_indices:
                fail(f"{suite} Release {fam} index set mismatch: {listed}")
            for hval, sz, rpath in sections[fam]:
                actual_p = sdir / rpath
                if actual_p.stat().st_size != sz:
                    fail(f"{suite} {rpath} size mismatch")
                if fn(actual_p) != hval:
                    fail(f"{suite} {rpath} {fam} mismatch")
                by_hash_p = actual_p.parent / "by-hash" / fam / hval
                if not by_hash_p.is_file() or by_hash_p.read_bytes() != actual_p.read_bytes():
                    fail(f"{suite} by-hash/{fam}/{hval} missing or content mismatch for {rpath}")

        # Verify Packages stanzas for both amd64 and arm64
        for da in ("amd64", "arm64"):
            pkg_idx = sdir / "main" / f"binary-{da}" / "Packages"
            raw_stanzas = [s.strip() for s in pkg_idx.read_text(encoding="utf-8").split("\n\n") if s.strip()]
            seen_pkgs: dict[str, dict[str, str]] = {}
            for st_text in raw_stanzas:
                kv: dict[str, str] = {}
                for line in st_text.splitlines():
                    if not line.startswith(" ") and ":" in line:
                        k, v = line.split(":", 1)
                        kv[k.strip()] = v.strip()
                if "MD5sum" in kv or "SHA1" in kv:
                    fail(f"{suite}/{da} Packages contains forbidden MD5sum/SHA1")
                pname = kv.get("Package", "")
                seen_pkgs[pname] = kv
            if sorted(seen_pkgs.keys()) != sorted(["bopomola-data", *BINARY_PKGS]):
                fail(f"{suite}/{da} Packages set mismatch: {sorted(seen_pkgs.keys())}")
            for pname, kv in seen_pkgs.items():
                want_v = data_version if pname == "bopomola-data" else version
                if kv.get("Version") != want_v:
                    fail(f"{suite}/{da} {pname} Version={kv.get('Version')!r}, expected {want_v!r}")
                want_prefix = (
                    "pool/main/b/bopomola-data/"
                    if pname == "bopomola-data"
                    else f"pool/{suite}/main/b/bopomola/"
                )
                if not kv.get("Filename", "").startswith(want_prefix):
                    fail(f"{suite}/{da} {pname} Filename={kv.get('Filename')!r} does not start with {want_prefix!r}")
                deb_p = repo_dir / "apt" / kv["Filename"]
                if not deb_p.is_file():
                    fail(f"{suite}/{da} {pname} Filename missing: {kv['Filename']}")
                if int(kv["Size"]) != deb_p.stat().st_size:
                    fail(f"{suite}/{da} {pname} Size mismatch")
                if kv["SHA256"] != sha256_file(deb_p) or kv["SHA512"] != sha512_file(deb_p):
                    fail(f"{suite}/{da} {pname} SHA256/SHA512 mismatch")
    print(f"apt metadata ok: verified {len(deb_distros)} suites x 2 arches + SHA256/SHA512 by-hash parity")
    return data_deb


def verify_dnf_metadata(
    repo_dir: pathlib.Path,
    distros: list[dict],
    version: str,
    data_version: str,
    keyring_asc: pathlib.Path,
    gpgv_keyring: pathlib.Path,
    rpmdb_dir: pathlib.Path,
    expected_primary_fpr: str,
) -> pathlib.Path:
    rpm_distros = [c for c in distros if c["fmt"] == "rpm"]
    ref_data_rpm: pathlib.Path | None = None
    ref_data_sha: str | None = None

    for cell in rpm_distros:
        relver = cell["releasever"]
        for arch in ARCHES:
            rdir = repo_dir / "rpm" / "fedora" / relver / arch
            rd = rdir / "repodata"
            repomd = rd / "repomd.xml"
            repomd_asc = rd / "repomd.xml.asc"
            verify_openpgp_sig_sha256(
                repomd_asc,
                repomd,
                keyring_asc,
                gpgv_keyring,
                clearsigned=False,
                expected_primary_fpr=expected_primary_fpr,
            )

            tree = ET.parse(repomd)
            root = tree.getroot()
            ns = {"r": "http://linux.duke.edu/metadata/repo"}
            referenced: set[str] = {"repomd.xml", "repomd.xml.asc"}
            for data_el in root.findall("r:data", ns):
                loc_el = data_el.find("r:location", ns)
                cs_el = data_el.find("r:checksum", ns)
                if loc_el is None or cs_el is None:
                    fail(f"malformed <data> entry in {repomd}")
                href = loc_el.attrib.get("href", "")
                if not href.startswith("repodata/"):
                    fail(f"unexpected href in {repomd}: {href!r}")
                bname = href.split("/", 1)[1]
                if ".sqlite" in bname or not re.match(r"^[0-9a-f]{64}-", bname):
                    fail(f"invalid repodata blob filename in {repomd}: {bname!r}")
                if cs_el.attrib.get("type") != "sha256":
                    fail(f"repomd checksum type is {cs_el.attrib.get('type')!r}, expected sha256")
                blob = rd / bname
                if not blob.is_file() or sha256_file(blob) != (cs_el.text or "").strip():
                    fail(f"repodata blob {blob} missing or SHA-256 mismatch")
                referenced.add(bname)

            actual_rd = {p.name for p in rd.iterdir()}
            if actual_rd != referenced:
                fail(f"unexpected repodata entries in {rd}: extra={actual_rd - referenced}, missing={referenced - actual_rd}")

            pkg_dir = rdir / "packages"
            data_matches = list(pkg_dir.glob(f"*/bopomola-data-{data_version}-1.noarch.rpm"))
            if len(data_matches) != 1:
                fail(f"expected 1 content-addressed bopomola-data RPM in {pkg_dir}, found {len(data_matches)}")
            d_rpm = data_matches[0]
            d_sha = sha256_file(d_rpm)
            if d_rpm.parent.name != d_sha[:16]:
                fail(f"{d_rpm} parent dir {d_rpm.parent.name!r} != sha256[:16] {d_sha[:16]!r}")
            if ref_data_sha is None:
                ref_data_sha = d_sha
                ref_data_rpm = d_rpm
            elif d_sha != ref_data_sha:
                fail(f"bopomola-data RPM in fedora/{relver}/{arch} differs from single-signed copy")

            verify_rpm_checksig(d_rpm, rpmdb_dir)
            for pkg in BINARY_PKGS:
                rp = pkg_dir / f"{pkg}-{version}-1.{arch}.rpm"
                if not rp.is_file():
                    fail(f"missing binary RPM {rp}")
                verify_rpm_checksig(rp, rpmdb_dir)

    assert ref_data_rpm is not None
    print(f"dnf metadata ok: verified {len(rpm_distros)} Fedora versions x 2 arches + single-signed bopomola-data + EdDSA/SHA256 rpm checksig")
    return ref_data_rpm


def verify_release_assets(
    repo_dir: pathlib.Path,
    release_dir: pathlib.Path,
    distros: list[dict],
    version: str,
    data_version: str,
    ref_data_deb: pathlib.Path,
    ref_data_rpm: pathlib.Path,
    keyring_asc: pathlib.Path,
    gpgv_keyring: pathlib.Path,
    rpmdb_dir: pathlib.Path,
    expected_primary_fpr: str,
) -> None:
    sums_name = f"bopomola-linux-{version}-SHA256SUMS"
    asc_name = f"{sums_name}.asc"
    sums_path = release_dir / sums_name
    asc_path = release_dir / asc_name
    verify_openpgp_sig_sha256(
        asc_path,
        sums_path,
        keyring_asc,
        gpgv_keyring,
        clearsigned=False,
        expected_primary_fpr=expected_primary_fpr,
    )

    data_deb_name = f"bopomola-data_{data_version}_all.deb"
    data_rpm_name = f"bopomola-data-{data_version}-1.noarch.rpm"
    if sha256_file(release_dir / data_deb_name) != sha256_file(ref_data_deb):
        fail("release bopomola-data .deb differs from APT pool copy")
    if sha256_file(release_dir / data_rpm_name) != sha256_file(ref_data_rpm):
        fail("release bopomola-data .rpm differs from single-signed DNF copy")
    verify_rpm_checksig(release_dir / data_rpm_name, rpmdb_dir)

    want_16 = [data_deb_name, data_rpm_name]
    for cell in distros:
        for arch in ARCHES:
            want_16.append(f"bopomola-{version}-linux-{cell['distro']}-{arch}.tar.gz")
    want_16.sort()

    sums_map: dict[str, str] = {}
    for line in sums_path.read_text(encoding="ascii").splitlines():
        m = SUM_LINE_RE.fullmatch(line)
        if not m:
            fail(f"malformed line in {sums_name}: {line!r}")
        sums_map[m.group(2)] = m.group(1)
    if sorted(sums_map.keys()) != want_16:
        fail(f"{sums_name} does not list exact 16 expected assets")
    for fn, want_h in sums_map.items():
        if sha256_file(release_dir / fn) != want_h:
            fail(f"{sums_name} hash mismatch for {fn}")

    with tempfile.TemporaryDirectory(prefix="verify-tar-") as ttmp:
        for cell in distros:
            distro = cell["distro"]
            fmt = cell["fmt"]
            for arch in ARCHES:
                bundle = f"bopomola-{version}-linux-{distro}-{arch}"
                tgz = release_dir / f"{bundle}.tar.gz"
                with tarfile.open(tgz, "r:gz") as tf:
                    members = tf.getmembers()
                    dir_seen = False
                    reg_bytes: dict[str, bytes] = {}
                    for m in members:
                        if m.name.startswith("/") or ".." in m.name.split("/"):
                            fail(f"tarball {tgz.name} contains traversal/absolute entry: {m.name!r}")
                        if m.issym() or m.islnk() or m.isdev() or m.isfifo():
                            fail(f"tarball {tgz.name} contains forbidden link/special entry: {m.name!r}")
                        if m.uid != 0 or m.gid != 0:
                            fail(f"tarball {tgz.name} entry {m.name} not owned by 0:0")
                        if m.isdir():
                            if m.name.rstrip("/") != bundle or dir_seen:
                                fail(f"tarball {tgz.name} unexpected directory entry: {m.name!r}")
                            if m.mode != 0o755:
                                fail(f"tarball {tgz.name} dir mode is {oct(m.mode)}, expected 0o755")
                            dir_seen = True
                        elif m.isfile():
                            if not m.name.startswith(f"{bundle}/") or "/" in m.name[len(bundle) + 1 :]:
                                fail(f"tarball {tgz.name} entry outside single top-level prefix: {m.name!r}")
                            if m.mode != 0o644:
                                fail(f"tarball {tgz.name} file {m.name} mode is {oct(m.mode)}, expected 0o644")
                            base = m.name[len(bundle) + 1 :]
                            if base in reg_bytes:
                                fail(f"{tgz.name}: duplicate member basename {base}")
                            ex = tf.extractfile(m)
                            assert ex is not None
                            reg_bytes[base] = ex.read()
                        else:
                            fail(f"tarball {tgz.name} unsupported member type: {m.name!r}")
                    if not dir_seen:
                        fail(f"tarball {tgz.name} missing top-level directory {bundle}/")

                    if fmt == "deb":
                        da = DEB_ARCH_MAP[arch]
                        want_pkgs = [f"{p}_{version}_{da}.deb" for p in BINARY_PKGS]
                    else:
                        want_pkgs = [f"{p}-{version}-1.{arch}.rpm" for p in BINARY_PKGS]
                    want_names = sorted(["SHA256SUMS", *want_pkgs])
                    if sorted(reg_bytes.keys()) != want_names:
                        fail(f"tarball {tgz.name} file set mismatch: {sorted(reg_bytes.keys())} != {want_names}")

                    inner_lines = reg_bytes["SHA256SUMS"].decode("ascii").splitlines()
                    inner_map = {}
                    for il in inner_lines:
                        im = SUM_LINE_RE.fullmatch(il)
                        if not im:
                            fail(f"tarball {tgz.name} malformed inner SHA256SUMS line: {il!r}")
                        inner_map[im.group(2)] = im.group(1)
                    if sorted(inner_map.keys()) != sorted(want_pkgs):
                        fail(f"tarball {tgz.name} inner SHA256SUMS package list mismatch")
                    for pn in want_pkgs:
                        got_h = hashlib.sha256(reg_bytes[pn]).hexdigest()
                        if got_h != inner_map[pn]:
                            fail(f"tarball {tgz.name} inner SHA256SUMS mismatch for {pn}")
                        if fmt == "deb":
                            repo_p = repo_dir / "apt" / "pool" / cell["suite"] / "main" / "b" / "bopomola" / pn
                        else:
                            repo_p = repo_dir / "rpm" / "fedora" / cell["releasever"] / arch / "packages" / pn
                        if got_h != sha256_file(repo_p):
                            fail(f"tarball {tgz.name} {pn} differs from repo copy")
                        if fmt == "rpm":
                            ext_p = pathlib.Path(ttmp) / f"{distro}-{arch}-{pn}"
                            ext_p.write_bytes(reg_bytes[pn])
                            verify_rpm_checksig(ext_p, rpmdb_dir)
    print("release assets ok: verified all 18 GitHub Release assets, deterministic tarballs, inner SHA256SUMS, and RPM signatures")


def resolve_loopback_path(root_dir: pathlib.Path, raw_path: str, test_keyring: bool) -> pathlib.Path | None:
    raw = raw_path
    if test_keyring:
        # apt's HTTP client percent-encodes `~` as `%7e` in `0~git...` prerelease .deb filenames.
        # Decode ONLY `%7e`/`%7E` in --test-keyring mode; all other percent-encodings remain rejected.
        raw = raw.replace("%7e", "~").replace("%7E", "~")
    if not raw.startswith("/") or "?" in raw or "#" in raw or "%" in raw or "//" in raw:
        return None
    rel = raw[1:]
    path_re = TEST_PATH_RE if test_keyring else PROD_PATH_RE
    if not rel or not path_re.fullmatch(rel):
        return None
    parts = rel.split("/")
    if any(p in ("", ".", "..") for p in parts):
        return None
    cur = root_dir
    for part in parts:
        cur = cur / part
        if not cur.exists():
            return None
        st = os.lstat(cur)
        if stat.S_ISLNK(st.st_mode):
            return None
    if not cur.is_file():
        return None
    return cur


class StrictLoopbackHandler(http.server.BaseHTTPRequestHandler):
    root_dir: pathlib.Path
    test_keyring: bool = False

    def log_message(self, fmt, *args):
        return

    def _resolve(self) -> pathlib.Path | None:
        return resolve_loopback_path(self.root_dir, self.path, self.test_keyring)

    def _serve(self, head_only: bool) -> None:
        target = self._resolve()
        if target is None:
            self.send_error(404)
            return
        size = target.stat().st_size
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(size))
        self.end_headers()
        if head_only:
            return
        with target.open("rb") as fh:
            shutil.copyfileobj(fh, self.wfile, length=1024 * 1024)

    def do_GET(self) -> None:
        self._serve(head_only=False)

    def do_HEAD(self) -> None:
        self._serve(head_only=True)


class ReusableTCPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


class LoopbackRepoServer:
    def __init__(self, root_dir: pathlib.Path, test_keyring: bool) -> None:
        self.root_dir = root_dir.resolve()
        self.test_keyring = test_keyring
        self.server: ReusableTCPServer | None = None
        self.thread: threading.Thread | None = None
        self.port: int = 0

    def __enter__(self) -> int:
        root = self.root_dir
        tk = self.test_keyring

        class Handler(StrictLoopbackHandler):
            root_dir = root
            test_keyring = tk

        self.server = ReusableTCPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        return self.port

    def __exit__(self, exc_type, exc, tb) -> None:
        if self.server is not None:
            self.server.shutdown()
            self.server.server_close()
            self.server = None
        if self.thread is not None:
            self.thread.join(timeout=5)
            self.thread = None


def run_container(image: str, keyring_path: pathlib.Path, script: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        [
            "docker",
            "run",
            "--rm",
            "--network=host",
            "-v",
            f"{keyring_path.resolve()}:/tmp/bopomola-key.asc:ro",
            image,
            "bash",
            "-c",
            script,
        ],
        capture_output=True,
        text=True,
        check=False,
    )


def verify_positive_containers(
    repo_dir: pathlib.Path,
    distros: list[dict],
    version: str,
    keyring_asc: pathlib.Path,
    test_keyring: bool,
) -> None:
    with LoopbackRepoServer(repo_dir, test_keyring) as port:
        for cell in distros:
            distro = cell["distro"]
            image = cell["image"]
            fmt = cell["fmt"]
            if fmt == "deb":
                suite = cell["suite"]
                script = f"""
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
. /etc/os-release
[ "${{VERSION_CODENAME:-}}" = "{suite}" ] || {{ echo "os-release VERSION_CODENAME=${{VERSION_CODENAME:-}} != {suite}" >&2; exit 1; }}
install -D -m 0644 /tmp/bopomola-key.asc /usr/share/keyrings/bopomola.asc
cat > /etc/apt/sources.list.d/bopomola.sources <<'EOF'
Types: deb
URIs: http://127.0.0.1:{port}/apt
Suites: {suite}
Components: main
By-Hash: force
Signed-By: /usr/share/keyrings/bopomola.asc
EOF
APT_OPTS=(
  -o Acquire::AllowInsecureRepositories=false
  -o Acquire::AllowDowngradeToInsecureRepositories=false
  -o APT::Get::AllowUnauthenticated=false
)
apt-get update -q "${{APT_OPTS[@]}}"
apt-get install -yq "${{APT_OPTS[@]}}" --no-install-recommends bopomola-engine bopomola-settings bopomola-fcitx5
for pkg in bopomola-data bopomola-engine bopomola-settings bopomola-fcitx5; do
  dpkg-query -W -f='${{Status}}\n' "$pkg" | grep -qx 'install ok installed'
done
GOT_VER="$(/usr/libexec/bopomola/bopomola-engine --version)"
[ "$GOT_VER" = "{version}" ] || {{ echo "engine version '$GOT_VER' != '{version}'" >&2; exit 1; }}
echo "PASS positive deb {distro} ({suite}): $GOT_VER"
"""
            else:
                relver = cell["releasever"]
                script = f"""
set -euo pipefail
. /etc/os-release
[ "${{VERSION_ID:-}}" = "{relver}" ] || {{ echo "os-release VERSION_ID=${{VERSION_ID:-}} != {relver}" >&2; exit 1; }}
install -D -m 0644 /tmp/bopomola-key.asc /etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola
cat > /etc/yum.repos.d/bopomola.repo <<'EOF'
[bopomola]
name=BopoMola
baseurl=http://127.0.0.1:{port}/rpm/fedora/$releasever/$basearch/
enabled=1
gpgcheck=1
repo_gpgcheck=1
skip_if_unavailable=0
gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola
EOF
dnf install -y bopomola-engine bopomola-settings bopomola-fcitx5
for pkg in bopomola-data bopomola-engine bopomola-settings bopomola-fcitx5; do
  rpm -q "$pkg" >/dev/null
done
GOT_VER="$(/usr/libexec/bopomola/bopomola-engine --version)"
[ "$GOT_VER" = "{version}" ] || {{ echo "engine version '$GOT_VER' != '{version}'" >&2; exit 1; }}
echo "PASS positive rpm {distro} (fedora {relver}): $GOT_VER"
"""
            res = run_container(image, keyring_asc, script)
            if res.returncode != 0:
                fail(
                    f"positive container install failed for {distro} ({image}):\n"
                    f"STDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}"
                )
            print(res.stdout.strip().splitlines()[-1])


def hardlink_clone(src: pathlib.Path, dst: pathlib.Path) -> None:
    shutil.copytree(src, dst, copy_function=os.link)


def mutate_file_copy(path: pathlib.Path, transform) -> None:
    # Unlink first so hardlinked original in repo_dir is NEVER mutated!
    orig = path.read_bytes()
    mutated = transform(orig)
    if mutated == orig:
        fail(f"mutation produced unchanged bytes for {path}")
    path.unlink()
    path.write_bytes(mutated)
    os.chmod(path, 0o644)


def flip_byte(data: bytes, offset: int = -1) -> bytes:
    if not data:
        return b"X"
    idx = (len(data) // 2) if offset < 0 else offset
    b = bytearray(data)
    b[idx] ^= 0x01
    return bytes(b)


def make_throwaway_ed25519_key(work_dir: pathlib.Path, uid: str) -> tuple[pathlib.Path, pathlib.Path, str]:
    gnupghome = work_dir / "gpg"
    gnupghome.mkdir(mode=0o700, parents=True)
    (gnupghome / "gpg-agent.conf").write_text("allow-loopback-pinentry\ndefault-cache-ttl 0\nmax-cache-ttl 0\n", encoding="ascii")
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": str(gnupghome), "GNUPGHOME": str(gnupghome), "LC_ALL": "C.UTF-8"}
    subprocess.run(
        ["gpg", "--batch", "--no-tty", "--passphrase", "", "--pinentry-mode", "loopback",
         "--quick-generate-key", uid, "ed25519", "default", "never"],
        env=env,
        check=True,
        capture_output=True,
    )
    ls = subprocess.run(
        ["gpg", "--batch", "--no-tty", "--with-colons", "--list-secret-keys", "--with-fingerprint"],
        env=env,
        check=True,
        capture_output=True,
        text=True,
    )
    fpr = next(l.split(":")[9] for l in ls.stdout.splitlines() if l.startswith("fpr:"))
    pub_asc = work_dir / "pub.asc"
    pub_bytes = subprocess.run(
        ["gpg", "--batch", "--no-tty", "--armor", "--export", fpr],
        env=env,
        check=True,
        capture_output=True,
    ).stdout
    pub_asc.write_bytes(pub_bytes)
    os.chmod(pub_asc, 0o644)
    return gnupghome, pub_asc, fpr


def gpg_sign_with_sandbox(gnupghome: pathlib.Path, fpr: str, src: pathlib.Path, dst: pathlib.Path, clearsign: bool = False) -> None:
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": str(gnupghome), "GNUPGHOME": str(gnupghome), "LC_ALL": "C.UTF-8"}
    if dst.exists():
        dst.unlink()
    mode = ["--clearsign"] if clearsign else ["--armor", "--detach-sign"]
    subprocess.run(
        ["gpg", "--batch", "--no-tty", "--passphrase", "", "--pinentry-mode", "loopback",
         "--digest-algo", "SHA256", "--cert-digest-algo", "SHA256", *mode, "-u", f"{fpr}!", "--output", str(dst), str(src)],
        env=env,
        check=True,
        capture_output=True,
    )
    os.chmod(dst, 0o644)


def kill_sandbox_gpg(gnupghome: pathlib.Path) -> None:
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": str(gnupghome), "GNUPGHOME": str(gnupghome)}
    subprocess.run(["gpgconf", "--kill", "gpg-agent"], env=env, check=False, capture_output=True)


def _extract_fail_stage_output(stdout: str, case_label: str) -> str:
    m = re.search(r"=== FAIL_STAGE_BEGIN ===\n([\s\S]*?)\n=== FAIL_STAGE_END ===", stdout)
    if not m:
        fail(f"negative tamper test ({case_label}) missing FAIL_STAGE output delimiters:\nSTDOUT:\n{stdout}")
    return m.group(1)


def run_apt_negative_container(
    deb_image: str,
    suite: str,
    port: int,
    keyring_asc: pathlib.Path,
    install_after_update: bool,
    expected_diag_re: str,
    case_label: str,
) -> None:
    if install_after_update:
        stage_block = """
if ! apt-get update -q "${APT_OPTS[@]}"; then
  echo "NEGATIVE_FAIL: apt-get update unexpectedly failed" >&2
  exit 1
fi
echo "STAGE1_OK"
rc=0
stage_out="$(apt-get install -yq "${APT_OPTS[@]}" --no-install-recommends bopomola-data 2>&1)" || rc=$?
printf '=== FAIL_STAGE_BEGIN ===\\n%s\\n=== FAIL_STAGE_END ===\\n' "$stage_out"
"""
    else:
        stage_block = """
rc=0
stage_out="$(apt-get update -q "${APT_OPTS[@]}" 2>&1)" || rc=$?
printf '=== FAIL_STAGE_BEGIN ===\\n%s\\n=== FAIL_STAGE_END ===\\n' "$stage_out"
"""
    script = f"""
set -uo pipefail
export DEBIAN_FRONTEND=noninteractive
rm -f /etc/apt/sources.list /etc/apt/sources.list.d/*
install -D -m 0644 /tmp/bopomola-key.asc /usr/share/keyrings/bopomola.asc
cat > /etc/apt/sources.list.d/bopomola.sources <<'EOF'
Types: deb
URIs: http://127.0.0.1:{port}/apt
Suites: {suite}
Components: main
By-Hash: force
Signed-By: /usr/share/keyrings/bopomola.asc
EOF
APT_OPTS=(
  -o Acquire::AllowInsecureRepositories=false
  -o Acquire::AllowDowngradeToInsecureRepositories=false
  -o APT::Get::AllowUnauthenticated=false
)
{stage_block}
installed="$(dpkg-query -W -f='${{Package}} ${{Status}}\\n' 'bopomola-*' 2>/dev/null | grep -E 'installed|unpacked|half-' || true)"
if [ "$rc" -eq 0 ]; then
  echo "FAIL_OPEN: apt succeeded unexpectedly" >&2
  exit 1
fi
if [ -n "$installed" ]; then
  echo "FAIL_RESIDUE: packages installed after failure: $installed" >&2
  exit 1
fi
echo "NEGATIVE_OK rc=$rc installed=0"
"""
    res = run_container(deb_image, keyring_asc, script)
    if res.returncode != 0 or "NEGATIVE_OK" not in res.stdout:
        fail(f"APT negative tamper test ({case_label}) failed:\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}")
    if install_after_update and "STAGE1_OK" not in res.stdout:
        fail(f"APT negative tamper test ({case_label}) did not pass Stage 1 (apt-get update):\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}")
    stage_out = _extract_fail_stage_output(res.stdout, case_label)
    if not re.search(expected_diag_re, stage_out, re.IGNORECASE):
        fail(
            f"APT negative tamper test ({case_label}) failed for unexpected reason "
            f"(missing /{expected_diag_re}/i):\nSTAGE_OUT:\n{stage_out}\nSTDERR:\n{res.stderr}"
        )


def run_dnf_negative_container(
    rpm_image: str,
    port: int,
    keyring_asc: pathlib.Path,
    install_after_makecache: bool,
    expected_diag_re: str,
    case_label: str,
) -> None:
    if install_after_makecache:
        stage_block = """
if ! dnf --disablerepo='*' --enablerepo=bopomola --setopt=skip_if_unavailable=0 makecache -y; then
  echo "NEGATIVE_FAIL: dnf makecache unexpectedly failed" >&2
  exit 1
fi
echo "STAGE1_OK"
rc=0
stage_out="$(dnf --disablerepo='*' --enablerepo=bopomola --setopt=skip_if_unavailable=0 install -y bopomola-data 2>&1)" || rc=$?
printf '=== FAIL_STAGE_BEGIN ===\\n%s\\n=== FAIL_STAGE_END ===\\n' "$stage_out"
"""
    else:
        stage_block = """
rc=0
stage_out="$(dnf --disablerepo='*' --enablerepo=bopomola --setopt=skip_if_unavailable=0 makecache -y 2>&1)" || rc=$?
printf '=== FAIL_STAGE_BEGIN ===\\n%s\\n=== FAIL_STAGE_END ===\\n' "$stage_out"
"""
    script = f"""
set -uo pipefail
install -D -m 0644 /tmp/bopomola-key.asc /etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola
cat > /etc/yum.repos.d/bopomola.repo <<'EOF'
[bopomola]
name=BopoMola
baseurl=http://127.0.0.1:{port}/rpm/fedora/$releasever/$basearch/
enabled=1
gpgcheck=1
repo_gpgcheck=1
skip_if_unavailable=0
gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola
EOF
{stage_block}
installed="$(rpm -qa 'bopomola-*' 2>/dev/null || true)"
if [ "$rc" -eq 0 ]; then
  echo "FAIL_OPEN: dnf succeeded unexpectedly" >&2
  exit 1
fi
if [ -n "$installed" ]; then
  echo "FAIL_RESIDUE: packages installed after failure: $installed" >&2
  exit 1
fi
echo "NEGATIVE_OK rc=$rc installed=0"
"""
    res = run_container(rpm_image, keyring_asc, script)
    if res.returncode != 0 or "NEGATIVE_OK" not in res.stdout:
        fail(f"DNF negative tamper test ({case_label}) failed:\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}")
    if install_after_makecache and "STAGE1_OK" not in res.stdout:
        fail(f"DNF negative tamper test ({case_label}) did not pass Stage 1 (dnf makecache):\nSTDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}")
    stage_out = _extract_fail_stage_output(res.stdout, case_label)
    if not re.search(expected_diag_re, stage_out, re.IGNORECASE):
        fail(
            f"DNF negative tamper test ({case_label}) failed for unexpected reason "
            f"(missing /{expected_diag_re}/i):\nSTAGE_OUT:\n{stage_out}\nSTDERR:\n{res.stderr}"
        )


def verify_negative_tamper_tests(
    repo_dir: pathlib.Path,
    distros: list[dict],
    data_version: str,
    keyring_asc: pathlib.Path,
    test_keyring: bool,
) -> None:
    deb_cell = next(c for c in distros if c["distro"] == "debian-13")
    rpm_cell = next(c for c in distros if c["distro"] == "fedora-45")
    deb_img, deb_suite = deb_cell["image"], deb_cell["suite"]
    rpm_img, rpm_ver = rpm_cell["image"], rpm_cell["releasever"]

    # Case 1: Tampered .deb in pool/
    with tempfile.TemporaryDirectory(prefix="neg1-deb-") as tmp:
        clone = pathlib.Path(tmp) / "repo"
        hardlink_clone(repo_dir, clone)
        deb_target = next((clone / "apt" / "pool" / "main" / "b" / "bopomola-data").glob(f"*/bopomola-data_{data_version}_all.deb"))
        mutate_file_copy(deb_target, flip_byte)
        with LoopbackRepoServer(clone, test_keyring) as port:
            run_apt_negative_container(
                deb_img,
                deb_suite,
                port,
                keyring_asc,
                install_after_update=True,
                expected_diag_re=r"Hash Sum mismatch",
                case_label="Case 1: tampered .deb",
            )
    print("PASS negative #1: tampered .deb rejected (debian-13, zero packages installed)")

    # Case 2: Unsigned .rpm with validly regenerated & signed repodata (sandboxed throwaway Ed25519 key, zero prod secrets!)
    with tempfile.TemporaryDirectory(prefix="neg2-unsigned-rpm-") as tmp:
        tmp_p = pathlib.Path(tmp)
        clone = tmp_p / "repo"
        hardlink_clone(repo_dir, clone)
        fedora_dir = clone / "rpm" / "fedora" / rpm_ver / "x86_64"
        rpm_target = next((fedora_dir / "packages").glob(f"*/bopomola-data-{data_version}-1.noarch.rpm"))
        # Break hardlink before rpmsign --delsign modifies the file in place!
        rpm_bytes = rpm_target.read_bytes()
        rpm_target.unlink()
        rpm_target.write_bytes(rpm_bytes)
        os.chmod(rpm_target, 0o644)
        subprocess.run(["rpmsign", "--delsign", str(rpm_target)], check=True, capture_output=True)
        shutil.rmtree(fedora_dir / "repodata")
        subprocess.run(
            ["createrepo_c", "--no-database", "--unique-md-filenames", str(fedora_dir)],
            check=True,
            capture_output=True,
        )
        sb_gpg, sb_pub, sb_fpr = make_throwaway_ed25519_key(tmp_p / "sandbox", "Neg2 Sandbox <neg2@invalid>")
        try:
            gpg_sign_with_sandbox(sb_gpg, sb_fpr, fedora_dir / "repodata" / "repomd.xml", fedora_dir / "repodata" / "repomd.xml.asc")
        finally:
            kill_sandbox_gpg(sb_gpg)
        with LoopbackRepoServer(clone, test_keyring) as port:
            run_dnf_negative_container(
                rpm_img,
                port,
                sb_pub,
                install_after_makecache=True,
                expected_diag_re=r"not signed|NOKEY|OpenPGP|GPG check FAILED|Signature.*invalid|unsigned|does not verify",
                case_label="Case 2: unsigned .rpm",
            )
    print("PASS negative #2: unsigned .rpm with validly signed repodata rejected by gpgcheck=1 (fedora-45, zero packages installed)")

    # Case 3: Tampered APT by-hash/{SHA256,SHA512}/* + Packages*
    with tempfile.TemporaryDirectory(prefix="neg3-byhash-") as tmp:
        clone = pathlib.Path(tmp) / "repo"
        hardlink_clone(repo_dir, clone)
        bin_dir = clone / "apt" / "dists" / deb_suite / "main" / "binary-amd64"
        for p in list((bin_dir / "by-hash" / "SHA256").iterdir()) + list((bin_dir / "by-hash" / "SHA512").iterdir()):
            mutate_file_copy(p, flip_byte)
        for name in ("Packages", "Packages.gz", "Packages.xz"):
            mutate_file_copy(bin_dir / name, flip_byte)
        with LoopbackRepoServer(clone, test_keyring) as port:
            run_apt_negative_container(
                deb_img,
                deb_suite,
                port,
                keyring_asc,
                install_after_update=False,
                expected_diag_re=r"Hash Sum mismatch|checksum|BADSIG",
                case_label="Case 3: tampered APT by-hash/Packages",
            )
    print("PASS negative #3: tampered APT by-hash/{SHA256,SHA512}/* + Packages* rejected (debian-13, zero packages installed)")

    # Case 4: Tampered APT InRelease body
    with tempfile.TemporaryDirectory(prefix="neg4-inrelease-") as tmp:
        clone = pathlib.Path(tmp) / "repo"
        hardlink_clone(repo_dir, clone)
        inr = clone / "apt" / "dists" / deb_suite / "InRelease"
        mutate_file_copy(inr, lambda b: b.replace(b"Origin: BopoMola", b"Origin: BopoMolb", 1))
        with LoopbackRepoServer(clone, test_keyring) as port:
            run_apt_negative_container(
                deb_img,
                deb_suite,
                port,
                keyring_asc,
                install_after_update=False,
                expected_diag_re=r"signature|OpenPGP|GPG|BADSIG|invalid|verification failed|is not signed",
                case_label="Case 4: tampered APT InRelease",
            )
    print("PASS negative #4: tampered APT InRelease body rejected (debian-13, zero packages installed)")

    # Case 5: Tampered DNF repomd.xml
    with tempfile.TemporaryDirectory(prefix="neg5-repomd-") as tmp:
        clone = pathlib.Path(tmp) / "repo"
        hardlink_clone(repo_dir, clone)
        rmd = clone / "rpm" / "fedora" / rpm_ver / "x86_64" / "repodata" / "repomd.xml"
        mutate_file_copy(rmd, lambda b: b + b"<!-- tamper -->\n")
        with LoopbackRepoServer(clone, test_keyring) as port:
            run_dnf_negative_container(
                rpm_img,
                port,
                keyring_asc,
                install_after_makecache=False,
                expected_diag_re=r"GPG|OpenPGP|signature|BADSIG|invalid|verification",
                case_label="Case 5: tampered DNF repomd.xml",
            )
    print("PASS negative #5: tampered DNF repomd.xml rejected by repo_gpgcheck=1 (fedora-45, zero packages installed)")

    # Case 6: Wrong-key signature on InRelease + Release.gpg + repomd.xml.asc + rogue HTTP /gpg.asc
    with tempfile.TemporaryDirectory(prefix="neg6-wrongkey-") as tmp:
        tmp_p = pathlib.Path(tmp)
        clone = tmp_p / "repo"
        hardlink_clone(repo_dir, clone)
        rogue_gpg, rogue_pub, rogue_fpr = make_throwaway_ed25519_key(tmp_p / "rogue", "Rogue Key <rogue@invalid>")
        try:
            sdir = clone / "apt" / "dists" / deb_suite
            gpg_sign_with_sandbox(rogue_gpg, rogue_fpr, sdir / "Release", sdir / "InRelease", clearsign=True)
            gpg_sign_with_sandbox(rogue_gpg, rogue_fpr, sdir / "Release", sdir / "Release.gpg", clearsign=False)
            rdir = clone / "rpm" / "fedora" / rpm_ver / "x86_64" / "repodata"
            gpg_sign_with_sandbox(rogue_gpg, rogue_fpr, rdir / "repomd.xml", rdir / "repomd.xml.asc", clearsign=False)
        finally:
            kill_sandbox_gpg(rogue_gpg)
        (clone / "gpg.asc").unlink()
        shutil.copyfile(rogue_pub, clone / "gpg.asc")
        os.chmod(clone / "gpg.asc", 0o644)
        with LoopbackRepoServer(clone, test_keyring) as port:
            run_apt_negative_container(
                deb_img,
                deb_suite,
                port,
                keyring_asc,
                install_after_update=False,
                expected_diag_re=r"NO_PUBKEY|Missing key|is not signed|signature|OpenPGP|GPG|BADSIG|invalid|verification failed",
                case_label="Case 6: wrong-key APT",
            )
            run_dnf_negative_container(
                rpm_img,
                port,
                keyring_asc,
                install_after_makecache=False,
                expected_diag_re=r"NOKEY|Signing key not found|GPG|OpenPGP|signature|invalid|verification",
                case_label="Case 6: wrong-key DNF",
            )
    print("PASS negative #6: wrong-key signatures + rogue HTTP /gpg.asc rejected by both APT and DNF (zero packages installed)")

    # Case 7: Stripped InRelease + Release.gpg (APT) and stripped repomd.xml.asc (DNF)
    with tempfile.TemporaryDirectory(prefix="neg7-stripped-") as tmp:
        clone = pathlib.Path(tmp) / "repo"
        hardlink_clone(repo_dir, clone)
        sdir = clone / "apt" / "dists" / deb_suite
        (sdir / "InRelease").unlink()
        (sdir / "Release.gpg").unlink()
        (clone / "rpm" / "fedora" / rpm_ver / "x86_64" / "repodata" / "repomd.xml.asc").unlink()
        with LoopbackRepoServer(clone, test_keyring) as port:
            run_apt_negative_container(
                deb_img,
                deb_suite,
                port,
                keyring_asc,
                install_after_update=False,
                expected_diag_re=r"is not signed|not signed|signature|OpenPGP|GPG",
                case_label="Case 7: stripped APT signatures",
            )
            run_dnf_negative_container(
                rpm_img,
                port,
                keyring_asc,
                install_after_makecache=False,
                expected_diag_re=r"repomd\.xml\.asc|GPG|OpenPGP|signature|not signed",
                case_label="Case 7: stripped DNF repomd.xml.asc",
            )
    print("PASS negative #7: stripped signatures rejected by both APT and DNF without unsigned fallback (zero packages installed)")


def main() -> None:
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    here = pathlib.Path(sys.argv[1])
    raw_argv = sys.argv[2:]
    test_keyring = False
    filtered: list[str] = []
    for tok in raw_argv:
        if tok == "--test-keyring":
            test_keyring = True
        else:
            filtered.append(tok)

    parser = argparse.ArgumentParser(prog="repo-verify.sh")
    parser.add_argument("--repo-dir", required=True)
    parser.add_argument("--release-dir", required=True)
    parser.add_argument("--repo-sums-sha256", required=True)
    parser.add_argument("--release-assets-sums-sha256", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--data-version", required=True)
    parser.add_argument("--expected-keyring", required=True)
    parser.add_argument("--expected-primary-fpr", required=True)
    parser.add_argument("--skip-containers", action="store_true")
    args = parser.parse_args(filtered)

    ver_re = TEST_VERSION_RE if test_keyring else PROD_VERSION_RE
    if not ver_re.fullmatch(args.version):
        fail(f"invalid version {args.version!r} for test_keyring={test_keyring}")
    if not DATA_VERSION_RE.fullmatch(args.data_version):
        fail(f"invalid data-version {args.data_version!r}")

    distros = load_distros(here)
    repo_dir = pathlib.Path(args.repo_dir)
    release_dir = pathlib.Path(args.release_dir)
    keyring_asc = pathlib.Path(args.expected_keyring)

    verify_keyring_fpr(keyring_asc, args.expected_primary_fpr)
    verify_manifest(repo_dir, "repo-sums.sha256", args.repo_sums_sha256, test_keyring)
    release_files = verify_manifest(release_dir, "release-assets-sums.sha256", args.release_assets_sums_sha256, test_keyring)
    if len(release_files) != 18:
        fail(f"expected 18 release assets, found {len(release_files)}")

    if (repo_dir / "gpg.asc").read_bytes() != keyring_asc.read_bytes():
        fail("staged gpg.asc does not match expected keyring byte-for-byte")
    if (repo_dir / "release-version.txt").read_text(encoding="ascii") != f"{args.version}\n":
        fail("staged release-version.txt does not match expected version")

    with tempfile.TemporaryDirectory(prefix="repo-verify-db-") as db_tmp:
        db_p = pathlib.Path(db_tmp)
        gpgv_keyring = db_p / "pubring.gpg"
        dearmor = subprocess.run(
            ["gpg", "--batch", "--no-tty", "--dearmor", "--output", str(gpgv_keyring), str(keyring_asc)],
            capture_output=True,
            text=True,
            check=False,
        )
        if dearmor.returncode != 0:
            fail(f"gpg --dearmor failed: {dearmor.stderr.strip()}")

        rpmdb_dir = db_p / "rpmdb"
        rpmdb_dir.mkdir()
        subprocess.run(["rpm", "--dbpath", str(rpmdb_dir), "--initdb"], check=True, capture_output=True)
        subprocess.run(["rpm", "--dbpath", str(rpmdb_dir), "--import", str(keyring_asc)], check=True, capture_output=True)

        ref_data_deb = verify_apt_metadata(
            repo_dir, distros, args.version, args.data_version, keyring_asc, gpgv_keyring, args.expected_primary_fpr
        )
        ref_data_rpm = verify_dnf_metadata(
            repo_dir, distros, args.version, args.data_version, keyring_asc, gpgv_keyring, rpmdb_dir, args.expected_primary_fpr
        )
        verify_release_assets(
            repo_dir,
            release_dir,
            distros,
            args.version,
            args.data_version,
            ref_data_deb,
            ref_data_rpm,
            keyring_asc,
            gpgv_keyring,
            rpmdb_dir,
            args.expected_primary_fpr,
        )

    if not args.skip_containers:
        verify_positive_containers(repo_dir, distros, args.version, keyring_asc, test_keyring)
        verify_negative_tamper_tests(repo_dir, distros, args.data_version, keyring_asc, test_keyring)

    print(f"REPO VERIFY PASSED (version={args.version}, test_keyring={test_keyring}, containers={not args.skip_containers})")


if __name__ == "__main__":
    main()
PY
