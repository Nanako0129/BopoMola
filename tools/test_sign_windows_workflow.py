"""Offline static and YAML security regression suite for the Windows Authenticode
code-signing pipeline (WIN-CODESIGN-1, SEC-01 through SEC-11).
"""

import base64
import hashlib
import json
import os
import pathlib
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
RELEASE_YML_PATH = REPO_ROOT / ".github" / "workflows" / "release.yml"
CI_YML_PATH = REPO_ROOT / ".github" / "workflows" / "ci.yml"
SIGN_PS1_PATH = REPO_ROOT / "scripts" / "windows" / "sign-windows.ps1"
TEST_SIGN_PS1_PATH = REPO_ROOT / "scripts" / "windows" / "test-sign-windows.ps1"
LAUNCHER_JAVA_PATH = REPO_ROOT / "scripts" / "windows" / "JsignNameLauncher.java"
UPDATER_RS_PATH = REPO_ROOT / "windows" / "settings" / "src" / "updater.rs"
CI_CHANGES_PATH = REPO_ROOT / "scripts" / "ci-changes.sh"
MAKEFILE_PATH = REPO_ROOT / "Makefile"

EXPECTED_JSIGN_COMMIT = "524d7dcdb5e6ece2eb6318cb392683fb6a5828ba"
EXPECTED_JSIGN_SHA256 = "9741050bb510536500d0eda6056f0b08c3aa047d10a7eab7e5f6e4214ac60b40"
PINNED_CHECKOUT = "actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803"
PINNED_SETUP_JAVA = "actions/setup-java@d1374f8ac74474200d16ef8ecee22c7ae7a51880"
PINNED_UPLOAD = "actions/upload-artifact@043fb46d1a93c77aae656e7c1c64a875d1fc6a0a"
PINNED_DOWNLOAD = "actions/download-artifact@3e5f45b2cfb9172054b4087a40e8e0b5a5461e7c"
PINNED_RUST = "dtolnay/rust-toolchain@7e38f4b43b4db5c8dd498af069a4f6196df1d067"
FULL_SHA_USES_RE = re.compile(r"^[^@\s]+@[0-9a-f]{40}$")


