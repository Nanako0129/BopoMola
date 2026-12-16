#!/bin/bash
# Pure-stdlib AWS SigV4 single-PUT publisher for Cloudflare R2 (LINUX-C9b; docs/spec/linux.md §9; SEC-01..04, SEC-08, SEC-09).
# Never enables `set -x`, never passes secrets in argv, and never logs R2 credentials.
#
# Upload ordering & interrupted paired-PUT recovery contract:
# - Phase 1 (immutable packages) and Phase 2 (immutable by-hash/{SHA256,SHA512} & repodata/<sha256>-* blobs)
#   use `If-None-Match: *` and `x-amz-checksum-sha256`; HTTP 412 is verified via `HEAD` (`x-amz-checksum-mode: ENABLED`)
#   and skips identical objects while aborting on any digest mismatch.
# - Phase 3 updates mutable `Packages{,.gz,.xz}`; Phase 4 updates mutable root pointers (`gpg.asc`,
#   `Release` / `Release.gpg` / `InRelease`, `repomd.xml.asc` / `repomd.xml`), and writes `release-version.txt` LAST.
# - APT clients use single-object clearsigned `InRelease` + `Acquire-By-Hash: yes` as their atomic swap point.
# - DNF (`repomd.xml.asc` + `repomd.xml`) and legacy APT (`Release` + `Release.gpg`) are two-object pairs on
#   plain S3/R2 object storage (no multi-key transaction). If a network/5xx failure interrupts between the two
#   paired PUTs, this script exits non-zero BEFORE Phase 4 updates `release-version.txt`.
# - Recovery is an idempotent re-run of `publish-linux-repo` with the exact same `linux-repo-signed` artifact:
#   Phase 1/2 skip identical immutable objects via `If-None-Match: *` + `412` SHA-256 verification, Phase 3/4
#   finish both objects of every mutable pair, and `release-version.txt` advances only after every pair succeeds.
set -euo pipefail
exec python3 -I - "$@" <<'PY'
import argparse
import base64
import datetime
import hashlib
import hmac
import http.client
import http.server
import os
import pathlib
import re
import socketserver
import ssl
import stat
import sys
import tempfile
import threading
import time
import urllib.parse


ACCOUNT_ID_RE = re.compile(r"^[0-9a-f]{32}$")
BUCKET_RE = re.compile(r"^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$")
SEMVER_RE = re.compile(r"^([0-9]+)\.([0-9]+)\.([0-9]+)$")
KEY_RE = re.compile(r"^[A-Za-z0-9._/-]+$")
ACCESS_KEY_RE = re.compile(r"^[!-~]+$")

IMMUTABLE_CC = "public, max-age=31536000, immutable"
MUTABLE_CC = "no-cache, no-store, must-revalidate"

PHASE1_RE = re.compile(
    r"^(?:apt/pool/[A-Za-z0-9._/-]+|rpm/fedora/[0-9]+/(?:x86_64|aarch64)/packages/[A-Za-z0-9._/-]+)$"
)
PHASE2_RE = re.compile(
    r"^(?:apt/dists/[a-z0-9-]+/main/binary-(?:amd64|arm64)/by-hash/(?:SHA256/[0-9a-f]{64}|SHA512/[0-9a-f]{128})"
    r"|rpm/fedora/[0-9]+/(?:x86_64|aarch64)/repodata/[0-9a-f]{64}-[A-Za-z0-9._-]+)$"
)
PHASE3_RE = re.compile(
    r"^apt/dists/[a-z0-9-]+/main/binary-(?:amd64|arm64)/Packages(?:\.gz|\.xz)?$"
)
APT_ROOT_RE = re.compile(r"^apt/dists/([a-z0-9-]+)/(Release|Release\.gpg|InRelease)$")
RPM_ROOT_RE = re.compile(r"^rpm/fedora/([0-9]+)/(x86_64|aarch64)/repodata/(repomd\.xml(?:\.asc)?)$")


class PublishError(RuntimeError):
    pass


def parse_semver(text: str, label: str) -> tuple[int, int, int]:
    m = SEMVER_RE.fullmatch(text)
    if not m:
        raise PublishError(f"invalid SemVer for {label}: {text!r}")
    return int(m.group(1)), int(m.group(2)), int(m.group(3))


def validate_key(rel: str) -> None:
    if not rel or rel.startswith("/") or rel.endswith("/") or "//" in rel:
        raise PublishError(f"disallowed object key: {rel!r}")
    if any(seg in ("", ".", "..") for seg in rel.split("/")):
        raise PublishError(f"traversal segment in object key: {rel!r}")
    if not KEY_RE.fullmatch(rel):
        raise PublishError(f"object key violates strict production allowlist: {rel!r}")


def sha256_file_hex_and_b64(path: pathlib.Path) -> tuple[str, str, int]:
    h = hashlib.sha256()
    size = 0
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
            size += len(chunk)
    raw = h.digest()
    return raw.hex(), base64.b64encode(raw).decode("ascii"), size


def content_type_for(key: str) -> str:
    if key.endswith(".asc") or key.endswith(".gpg") or key.endswith(".txt") or key.endswith("/Release") or key.endswith("/InRelease") or key.endswith("/Packages"):
        return "text/plain; charset=utf-8"
    if key.endswith(".xml"):
        return "application/xml"
    if key.endswith(".gz"):
        return "application/gzip"
    if key.endswith(".xz"):
        return "application/x-xz"
    if key.endswith(".deb"):
        return "application/vnd.debian.binary-package"
    if key.endswith(".rpm"):
        return "application/x-rpm"
    return "application/octet-stream"


def walk_repo_files(repo_dir: pathlib.Path) -> list[str]:
    if not repo_dir.exists() or repo_dir.is_symlink() or not repo_dir.is_dir():
        raise PublishError(f"repo directory missing, not a directory, or symlink: {repo_dir}")
    files: list[str] = []
    for cur, dirnames, filenames in os.walk(repo_dir, followlinks=False):
        dirnames.sort()
        filenames.sort()
        cur_p = pathlib.Path(cur)
        for d in dirnames:
            dp = cur_p / d
            st = os.lstat(dp)
            if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
                raise PublishError(f"symlink or non-directory forbidden: {dp}")
            validate_key(dp.relative_to(repo_dir).as_posix())
        for f in filenames:
            fp = cur_p / f
            st = os.lstat(fp)
            if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
                raise PublishError(f"symlink or non-regular file forbidden: {fp}")
            rel = fp.relative_to(repo_dir).as_posix()
            if rel == "repo-sums.sha256":
                continue
            validate_key(rel)
            files.append(rel)
    files.sort()
    return files


def classify_phases(files: list[str]) -> tuple[list[str], list[str], list[str], list[str]]:
    p1: list[str] = []
    p2: list[str] = []
    p3: list[str] = []
    apt_roots: dict[str, dict[str, str]] = {}
    rpm_roots: dict[tuple[str, str], dict[str, str]] = {}
    has_gpg = False
    has_ver = False

    for k in files:
        if k == "gpg.asc":
            has_gpg = True
        elif k == "release-version.txt":
            has_ver = True
        elif PHASE1_RE.fullmatch(k):
            p1.append(k)
        elif PHASE2_RE.fullmatch(k):
            p2.append(k)
        elif PHASE3_RE.fullmatch(k):
            p3.append(k)
        else:
            am = APT_ROOT_RE.fullmatch(k)
            if am:
                apt_roots.setdefault(am.group(1), {})[am.group(2)] = k
                continue
            rm = RPM_ROOT_RE.fullmatch(k)
            if rm:
                rpm_roots.setdefault((rm.group(1), rm.group(2)), {})[rm.group(3)] = k
                continue
            raise PublishError(f"unclassified file in repo staging directory (refusing to publish): {k!r}")

    if not has_gpg or not has_ver:
        raise PublishError("repo staging directory missing gpg.asc or release-version.txt")

    p4: list[str] = ["gpg.asc"]
    for suite in sorted(apt_roots.keys()):
        d = apt_roots[suite]
        for fname in ("Release", "Release.gpg", "InRelease"):
            if fname not in d:
                raise PublishError(f"APT suite {suite} missing required root file {fname}")
            p4.append(d[fname])
    for key_pair in sorted(rpm_roots.keys()):
        d = rpm_roots[key_pair]
        for fname in ("repomd.xml.asc", "repomd.xml"):
            if fname not in d:
                raise PublishError(f"Fedora repo {key_pair} missing required root file {fname}")
            p4.append(d[fname])
    p4.append("release-version.txt")

    p1.sort()
    p2.sort()
    p3.sort()
    return p1, p2, p3, p4


def parse_noble_engine_version(packages_bytes: bytes) -> tuple[int, int, int]:
    try:
        text = packages_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise PublishError("live noble Packages is not valid UTF-8") from exc
    stanzas = [s.strip() for s in text.split("\n\n") if s.strip()]
    found: list[str] = []
    for st in stanzas:
        pkg = ""
        ver = ""
        for line in st.splitlines():
            if line.startswith("Package:"):
                pkg = line.split(":", 1)[1].strip()
            elif line.startswith("Version:"):
                ver = line.split(":", 1)[1].strip()
        if pkg == "bopomola-engine":
            found.append(ver)
    if len(found) != 1 or not found[0]:
        raise PublishError(f"live noble Packages must contain exactly 1 bopomola-engine stanza (found {len(found)})")
    return parse_semver(found[0], "live noble Packages bopomola-engine Version")