def strip_rust_comments(src: str) -> str:
    """Strip Rust `//` line comments and nested `/* ... */` block comments outside strings."""
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        ch = src[i]
        # Raw string literal: r"..." or r#"..."# (preceded by non-identifier char).
        if ch == "r" and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            j = i + 1
            while j < n and src[j] == "#":
                j += 1
            if j < n and src[j] == '"':
                hashes = j - (i + 1)
                end_marker = '"' + ("#" * hashes)
                end_idx = src.find(end_marker, j + 1)
                if end_idx == -1:
                    raise ValueError("unterminated Rust raw string literal")
                out.append(src[i : end_idx + len(end_marker)])
                i = end_idx + len(end_marker)
                continue
        # Normal string literal.
        if ch == '"':
            j = i + 1
            while j < n:
                if src[j] == "\\":
                    j += 2
                    continue
                if src[j] == '"':
                    j += 1
                    break
                j += 1
            else:
                raise ValueError("unterminated Rust string literal")
            out.append(src[i:j])
            i = j
            continue
        # Line comment.
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            i += 2
            while i < n and src[i] != "\n":
                i += 1
            continue
        # Block comment (supports Rust nesting).
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if src[i] == "/" and i + 1 < n and src[i + 1] == "*":
                    depth += 1
                    i += 2
                elif src[i] == "*" and i + 1 < n and src[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            if depth != 0:
                raise ValueError("unterminated Rust block comment")
            out.append(" ")
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def extract_rust_allowed_signer_pins(src: str) -> list[str]:
    """Extract lowercase 64-hex SHA-256 digests from `pub const ALLOWED_SIGNER_CERT_SHA256`."""
    clean = strip_rust_comments(src)
    matches = list(
        re.finditer(
            r"\bpub\s+const\s+ALLOWED_SIGNER_CERT_SHA256\s*:\s*&\s*\[\s*\[\s*u8\s*;\s*32\s*\]\s*\]\s*=\s*&\s*\[",
            clean,
        )
    )
    if len(matches) != 1:
        raise ValueError(f"expected 1 ALLOWED_SIGNER_CERT_SHA256 definition, found {len(matches)}")
    open_idx = matches[0].end() - 1
    depth = 0
    close_idx = -1
    for idx in range(open_idx, len(clean)):
        if clean[idx] == "[":
            depth += 1
        elif clean[idx] == "]":
            depth -= 1
            if depth == 0:
                close_idx = idx
                break
    if close_idx == -1:
        raise ValueError("unterminated ALLOWED_SIGNER_CERT_SHA256 slice")
    tail = clean[close_idx + 1 :].lstrip()
    if not tail.startswith(";"):
        raise ValueError("expected ';' after ALLOWED_SIGNER_CERT_SHA256 slice")

    slice_body = clean[open_idx + 1 : close_idx]
    entry_re = re.compile(r"\[([^\[\]]+)\]")
    entries = list(entry_re.finditer(slice_body))
    if not entries:
        raise ValueError("ALLOWED_SIGNER_CERT_SHA256 must contain at least one cert entry")
    leftover = entry_re.sub("", slice_body)
    if re.fullmatch(r"[\s,]*", leftover) is None:
        raise ValueError(f"unexpected unparsed tokens in ALLOWED_SIGNER_CERT_SHA256: {leftover.strip()!r}")

    pins: list[str] = []
    for idx, entry_m in enumerate(entries):
        raw_items = entry_m.group(1).split(",")
        # Allow a single optional trailing comma, but reject empty middle slots like `0x01,,0x02`.
        while raw_items and not raw_items[-1].strip():
            raw_items.pop()
        tokens = [tok.strip() for tok in raw_items]
        if len(tokens) != 32:
            raise ValueError(f"ALLOWED_SIGNER_CERT_SHA256[{idx}] must have 32 bytes, got {len(tokens)}")
        buf = bytearray()
        for tok in tokens:
            if re.fullmatch(r"0x[0-9a-fA-F]{2}", tok) is None:
                raise ValueError(f"unexpected byte literal {tok!r} in ALLOWED_SIGNER_CERT_SHA256[{idx}]")
            buf.append(int(tok, 16))
        pins.append(buf.hex())
    if len(pins) != len(set(pins)):
        raise ValueError("duplicate digests in ALLOWED_SIGNER_CERT_SHA256")
    return pins


def strip_powershell_comments(src: str) -> str:
    """Strip PowerShell `<# ... #>` block comments and `# ...` line comments outside quoted strings."""
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        ch = src[i]
        # Single-quoted string ('' escapes a literal single quote).
        if ch == "'":
            j = i + 1
            while j < n:
                if src[j] == "'":
                    if j + 1 < n and src[j + 1] == "'":
                        j += 2
                        continue
                    j += 1
                    break
                j += 1
            else:
                raise ValueError("unterminated PowerShell single-quoted string")
            out.append(src[i:j])
            i = j
            continue
        # Double-quoted string (` escapes the next char).
        if ch == '"':
            j = i + 1
            while j < n:
                if src[j] == "`":
                    j += 2
                    continue
                if src[j] == '"':
                    j += 1
                    break
                j += 1
            else:
                raise ValueError("unterminated PowerShell double-quoted string")
            out.append(src[i:j])
            i = j
            continue
        # Block comment `<# ... #>`.
        if ch == "<" and i + 1 < n and src[i + 1] == "#":
            end_idx = src.find("#>", i + 2)
            if end_idx == -1:
                raise ValueError("unterminated PowerShell block comment")
            out.append(" ")
            i = end_idx + 2
            continue
        # Line comment `# ...`.
        if ch == "#":
            i += 1
            while i < n and src[i] != "\n":
                i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def extract_powershell_allowed_signer_pins(src: str) -> list[str]:
    """Extract lowercase 64-hex SHA-256 digests from `$allowedSignerSha256 = @(...)`."""
    clean = strip_powershell_comments(src)
    assigns = re.findall(r"(?i)\$allowedSignerSha256\s*(?:\+?=)", clean)
    if len(assigns) != 1:
        raise ValueError(f"expected exactly 1 assignment to $allowedSignerSha256, found {len(assigns)}")
    if re.search(r"(?i)\$allowedSignerSha256\s*\.\s*Add", clean):
        raise ValueError("unexpected mutation method on $allowedSignerSha256")
    m = re.search(r"(?i)\$allowedSignerSha256\s*=\s*@\(", clean)
    if m is None:
        raise ValueError("$allowedSignerSha256 = @(...) not found")
    # Walk to matching closing ')' outside quotes.
    i = m.end()
    n = len(clean)
    depth = 1
    close_idx = -1
    while i < n:
        ch = clean[i]
        if ch == "'":
            i += 1
            while i < n:
                if clean[i] == "'":
                    if i + 1 < n and clean[i + 1] == "'":
                        i += 2
                        continue
                    i += 1
                    break
                i += 1
            continue
        if ch == '"':
            i += 1
            while i < n:
                if clean[i] == "`":
                    i += 2
                    continue
                if clean[i] == '"':
                    i += 1
                    break
                i += 1
            continue
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth == 0:
                close_idx = i
                break
        i += 1
    if close_idx == -1:
        raise ValueError("unterminated $allowedSignerSha256 = @(...)")

    inner = clean[m.end() : close_idx]
    tokens = [tok.strip() for tok in re.split(r"[\s,]+", inner) if tok.strip()]
    if not tokens:
        raise ValueError("$allowedSignerSha256 must contain at least one digest")
    pins: list[str] = []
    for tok in tokens:
        tm = re.fullmatch(r"['\"]([0-9a-f]{64})['\"]", tok)
        if tm is None:
            raise ValueError(f"invalid SHA-256 entry {tok!r} in $allowedSignerSha256")
        pins.append(tm.group(1))
    if len(pins) != len(set(pins)):
        raise ValueError("duplicate digests in $allowedSignerSha256")
    return pins


def load_yaml(path: pathlib.Path) -> dict:
    try:
        import yaml  # type: ignore

        with path.open("r", encoding="utf-8") as fh:
            return yaml.safe_load(fh)
    except ModuleNotFoundError:
        try:
            proc = subprocess.run(
                [
                    "ruby",
                    "-ryaml",
                    "-rjson",
                    "-e",
                    "puts JSON.generate(YAML.load_file(ARGV[0]))",
                    str(path),
                ],
                check=True,
                capture_output=True,
                text=True,
            )
        except FileNotFoundError as exc:
            raise RuntimeError(
                "YAML parser required for tools/test_sign_windows_workflow.py: "
                "install PyYAML (pip install pyyaml) or ensure ruby is on PATH"
            ) from exc
        return json.loads(proc.stdout)


def step_text(step: dict) -> str:
    parts = [str(step.get("run", ""))]
    env = step.get("env") or {}
    for k, v in env.items():
        parts.append(f"{k}={v}")
    return "\n".join(parts)


def step_uses_secret(step: dict) -> bool:
    return "secrets." in step_text(step)


def step_uses_win_sign_secret(step: dict) -> bool:
    return "secrets.WIN_SIGN_" in step_text(step)


def normalize_needs(job: dict) -> list[str]:
    needs = job.get("needs", [])
    if isinstance(needs, str):
        return [needs]
    return list(needs)


def is_soft_fail_enabled(block: dict) -> bool:
    coe = block.get("continue-on-error")
    if coe is True:
        return True
    if isinstance(coe, str) and re.sub(r"\s+", "", coe).lower() not in ("", "false", "${{false}}"):
        return True
    return False


def job_is_active_gate(job: dict) -> bool:
    """Return True when a job is neither disabled (`if: false` / `${{ false }}`)
    nor soft-failed via `continue-on-error` (preserving path-routing `if:` expressions)."""
    if is_soft_fail_enabled(job):
        return False
    if "if" not in job or job["if"] is None:
        return True
    cond = job["if"]
    if isinstance(cond, bool):
        return cond
    norm = re.sub(r"\s+", "", str(cond)).lower()
    return norm not in ("false", "${{false}}")


def step_is_active_gate(step: dict) -> bool:
    """Return True only when a workflow step runs unconditionally and cannot
    soft-fail via `continue-on-error`."""
    if is_soft_fail_enabled(step):
        return False
    if "if" not in step or step["if"] is None:
        return True
    cond = step["if"]
    if isinstance(cond, bool):
        return cond
    norm = re.sub(r"\s+", "", str(cond)).lower()
    return norm in ("true", "${{true}}", "always()", "${{always()}}")


def has_enabled_run_step(steps: list[dict], needle: str) -> bool:
    for s in steps:
        if not step_is_active_gate(s):
            continue
        active_lines = [
            line
            for line in str(s.get("run", "")).splitlines()
            if not line.lstrip().startswith("#")
        ]
        if needle in "\n".join(active_lines):
            return True
    return False


class TestSignWindowsWorkflowSecurity(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.release = load_yaml(RELEASE_YML_PATH)
        cls.ci = load_yaml(CI_YML_PATH)
        cls.sign_ps1 = SIGN_PS1_PATH.read_text(encoding="utf-8-sig")
        cls.test_sign_ps1 = TEST_SIGN_PS1_PATH.read_text(encoding="utf-8-sig")
        cls.launcher_java = LAUNCHER_JAVA_PATH.read_text(encoding="utf-8")
        cls.release_raw = RELEASE_YML_PATH.read_text(encoding="utf-8")
        cls.ci_changes = CI_CHANGES_PATH.read_text(encoding="utf-8")
        cls.makefile = MAKEFILE_PATH.read_text(encoding="utf-8")

    # ---- SEC-01: Step-level secret isolation ----
    def test_sec01_sign_windows_step_secret_isolation(self) -> None:
        job = self.release["jobs"]["sign-windows"]
        self.assertEqual(job.get("environment"), "release")
        self.assertNotIn("secrets.", json.dumps(job.get("env") or {}))

        steps = job["steps"]
        signing_steps = [s for s in steps if step_uses_win_sign_secret(s)]
        self.assertEqual(len(signing_steps), 3, "expected exactly 3 signing steps (S1, S2, S3) with WIN_SIGN_* secrets")

        forbidden_in_secret_steps = (
            "cargo ",
            "build-msi.ps1",
            "fetch-models.sh",
            "check-msi.ps1",
            "check-setup.ps1",
        )
        for s in signing_steps:
            run_body = str(s.get("run", ""))
            self.assertIn("sign-windows.ps1", run_body)
            self.assertIn("-Mode SignFiles", run_body)
            for forbidden in forbidden_in_secret_steps:
                self.assertNotIn(
                    forbidden,
                    run_body,
                    f"secret-bearing step {s.get('name')!r} must not invoke {forbidden!r}",
                )

        # Verify S3 passes -WipeCacheOnExit.
        self.assertIn("-WipeCacheOnExit", str(signing_steps[-1].get("run", "")))

        # Every build, pack, model-fetch, wipe, or verification step must have ZERO secrets.
        b2_steps = []
        for s in steps:
            run_body = str(s.get("run", ""))
            if any(
                tok in run_body
                for tok in (
                    "cargo fetch",
                    "cargo build",
                    "build-msi.ps1",
                    "fetch-models.sh",
                    "check-msi.ps1",
                    "check-setup.ps1",
                    "-Mode InitCache",
                    "-Mode WipeCache",
                    "-Mode VerifyFiles",
                )
            ):
                self.assertFalse(
                    step_uses_secret(s),
                    f"non-signing step {s.get('name')!r} must not reference secrets.*",
                )
            if "build-msi.ps1 setup" in run_body:
                b2_steps.append(s)

        self.assertEqual(len(b2_steps), 1, "expected exactly one offline setup.exe build step (B2)")
        self.assertEqual(
            str((b2_steps[0].get("env") or {}).get("CARGO_NET_OFFLINE", "")).lower(),
            "true",
            "Step B2 must set CARGO_NET_OFFLINE: 'true'",
        )

        # sign-windows.ps1 must tightly scope WIN_SIGN_STOREPASS around & java "@$argFile".
        self.assertIn("$env:WIN_SIGN_STOREPASS = $Config.StorePass", self.sign_ps1)
        self.assertIn('java "@$argFile"', self.sign_ps1)
        self.assertIn("Remove-Item -LiteralPath Env:WIN_SIGN_STOREPASS", self.sign_ps1)

    # ---- SEC-02: Zero-argv secret & WIN_SIGN_CARD passing via JDK 21 @argfile ----
    def test_sec02_argfile_and_secret_scrubbing(self) -> None:
        self.assertIn("function Format-JavaArgFileToken", self.sign_ps1)
        self.assertIn("function New-JsignArgFile", self.sign_ps1)
        self.assertIn("$Token.Replace('\\', '\\\\').Replace('\"', '\\\"')", self.sign_ps1)
        self.assertIn("'--storepass'", self.sign_ps1)
        self.assertIn("'env:WIN_SIGN_STOREPASS'", self.sign_ps1)
        self.assertIn("'--keystore'", self.sign_ps1)
        self.assertIn('"@$argFile"', self.sign_ps1)
        self.assertIn("Remove-Item -LiteralPath $argFile -Force", self.sign_ps1)
        self.assertIn("failed to delete signing argfile", self.sign_ps1)
        self.assertIn("function Remove-SecretFromText", self.sign_ps1)
        self.assertNotIn("Sort-Object -Property Length -Descending -Unique", self.sign_ps1)
        self.assertIn("'WIN_SIGN_CARD'", self.sign_ps1)
        # Never enable debug logging on jsign or TLS.
        self.assertNotRegex(self.sign_ps1, r"(?i)(--debug|\s-d\s|-Djavax\.net\.debug)")

    # ---- SEC-03: Masking order, Console.Out, CR/LF/NUL guard, JVM env hygiene ----
    def test_sec03_masking_and_jvm_env_hygiene(self) -> None:
        self.assertIn("$encoded = $Value.Replace('%', '%25')", self.sign_ps1)
        self.assertIn('[Console]::Out.WriteLine("::add-mask::$encoded")', self.sign_ps1)
        self.assertIn("[Console]::Out.Flush()", self.sign_ps1)
        self.assertNotIn("Write-Output", self.sign_ps1)
        # CR/LF/NUL check appears before ::add-mask:: emission in Read-SigningConfig.
        pos_safe = self.sign_ps1.index("Assert-RawEnvSafe -Name 'WIN_SIGN_EMAIL'")
        pos_mask = self.sign_ps1.index("Write-WorkflowMask -Value $secretCandidate")
        self.assertLess(pos_safe, pos_mask)
        for env_var in ("JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS", "CLASSPATH"):
            self.assertIn(f"'{env_var}'", self.sign_ps1)
        self.assertIn(r"^[^|\s\x00-\x1F\x7F]+@[^|\s\x00-\x1F\x7F]+$", self.sign_ps1)
        self.assertIn(r"^[A-Z2-7]{16,}={0,6}$", self.sign_ps1)
        self.assertIn(r"^[0-9A-Fa-f]{40}$", self.sign_ps1)
        self.assertIn(r"^[0-9]{16}$", self.sign_ps1)

    # ---- SEC-04: SID-based icacls and 7-path cache wipe under if: always() ----
    def test_sec04_cache_acl_and_seven_path_wipe(self) -> None:
        self.assertIn("/inheritance:r", self.sign_ps1)
        self.assertIn('/grant:r "*${userSid}:(OI)(CI)F" /grant:r "*S-1-5-18:(OI)(CI)F"', self.sign_ps1)
        self.assertIn("WindowsIdentity]::GetCurrent().User.Value", self.sign_ps1)
        self.assertIn("[IO.FileAttributes]::ReparsePoint", self.sign_ps1)
        for path_expr in (
            "Join-Path $env:RUNNER_TEMP 'jsign-cache'",
            "Join-Path $env:LOCALAPPDATA 'cache\\jsign'",
            "Join-Path $env:LOCALAPPDATA 'jsign'",
            "Join-Path $env:USERPROFILE '.cache\\jsign'",
            "Join-Path $env:APPDATA 'jsign'",
            "Join-Path (Get-Location).Path '.cache\\jsign'",
            "Join-Path $env:GITHUB_WORKSPACE '.cache\\jsign'",
        ):
            self.assertIn(path_expr, self.sign_ps1)

        steps = self.release["jobs"]["sign-windows"]["steps"]
        wipe_steps = [s for s in steps if "-Mode WipeCache" in str(s.get("run", ""))]
        self.assertEqual(len(wipe_steps), 1, "expected exactly one mandatory WipeCache step (W0)")
        self.assertEqual(wipe_steps[0].get("if"), "always()")
        self.assertFalse(step_uses_secret(wipe_steps[0]))

    # ---- SEC-05: build-windows hardening, sign-windows outputs, and downstream handoff ----
    def test_sec05_build_windows_and_downstream_handoff(self) -> None:
        bw = self.release["jobs"]["build-windows"]
        self.assertNotIn("environment", bw)
        self.assertEqual(bw.get("permissions"), {"contents": "read"})
        self.assertEqual(
            set((bw.get("outputs") or {}).keys()),
            {"version", "product-name", "staging-sums-sha256"},
        )
        bw_uploads = [
            (s.get("with") or {}).get("name")
            for s in bw["steps"]
            if str(s.get("uses", "")).startswith("actions/upload-artifact@")
        ]
        self.assertEqual(bw_uploads, ["windows-unsigned-staging"])
        bw_text = json.dumps(bw)
        self.assertNotIn("windows-unsigned-binaries", bw_text)
        self.assertIn("stage-x64/bin", bw_text)
        self.assertIn("stage-arm64/bin", bw_text)

        sw = self.release["jobs"]["sign-windows"]
        self.assertEqual(set((sw.get("outputs") or {}).keys()), {"version", "sums-sha256"})
        sw_uploads = [
            (s.get("with") or {}).get("name")
            for s in sw["steps"]
            if str(s.get("uses", "")).startswith("actions/upload-artifact@")
        ]
        self.assertEqual(sw_uploads, ["windows-release"])

        for downstream_name in ("sign-windows-feed", "verify-windows-feed", "publish"):
            job = self.release["jobs"][downstream_name]
            needs = normalize_needs(job)
            self.assertIn("sign-windows", needs, f"{downstream_name} must depend on sign-windows")
            self.assertNotIn("build-windows", needs, f"{downstream_name} must not depend on build-windows")
            env = job.get("env") or {}
            self.assertEqual(env.get("WIN_VERSION"), "${{ needs.sign-windows.outputs.version }}")
            self.assertEqual(env.get("WIN_SUMS_SHA256"), "${{ needs.sign-windows.outputs.sums-sha256 }}")
            job_text = "\n".join(str(s.get("run", "")) for s in job["steps"])
            self.assertIn('"$WIN_VERSION" = "$VERSION"', job_text)
            self.assertIn('"$WIN_SUMS_SHA256" =~ ^[0-9a-f]{64}$', job_text)
            self.assertIn('"$GOT_SUMS" = "$WIN_SUMS_SHA256"', job_text)
            self.assertIn("shasum -a 256 -c", job_text)

    # ---- SEC-06: Verify-SignedFile rigor and post-sign MSI extraction check ----
    def test_sec06_verify_signed_file_and_post_sign_gate(self) -> None:
        self.assertIn(r"^\d+\.\d+\.\d+\.\d+$", self.sign_ps1)
        self.assertIn("[version]$_.Name", self.sign_ps1)
        self.assertIn("verify /all /pa /tw /v", self.sign_ps1)
        self.assertIn("Hash of file \\(sha256\\):", self.sign_ps1)
        self.assertIn("Signature Index:\\s*0\\b", self.sign_ps1)
        self.assertIn("Signature Index:\\s*[1-9]\\d*\\b", self.sign_ps1)
        self.assertIn("The signature is timestamped:", self.sign_ps1)
        self.assertIn("Timestamp Verified by:", self.sign_ps1)
        self.assertIn("Get-AuthenticodeSignature", self.sign_ps1)
        self.assertIn("TimeStamperCertificate", self.sign_ps1)

        v1_steps = [
            s
            for s in self.release["jobs"]["sign-windows"]["steps"]
            if s.get("id") == "verify-and-stage"
        ]
        self.assertEqual(len(v1_steps), 1)
        v1_run = str(v1_steps[0].get("run", ""))
        self.assertIn("check-msi.ps1", v1_run)
        self.assertIn("decompiled.wxs", v1_run)
        self.assertIn("Binary[@Id='InstallerCa']", v1_run)
        self.assertIn("installer-ca-verify.dll", v1_run)
        self.assertIn("staging-sums.sha256", v1_run)
        self.assertIn("check-setup.ps1 -Arch x64", v1_run)
        self.assertIn("check-setup.ps1 -Arch arm64", v1_run)
        self.assertIn("-Mode VerifyFiles", v1_run)

    def test_staged_files_are_the_ones_the_msi_is_built_from(self) -> None:
        """release.yml runs on a tag only: its lists of <arch>/bin are held here against build-msi.ps1's, and no count is written beside them."""
        names = lambda text: sorted(re.findall(r"'([^']+)'", text))
        build = (REPO_ROOT / "scripts" / "windows" / "build-msi.ps1").read_text(encoding="utf-8-sig")
        required = re.search(r"^\$requiredBin = @\((.*?)\)", build, re.M | re.S)
        self.assertIsNotNone(required)
        want = names(required.group(1))
        self.assertIn("packs-default.sjpk", want)
        for var in ("expectedBin", "wantBinNames"):
            lists = re.findall(r"\$%s = @\((.*?)\) \| Sort-Object" % var, self.release_raw, re.S)
            self.assertEqual([names(x) for x in lists], [want], var)
        self.assertNotRegex(self.release_raw, r"\$(?:gotBinNames|actualBin|wantBinNames|expectedBin)\.Count -(?:ne|eq) \d|\d -(?:ne|eq) \$(?:gotBinNames|actualBin|wantBinNames|expectedBin)\.Count")
        for name in (n for n in want if not n.endswith((".dll", ".exe"))):
            self.assertIn("StgKey = \"$arch/bin/%s\"" % name, self.release_raw)

    # ---- SEC-07: Concurrency serialization on sign-windows ----
    def test_sec07_sign_windows_concurrency(self) -> None:
        conc = self.release["jobs"]["sign-windows"].get("concurrency")
        self.assertEqual(
            conc,
            {"group": "sign-windows-release", "cancel-in-progress": False, "queue": "max"},
        )

    def assert_pinned_microsoft_jdk_step(self, step: dict, context: str) -> None:
        self.assertTrue(
            step_is_active_gate(step),
            f"{context}: setup-java step must be an unconditional active gate",
        )
        self.assertEqual(
            step.get("uses"),
            PINNED_SETUP_JAVA,
            f"{context}: setup-java must pin {PINNED_SETUP_JAVA}",
        )
        with_cfg = step.get("with")
        self.assertIsInstance(
            with_cfg,
            dict,
            f"{context}: setup-java step must define a 'with' mapping",
        )
        self.assertEqual(
            with_cfg.get("distribution"),
            "microsoft",
            f"{context}: distribution must be 'microsoft'",
        )
        self.assertEqual(
            str(with_cfg.get("java-version")),
            "21.0.7",
            f"{context}: java-version must be '21.0.7'",
        )
        self.assertIs(
            with_cfg.get("verify-signature"),
            True,
            f"{context}: verify-signature must be YAML boolean True",
        )
        lower_keys = {str(k).lower() for k in with_cfg}
        self.assertNotIn(
            "verify-signature-public-key",
            with_cfg,
            f"{context}: verify-signature-public-key override is forbidden",
        )
        self.assertNotIn(
            "verify-signature-public-key",
            lower_keys,
            f"{context}: verify-signature-public-key override is forbidden (case-insensitive)",
        )
        self.assertNotIn(
            "jdkFile",
            with_cfg,
            f"{context}: jdkFile override is forbidden",
        )
        self.assertNotIn(
            "jdkfile",
            lower_keys,
            f"{context}: jdkFile override is forbidden (case-insensitive)",
        )
        self.assertNotIn(
            "cache",
            lower_keys,
            f"{context}: cache enables JDK caching when cache-jdk is omitted; forbidden",
        )
        cache_jdk = with_cfg.get("cache-jdk")
        self.assertTrue(
            cache_jdk is None or cache_jdk is False,
            f"{context}: cache-jdk must be None or False, got {cache_jdk!r}",
        )
        for key, val in with_cfg.items():
            if str(key).lower() == "cache-jdk":
                self.assertTrue(
                    val is None or val is False,
                    f"{context}: {key} must be None or False, got {val!r}",
                )

    # ---- SEC-08: Isolated build-jsign, pinned actions, concrete SHA-256 parity ----
    def test_sec08_build_jsign_pinning_and_sha256_parity(self) -> None:
        bj = self.release["jobs"]["build-jsign"]
        self.assertEqual(normalize_needs(bj), ["gate"])
        self.assertEqual(bj.get("permissions"), {})
        self.assertNotIn("environment", bj)
        self.assertNotIn("secrets.", json.dumps(bj))

        # Check exact action pins across build-jsign, build-windows, sign-windows, sign-windows-feed, verify-windows-feed.
        for job_name in (
            "build-jsign",
            "build-windows",
            "sign-windows",
            "sign-windows-feed",
            "verify-windows-feed",
        ):
            for s in self.release["jobs"][job_name]["steps"]:
                uses = s.get("uses")
                if uses:
                    self.assertRegex(
                        uses,
                        FULL_SHA_USES_RE,
                        f"{job_name} step {s.get('name')!r} must pin action by 40-char SHA: {uses}",
                    )

        checkout_step = bj["steps"][0]
        self.assertEqual(checkout_step["uses"], PINNED_CHECKOUT)
        self.assertEqual(checkout_step["with"]["repository"], "ebourg/jsign")
        self.assertEqual(checkout_step["with"]["ref"], EXPECTED_JSIGN_COMMIT)
        self.assertIs(checkout_step["with"]["submodules"], False)
        self.assertIs(checkout_step["with"]["persist-credentials"], False)

        bj_java = [
            s for s in bj["steps"] if str(s.get("uses", "")).lower().startswith("actions/setup-java")
        ]
        self.assertEqual(len(bj_java), 1)
        java_step = bj["steps"][1]
        self.assertIs(java_step, bj_java[0])
        self.assert_pinned_microsoft_jdk_step(java_step, "release.yml build-jsign")

        build_step = bj["steps"][2]
        self.assertEqual(build_step["env"]["JSIGN_EXPECTED_COMMIT"], EXPECTED_JSIGN_COMMIT)
        self.assertEqual(build_step["env"]["JSIGN_EXPECTED_SHA256"], EXPECTED_JSIGN_SHA256)
        build_run = str(build_step["run"])
        self.assertIn("git rev-parse HEAD", build_run)
        self.assertIn("-Dmaven.javadoc.skip=true", build_run)
        self.assertIn("-Dproject.build.outputTimestamp=2026-07-16T08:44:33Z", build_run)

        upload_step = bj["steps"][3]
        self.assertEqual(upload_step["uses"], PINNED_UPLOAD)
        self.assertEqual(upload_step["with"]["name"], "jsign-jar")

        # Verify sign-windows pins identical Microsoft JDK 21.0.7 and identical hardcoded JSIGN_EXPECTED_SHA256.
        sw_steps = self.release["jobs"]["sign-windows"]["steps"]
        sw_java = [
            s for s in sw_steps if str(s.get("uses", "")).lower().startswith("actions/setup-java")
        ]
        self.assertEqual(len(sw_java), 1)
        self.assert_pinned_microsoft_jdk_step(sw_java[0], "release.yml sign-windows")

        sw_verify_jar = [
            s for s in sw_steps if "JSIGN_EXPECTED_SHA256" in (s.get("env") or {})
        ]
        self.assertEqual(len(sw_verify_jar), 1)
        self.assertEqual(
            sw_verify_jar[0]["env"]["JSIGN_EXPECTED_SHA256"],
            EXPECTED_JSIGN_SHA256,
        )
        self.assertRegex(EXPECTED_JSIGN_SHA256, r"^[0-9a-f]{64}$")

    def test_sec08_setup_java_validator_rejects_unsafe_configs(self) -> None:
        base_with = {
            "distribution": "microsoft",
            "java-version": "21.0.7",
            "verify-signature": True,
        }
        valid_cases = (
            ("minimal-valid", {"uses": PINNED_SETUP_JAVA, "with": dict(base_with)}),
            (
                "cache-jdk-false",
                {"uses": PINNED_SETUP_JAVA, "with": {**base_with, "cache-jdk": False}},
            ),
            (
                "cache-jdk-none",
                {"uses": PINNED_SETUP_JAVA, "with": {**base_with, "cache-jdk": None}},
            ),
        )
        for label, step in valid_cases:
            with self.subTest(valid=label):
                self.assert_pinned_microsoft_jdk_step(step, label)

        invalid_cases = (
            (
                "unpinned-action",
                {"uses": "actions/setup-java@v6", "with": dict(base_with)},
            ),
            (
                "wrong-distribution",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {**base_with, "distribution": "zulu"},
                },
            ),
            (
                "wrong-java-version",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {**base_with, "java-version": "21"},
                },
            ),
            (
                "cache-maven-enables-jdk-cache",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {**base_with, "cache": "maven"},
                },
            ),
            (
                "cache-case-variant",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {**base_with, "Cache": "gradle"},
                },
            ),
            (
                "missing-java-version",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {"distribution": "microsoft", "verify-signature": True},
                },
            ),
            (
                "missing-verify-signature",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {"distribution": "microsoft", "java-version": "21.0.7"},
                },
            ),
            (
                "verify-signature-false",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {**base_with, "verify-signature": False},
                },
            ),
            (
                "verify-signature-string-true",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {**base_with, "verify-signature": "true"},
                },
            ),
            (
                "injected-verify-signature-public-key",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {
                        **base_with,
                        "verify-signature-public-key": "-----BEGIN PGP PUBLIC KEY BLOCK-----",
                    },
                },
            ),
            (
                "injected-verify-signature-public-key-case",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {**base_with, "Verify-Signature-Public-Key": "custom-key"},
                },
            ),
            (
                "injected-jdkFile",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {**base_with, "jdkFile": "/tmp/jdk.tar.gz"},
                },
            ),
            (
                "injected-jdkfile-case",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "with": {**base_with, "jdkfile": "/tmp/jdk.tar.gz"},
                },
            ),
            (
                "cache-jdk-true",
                {"uses": PINNED_SETUP_JAVA, "with": {**base_with, "cache-jdk": True}},
            ),
            (
                "cache-jdk-string-true",
                {"uses": PINNED_SETUP_JAVA, "with": {**base_with, "cache-jdk": "true"}},
            ),
            (
                "cache-jdk-string-false",
                {"uses": PINNED_SETUP_JAVA, "with": {**base_with, "cache-jdk": "false"}},
            ),
            (
                "cache-jdk-case-true",
                {"uses": PINNED_SETUP_JAVA, "with": {**base_with, "Cache-Jdk": True}},
            ),
            (
                "step-if-false",
                {"uses": PINNED_SETUP_JAVA, "if": False, "with": dict(base_with)},
            ),
            (
                "step-if-expr-false",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "if": "${{ false }}",
                    "with": dict(base_with),
                },
            ),
            (
                "step-if-conditional",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "if": "runner.os == 'Windows'",
                    "with": dict(base_with),
                },
            ),
            (
                "step-continue-on-error-true",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "continue-on-error": True,
                    "with": dict(base_with),
                },
            ),
            (
                "step-continue-on-error-expr",
                {
                    "uses": PINNED_SETUP_JAVA,
                    "continue-on-error": "${{ true }}",
                    "with": dict(base_with),
                },
            ),
            ("missing-with", {"uses": PINNED_SETUP_JAVA}),
        )
        for label, step in invalid_cases:
            with self.subTest(invalid=label):
                with self.assertRaises(AssertionError, msg=f"{label} must be rejected"):
                    self.assert_pinned_microsoft_jdk_step(step, label)

    # ---- SEC-09: Option A1 parameterization & strict validation ----
    def test_sec09_option_a1_parameterization(self) -> None:
        sw_steps = self.release["jobs"]["sign-windows"]["steps"]
        signing_steps = [s for s in sw_steps if step_uses_win_sign_secret(s)]
        for s in signing_steps:
            env = s.get("env") or {}
            self.assertEqual(env.get("WIN_SIGN_STORETYPE"), "${{ vars.WIN_SIGN_STORETYPE }}")
            self.assertEqual(env.get("WIN_SIGN_TSA_URLS"), "${{ vars.WIN_SIGN_TSA_URLS }}")
            self.assertEqual(env.get("WIN_SIGN_CERT_SHA1"), "${{ vars.WIN_SIGN_CERT_SHA1 }}")

        self.assertIn(r"^[A-Z][A-Z0-9_]{2,31}$", self.sign_ps1)
        self.assertIn("function Test-ValidatedTsaUrls", self.sign_ps1)
        self.assertIn("[UriHostNameType]::Dns", self.sign_ps1)
        self.assertIn(".EndsWith('.local')", self.sign_ps1)
        self.assertIn(".EndsWith('.internal')", self.sign_ps1)

    # ---- SEC-10: Ref/tag & product-name backstops in sign-windows ----
    def test_sec10_ref_and_product_name_backstops(self) -> None:
        sw_steps = self.release["jobs"]["sign-windows"]["steps"]
        prep_run = str(sw_steps[0].get("run", ""))
        self.assertIn('"v$ver" -cne $env:GITHUB_REF_NAME', prep_run)
        self.assertIn("$ver -cne '0.0.0'", prep_run)
        self.assertIn("255.255.65535", prep_run)
        wxs_parity = [s for s in sw_steps if "shanjie.wxs" in str(s.get("run", ""))]
        self.assertEqual(len(wxs_parity), 1)
        self.assertIn("WIN_PRODUCT_NAME", str(wxs_parity[0].get("run", "")))

    # ---- SEC-11: CI wiring, Makefile registration, and ci-changes.sh routing ----
    def test_sec11_ci_wiring_and_change_routing(self) -> None:
        win_job = self.ci["jobs"]["windows"]
        py_job = self.ci["jobs"]["python"]
        self.assertTrue(
            job_is_active_gate(win_job),
            "ci.yml windows job must not be disabled or continue-on-error",
        )
        self.assertTrue(
            job_is_active_gate(py_job),
            "ci.yml python job must not be disabled or continue-on-error",
        )
        win_steps = win_job["steps"]
        self.assertTrue(
            has_enabled_run_step(win_steps, "scripts/windows/test-sign-windows.ps1"),
            "ci.yml windows job must have an enabled step running scripts/windows/test-sign-windows.ps1",
        )
        py_steps = py_job["steps"]
        self.assertTrue(
            has_enabled_run_step(py_steps, "tools/test_sign_windows_workflow.py"),
            "ci.yml python job must have an enabled step running tools/test_sign_windows_workflow.py",
        )
        self.assertTrue(
            has_enabled_run_step(py_steps, "windows/settings/check-feed-body.sh .github/workflows/release.yml"),
            "ci.yml python job must have an enabled step running check-feed-body.sh against release.yml",
        )
        self.assertTrue(
            has_enabled_run_step(py_steps, "cargo test --locked -p shanjie-settings --lib updater::"),
            "ci.yml python job must have an enabled step running shanjie-settings updater:: parity tests",
        )
        self.assertTrue(
            has_enabled_run_step(py_steps, "scripts/windows/test-sign-windows.ps1 -AstOnly"),
            "ci.yml python job must have an enabled step running scripts/windows/test-sign-windows.ps1 -AstOnly",
        )
        self.assertIn("tools/test_sign_windows_workflow.py", self.makefile)
        self.assertIn(
            "scripts/windows/sign-windows.ps1 | scripts/windows/test-sign-windows.ps1 | scripts/windows/JsignNameLauncher.java) run=true; win=true; win_msi=true; python=true ;;",
            self.ci_changes,
        )

    def test_sec11_disabled_check_step_rejected(self) -> None:
        cmd_feed = "bash windows/settings/check-feed-body.sh .github/workflows/release.yml"
        cmd_cargo = "cargo test --locked -p shanjie-settings --lib updater::"
        cmd_ast = "pwsh -NoProfile -File scripts/windows/test-sign-windows.ps1 -AstOnly"

        # Disabled, conditional, soft-fail, or commented-out steps must not satisfy the gate.
        for bad_step in (
            {"name": "disabled bool", "if": False, "run": cmd_feed},
            {"name": "disabled expr", "if": "${{ false }}", "run": cmd_feed},
            {"name": "disabled ast", "if": "${{ false }}", "run": cmd_ast},
            {"name": "conditional", "if": "${{ github.event_name == 'schedule' }}", "run": cmd_cargo},
            {"name": "soft-fail", "continue-on-error": True, "run": cmd_ast},
            {"name": "soft-fail expr", "continue-on-error": "${{ true }}", "run": cmd_feed},
            {"name": "commented ast", "run": f"# {cmd_ast}\necho ok"},
            {"name": "indented comment feed", "run": f"  # {cmd_feed}\n"},
        ):
            for needle in (cmd_feed, cmd_cargo, cmd_ast):
                if needle in bad_step["run"]:
                    self.assertFalse(
                        has_enabled_run_step([bad_step], needle),
                        f"disabled/conditional/commented step {bad_step!r} must fail has_enabled_run_step",
                    )

        # Disabled or continue-on-error jobs must fail job_is_active_gate, while path-routing `if:` stays allowed.
        for bad_job in (
            {"if": False},
            {"if": "false"},
            {"if": "${{ false }}"},
            {"continue-on-error": True},
            {"continue-on-error": "${{ true }}"},
            {"if": "needs.changes.outputs.python == 'true'", "continue-on-error": True},
        ):
            self.assertFalse(
                job_is_active_gate(bad_job),
                f"disabled/soft-fail job {bad_job!r} must fail job_is_active_gate",
            )
        self.assertTrue(job_is_active_gate({"if": "needs.changes.outputs.run == 'true' && needs.changes.outputs.python == 'true'"}))
        self.assertTrue(job_is_active_gate({"steps": []}))

        # Splitting the two parity commands across two enabled steps must still pass.
        split_steps = [
            {"name": "Feed body check", "run": cmd_feed},
            {"name": "Settings updater parity", "if": "${{ true }}", "run": cmd_cargo},
            {"name": "AST check", "if": True, "run": cmd_ast},
        ]
        self.assertTrue(has_enabled_run_step(split_steps, cmd_feed))
        self.assertTrue(has_enabled_run_step(split_steps, cmd_cargo))
        self.assertTrue(has_enabled_run_step(split_steps, cmd_ast))

    def test_ci_changes_rerun_preserves_platform_obligation(self) -> None:
        """Execute ci.yml's changes/diff script against a synthetic repo and fake gh CLI
        to verify main-push narrowing and rerun platform-obligation preservation."""
        diff_steps = [s for s in self.ci["jobs"]["changes"]["steps"] if s.get("id") == "diff"]
        self.assertEqual(len(diff_steps), 1, "expected exactly one id: diff step in ci.yml changes job")
        diff_run = str(diff_steps[0]["run"])

        def run_case(
            *,
            changed_path: str,
            prev_conclusion: str,
            run_attempt: int,
            attempt_jobs: list[dict] | None = None,
            attempt_api_fail: bool = False,
        ) -> dict[str, str]:
            with tempfile.TemporaryDirectory() as tmp:
                tmp_path = pathlib.Path(tmp)
                repo = tmp_path / "repo"
                repo.mkdir()
                git_env = {
                    **os.environ,
                    "GIT_AUTHOR_NAME": "Test",
                    "GIT_AUTHOR_EMAIL": "test@example.com",
                    "GIT_COMMITTER_NAME": "Test",
                    "GIT_COMMITTER_EMAIL": "test@example.com",
                }
                subprocess.run(["git", "init", "-q", "-b", "main"], cwd=repo, env=git_env, check=True)
                scripts_dir = repo / "scripts"
                scripts_dir.mkdir(parents=True)
                shutil.copy2(CI_CHANGES_PATH, scripts_dir / "ci-changes.sh")
                (repo / "README.md").write_text("base\n", encoding="utf-8")
                subprocess.run(["git", "add", "."], cwd=repo, env=git_env, check=True)
                subprocess.run(["git", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "base"], cwd=repo, env=git_env, check=True)
                base_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()

                target = repo / changed_path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text("changed\n", encoding="utf-8")
                subprocess.run(["git", "add", "."], cwd=repo, env=git_env, check=True)
                subprocess.run(["git", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "change"], cwd=repo, env=git_env, check=True)
                head_sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()

                bin_dir = tmp_path / "bin"
                bin_dir.mkdir()
                fake_gh = bin_dir / "gh"
                jobs_json = json.dumps({"jobs": attempt_jobs or []})
                fake_gh.write_text(
                    "#!/usr/bin/env python3\n"
                    "import json, sys\n"
                    "args = sys.argv[1:]\n"
                    "endpoint = next((a for a in args if a.startswith('repos/')), '')\n"
                    "if '/actions/workflows/ci.yml/runs?' in endpoint:\n"
                    f"    print({prev_conclusion!r})\n"
                    "    sys.exit(0)\n"
                    "if '/attempts/' in endpoint and '/jobs' in endpoint:\n"
                    f"    if {attempt_api_fail!r}:\n"
                    "        sys.exit(1)\n"
                    f"    data = json.loads({jobs_json!r})\n"
                    "    jq_idx = args.index('--jq') + 1 if '--jq' in args else -1\n"
                    "    jq_expr = args[jq_idx] if jq_idx > 0 else ''\n"
                    "    exclude_py = '.name != \"python\"' in jq_expr\n"
                    "    for j in data['jobs']:\n"
                    "        if j['name'] == 'changes':\n"
                    "            continue\n"
                    "        if exclude_py and j['name'] == 'python':\n"
                    "            continue\n"
                    "        if j.get('conclusion') not in ('success', 'skipped'):\n"
                    "            print(j['name'])\n"
                    "    sys.exit(0)\n"
                    "sys.stderr.write(f'unexpected gh call: {args}\\n')\n"
                    "sys.exit(2)\n",
                    encoding="utf-8",
                )
                fake_gh.chmod(fake_gh.stat().st_mode | stat.S_IXUSR)

                gh_out = tmp_path / "github_output.txt"
                gh_out.write_text("", encoding="utf-8")
                env = {
                    **git_env,
                    "PATH": f"{bin_dir}:{os.environ['PATH']}",
                    "BASE": base_sha,
                    "GITHUB_SHA": head_sha,
                    "GITHUB_EVENT_NAME": "push",
                    "GITHUB_REPOSITORY": "Nanako0129/BopoMola",
                    "GITHUB_RUN_ID": "999999",
                    "GITHUB_RUN_ATTEMPT": str(run_attempt),
                    "GITHUB_OUTPUT": str(gh_out),
                    "GH_TOKEN": "dummy",
                }
                proc = subprocess.run(
                    ["bash", "-c", diff_run],
                    cwd=repo,
                    env=env,
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(proc.returncode, 0, f"diff step failed:\nstdout={proc.stdout}\nstderr={proc.stderr}")
                return dict(
                    line.split("=", 1)
                    for line in gh_out.read_text(encoding="utf-8").splitlines()
                    if "=" in line
                )

        all_true = {k: "true" for k in ("run", "core", "mac_app", "win", "win_msi", "linux", "linux_fcitx5_old", "python")}
        py_only = {**{k: "false" for k in all_true}, "run": "true", "python": "true"}
        docs_only = {k: "false" for k in all_true}

        # 1. Attempt 1: release.yml-only on green prev -> narrowed to python-only.
        self.assertEqual(
            run_case(changed_path=".github/workflows/release.yml", prev_conclusion="success", run_attempt=1),
            py_only,
        )
        # 2. Attempt 1: release.yml-only on failed prev -> full matrix.
        self.assertEqual(
            run_case(changed_path=".github/workflows/release.yml", prev_conclusion="failure", run_attempt=1),
            all_true,
        )
        # 3. Attempt 2: prev later turned green, but attempt 1 had a failed platform job -> must preserve full matrix.
        self.assertEqual(
            run_case(
                changed_path=".github/workflows/release.yml",
                prev_conclusion="success",
                run_attempt=2,
                attempt_jobs=[
                    {"name": "changes", "conclusion": "success"},
                    {"name": "python", "conclusion": "success"},
                    {"name": "swift", "conclusion": "failure"},
                ],
            ),
            all_true,
        )
        # 4. Attempt 2: attempt 1 was narrowed (platform jobs skipped) and only python failed -> stays narrowed.
        self.assertEqual(
            run_case(
                changed_path=".github/workflows/release.yml",
                prev_conclusion="success",
                run_attempt=2,
                attempt_jobs=[
                    {"name": "changes", "conclusion": "success"},
                    {"name": "python", "conclusion": "failure"},
                    {"name": "swift", "conclusion": "skipped"},
                    {"name": "windows", "conclusion": "skipped"},
                ],
            ),
            py_only,
        )
        # 5. Attempt 2: docs-only commit where attempt 1 ran full matrix and python failed -> must preserve full matrix.
        self.assertEqual(
            run_case(
                changed_path="docs/spec/x.md",
                prev_conclusion="success",
                run_attempt=2,
                attempt_jobs=[
                    {"name": "changes", "conclusion": "success"},
                    {"name": "python", "conclusion": "failure"},
                    {"name": "swift", "conclusion": "success"},
                ],
            ),
            all_true,
        )
        # 6. Attempt 2: docs-only commit where attempt 1 had all non-changes jobs skipped -> stays docs-only.
        self.assertEqual(
            run_case(
                changed_path="docs/spec/x.md",
                prev_conclusion="success",
                run_attempt=2,
                attempt_jobs=[
                    {"name": "changes", "conclusion": "success"},
                    {"name": "python", "conclusion": "skipped"},
                ],
            ),
            docs_only,
        )
        # 7. Attempt 2: prior attempt API lookup fails -> fail closed to full matrix.
        self.assertEqual(
            run_case(
                changed_path=".github/workflows/release.yml",
                prev_conclusion="success",
                run_attempt=2,
                attempt_api_fail=True,
            ),
            all_true,
        )

    # ---- WIN-SIGN-NAME-1: ProgramName workflow wiring, CI JDK 21 pin, and static security invariants ----
    def test_win_sign_name_1_workflow_wiring_and_security(self) -> None:
        sw_steps = self.release["jobs"]["sign-windows"]["steps"]

        # Step P0c must have id: product-parity and export validated product-name to GITHUB_OUTPUT.
        p0c_steps = [s for s in sw_steps if s.get("id") == "product-parity"]
        self.assertEqual(len(p0c_steps), 1, "expected exactly one Step P0c with id: product-parity")
        p0c_run = str(p0c_steps[0].get("run", ""))
        self.assertIn("shanjie.wxs", p0c_run)
        self.assertIn("product-name=$wxsProduct", p0c_run)
        self.assertIn("GITHUB_OUTPUT", p0c_run)

        expected_product_expr = "${{ steps.product-parity.outputs.product-name }}"

        # Step S1 (12 internal PEs) must NOT pass -ProgramName.
        signing_steps = [s for s in sw_steps if step_uses_win_sign_secret(s)]
        self.assertEqual(len(signing_steps), 3)
        s1, s2, s3 = signing_steps
        self.assertNotIn("-ProgramName", str(s1.get("run", "")))

        # Step B1 & B2 must consume steps.product-parity.outputs.product-name.
        for label, needle in (("Step B1", "build-msi.ps1 msi"), ("Step B2", "build-msi.ps1 setup")):
            matched = [s for s in sw_steps if needle in str(s.get("run", ""))]
            self.assertEqual(len(matched), 1, f"expected 1 step for {label}")
            self.assertEqual(
                (matched[0].get("env") or {}).get("SHANJIE_PRODUCT_NAME"),
                expected_product_expr,
                f"{label} must bind SHANJIE_PRODUCT_NAME to {expected_product_expr}",
            )

        # Step S2 (2 MSIs) and Step S3 (2 setup.exe) must bind SHANJIE_PRODUCT_NAME, assert non-empty,
        # and pass -ProgramName $env:SHANJIE_PRODUCT_NAME.
        for label, step in (("Step S2", s2), ("Step S3", s3)):
            env = step.get("env") or {}
            run_body = str(step.get("run", ""))
            self.assertEqual(
                env.get("SHANJIE_PRODUCT_NAME"),
                expected_product_expr,
                f"{label} must bind SHANJIE_PRODUCT_NAME to {expected_product_expr}",
            )
            self.assertIn(
                "[string]::IsNullOrWhiteSpace($env:SHANJIE_PRODUCT_NAME)",
                run_body,
                f"{label} must fail-closed if SHANJIE_PRODUCT_NAME is empty",
            )
            self.assertIn(
                "-ProgramName $env:SHANJIE_PRODUCT_NAME",
                run_body,
                f"{label} must pass -ProgramName $env:SHANJIE_PRODUCT_NAME",
            )

        # Step V1 must bind SHANJIE_PRODUCT_NAME, assert non-empty, omit -ProgramName on extracted
        # internal PEs ($toVerify), and enforce -ProgramName on final 4 installers ($finalSignVerify).
        v1 = next(s for s in sw_steps if s.get("id") == "verify-and-stage")
        self.assertEqual(
            (v1.get("env") or {}).get("SHANJIE_PRODUCT_NAME"),
            expected_product_expr,
            "Step V1 must bind SHANJIE_PRODUCT_NAME to steps.product-parity.outputs.product-name",
        )
        v1_run = str(v1.get("run", ""))
        self.assertIn("[string]::IsNullOrWhiteSpace($env:SHANJIE_PRODUCT_NAME)", v1_run)
        verify_lines = [
            line.strip()
            for line in v1_run.splitlines()
            if line.strip().startswith("./scripts/windows/sign-windows.ps1")
            and "-Mode VerifyFiles" in line
        ]
        self.assertEqual(len(verify_lines), 2, f"expected 2 VerifyFiles calls in Step V1, got {verify_lines!r}")
        self.assertIn("$toVerify.ToArray()", verify_lines[0])
        self.assertNotIn("-ProgramName", verify_lines[0])
        self.assertIn("$finalSignVerify.ToArray()", verify_lines[1])
        self.assertIn("-ProgramName $env:SHANJIE_PRODUCT_NAME", verify_lines[1])
        # S8-SEC-05: Step V1 verifies both final setup.exe leaf signer cert SHA-256 against ALLOWED_SIGNER_CERT_SHA256.
        self.assertIn("3b52bb5bc1643076f8e7ea4fe2db3a5b0aeb43ebb028fdb590decf2f9626bb95", v1_run)
        self.assertIn("Get-AuthenticodeSignature", v1_run)
        self.assertIn("GetCertHashString('SHA256')", v1_run)
        self.assertIn("bopomola-$v-x64-setup.exe", v1_run)
        self.assertIn("bopomola-$v-arm64-setup.exe", v1_run)
        # S8-SEC-03: build-windows keeps wintrust.dll in $forbiddenNet with shanjie-settings.exe-only exemption.
        bw_run = "\n".join(str(s.get("run", "")) for s in self.release["jobs"]["build-windows"]["steps"])
        self.assertIn("'wintrust.dll'", bw_run)
        self.assertIn(
            "if ($name -ceq 'shanjie-settings.exe' -and ($d -eq 'winhttp.dll' -or $d -eq 'wintrust.dll')) { continue }",
            bw_run,
        )

        # ci.yml windows job must install pinned Microsoft JDK 21.0.7 BEFORE test-sign-windows.ps1 (SEC-NAME-09).
        win_steps = self.ci["jobs"]["windows"]["steps"]
        java_indices = [
            idx
            for idx, s in enumerate(win_steps)
            if str(s.get("uses", "")).lower().startswith("actions/setup-java")
        ]
        test_indices = [
            idx
            for idx, s in enumerate(win_steps)
            if "scripts/windows/test-sign-windows.ps1" in str(s.get("run", ""))
        ]
        self.assertEqual(len(java_indices), 1, "ci.yml windows job must pin Microsoft JDK 21.0.7 once")
        self.assert_pinned_microsoft_jdk_step(win_steps[java_indices[0]], "ci.yml windows")
        self.assertEqual(len(test_indices), 1, "ci.yml windows job must run test-sign-windows.ps1 once")
        self.assertTrue(
            step_is_active_gate(win_steps[test_indices[0]]),
            "ci.yml windows job test-sign-windows.ps1 step must be an unconditional active gate",
        )
        self.assertLess(
            java_indices[0],
            test_indices[0],
            "ci.yml windows job must setup Microsoft JDK 21.0.7 before running test-sign-windows.ps1",
        )

        # Static security invariants in scripts/windows/sign-windows.ps1.
        for token in (
            "'-cp'",
            "'--source'",
            "'21'",
            "'WIN_SIGN_PROGRAM_NAME_B64'",
            "'_JAVA_LAUNCHER_DEBUG'",
            "$PSBoundParameters.ContainsKey('ProgramName')",
            "$PSBoundParameters.ContainsKey('ExpectedProgramName')",
            "1.3.6.1.4.1.311.2.1.12",
            "1.3.6.1.4.1.311.2.1.4",
            "1.3.6.1.4.1.311.2.4.1",
            "0x00000400",
            "AsnEncodingRules]::DER",
            "ShanjieWinSign.Crypt32OpusNative",
            "function Test-ValidatedProgramName",
            "function Resolve-JsignNameLauncherPath",
            "function Get-SpcSpOpusProgramNameFromCmsBytes",
            "function Get-AuthenticodeProgramName",
            "function Test-AuthenticodeProgramName",
        ):
            self.assertIn(token, self.sign_ps1, f"sign-windows.ps1 missing required invariant {token!r}")

        # Static security invariants in scripts/windows/JsignNameLauncher.java.
        for token in (
            "WIN_SIGN_PROGRAM_NAME_B64",
            "CodingErrorAction.REPORT",
            "Base64.getEncoder().encodeToString(",
            "isBlank()",
            "Character.FORMAT",
            "Character.isSurrogate(",
            'arg.equals("-")',
            'arg.equals("--")',
            'arg.startsWith("-n")',
            'arg.startsWith("--n")',
            "net.jsign.JsignCLI.main(",
        ):
            self.assertIn(token, self.launcher_java, f"JsignNameLauncher.java missing required invariant {token!r}")
        self.assertNotIn("WIN_SIGN_STOREPASS", self.launcher_java)

    def test_allowed_signer_cert_sha256_parity_between_updater_rs_and_release_yml(self) -> None:
        rust_pins = extract_rust_allowed_signer_pins(UPDATER_RS_PATH.read_text(encoding="utf-8"))
        sw_steps = self.release["jobs"]["sign-windows"]["steps"]
        v1 = next(s for s in sw_steps if s.get("id") == "verify-and-stage")
        release_pins = extract_powershell_allowed_signer_pins(str(v1.get("run", "")))

        # Single-source parity: exact set and order equality between updater.rs and release.yml.
        self.assertEqual(
            release_pins,
            rust_pins,
            "release.yml $allowedSignerSha256 must match windows/settings/src/updater.rs ALLOWED_SIGNER_CERT_SHA256 exactly",
        )
        self.assertIn(
            "3b52bb5bc1643076f8e7ea4fe2db3a5b0aeb43ebb028fdb590decf2f9626bb95",
            rust_pins,
        )

    def test_allowed_signer_cert_sha256_extractors_handle_comments_and_reject_tampering(self) -> None:
        p1 = "3b52bb5bc1643076f8e7ea4fe2db3a5b0aeb43ebb028fdb590decf2f9626bb95"
        p2 = "11" * 32
        rust_bytes_1 = ", ".join(f"0x{b:02x}" for b in bytes.fromhex(p1))
        rust_bytes_2 = ", ".join(f"0x{b:02x}" for b in bytes.fromhex(p2))

        # PowerShell: `# comment (v1.4.0)` before/after entries and `<# block (comment) #>` never truncate `@(...)`.
        ps_with_comments = (
            "$allowedSignerSha256 = @(\n"
            "  # active cert (v1.4.0)\n"
            f"  '{p1}', # current leaf (valid 2026-2027)\n"
            "  <# planned rotation (v1.5.0) #>\n"
            f"  '{p2}' # next leaf (pending)\n"
            ")\n"
        )
        self.assertEqual(extract_powershell_allowed_signer_pins(ps_with_comments), [p1, p2])

        # PowerShell: `$allowedSignerSha256 += '...'` or a second assignment must be rejected.
        ps_append = f"$allowedSignerSha256 = @(\n  '{p1}'\n)\n$allowedSignerSha256 += '{p2}'\n"
        with self.assertRaises(ValueError):
            extract_powershell_allowed_signer_pins(ps_append)
        ps_reassign = f"$allowedSignerSha256 = @('{p1}')\n$allowedSignerSha256 = @('{p2}')\n"
        with self.assertRaises(ValueError):
            extract_powershell_allowed_signer_pins(ps_reassign)

        # Rust: `// ... ];` line comment and `/* [PIN2], */` block comment are stripped before parsing.
        rust_with_comments = (
            "pub const ALLOWED_SIGNER_CERT_SHA256: &[[u8; 32]] = &[\n"
            "    // active cert (note: ]; in comment must not end slice)\n"
            f"    [{rust_bytes_1}],\n"
            f"    /* commented out cert: [{rust_bytes_2}], */\n"
            "];\n"
        )
        self.assertEqual(extract_rust_allowed_signer_pins(rust_with_comments), [p1])

        # Rust: two valid entries parse in exact order.
        rust_two = (
            "pub const ALLOWED_SIGNER_CERT_SHA256: &[[u8; 32]] = &[\n"
            f"    [{rust_bytes_1}],\n"
            f"    [{rust_bytes_2}],\n"
            "];\n"
        )
        self.assertEqual(extract_rust_allowed_signer_pins(rust_two), [p1, p2])

        # Rust: bare const identifier outside `[...]` must be rejected (no silent ignore).
        rust_bare_ident = (
            "pub const ALLOWED_SIGNER_CERT_SHA256: &[[u8; 32]] = &[\n"
            f"    [{rust_bytes_1}],\n"
            "    SECOND_CERT,\n"
            "];\n"
        )
        with self.assertRaises(ValueError):
            extract_rust_allowed_signer_pins(rust_bare_ident)

    # ---- REL-WINFEED-UBUNTU-1: sign-windows-feed on ubuntu-24.04 with OpenSSL 3 + memfd ----
    def test_sign_windows_feed_ubuntu_structure_and_isolation(self) -> None:
        job = self.release["jobs"]["sign-windows-feed"]
        self.assertEqual(job.get("runs-on"), "ubuntu-24.04")
        self.assertEqual(job.get("environment"), "release")
        self.assertEqual(job.get("permissions"), {"contents": "read"})
        self.assertEqual(normalize_needs(job), ["build", "sign-windows"])
        self.assertEqual(
            (job.get("outputs") or {}).get("manifest-sha256"),
            "${{ steps.verify.outputs.manifest-sha256 }}",
        )

        steps = job["steps"]
        job_dump = json.dumps(job)
        for forbidden in ("actions/checkout", "Sparkle-", "sign_update", "curl ", "swift "):
            self.assertNotIn(forbidden, job_dump, f"sign-windows-feed must not contain {forbidden!r}")

        self.assertNotIn("secrets.", json.dumps(self.release.get("env") or {}))
        self.assertNotIn("secrets.", json.dumps(job.get("env") or {}))

        secret_steps = [s.get("name") for s in steps if "secrets." in json.dumps(s)]
        self.assertEqual(secret_steps, ["Require the feed key", "Sign the manifest"])
        for s in steps:
            if s.get("name") in secret_steps:
                self.assertEqual(
                    s.get("env") or {},
                    {"SPARKLE_PRIVATE_KEY": "${{ secrets.SPARKLE_PRIVATE_KEY }}"},
                    f"step {s.get('name')!r} must bind only SPARKLE_PRIVATE_KEY to secrets.SPARKLE_PRIVATE_KEY",
                )

        sign_step = next(s for s in steps if s.get("name") == "Sign the manifest")
        sign_run = str(sign_step.get("run", ""))
        self.assertIn("umask 077", sign_run)
        self.assertIn("set -euo pipefail", sign_run)
        self.assertIn('os.environ.pop("SPARKLE_PRIVATE_KEY"', sign_run)
        self.assertIn("os.memfd_create(", sign_run)
        self.assertIn("302e020100300506032b657004220420", sign_run)
        self.assertIn("302a300506032b6570032100", sign_run)

        verify_step = next(s for s in steps if s.get("id") == "verify")
        self.assertEqual(verify_step.get("name"), "Verify the signature with OpenSSL")
        verify_run = str(verify_step.get("run", ""))
        self.assertIn("umask 077", verify_run)
        self.assertIn("set -euo pipefail", verify_run)
        self.assertIn("openssl pkeyutl -verify -rawin -pubin", verify_run)
        self.assertNotIn("secrets.", json.dumps(verify_step))

        # Independent downstream verifier job must have no environment and zero secrets.
        verify_job = self.release["jobs"]["verify-windows-feed"]
        self.assertEqual(verify_job.get("runs-on"), "ubuntu-24.04")
        self.assertNotIn("environment", verify_job)
        self.assertNotIn("secrets.", json.dumps(verify_job))

    def test_sign_windows_feed_ed25519_rfc8032_and_workflow_roundtrip(self) -> None:
        job = self.release["jobs"]["sign-windows-feed"]
        steps = job["steps"]
        sign_run = str(next(s for s in steps if s.get("name") == "Sign the manifest")["run"])
        verify_run = str(next(s for s in steps if s.get("id") == "verify")["run"])

        # Extract RFC 8410 DER prefixes directly from release.yml so tests cannot drift.
        pkcs8_m = re.search(r'PKCS8_PREFIX\s*=\s*bytes\.fromhex\("([0-9a-f]+)"\)', sign_run)
        spki_m = re.search(r'SPKI_PREFIX\s*=\s*bytes\.fromhex\("([0-9a-f]+)"\)', sign_run)
        self.assertIsNotNone(pkcs8_m)
        self.assertIsNotNone(spki_m)
        assert pkcs8_m is not None and spki_m is not None
        pkcs8_prefix = bytes.fromhex(pkcs8_m.group(1))
        spki_prefix = bytes.fromhex(spki_m.group(1))

        must_run = sys.platform == "linux" or bool(os.environ.get("CI"))
        has_memfd = hasattr(os, "memfd_create")
        if not has_memfd:
            if must_run:
                self.fail("os.memfd_create is required on Linux / CI")
            self.skipTest("os.memfd_create + Linux /proc/self/fd workflow test runs on Linux CI")

        def run_bash(script: str, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
            return subprocess.run(
                ["bash", "-c", script],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )

        # (a) Direct DER + os.memfd_create + OpenSSL 3 primitive KATs (RFC 8032 Test Vectors 2 & 3).
        rfc8032_vectors = [
            (
                "vector2",
                bytes.fromhex("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb"),
                bytes.fromhex("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"),
                bytes.fromhex("72"),
                bytes.fromhex(
                    "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da"
                    "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
                ),
            ),
            (
                "vector3",
                bytes.fromhex("c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7"),
                bytes.fromhex("fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025"),
                bytes.fromhex("af82"),
                bytes.fromhex(
                    "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac"
                    "18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a"
                ),
            ),
        ]
        with tempfile.TemporaryDirectory() as tmp:
            for name, seed, want_pub, msg, want_sig in rfc8032_vectors:
                msg_path = pathlib.Path(tmp) / f"{name}.bin"
                pub_path = pathlib.Path(tmp) / f"{name}.pub.der"
                sig_path = pathlib.Path(tmp) / f"{name}.sig"
                msg_path.write_bytes(msg)
                fd = os.memfd_create("ed25519-kat", os.MFD_CLOEXEC)
                try:
                    os.write(fd, pkcs8_prefix + seed)
                    os.lseek(fd, 0, os.SEEK_SET)
                    pub_res = subprocess.run(
                        ["openssl", "pkey", "-inform", "DER", "-in", f"/proc/self/fd/{fd}", "-pubout", "-outform", "DER"],
                        pass_fds=(fd,),
                        capture_output=True,
                        check=True,
                    )
                    self.assertEqual(pub_res.stdout, spki_prefix + want_pub, name)
                    os.lseek(fd, 0, os.SEEK_SET)
                    sig_res = subprocess.run(
                        ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", f"/proc/self/fd/{fd}", "-keyform", "DER", "-in", str(msg_path)],
                        pass_fds=(fd,),
                        capture_output=True,
                        check=True,
                    )
                    self.assertEqual(sig_res.stdout, want_sig, name)
                finally:
                    os.close(fd)
                pub_path.write_bytes(spki_prefix + want_pub)
                sig_path.write_bytes(want_sig)
                ver_res = subprocess.run(
                    ["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", str(pub_path), "-keyform", "DER", "-in", str(msg_path), "-sigfile", str(sig_path)],
                    capture_output=True,
                    check=False,
                )
                self.assertEqual(ver_res.returncode, 0, f"{name}: {ver_res.stderr!r}")

            # (b) Verify-only extracted `Verify the signature with OpenSSL` step against 4-line M2 vector (updater.rs),
            # and verify legacy 3-line V100 manifest is rejected now that sha256_arm64 is mandatory (S8-SEC-02).
            m2_dir = pathlib.Path(tmp) / "m2"
            (m2_dir / "feed-body").mkdir(parents=True)
            (m2_dir / "windows-feed").mkdir(parents=True)
            m2_body = (
                "format=shanjie-windows-update-v1\n"
                "version=2.0.1\n"
                "sha256_x64=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"
                "sha256_arm64=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n"
            )
            m2_sig = "zGb99d59jQqE94m5vq4Tnjmy8qfVHMlS/q4XOZFXiqoqlVFmqAbBFgFOokx6nK64B7L2Zm2yWt1krluRe8yuDA=="
            m2_pub = "fjuYpRHh1M3tlF9pTaEL0DEyB6/BnkZ640Fw7W3o7qY="
            (m2_dir / "feed-body" / "body.txt").write_text(m2_body, encoding="ascii")
            m2_manifest = m2_body + f"ed25519={m2_sig}\n"
            (m2_dir / "windows-feed" / "windows-update.txt").write_text(m2_manifest, encoding="ascii")
            m2_out = m2_dir / "github_output.txt"
            m2_out.write_text("", encoding="ascii")
            base_env = {"PATH": os.environ["PATH"], "HOME": tmp}
            res = run_bash(
                verify_run,
                {**base_env, "RUNNER_TEMP": str(m2_dir), "FEED_PUBLIC_KEY": m2_pub, "GITHUB_OUTPUT": str(m2_out)},
            )
            self.assertEqual(res.returncode, 0, f"M2 verify failed: {res.stderr}")
            self.assertEqual(
                m2_out.read_text(encoding="ascii").splitlines(),
                [f"manifest-sha256={hashlib.sha256(m2_manifest.encode('ascii')).hexdigest()}"],
            )

            # Legacy 3-line V100 manifest must be rejected by the 5-line check.
            v100_dir = pathlib.Path(tmp) / "v100"
            (v100_dir / "feed-body").mkdir(parents=True)
            (v100_dir / "windows-feed").mkdir(parents=True)
            v100_body = (
                "format=shanjie-windows-update-v1\n"
                "version=1.0.0\n"
                "sha256_x64=c23c5d35a44c0cb25d4240dd36a1597b0938b94fcc2701766d2988a6a5471f07\n"
            )
            v100_sig = "d006sHAaabNvEsF82RslL7aHmCfd2zGHXwDq92gt4ur68vjYEFvH8hCmmZXJ8glcCtLDYQWQsy8S66WZtcx2CA=="
            v100_pub = "lsKol8Y+PWZ1qCmwEtNjy2FZfuibIbBRWmu6LCwXXfc="
            (v100_dir / "feed-body" / "body.txt").write_text(v100_body, encoding="ascii")
            (v100_dir / "windows-feed" / "windows-update.txt").write_text(v100_body + f"ed25519={v100_sig}\n", encoding="ascii")
            v100_out = v100_dir / "github_output.txt"
            v100_out.write_text("", encoding="ascii")
            res = run_bash(
                verify_run,
                {**base_env, "RUNNER_TEMP": str(v100_dir), "FEED_PUBLIC_KEY": v100_pub, "GITHUB_OUTPUT": str(v100_out)},
            )
            self.assertNotEqual(res.returncode, 0, "legacy 3-line manifest must be rejected")
            self.assertEqual(v100_out.read_text(encoding="ascii"), "")

            # (c) End-to-end extracted `Sign the manifest` -> `Verify the signature with OpenSSL` with FEED_TEST_SEED.
            feed_seed = b"shanjie-win-update-feed-test-key"
            feed_seed_b64 = base64.b64encode(feed_seed).decode("ascii")
            fd = os.memfd_create("ed25519-pub", os.MFD_CLOEXEC)
            try:
                os.write(fd, pkcs8_prefix + feed_seed)
                os.lseek(fd, 0, os.SEEK_SET)
                pub_der = subprocess.run(
                    ["openssl", "pkey", "-inform", "DER", "-in", f"/proc/self/fd/{fd}", "-pubout", "-outform", "DER"],
                    pass_fds=(fd,),
                    capture_output=True,
                    check=True,
                ).stdout
            finally:
                os.close(fd)
            feed_pub_b64 = base64.b64encode(pub_der[12:]).decode("ascii")
            valid_body = (
                "format=shanjie-windows-update-v1\n"
                "version=0.0.0\n"
                "sha256_x64=5115555dfdc9f6a5c4a81d16379d5481da2fa877e0d2bfbcfea74a26bb2c9241\n"
                "sha256_arm64=6226666eed0a7b6d5b92e27480e6592eb3b088f1e3c0cd0fb85b37cc3d0352ab\n"
            )

            e2e_dir = pathlib.Path(tmp) / "e2e"
            (e2e_dir / "feed-body").mkdir(parents=True)
            (e2e_dir / "feed-body" / "body.txt").write_text(valid_body, encoding="ascii")

            # Wrap openssl to assert SPARKLE_PRIVATE_KEY is completely unset (not even empty) in child env
            # and record every openssl subcommand invoked.
            wrap_bin = pathlib.Path(tmp) / "wrap-bin"
            wrap_bin.mkdir()
            real_openssl = shutil.which("openssl")
            self.assertIsNotNone(real_openssl, "openssl must be on PATH")
            assert real_openssl is not None
            call_log = e2e_dir / "openssl-calls.log"
            wrapper = wrap_bin / "openssl"
            wrapper.write_text(
                "#!/bin/sh\n"
                'if [ "${SPARKLE_PRIVATE_KEY+x}" = x ]; then echo LEAK >&2; exit 99; fi\n'
                f'printf "%s\\n" "$1" >> {shlex.quote(str(call_log))}\n'
                f'exec {shlex.quote(real_openssl)} "$@"\n',
                encoding="ascii",
            )
            wrapper.chmod(wrapper.stat().st_mode | stat.S_IXUSR)

            res = run_bash(
                sign_run,
                {
                    **base_env,
                    "PATH": f"{wrap_bin}:{os.environ['PATH']}",
                    "RUNNER_TEMP": str(e2e_dir),
                    "FEED_PUBLIC_KEY": feed_pub_b64,
                    "SPARKLE_PRIVATE_KEY": feed_seed_b64,
                },
            )
            self.assertEqual(res.returncode, 0, f"e2e sign failed: {res.stderr}")
            self.assertEqual(call_log.read_text(encoding="ascii").splitlines(), ["pkey", "pkeyutl"])
            manifest_path = e2e_dir / "windows-feed" / "windows-update.txt"
            manifest_text = manifest_path.read_text(encoding="ascii")
            self.assertTrue(manifest_text.startswith(valid_body))
            self.assertRegex(manifest_text.splitlines()[-1], r"^ed25519=[A-Za-z0-9+/]{86}==$")

            e2e_out = e2e_dir / "github_output.txt"
            e2e_out.write_text("", encoding="ascii")
            res = run_bash(
                verify_run,
                {**base_env, "RUNNER_TEMP": str(e2e_dir), "FEED_PUBLIC_KEY": feed_pub_b64, "GITHUB_OUTPUT": str(e2e_out)},
            )
            self.assertEqual(res.returncode, 0, f"e2e verify failed: {res.stderr}")
            self.assertEqual(
                e2e_out.read_text(encoding="ascii").splitlines(),
                [f"manifest-sha256={hashlib.sha256(manifest_text.encode('ascii')).hexdigest()}"],
            )

            # (d) Negative tests through extracted workflow scripts.
            # 1. Reject non-manifest bodies (0x72, 0xaf82, and legacy 3-line body missing sha256_arm64).
            for tag, raw_body in (("vec2", b"\x72"), ("vec3", b"\xaf\x82"), ("missing-arm64", v100_body.encode("ascii"))):
                neg_dir = pathlib.Path(tmp) / f"neg-body-{tag}"
                (neg_dir / "feed-body").mkdir(parents=True)
                (neg_dir / "feed-body" / "body.txt").write_bytes(raw_body)
                r = run_bash(
                    sign_run,
                    {**base_env, "RUNNER_TEMP": str(neg_dir), "FEED_PUBLIC_KEY": feed_pub_b64, "SPARKLE_PRIVATE_KEY": feed_seed_b64},
                )
                self.assertNotEqual(r.returncode, 0, f"non-manifest {tag} must be rejected")
                self.assertFalse((neg_dir / "windows-feed" / "windows-update.txt").exists())
                self.assertNotIn(feed_seed_b64, r.stderr + r.stdout)

            # 2. Reject non-canonical base64 padding bits in SPARKLE_PRIVATE_KEY (and never echo secret).
            # Pick a char with low 2 padding bits non-zero (index % 4 != 0).
            alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
            orig_idx = alphabet.index(feed_seed_b64[-2])
            bad_pad_seed = feed_seed_b64[:-2] + alphabet[(orig_idx & ~0x3) | 0x1] + "="
            neg_pad = pathlib.Path(tmp) / "neg-pad"
            (neg_pad / "feed-body").mkdir(parents=True)
            (neg_pad / "feed-body" / "body.txt").write_text(valid_body, encoding="ascii")
            r = run_bash(
                sign_run,
                {**base_env, "RUNNER_TEMP": str(neg_pad), "FEED_PUBLIC_KEY": feed_pub_b64, "SPARKLE_PRIVATE_KEY": bad_pad_seed},
            )
            self.assertNotEqual(r.returncode, 0, "non-canonical base64 seed must fail")
            self.assertFalse((neg_pad / "windows-feed" / "windows-update.txt").exists())
            self.assertNotIn(bad_pad_seed, r.stderr + r.stdout)

            # 3. Reject 31-byte seed.
            short_seed_b64 = base64.b64encode(feed_seed[:31]).decode("ascii")
            neg_short = pathlib.Path(tmp) / "neg-short"
            (neg_short / "feed-body").mkdir(parents=True)
            (neg_short / "feed-body" / "body.txt").write_text(valid_body, encoding="ascii")
            r = run_bash(
                sign_run,
                {**base_env, "RUNNER_TEMP": str(neg_short), "FEED_PUBLIC_KEY": feed_pub_b64, "SPARKLE_PRIVATE_KEY": short_seed_b64},
            )
            self.assertNotEqual(r.returncode, 0, "31-byte seed must fail")
            self.assertFalse((neg_short / "windows-feed" / "windows-update.txt").exists())
            self.assertNotIn(short_seed_b64, r.stderr + r.stdout)

            # 4. Reject pubkey mismatch.
            neg_pk = pathlib.Path(tmp) / "neg-pk"
            (neg_pk / "feed-body").mkdir(parents=True)
            (neg_pk / "feed-body" / "body.txt").write_text(valid_body, encoding="ascii")
            r = run_bash(
                sign_run,
                {**base_env, "RUNNER_TEMP": str(neg_pk), "FEED_PUBLIC_KEY": v100_pub, "SPARKLE_PRIVATE_KEY": feed_seed_b64},
            )
            self.assertNotEqual(r.returncode, 0, "pubkey mismatch must fail")
            self.assertFalse((neg_pk / "windows-feed" / "windows-update.txt").exists())
            self.assertNotIn(feed_seed_b64, r.stderr + r.stdout)

            # 5. Propagate openssl non-zero exit cleanly on BOTH pkey derivation and pkeyutl signing.
            fail_pkey_bin = pathlib.Path(tmp) / "fail-pkey-bin"
            fail_pkey_bin.mkdir()
            fake_pkey = fail_pkey_bin / "openssl"
            fake_pkey.write_text("#!/bin/sh\nexit 17\n", encoding="ascii")
            fake_pkey.chmod(fake_pkey.stat().st_mode | stat.S_IXUSR)
            neg_ssl_pkey = pathlib.Path(tmp) / "neg-ssl-pkey"
            (neg_ssl_pkey / "feed-body").mkdir(parents=True)
            (neg_ssl_pkey / "feed-body" / "body.txt").write_text(valid_body, encoding="ascii")
            r = run_bash(
                sign_run,
                {
                    **base_env,
                    "PATH": f"{fail_pkey_bin}:{os.environ['PATH']}",
                    "RUNNER_TEMP": str(neg_ssl_pkey),
                    "FEED_PUBLIC_KEY": feed_pub_b64,
                    "SPARKLE_PRIVATE_KEY": feed_seed_b64,
                },
            )
            self.assertNotEqual(r.returncode, 0, "openssl pkey failure must fail signing step")
            self.assertIn("openssl failed to derive Ed25519 public key", r.stderr)
            self.assertFalse((neg_ssl_pkey / "windows-feed" / "windows-update.txt").exists())
            self.assertNotIn(feed_seed_b64, r.stderr + r.stdout)

            fail_sign_bin = pathlib.Path(tmp) / "fail-sign-bin"
            fail_sign_bin.mkdir()
            fake_sign = fail_sign_bin / "openssl"
            fake_sign.write_text(
                "#!/bin/sh\n"
                'if [ "$1" = "pkeyutl" ]; then exit 19; fi\n'
                f'exec {shlex.quote(real_openssl)} "$@"\n',
                encoding="ascii",
            )
            fake_sign.chmod(fake_sign.stat().st_mode | stat.S_IXUSR)
            neg_ssl_sign = pathlib.Path(tmp) / "neg-ssl-sign"
            (neg_ssl_sign / "feed-body").mkdir(parents=True)
            (neg_ssl_sign / "feed-body" / "body.txt").write_text(valid_body, encoding="ascii")
            r = run_bash(
                sign_run,
                {
                    **base_env,
                    "PATH": f"{fail_sign_bin}:{os.environ['PATH']}",
                    "RUNNER_TEMP": str(neg_ssl_sign),
                    "FEED_PUBLIC_KEY": feed_pub_b64,
                    "SPARKLE_PRIVATE_KEY": feed_seed_b64,
                },
            )
            self.assertNotEqual(r.returncode, 0, "openssl pkeyutl -sign failure must fail signing step")
            self.assertIn("openssl failed to sign manifest body", r.stderr)
            self.assertFalse((neg_ssl_sign / "windows-feed" / "windows-update.txt").exists())
            self.assertNotIn(feed_seed_b64, r.stderr + r.stdout)

            # 6. Reject tampered signature, non-canonical signature padding, and tampered body in Verify step,
            # leaving GITHUB_OUTPUT empty on every failure.
            sig_line = manifest_text.splitlines()[-1].removeprefix("ed25519=")
            tampered_sig = ("A" if sig_line[0] != "A" else "B") + sig_line[1:]
            tampered_body = valid_body.replace("version=0.0.0\n", "version=0.0.1\n")
            sig_last_idx = alphabet.index(sig_line[-3])
            bad_pad_sig = sig_line[:-3] + alphabet[(sig_last_idx & ~0xF) | 0x1] + "=="
            for case_name, ref_body, signed_manifest in (
                ("tampered-sig", valid_body, valid_body + f"ed25519={tampered_sig}\n"),
                ("bad-pad-sig", valid_body, valid_body + f"ed25519={bad_pad_sig}\n"),
                ("body-mismatch", valid_body, tampered_body + f"ed25519={sig_line}\n"),
                ("tampered-body", tampered_body, tampered_body + f"ed25519={sig_line}\n"),
            ):
                tamper_dir = pathlib.Path(tmp) / f"neg-{case_name}"
                (tamper_dir / "feed-body").mkdir(parents=True)
                (tamper_dir / "windows-feed").mkdir(parents=True)
                (tamper_dir / "feed-body" / "body.txt").write_text(ref_body, encoding="ascii")
                (tamper_dir / "windows-feed" / "windows-update.txt").write_text(signed_manifest, encoding="ascii")
                t_out = tamper_dir / "out.txt"
                t_out.write_text("", encoding="ascii")
                r = run_bash(
                    verify_run,
                    {**base_env, "RUNNER_TEMP": str(tamper_dir), "FEED_PUBLIC_KEY": feed_pub_b64, "GITHUB_OUTPUT": str(t_out)},
                )
                self.assertNotEqual(r.returncode, 0, f"{case_name} must fail verify")
                self.assertEqual(t_out.read_text(encoding="ascii"), "", f"{case_name} must leave GITHUB_OUTPUT empty")

    # ---- Publish feeds via stdin (no Linux 128 KiB MAX_ARG_STRLEN E2BIG on large appcast.xml) ----
    def test_publish_feeds_use_stdin_and_handle_large_payload(self) -> None:
        pub_steps = self.release["jobs"]["publish"]["steps"]
        by_name = {s.get("name"): str(s.get("run", "")) for s in pub_steps}
        appcast_run = by_name["Publish the appcast to main"]
        winfeed_run = by_name["Publish windows-update.txt to main"]
        for name, script in (
            ("Publish the appcast to main", appcast_run),
            ("Publish windows-update.txt to main", winfeed_run),
        ):
            active = "\n".join(l for l in script.splitlines() if not l.lstrip().startswith("#"))
            self.assertIn("--input -", active, f"{name} must pipe JSON payload via --input -")
            self.assertNotIn("-f content=", active, f"{name} must not pass base64 content on argv")

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = pathlib.Path(tmp)
            bin_dir = tmp_path / "bin"
            bin_dir.mkdir()
            capture_path = tmp_path / "put_payload.json"
            fake_gh = bin_dir / "gh"
            fake_gh.write_text(
                "#!/usr/bin/env python3\n"
                "import base64, json, os, pathlib, sys\n"
                "args = sys.argv[1:]\n"
                "if args[:1] == ['release'] and 'download' in args:\n"
                "    out = args[args.index('-O') + 1]\n"
                "    pat = args[args.index('-p') + 1]\n"
                "    sha = os.environ['FAKE_SETUP_ARM64_SHA256'] if 'arm64' in pat else os.environ['FAKE_SETUP_X64_SHA256']\n"
                "    pathlib.Path(out).write_text(sha + '  ' + pat.removesuffix('.sha256') + '\\n', encoding='ascii')\n"
                "    sys.exit(0)\n"
                "if args[:1] == ['api']:\n"
                "    if '-X' in args and args[args.index('-X') + 1] == 'PUT':\n"
                "        assert '--input' in args and args[args.index('--input') + 1] == '-', args\n"
                "        raw = sys.stdin.read()\n"
                "        pathlib.Path(os.environ['CAPTURE_PATH']).write_text(raw, encoding='utf-8')\n"
                "        sys.exit(0)\n"
                "    endpoint = next((a for a in args if a.startswith('repos/')), '')\n"
                "    if '/git/blobs/' in endpoint:\n"
                "        old_manifest = 'format=shanjie-windows-update-v1\\nversion=1.3.1\\n'\n"
                "        print(base64.b64encode(old_manifest.encode('ascii')).decode('ascii'))\n"
                "        sys.exit(0)\n"
                "    if '/contents/' in endpoint:\n"
                "        mode = os.environ['FAKE_MAIN_MODE']\n"
                "        if mode == 'absent':\n"
                "            sys.stderr.write('gh: Not Found (HTTP 404)\\n')\n"
                "            sys.exit(1)\n"
                "        print(mode)\n"
                "        sys.exit(0)\n"
                "sys.stderr.write(f'unexpected gh call: {args}\\n')\n"
                "sys.exit(2)\n",
                encoding="utf-8",
            )
            fake_gh.chmod(fake_gh.stat().st_mode | stat.S_IXUSR)

            # 1. Large (>128 KiB raw, >260 KiB base64) appcast.xml with existing main SHA and absent main.
            signed_dir = tmp_path / "signed"
            signed_dir.mkdir()
            large_appcast = b"<rss>" + (b"A" * 200_000) + b"</rss>\n"
            (signed_dir / "appcast.xml").write_bytes(large_appcast)
            for main_mode in ("1111111111111111111111111111111111111111", "absent"):
                capture_path.unlink(missing_ok=True)
                env = {
                    **os.environ,
                    "PATH": f"{bin_dir}:{os.environ['PATH']}",
                    "RUNNER_TEMP": str(tmp_path),
                    "GITHUB_REPOSITORY": "Nanako0129/BopoMola",
                    "GITHUB_REF_NAME": "v1.3.3",
                    "TAGGED": main_mode,
                    "FAKE_MAIN_MODE": main_mode,
                    "CAPTURE_PATH": str(capture_path),
                }
                proc = subprocess.run(["bash", "-c", appcast_run], env=env, capture_output=True, text=True)
                self.assertEqual(proc.returncode, 0, f"appcast ({main_mode}) failed:\n{proc.stdout}\n{proc.stderr}")
                payload = json.loads(capture_path.read_text(encoding="utf-8"))
                self.assertEqual(payload["branch"], "main")
                self.assertEqual(payload["message"], "chore(release): appcast for v1.3.3")
                self.assertEqual(base64.b64decode(payload["content"]), large_appcast)
                if main_mode == "absent":
                    self.assertNotIn("sha", payload)
                else:
                    self.assertEqual(payload["sha"], main_mode)

            # 2. windows-update.txt (4-line body + ed25519 signature) with existing main SHA and absent main.
            win_dir = tmp_path / "windows-feed"
            win_dir.mkdir()
            setup_x64_sha = "a" * 64
            setup_arm64_sha = "b" * 64
            manifest = (
                "format=shanjie-windows-update-v1\n"
                "version=1.3.3\n"
                f"sha256_x64={setup_x64_sha}\n"
                f"sha256_arm64={setup_arm64_sha}\n"
                "ed25519=AAAA\n"
            ).encode("ascii")
            (win_dir / "windows-update.txt").write_bytes(manifest)
            for main_mode in ("2222222222222222222222222222222222222222", "absent"):
                capture_path.unlink(missing_ok=True)
                env = {
                    **os.environ,
                    "PATH": f"{bin_dir}:{os.environ['PATH']}",
                    "RUNNER_TEMP": str(tmp_path),
                    "GITHUB_REPOSITORY": "Nanako0129/BopoMola",
                    "GITHUB_REF_NAME": "v1.3.3",
                    "WIN_X64_SETUP": "bopomola-1.3.3-x64-setup.exe",
                    "WIN_ARM64_SETUP": "bopomola-1.3.3-arm64-setup.exe",
                    "TAGGED": main_mode,
                    "FAKE_MAIN_MODE": main_mode,
                    "FAKE_SETUP_X64_SHA256": setup_x64_sha,
                    "FAKE_SETUP_ARM64_SHA256": setup_arm64_sha,
                    "CAPTURE_PATH": str(capture_path),
                }
                proc = subprocess.run(["bash", "-c", winfeed_run], env=env, capture_output=True, text=True)
                self.assertEqual(proc.returncode, 0, f"winfeed ({main_mode}) failed:\n{proc.stdout}\n{proc.stderr}")
                payload = json.loads(capture_path.read_text(encoding="utf-8"))
                self.assertEqual(payload["branch"], "main")
                self.assertEqual(payload["message"], "chore(release): windows-update.txt for v1.3.3")
                self.assertEqual(base64.b64decode(payload["content"]), manifest)
                if main_mode == "absent":
                    self.assertNotIn("sha", payload)
                else:
                    self.assertEqual(payload["sha"], main_mode)

            # Negative: mismatched sha256_arm64 against Release asset must fail without PUT.
            capture_path.unlink(missing_ok=True)
            bad_env = {
                **os.environ,
                "PATH": f"{bin_dir}:{os.environ['PATH']}",
                "RUNNER_TEMP": str(tmp_path),
                "GITHUB_REPOSITORY": "Nanako0129/BopoMola",
                "GITHUB_REF_NAME": "v1.3.3",
                "WIN_X64_SETUP": "bopomola-1.3.3-x64-setup.exe",
                "WIN_ARM64_SETUP": "bopomola-1.3.3-arm64-setup.exe",
                "TAGGED": "absent",
                "FAKE_MAIN_MODE": "absent",
                "FAKE_SETUP_X64_SHA256": setup_x64_sha,
                "FAKE_SETUP_ARM64_SHA256": "c" * 64,
                "CAPTURE_PATH": str(capture_path),
            }
            proc = subprocess.run(["bash", "-c", winfeed_run], env=bad_env, capture_output=True, text=True)
            self.assertNotEqual(proc.returncode, 0, "mismatched sha256_arm64 must fail publish")
            self.assertFalse(capture_path.exists())

    # ---- Encoding / BOM / LF / ASCII hygiene ----
    def test_file_encoding_and_line_endings(self) -> None:
        for ps1 in (SIGN_PS1_PATH, TEST_SIGN_PS1_PATH):
            raw = ps1.read_bytes()
            self.assertTrue(raw.startswith(b"\xef\xbb\xbf"), f"{ps1.name} must have UTF-8 BOM")
            self.assertNotIn(b"\r", raw, f"{ps1.name} must be LF-only")
            self.assertTrue(
                all(b < 128 for b in raw[3:]),
                f"{ps1.name} must be pure ASCII after UTF-8 BOM",
            )
        launcher_raw = LAUNCHER_JAVA_PATH.read_bytes()
        self.assertFalse(
            launcher_raw.startswith(b"\xef\xbb\xbf"),
            f"{LAUNCHER_JAVA_PATH.name} must not have UTF-8 BOM",
        )
        self.assertNotIn(b"\r", launcher_raw, f"{LAUNCHER_JAVA_PATH.name} must be LF-only")
        self.assertTrue(
            all(b < 128 for b in launcher_raw),
            f"{LAUNCHER_JAVA_PATH.name} must be pure 7-bit ASCII",
        )
        for non_bom in (
            RELEASE_YML_PATH,
            CI_YML_PATH,
            pathlib.Path(__file__).resolve(),
            CI_CHANGES_PATH,
            MAKEFILE_PATH,
        ):
            raw = non_bom.read_bytes()
            self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), f"{non_bom.name} must not have UTF-8 BOM")
            self.assertNotIn(b"\r", raw, f"{non_bom.name} must be LF-only")


if __name__ == "__main__":
    unittest.main()