class R2Client:
    def __init__(
        self,
        account_id: str,
        bucket: str,
        access_key: str,
        secret_key: str,
        *,
        self_test_host: str | None = None,
        self_test_port: int | None = None,
    ) -> None:
        if not ACCOUNT_ID_RE.fullmatch(account_id):
            raise PublishError("R2_ACCOUNT_ID must be 32 lowercase hex characters")
        if not BUCKET_RE.fullmatch(bucket):
            raise PublishError("R2_BUCKET violates S3 bucket naming allowlist")
        if not access_key or not ACCESS_KEY_RE.fullmatch(access_key):
            raise PublishError("R2_ACCESS_KEY_ID is empty or contains invalid characters")
        if not secret_key or "\n" in secret_key or "\r" in secret_key or "\x00" in secret_key:
            raise PublishError("R2_SECRET_ACCESS_KEY is empty or contains CR/LF/NUL")

        self.bucket = bucket
        self.access_key = access_key
        self._secret_key = secret_key
        self.region = "auto"
        self.service = "s3"

        if self_test_host is not None:
            if self_test_host != "127.0.0.1" or not isinstance(self_test_port, int):
                raise PublishError("non-R2 endpoint is strictly restricted to 127.0.0.1 in --self-test")
            self.use_tls = False
            self.host = self_test_host
            self.port = self_test_port
            self.host_header = f"{self_test_host}:{self_test_port}"
            self.ssl_ctx = None
        else:
            self.use_tls = True
            self.host = f"{account_id}.r2.cloudflarestorage.com"
            self.port = 443
            self.host_header = self.host
            ctx = ssl.create_default_context()
            ctx.minimum_version = ssl.TLSVersion.TLSv1_2
            self.ssl_ctx = ctx

    def _sigv4_headers(
        self,
        method: str,
        canonical_uri: str,
        payload_sha256: str,
        extra_headers: dict[str, str],
    ) -> dict[str, str]:
        now = datetime.datetime.now(datetime.timezone.utc)
        amz_date = now.strftime("%Y%m%dT%H%M%SZ")
        date_stamp = now.strftime("%Y%m%d")

        headers_lower: dict[str, str] = {
            "host": self.host_header,
            "x-amz-content-sha256": payload_sha256,
            "x-amz-date": amz_date,
        }
        for k, v in extra_headers.items():
            headers_lower[k.lower()] = v.strip()

        signed_keys = sorted(headers_lower.keys())
        canonical_headers = "".join(f"{k}:{headers_lower[k]}\n" for k in signed_keys)
        signed_headers = ";".join(signed_keys)
        canonical_request = "\n".join(
            [method, canonical_uri, "", canonical_headers, signed_headers, payload_sha256]
        )

        scope = f"{date_stamp}/{self.region}/{self.service}/aws4_request"
        string_to_sign = "\n".join(
            [
                "AWS4-HMAC-SHA256",
                amz_date,
                scope,
                hashlib.sha256(canonical_request.encode("utf-8")).hexdigest(),
            ]
        )

        def _hmac(key: bytes, msg: str) -> bytes:
            return hmac.new(key, msg.encode("utf-8"), hashlib.sha256).digest()

        k_date = _hmac(f"AWS4{self._secret_key}".encode("utf-8"), date_stamp)
        k_region = _hmac(k_date, self.region)
        k_service = _hmac(k_region, self.service)
        k_signing = _hmac(k_service, "aws4_request")
        signature = hmac.new(k_signing, string_to_sign.encode("utf-8"), hashlib.sha256).hexdigest()

        auth = (
            f"AWS4-HMAC-SHA256 Credential={self.access_key}/{scope}, "
            f"SignedHeaders={signed_headers}, Signature={signature}"
        )
        out = {
            "Host": self.host_header,
            "x-amz-content-sha256": payload_sha256,
            "x-amz-date": amz_date,
            "Authorization": auth,
        }
        out.update(extra_headers)
        return out

    def _connect(self) -> http.client.HTTPConnection:
        if self.use_tls:
            return http.client.HTTPSConnection(self.host, self.port, timeout=120, context=self.ssl_ctx)
        return http.client.HTTPConnection(self.host, self.port, timeout=30)

    def _uri(self, key: str) -> str:
        validate_key(key)
        return f"/{self.bucket}/{urllib.parse.quote(key, safe='/')}"

    def _request_once(
        self,
        method: str,
        key: str,
        extra_headers: dict[str, str],
        payload_sha256: str,
        body_path: pathlib.Path | None = None,
    ) -> tuple[int, dict[str, str], bytes]:
        uri = self._uri(key)
        hdrs = self._sigv4_headers(method, uri, payload_sha256, extra_headers)
        conn = self._connect()
        try:
            if body_path is not None:
                with body_path.open("rb") as fh:
                    conn.request(method, uri, body=fh, headers=hdrs)
                    resp = conn.getresponse()
                    data = resp.read()
            else:
                conn.request(method, uri, body=b"", headers=hdrs)
                resp = conn.getresponse()
                data = resp.read()
            resp_hdrs = {k.lower(): v for k, v in resp.getheaders()}
            return resp.status, resp_hdrs, data
        finally:
            conn.close()

    def _request_retry(
        self,
        method: str,
        key: str,
        extra_headers: dict[str, str],
        payload_sha256: str,
        body_path: pathlib.Path | None = None,
    ) -> tuple[int, dict[str, str], bytes]:
        last_exc: Exception | None = None
        for attempt in range(3):
            try:
                status, hdrs, data = self._request_once(method, key, extra_headers, payload_sha256, body_path)
                if status >= 500 and attempt < 2:
                    time.sleep(0.5 * (attempt + 1))
                    continue
                return status, hdrs, data
            except (OSError, http.client.HTTPException) as exc:
                last_exc = exc
                if attempt < 2:
                    time.sleep(0.5 * (attempt + 1))
                    continue
                raise PublishError(f"{method} {key} network error: {exc}") from exc
        raise PublishError(f"{method} {key} failed after retries: {last_exc}")

    def get_object(self, key: str) -> tuple[int, dict[str, str], bytes]:
        empty_sha = hashlib.sha256(b"").hexdigest()
        return self._request_retry("GET", key, {}, empty_sha)

    def head_object_checksum(self, key: str) -> tuple[int, dict[str, str]]:
        empty_sha = hashlib.sha256(b"").hexdigest()
        status, hdrs, _ = self._request_retry("HEAD", key, {"x-amz-checksum-mode": "ENABLED"}, empty_sha)
        return status, hdrs

    def put_file(
        self,
        key: str,
        local_path: pathlib.Path,
        *,
        cache_control: str,
        if_none_match: bool,
    ) -> str:
        hex_sha, b64_sha, size = sha256_file_hex_and_b64(local_path)
        hdrs = {
            "Content-Length": str(size),
            "Content-Type": content_type_for(key),
            "Cache-Control": cache_control,
            "x-amz-checksum-sha256": b64_sha,
        }
        if if_none_match:
            hdrs["If-None-Match"] = "*"

        status, _, body = self._request_retry("PUT", key, hdrs, hex_sha, body_path=local_path)
        if status in (200, 201, 204):
            return "uploaded"
        if status == 412 and if_none_match:
            h_status, h_hdrs = self.head_object_checksum(key)
            if h_status != 200:
                raise PublishError(f"412 on {key} followed by HEAD status {h_status}")
            remote_b64 = h_hdrs.get("x-amz-checksum-sha256", "").strip()
            if not remote_b64:
                raise PublishError(f"412 on {key} but remote HEAD omitted x-amz-checksum-sha256")
            if remote_b64 != b64_sha:
                raise PublishError(
                    f"immutable object collision/tamper on {key}: remote sha256={remote_b64} != local {b64_sha}"
                )
            return "skipped-match"
        raise PublishError(f"PUT {key} failed with HTTP {status}: {body[:200]!r}")


def publish_repo(
    client: R2Client,
    repo_dir: pathlib.Path,
    version: str,
    expected_keyring: pathlib.Path,
    *,
    allow_gpg_rotation: bool = False,
) -> int:
    new_ver = parse_semver(version, "target version")
    if version == "0.0.0":
        raise PublishError("refusing to publish dry-run version 0.0.0 to R2")

    if not expected_keyring.exists() or expected_keyring.is_symlink() or not expected_keyring.is_file():
        raise PublishError(f"expected keyring missing or not regular: {expected_keyring}")

    files = walk_repo_files(repo_dir)
    p1, p2, p3, p4 = classify_phases(files)

    staged_gpg = repo_dir / "gpg.asc"
    if staged_gpg.read_bytes() != expected_keyring.read_bytes():
        raise PublishError("staged gpg.asc does not match committed expected keyring byte-for-byte")
    if (repo_dir / "release-version.txt").read_text(encoding="ascii") != f"{version}\n":
        raise PublishError("staged release-version.txt does not match --version")

    # Pre-flight /gpg.asc immutability guard (SEC-02) before ANY upload.
    g_status, _, g_body = client.get_object("gpg.asc")
    if g_status == 200:
        if g_body != staged_gpg.read_bytes() and not allow_gpg_rotation:
            raise PublishError("live /gpg.asc differs from committed keyring; pass --allow-gpg-rotation explicitly for planned key rotation")
    elif g_status != 404:
        raise PublishError(f"unexpected HTTP {g_status} reading live /gpg.asc")

    # Single deterministic SemVer monotonicity check (SEC-04): live = max(release-version.txt, live noble Packages).
    observed_versions: list[tuple[int, int, int]] = []

    rv_status, _, rv_body = client.get_object("release-version.txt")
    if rv_status == 200:
        rv_text = rv_body.decode("ascii", errors="strict").strip()
        observed_versions.append(parse_semver(rv_text, "live release-version.txt"))
    elif rv_status != 404:
        raise PublishError(f"unexpected HTTP {rv_status} reading live release-version.txt")

    np_status, _, np_body = client.get_object("apt/dists/noble/main/binary-amd64/Packages")
    if np_status == 200:
        observed_versions.append(parse_noble_engine_version(np_body))
    elif np_status != 404:
        raise PublishError(f"unexpected HTTP {np_status} reading live apt/dists/noble/main/binary-amd64/Packages")

    live_ver = max(observed_versions) if observed_versions else None
    if live_ver is not None and new_ver < live_ver:
        live_str = ".".join(str(x) for x in live_ver)
        print(f"skipping live R2 repo update: target {version} < live {live_str} (GitHub Release retains maintenance assets)")
        print("PUBLISHED=0")
        return 0

    # Strict 4-phase ordered upload
    for k in p1:
        res = client.put_file(k, repo_dir / k, cache_control=IMMUTABLE_CC, if_none_match=True)
        print(f"[phase1] {k}: {res}")
    for k in p2:
        res = client.put_file(k, repo_dir / k, cache_control=IMMUTABLE_CC, if_none_match=True)
        print(f"[phase2] {k}: {res}")
    for k in p3:
        res = client.put_file(k, repo_dir / k, cache_control=MUTABLE_CC, if_none_match=False)
        print(f"[phase3] {k}: {res}")
    for k in p4:
        inm = (k == "gpg.asc") and (not allow_gpg_rotation)
        res = client.put_file(k, repo_dir / k, cache_control=MUTABLE_CC, if_none_match=inm)
        print(f"[phase4] {k}: {res}")

    print("PUBLISHED=1")
    return 1


# ---- Self-test against local 127.0.0.1 Python mock S3 HTTP server ----

def make_synthetic_repo(root: pathlib.Path, version: str, data_ver: str, data_payload: bytes, gpg_bytes: bytes) -> None:
    if root.exists():
        import shutil
        shutil.rmtree(root)
    root.mkdir(parents=True)

    def w(rel: str, b: bytes) -> None:
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(b)

    data_deb_sha = hashlib.sha256(data_payload).hexdigest()
    data_rpm_bytes = b"rpm-" + data_payload
    data_rpm_sha = hashlib.sha256(data_rpm_bytes).hexdigest()

    w(f"apt/pool/main/b/bopomola-data/{data_deb_sha[:16]}/bopomola-data_{data_ver}_all.deb", data_payload)
    w(f"apt/pool/noble/main/b/bopomola/bopomola-engine_{version}_amd64.deb", f"eng-{version}".encode())
    pkgs = (
        f"Package: bopomola-engine\nVersion: {version}\nArchitecture: amd64\n"
        f"Filename: pool/noble/main/b/bopomola/bopomola-engine_{version}_amd64.deb\n"
        f"Size: {len(version) + 4}\n\n"
    ).encode()
    p_sha256 = hashlib.sha256(pkgs).hexdigest()
    p_sha512 = hashlib.sha512(pkgs).hexdigest()
    w("apt/dists/noble/main/binary-amd64/Packages", pkgs)
    w("apt/dists/noble/main/binary-amd64/Packages.gz", b"gz-" + pkgs)
    w("apt/dists/noble/main/binary-amd64/Packages.xz", b"xz-" + pkgs)
    w(f"apt/dists/noble/main/binary-amd64/by-hash/SHA256/{p_sha256}", pkgs)
    w(f"apt/dists/noble/main/binary-amd64/by-hash/SHA512/{p_sha512}", pkgs)
    w("apt/dists/noble/Release", f"Suite: noble\nVersion: {version}\n".encode())
    w("apt/dists/noble/Release.gpg", b"sig-release-gpg")
    w("apt/dists/noble/InRelease", f"clearsigned-{version}".encode())

    w(f"rpm/fedora/45/x86_64/packages/{data_rpm_sha[:16]}/bopomola-data-{data_ver}-1.noarch.rpm", data_rpm_bytes)
    w(f"rpm/fedora/45/x86_64/packages/bopomola-engine-{version}-1.x86_64.rpm", f"rpm-eng-{version}".encode())
    prim = f"primary-{version}".encode()
    prim_sha = hashlib.sha256(prim).hexdigest()
    w(f"rpm/fedora/45/x86_64/repodata/{prim_sha}-primary.xml.zst", prim)
    w("rpm/fedora/45/x86_64/repodata/repomd.xml", f"<repomd>{version}</repomd>".encode())
    w("rpm/fedora/45/x86_64/repodata/repomd.xml.asc", f"sig-repomd-{version}".encode())

    w("gpg.asc", gpg_bytes)
    w("release-version.txt", f"{version}\n".encode())
    w("repo-sums.sha256", b"ignored-ci-manifest\n")


def run_self_test() -> None:
    store: dict[str, dict] = {}
    put_log: list[dict] = []
    fault_500_keys: set[str] = set()
    bucket = "bopomola-pkg"
    acct = "0123456789abcdef0123456789abcdef"

    class MockS3Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            return

        def _key(self) -> str | None:
            prefix = f"/{bucket}/"
            if not self.path.startswith(prefix):
                return None
            return urllib.parse.unquote(self.path[len(prefix) :])

        def _check_auth(self) -> bool:
            auth = self.headers.get("Authorization", "")
            return auth.startswith("AWS4-HMAC-SHA256 Credential=") and "auto/s3/aws4_request" in auth

        def do_GET(self) -> None:
            if not self._check_auth():
                self.send_response(403)
                self.end_headers()
                return
            key = self._key()
            if key is None or key not in store:
                self.send_response(404)
                self.end_headers()
                return
            obj = store[key]
            self.send_response(200)
            self.send_header("Content-Length", str(len(obj["body"])))
            self.send_header("Cache-Control", obj["cc"])
            self.end_headers()
            self.wfile.write(obj["body"])

        def do_HEAD(self) -> None:
            if not self._check_auth():
                self.send_response(403)
                self.end_headers()
                return
            key = self._key()
            if key is None or key not in store:
                self.send_response(404)
                self.end_headers()
                return
            obj = store[key]
            self.send_response(200)
            self.send_header("Content-Length", str(len(obj["body"])))
            if self.headers.get("x-amz-checksum-mode", "").upper() == "ENABLED":
                self.send_header("x-amz-checksum-sha256", obj["sha256_b64"])
            self.end_headers()

        def do_PUT(self) -> None:
            if not self._check_auth():
                self.send_response(403)
                self.end_headers()
                return
            key = self._key()
            if key is None:
                self.send_response(400)
                self.end_headers()
                return
            length = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(length)
            b64_sha = self.headers.get("x-amz-checksum-sha256", "")
            calc_b64 = base64.b64encode(hashlib.sha256(body).digest()).decode("ascii")
            if b64_sha != calc_b64:
                self.send_response(400)
                self.end_headers()
                self.wfile.write(b"checksum mismatch")
                return
            inm = self.headers.get("If-None-Match", "")
            cc = self.headers.get("Cache-Control", "")
            if key in fault_500_keys:
                self.send_response(500)
                self.end_headers()
                self.wfile.write(b"injected transient 500")
                return
            put_log.append({"key": key, "inm": inm, "cc": cc, "sha256_b64": b64_sha})
            if inm == "*" and key in store:
                self.send_response(412)
                self.end_headers()
                return
            store[key] = {"body": body, "cc": cc, "sha256_b64": b64_sha}
            self.send_response(200)
            self.end_headers()

    class MockServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
        daemon_threads = True
        allow_reuse_address = True

    srv = MockServer(("127.0.0.1", 0), MockS3Handler)
    port = srv.server_address[1]
    th = threading.Thread(target=srv.serve_forever, daemon=True)
    th.start()

    try:
        client = R2Client(acct, bucket, "testaccesskey", "testsecretkey", self_test_host="127.0.0.1", self_test_port=port)
        with tempfile.TemporaryDirectory(prefix="r2-selftest-") as tmp:
            tp = pathlib.Path(tmp)
            gpg1 = b"-----BEGIN PGP PUBLIC KEY BLOCK-----\nKEY-ONE\n-----END PGP PUBLIC KEY BLOCK-----\n"
            gpg2 = b"-----BEGIN PGP PUBLIC KEY BLOCK-----\nKEY-TWO\n-----END PGP PUBLIC KEY BLOCK-----\n"
            kr1 = tp / "keyring1.asc"
            kr2 = tp / "keyring2.asc"
            kr1.write_bytes(gpg1)
            kr2.write_bytes(gpg2)

            # 1. Empty bucket initial publish 1.3.0 + strict 4-phase order + Cache-Control + If-None-Match
            r130 = tp / "repo-1.3.0"
            make_synthetic_repo(r130, "1.3.0", "2026.12.17", b"data-build-130", gpg1)
            put_log.clear()
            pub = publish_repo(client, r130, "1.3.0", kr1)
            assert pub == 1, "initial publish must emit 1"
            assert "repo-sums.sha256" not in store, "CI manifest must not upload to R2"
            keys_order = [e["key"] for e in put_log]
            idx_pool = max(i for i, k in enumerate(keys_order) if k.startswith("apt/pool/") or "/packages/" in k)
            idx_byhash = max(i for i, k in enumerate(keys_order) if "/by-hash/" in k or ("/repodata/" in k and not k.endswith(("repomd.xml", "repomd.xml.asc"))))
            idx_pkgs = max(i for i, k in enumerate(keys_order) if "/Packages" in k)
            idx_gpg = keys_order.index("gpg.asc")
            idx_rel = keys_order.index("apt/dists/noble/Release")
            idx_relgpg = keys_order.index("apt/dists/noble/Release.gpg")
            idx_inrel = keys_order.index("apt/dists/noble/InRelease")
            idx_rmd_asc = keys_order.index("rpm/fedora/45/x86_64/repodata/repomd.xml.asc")
            idx_rmd = keys_order.index("rpm/fedora/45/x86_64/repodata/repomd.xml")
            idx_ver = keys_order.index("release-version.txt")
            assert idx_pool < idx_byhash < idx_pkgs < idx_gpg < idx_rel < idx_relgpg < idx_inrel < idx_rmd_asc < idx_rmd < idx_ver, f"bad upload order: {keys_order}"
            assert idx_ver == len(keys_order) - 1, "release-version.txt must be last"
            for e in put_log:
                if PHASE1_RE.fullmatch(e["key"]) or PHASE2_RE.fullmatch(e["key"]):
                    assert e["cc"] == IMMUTABLE_CC and e["inm"] == "*", f"immutable header mismatch: {e}"
                else:
                    assert e["cc"] == MUTABLE_CC, f"mutable header mismatch: {e}"
                    if e["key"] == "gpg.asc":
                        assert e["inm"] == "*", "gpg.asc must use If-None-Match: *"

            # 2. Point release 1.3.1 with UNCHANGED data-version 2026.12.17 but new bytes (SEC-01)
            r131 = tp / "repo-1.3.1"
            make_synthetic_repo(r131, "1.3.1", "2026.12.17", b"data-build-131-new-sde", gpg1)
            old_pool_keys = {k for k in store if "bopomola-data" in k}
            put_log.clear()
            assert publish_repo(client, r131, "1.3.1", kr1) == 1
            new_pool_keys = {k for k in store if "bopomola-data" in k}
            assert old_pool_keys.issubset(new_pool_keys) and len(new_pool_keys) == len(old_pool_keys) + 2, "old data blobs must be retained and new ones landed at distinct <sha256-16>/"

            # 3. Idempotent rerun 1.3.1 -> 412 HEAD checksum match skips cleanly
            put_log.clear()
            assert publish_repo(client, r131, "1.3.1", kr1) == 1

            # 4. 412 checksum mismatch abort (SEC-09)
            sample_imm = "apt/pool/noble/main/b/bopomola/bopomola-engine_1.3.1_amd64.deb"
            orig_sha = store[sample_imm]["sha256_b64"]
            store[sample_imm]["sha256_b64"] = base64.b64encode(b"\x00" * 32).decode("ascii")
            try:
                publish_repo(client, r131, "1.3.1", kr1)
                raise AssertionError("expected 412 checksum mismatch to fail")
            except PublishError as exc:
                assert "collision/tamper" in str(exc)
            finally:
                store[sample_imm]["sha256_b64"] = orig_sha

            # 5. Mid-Phase-4 crash recovery (SEC-04): Packages already at 1.4.0 while release-version.txt still 1.3.1
            r140 = tp / "repo-1.4.0"
            make_synthetic_repo(r140, "1.4.0", "2026.12.17", b"data-build-140", gpg1)
            store["apt/dists/noble/main/binary-amd64/Packages"]["body"] = (r140 / "apt/dists/noble/main/binary-amd64/Packages").read_bytes()
            # 5a. Older 1.3.2 < max(1.3.1, 1.4.0) MUST be refused with PUBLISHED=0 and zero PUTs
            r132 = tp / "repo-1.3.2"
            make_synthetic_repo(r132, "1.3.2", "2026.12.17", b"data-build-132", gpg1)
            put_log.clear()
            assert publish_repo(client, r132, "1.3.2", kr1) == 0
            assert len(put_log) == 0, "downgrade refusal must issue zero PUTs"
            # 5b. Crash-recovery rerun of 1.4.0 == max(1.3.1, 1.4.0) MUST succeed and advance release-version.txt
            put_log.clear()
            assert publish_repo(client, r140, "1.4.0", kr1) == 1
            assert store["release-version.txt"]["body"] == b"1.4.0\n"

            # 6. Normal downgrade refusal 1.4.0 -> 1.3.1
            put_log.clear()
            assert publish_repo(client, r131, "1.3.1", kr1) == 0
            assert len(put_log) == 0

            # 7. /gpg.asc mismatch refusal (SEC-02), and explicit --allow-gpg-rotation opt-in
            r141 = tp / "repo-1.4.1"
            make_synthetic_repo(r141, "1.4.1", "2026.12.17", b"data-build-141", gpg2)
            put_log.clear()
            try:
                publish_repo(client, r141, "1.4.1", kr2, allow_gpg_rotation=False)
                raise AssertionError("expected /gpg.asc mismatch refusal")
            except PublishError as exc:
                assert "allow-gpg-rotation" in str(exc)
            assert len(put_log) == 0, "/gpg.asc preflight refusal must issue zero PUTs"
            assert publish_repo(client, r141, "1.4.1", kr2, allow_gpg_rotation=True) == 1
            assert store["gpg.asc"]["body"] == gpg2

            # 8. 0.0.0 dry-run refusal (SEC-08)
            r000 = tp / "repo-0.0.0"
            make_synthetic_repo(r000, "0.0.0", "2026.12.17", b"data-000", gpg2)
            try:
                publish_repo(client, r000, "0.0.0", kr2)
                raise AssertionError("expected 0.0.0 refusal")
            except PublishError as exc:
                assert "0.0.0" in str(exc)

            # 9. Malformed R2_ACCOUNT_ID / R2_BUCKET / `~` / traversal rejection (SEC-09)
            for bad_acct in ("not-hex", "0123", "0123456789abcdef0123456789abcdef.evil.com"):
                try:
                    R2Client(bad_acct, bucket, "ak", "sk")
                    raise AssertionError(f"expected account rejection for {bad_acct}")
                except PublishError:
                    pass
            for bad_bkt in ("UPPER", "-bad", "bad/slash", "a"):
                try:
                    R2Client(acct, bad_bkt, "ak", "sk")
                    raise AssertionError(f"expected bucket rejection for {bad_bkt}")
                except PublishError:
                    pass
            for bad_key in ("apt/pool/pkg_0~git1.deb", "../escape", "apt//double", "/leading"):
                try:
                    validate_key(bad_key)
                    raise AssertionError(f"expected key rejection for {bad_key}")
                except PublishError:
                    pass

            # 10. Interrupted paired PUT between repomd.xml.asc and repomd.xml -> fail before release-version.txt + idempotent rerun recovery
            r142 = tp / "repo-1.4.2"
            make_synthetic_repo(r142, "1.4.2", "2026.12.17", b"data-build-142", gpg2)
            rmd_key = "rpm/fedora/45/x86_64/repodata/repomd.xml"
            rmd_asc_key = "rpm/fedora/45/x86_64/repodata/repomd.xml.asc"
            fault_500_keys.add(rmd_key)
            put_log.clear()
            try:
                publish_repo(client, r142, "1.4.2", kr2)
                raise AssertionError("expected injected 500 on repomd.xml to fail publish")
            except PublishError as exc:
                assert "HTTP 500" in str(exc), f"unexpected error: {exc}"
            finally:
                fault_500_keys.discard(rmd_key)
            assert store[rmd_asc_key]["body"] == b"sig-repomd-1.4.2", "repomd.xml.asc should have uploaded before repomd.xml fault"
            assert store[rmd_key]["body"] == b"<repomd>1.4.1</repomd>", "repomd.xml must remain at 1.4.1 after injected 500"
            assert store["release-version.txt"]["body"] == b"1.4.1\n", "release-version.txt must not advance on interrupted paired PUT"

            put_log.clear()
            assert publish_repo(client, r142, "1.4.2", kr2) == 1, "idempotent rerun after fault clears must emit PUBLISHED=1"
            assert store[rmd_asc_key]["body"] == b"sig-repomd-1.4.2", "repomd.xml.asc must be updated to 1.4.2 after recovery"
            assert store[rmd_key]["body"] == b"<repomd>1.4.2</repomd>", "repomd.xml must be updated to 1.4.2 after recovery"
            assert store["release-version.txt"]["body"] == b"1.4.2\n", "release-version.txt must advance to 1.4.2 after recovery"
    finally:
        srv.shutdown()
        srv.server_close()
        th.join(timeout=5)
    print("SELF-TEST PASSED: all 10 R2 publish scenarios verified cleanly")


def main() -> None:
    parser = argparse.ArgumentParser(prog="repo-publish-r2.sh")
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--repo-dir", default="")
    parser.add_argument("--version", default="")
    parser.add_argument("--expected-keyring", default="")
    parser.add_argument("--allow-gpg-rotation", action="store_true")
    parser.add_argument("--github-output", default="")
    args = parser.parse_args()

    try:
        if args.self_test:
            run_self_test()
            return

        if not args.repo_dir or not args.version or not args.expected_keyring:
            raise PublishError("--repo-dir, --version, and --expected-keyring are required")

        account_id = os.environ.pop("R2_ACCOUNT_ID", "").strip()
        bucket = os.environ.pop("R2_BUCKET", "").strip()
        access_key = os.environ.pop("R2_ACCESS_KEY_ID", "").strip()
        secret_key = os.environ.pop("R2_SECRET_ACCESS_KEY", "")

        client = R2Client(account_id, bucket, access_key, secret_key)
        published = publish_repo(
            client,
            pathlib.Path(args.repo_dir),
            args.version,
            pathlib.Path(args.expected_keyring),
            allow_gpg_rotation=args.allow_gpg_rotation,
        )
        if args.github_output:
            with open(args.github_output, "a", encoding="ascii") as fh:
                fh.write(f"published={published}\n")
    except PublishError as exc:
        sys.stderr.write(f"error: {exc}\n")
        sys.exit(1)


if __name__ == "__main__":
    main()
PY
