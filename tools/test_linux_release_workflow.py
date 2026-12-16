"""Offline static, YAML, GPG key-policy, host-env, and mock-S3 security regression suite
for the Linux GPG-signed APT/DNF repository & GitHub Release pipeline (LINUX-C9b; SEC-01..SEC-11).
Runs natively on both Apple Silicon macOS and Linux CI with zero skips.
"""

import contextlib
import io
import json
import os
import pathlib
import re
import shutil
import stat
import subprocess
import tempfile
import time
import types
import unittest


REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
RELEASE_YML_PATH = REPO_ROOT / ".github" / "workflows" / "release.yml"
LINUX_PKGS_YML_PATH = REPO_ROOT / ".github" / "workflows" / "linux-packages.yml"
CI_YML_PATH = REPO_ROOT / ".github" / "workflows" / "ci.yml"
MAKEFILE_PATH = REPO_ROOT / "Makefile"
DISTROS_JSON_PATH = REPO_ROOT / "packaging" / "linux" / "distros.json"
KEYRING_ASC_PATH = REPO_ROOT / "packaging" / "linux" / "bopomola-archive-keyring.asc"
BUILD_SH_PATH = REPO_ROOT / "packaging" / "linux" / "build.sh"
REPO_BUILD_SH_PATH = REPO_ROOT / "packaging" / "linux" / "repo-build.sh"
REPO_VERIFY_SH_PATH = REPO_ROOT / "packaging" / "linux" / "repo-verify.sh"
REPO_PUBLISH_R2_SH_PATH = REPO_ROOT / "packaging" / "linux" / "repo-publish-r2.sh"
SITE_INSTALL_HTML_PATH = REPO_ROOT / "site" / "install.html"
README_MD_PATH = REPO_ROOT / "README.md"
README_EN_MD_PATH = REPO_ROOT / "README.en.md"
LINUX_SPEC_MD_PATH = REPO_ROOT / "docs" / "spec" / "linux.md"

EXPECTED_PRODUCTION_PRIMARY_FPR = "4B8BB98026FF13EF7843713890B6CBC9051F9E24"
EXPECTED_PRODUCTION_UID = "BopoMola Package Signing <noreply@bopomola.dev>"
FULL_SHA_USES_RE = re.compile(r"^[^@\s]+@[0-9a-f]{40}$")
FPR_40_HEX_RE = re.compile(r"^[0-9A-F]{40}$")
REMOTE_GPGKEY_RE = re.compile(r"gpgkey\s*=\s*https?://", re.IGNORECASE)


def load_yaml(path: pathlib.Path) -> dict:
    try:
        import yaml  # type: ignore

        with path.open("r", encoding="utf-8") as fh:
            return yaml.safe_load(fh)
    except ModuleNotFoundError:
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
        return json.loads(proc.stdout)


def normalize_needs(job: dict) -> list[str]:
    needs = job.get("needs", [])
    if isinstance(needs, str):
        return [needs]
    return list(needs)


def step_uses_secret(step: dict) -> bool:
    return "secrets." in json.dumps(step)


def yaml_on_block(doc: dict) -> dict:
    # PyYAML 1.1 parses bare `on:` as boolean True; Ruby YAML -> JSON serializes boolean True key as "true".
    for key in ("on", True, "true"):
        if key in doc:
            return doc[key]
    raise KeyError("workflow YAML missing `on:` block")


def load_embedded_python(script_path: pathlib.Path) -> types.ModuleType:
    src = script_path.read_text(encoding="utf-8")
    start_marker = "<<'PY'\n"
    start_idx = src.index(start_marker) + len(start_marker)
    end_marker = "\nPY"
    end_idx = src.rindex(end_marker)
    py_src = src[start_idx:end_idx]
    mod_name = f"_embedded_{script_path.stem.replace('-', '_')}"
    mod = types.ModuleType(mod_name)
    mod.__file__ = str(script_path)
    exec(compile(py_src, str(script_path), "exec"), mod.__dict__)
    return mod


def parse_public_keyring_colons(keyring_path: pathlib.Path) -> dict:
    with tempfile.TemporaryDirectory(prefix="kr-show-") as tmp:
        gnupg_home = pathlib.Path(tmp) / "gnupg"
        gnupg_home.mkdir(mode=0o700)
        env = {"PATH": os.environ["PATH"], "HOME": str(gnupg_home), "GNUPGHOME": str(gnupg_home)}
        try:
            proc = subprocess.run(
                [
                    "gpg",
                    "--batch",
                    "--no-tty",
                    "--show-keys",
                    "--with-colons",
                    "--with-fingerprint",
                    str(keyring_path),
                ],
                env=env,
                check=True,
                capture_output=True,
                text=True,
            )
        finally:
            subprocess.run(["gpgconf", "--kill", "gpg-agent"], env=env, check=False, capture_output=True)

    pubs: list[dict] = []
    subs: list[dict] = []
    uids: list[dict] = []
    secret_records: list[str] = []
    current_key: dict | None = None

    for line in proc.stdout.splitlines():
        fields = line.split(":")
        rec = fields[0]
        if rec in ("sec", "ssb"):
            secret_records.append(line)
        elif rec == "pub":
            current_key = {
                "validity": fields[1],
                "algo": fields[3],
                "expiry": fields[6],
                "caps": fields[11],
                "fpr": None,
            }
            pubs.append(current_key)
        elif rec == "sub":
            current_key = {
                "validity": fields[1],
                "algo": fields[3],
                "expiry": fields[6],
                "caps": fields[11],
                "fpr": None,
            }
            subs.append(current_key)
        elif rec == "fpr":
            if current_key is not None and current_key["fpr"] is None:
                current_key["fpr"] = fields[9]
        elif rec == "uid":
            uids.append({"validity": fields[1], "uid": fields[9]})

    return {
        "pubs": pubs,
        "subs": subs,
        "uids": uids,
        "secret_records": secret_records,
    }


class TestLinuxReleaseWorkflowSecurity(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.release = load_yaml(RELEASE_YML_PATH)
        cls.linux_pkgs = load_yaml(LINUX_PKGS_YML_PATH)
        cls.ci = load_yaml(CI_YML_PATH)
        cls.makefile = MAKEFILE_PATH.read_text(encoding="utf-8")
        cls.distros = json.loads(DISTROS_JSON_PATH.read_text(encoding="utf-8"))
        cls.repo_build_src = REPO_BUILD_SH_PATH.read_text(encoding="utf-8")
        cls.repo_verify_src = REPO_VERIFY_SH_PATH.read_text(encoding="utf-8")
        cls.repo_publish_src = REPO_PUBLISH_R2_SH_PATH.read_text(encoding="utf-8")

    # ---- distros.json suite / releasever metadata ----
    def test_distros_json_suite_and_releasever(self) -> None:
        self.assertEqual(len(self.distros), 7)
        expected_suites = {
            "ubuntu-22.04": "jammy",
            "ubuntu-24.04": "noble",
            "ubuntu-26.04": "resolute",
            "debian-12": "bookworm",
            "debian-13": "trixie",
        }
        expected_relvers = {
            "fedora-44": "44",
            "fedora-45": "45",
        }
        for cell in self.distros:
            self.assertRegex(cell["image"], r"@sha256:[0-9a-f]{64}$")
            if cell["fmt"] == "deb":
                self.assertEqual(cell.get("suite"), expected_suites[cell["distro"]])
                self.assertNotIn("releasever", cell)
            elif cell["fmt"] == "rpm":
                self.assertEqual(cell.get("releasever"), expected_relvers[cell["distro"]])
                self.assertNotIn("suite", cell)
            else:
                self.fail(f"unexpected fmt: {cell['fmt']!r}")

    # ---- CI & Makefile registration ----
    def test_ci_and_makefile_registration(self) -> None:
        py_steps = self.ci["jobs"]["python"]["steps"]
        test_indices = [
            i for i, s in enumerate(py_steps) if "tools/test_linux_release_workflow.py" in str(s.get("run", ""))
        ]
        self.assertTrue(test_indices, "ci.yml python job must run tools/test_linux_release_workflow.py")
        sqv_indices = [
            i
            for i, s in enumerate(py_steps)
            if "apt-get install" in str(s.get("run", "")) and "sqv" in str(s.get("run", ""))
        ]
        self.assertTrue(sqv_indices, "ci.yml python job must install sqv")
        self.assertLess(
            sqv_indices[0],
            test_indices[0],
            "ci.yml python job must install sqv before running tools/test_linux_release_workflow.py",
        )
        self.assertIn("tools/test_linux_release_workflow.py", self.makefile)

    # ---- linux-packages.yml workflow_call, dry_run propagation, unsigned-manifest, PR smoke lock ----
    def test_linux_packages_workflow_call_and_pr_smoke_lock(self) -> None:
        on_blk = yaml_on_block(self.linux_pkgs)
        self.assertIn("workflow_call", on_blk)
        wc = on_blk["workflow_call"]
        self.assertEqual(wc["inputs"]["dry_run"]["type"], "boolean")
        self.assertIs(wc["inputs"]["dry_run"]["default"], False)
        self.assertEqual(
            set(wc["outputs"].keys()),
            {"unsigned-sums-sha256", "version", "data-version"},
        )

        # No actions/cache or rust-cache anywhere in linux-packages.yml jobs
        lp_jobs_dump = json.dumps(self.linux_pkgs["jobs"])
        self.assertNotIn("actions/cache", lp_jobs_dump)
        self.assertNotIn("rust-cache", lp_jobs_dump)

        # Every job calling build.sh host-env (except PR-only repo-smoke) must propagate BOPOMOLA_RELEASE_DRY_RUN
        for jname in ("data", "data-rpm", "engine", "install", "unsigned-manifest"):
            job = self.linux_pkgs["jobs"][jname]
            host_env_steps = [s for s in job["steps"] if "build.sh host-env" in str(s.get("run", ""))]
            self.assertEqual(len(host_env_steps), 1, f"{jname} must have 1 host-env step")
            env = host_env_steps[0].get("env") or {}
            self.assertEqual(
                env.get("BOPOMOLA_RELEASE_DRY_RUN"),
                "${{ inputs.dry_run && '1' || '0' }}",
                f"{jname} must propagate inputs.dry_run to BOPOMOLA_RELEASE_DRY_RUN",
            )

        # unsigned-manifest depends on all build + install jobs and uploads linux-unsigned-sums (7-day retention)
        um = self.linux_pkgs["jobs"]["unsigned-manifest"]
        self.assertEqual(set(normalize_needs(um)), {"matrix", "data", "data-rpm", "engine", "install"})
        self.assertEqual(um.get("permissions"), {"contents": "read"})
        self.assertNotIn("environment", um)
        self.assertNotIn("secrets.", json.dumps(um))
        um_uploads = [s for s in um["steps"] if str(s.get("uses", "")).startswith("actions/upload-artifact@")]
        self.assertEqual(len(um_uploads), 1)
        self.assertEqual(um_uploads[0]["with"]["name"], "linux-unsigned-sums")
        self.assertEqual(um_uploads[0]["with"]["retention-days"], 7)

        # PR-only smoke job MUST be strictly locked to pull_request and upload ZERO artifacts
        smoke = self.linux_pkgs["jobs"]["repo-smoke"]
        self.assertEqual(smoke.get("if"), "github.event_name == 'pull_request'")
        self.assertEqual(normalize_needs(smoke), ["unsigned-manifest"])
        self.assertNotIn("environment", smoke)
        self.assertNotIn("secrets.", json.dumps(smoke))
        smoke_uploads = [s for s in smoke["steps"] if "upload-artifact" in str(s.get("uses", ""))]
        self.assertEqual(smoke_uploads, [], "PR repo-smoke job must upload zero artifacts")
        smoke_text = json.dumps(smoke)
        self.assertIn("repo-build.sh --test-keyring", smoke_text)
        self.assertIn("repo-verify.sh --test-keyring", smoke_text)

        # All third-party actions pinned to 40-char SHAs + persist-credentials: false on every checkout
        for jname, job in self.linux_pkgs["jobs"].items():
            for s in job["steps"]:
                uses = s.get("uses")
                if uses:
                    self.assertRegex(uses, FULL_SHA_USES_RE, f"linux-packages.{jname}: unpinned action {uses}")
                    if uses.startswith("actions/checkout@"):
                        self.assertIs((s.get("with") or {}).get("persist-credentials"), False)

    # ---- release.yml topology, step-level secret isolation, fail-closed checks, publish ordering ----
    def test_release_yml_linux_topology_and_secret_isolation(self) -> None:
        jobs = self.release["jobs"]

        # 1. build-linux: reusable workflow call, NO environment, ZERO secrets
        bl = jobs["build-linux"]
        self.assertEqual(normalize_needs(bl), ["gate"])
        self.assertEqual(bl.get("uses"), "./.github/workflows/linux-packages.yml")
        self.assertEqual((bl.get("with") or {}).get("dry_run"), "${{ github.event_name == 'workflow_dispatch' }}")
        self.assertNotIn("environment", bl)
        self.assertNotIn("secrets", bl)
        self.assertNotIn("secrets.", json.dumps(bl))

        # 2. sign-linux: environment: release, ZERO job-level secrets, strict S0 -> S1 -> B1 -> S2 -> Upload isolation
        sl = jobs["sign-linux"]
        self.assertEqual(normalize_needs(sl), ["build-linux"])
        self.assertEqual(sl.get("environment"), "release")
        self.assertEqual(sl.get("permissions"), {"contents": "read"})
        self.assertNotIn("secrets.", json.dumps(sl.get("env") or {}))
        self.assertEqual(
            set((sl.get("outputs") or {}).keys()),
            {"version", "data-version", "repo-sums-sha256", "release-assets-sums-sha256"},
        )

        sl_steps = sl["steps"]
        sl_dump = json.dumps(sl)
        self.assertNotIn("--test-keyring", sl_dump, "release.yml sign-linux must NEVER use --test-keyring")
        self.assertNotIn("actions/cache", sl_dump)

        secret_steps = [(i, s) for i, s in enumerate(sl_steps) if step_uses_secret(s)]
        self.assertEqual(len(secret_steps), 2, "sign-linux must have exactly 2 secret-bearing steps (S1 and S2)")
        s1_idx, s1_step = secret_steps[0]
        s2_idx, s2_step = secret_steps[1]
        for s_step, subcmd in ((s1_step, "repo-build.sh s1"), (s2_step, "repo-build.sh s2")):
            self.assertEqual(
                s_step.get("env") or {},
                {
                    "LINUX_GPG_PRIVATE_KEY": "${{ secrets.LINUX_GPG_PRIVATE_KEY }}",
                    "LINUX_GPG_PASSPHRASE": "${{ secrets.LINUX_GPG_PASSPHRASE }}",
                },
            )
            run_body = str(s_step.get("run", ""))
            self.assertIn(subcmd, run_body)
            for forbidden in ("createrepo_c", "tar ", "apt-get", "download-artifact", "upload-artifact"):
                self.assertNotIn(forbidden, run_body)

        s0_idx = next(i for i, s in enumerate(sl_steps) if "repo-build.sh s0" in str(s.get("run", "")))
        b1_idx = next(i for i, s in enumerate(sl_steps) if "repo-build.sh b1" in str(s.get("run", "")))
        mf_idx = next(i for i, s in enumerate(sl_steps) if "repo-build.sh manifests" in str(s.get("run", "")))
        cleanup_steps = [s for s in sl_steps if "gpgconf --kill gpg-agent" in str(s.get("run", ""))]
        self.assertEqual(len(cleanup_steps), 1)
        self.assertEqual(cleanup_steps[0].get("if"), "always()")
        self.assertFalse(step_uses_secret(cleanup_steps[0]))
        self.assertIn('GNUPGHOME="$d" gpgconf --kill gpg-agent', str(cleanup_steps[0].get("run", "")))
        self.assertLess(s0_idx, s1_idx)
        self.assertLess(s1_idx, b1_idx)
        self.assertLess(b1_idx, s2_idx)
        self.assertLess(s2_idx, mf_idx)

        sl_upload_steps = [
            s for s in sl_steps if str(s.get("uses", "")).startswith("actions/upload-artifact@")
        ]
        sl_uploads = [(s.get("with") or {}).get("name") for s in sl_upload_steps]
        self.assertEqual(sl_uploads, ["linux-repo-signed", "linux-release-assets"])
        for ustep in sl_upload_steps:
            self.assertEqual((ustep.get("with") or {}).get("retention-days"), 7)

        # 3. verify-linux-repo: NO environment, ZERO secrets, identical pinned EXPECTED_LINUX_GPG_PRIMARY_FPR
        vl = jobs["verify-linux-repo"]
        self.assertEqual(normalize_needs(vl), ["sign-linux"])
        self.assertNotIn("environment", vl)
        self.assertNotIn("secrets.", json.dumps(vl))
        self.assertEqual(vl.get("permissions"), {"contents": "read"})
        keyring_info = parse_public_keyring_colons(KEYRING_ASC_PATH)
        self.assertEqual(len(keyring_info["pubs"]), 1)
        committed_primary_fpr = keyring_info["pubs"][0]["fpr"]
        self.assertEqual(committed_primary_fpr, EXPECTED_PRODUCTION_PRIMARY_FPR)
        self.assertRegex(committed_primary_fpr, FPR_40_HEX_RE)
        for jname in ("sign-linux", "verify-linux-repo", "publish-linux-repo"):
            pinned_fpr = (jobs[jname].get("env") or {}).get("EXPECTED_LINUX_GPG_PRIMARY_FPR")
            self.assertEqual(
                pinned_fpr,
                committed_primary_fpr,
                f"release.{jname} must pin EXPECTED_LINUX_GPG_PRIMARY_FPR to committed keyring FPR",
            )
            self.assertRegex(str(pinned_fpr), FPR_40_HEX_RE)
        release_yml_raw = RELEASE_YML_PATH.read_text(encoding="utf-8")
        self.assertNotIn("REPLACE_WITH_", release_yml_raw, "release.yml must not contain REPLACE_WITH_ placeholders")
        vl_dump = json.dumps(vl)
        self.assertIn("repo-verify.sh", vl_dump)
        self.assertNotIn("--test-keyring", vl_dump)
        self.assertNotIn("--skip-containers", vl_dump)

        # 4. publish: depends on Linux jobs + runs BEFORE publish-linux-repo, tags ONLY, verifies 18 Linux assets + rerun
        pub = jobs["publish"]
        pub_needs = set(normalize_needs(pub))
        self.assertTrue({"build-linux", "sign-linux", "verify-linux-repo"}.issubset(pub_needs))
        self.assertNotIn("publish-linux-repo", pub_needs)
        self.assertEqual(pub.get("if"), "github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')")
        pub_env = pub.get("env") or {}
        self.assertEqual(pub_env.get("LINUX_VERSION"), "${{ needs.sign-linux.outputs.version }}")
        self.assertEqual(pub_env.get("LINUX_DATA_VERSION"), "${{ needs.sign-linux.outputs.data-version }}")
        self.assertEqual(
            pub_env.get("LINUX_RELEASE_ASSETS_SUMS_SHA256"),
            "${{ needs.sign-linux.outputs.release-assets-sums-sha256 }}",
        )
        pub_text = "\n".join(str(s.get("run", "")) for s in pub["steps"])
        self.assertIn("release-assets-sums.sha256", pub_text)
        self.assertIn("bopomola-linux-$VERSION-SHA256SUMS", pub_text)
        self.assertIn("expected 18 Linux assets", pub_text)
        self.assertIn('gh api "repos/${GITHUB_REPOSITORY}/releases/tags/${GITHUB_REF_NAME}"', pub_text)
        self.assertIn("^sha256:[0-9a-f]{64}$", pub_text)
        self.assertIn('gh release download "$GITHUB_REF_NAME" --repo "$GITHUB_REPOSITORY" -p "$name" -D "$TMP_VERIFY"', pub_text)
        self.assertIn('"$LINUX_VERIFIED" -eq 18', pub_text)

        # 5. publish-linux-repo: AFTER publish, serialized concurrency, tags ONLY, step-scoped R2_* ONLY
        plr = jobs["publish-linux-repo"]
        self.assertEqual(set(normalize_needs(plr)), {"build", "sign-linux", "verify-linux-repo", "publish"})
        self.assertEqual(plr.get("if"), "github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')")
        self.assertEqual(plr.get("environment"), "release")
        self.assertEqual(plr.get("permissions"), {"contents": "read"})
        self.assertEqual(
            plr.get("concurrency"),
            {"group": "publish-linux-repo-release", "cancel-in-progress": False},
        )
        self.assertNotIn("secrets.", json.dumps(plr.get("env") or {}))
        plr_secret_steps = [s for s in plr["steps"] if step_uses_secret(s)]
        self.assertEqual(len(plr_secret_steps), 1, "publish-linux-repo must isolate R2_* to exactly 1 upload step")
        self.assertEqual(
            plr_secret_steps[0].get("env") or {},
            {
                "R2_ACCOUNT_ID": "${{ secrets.R2_ACCOUNT_ID }}",
                "R2_BUCKET": "${{ secrets.R2_BUCKET }}",
                "R2_ACCESS_KEY_ID": "${{ secrets.R2_ACCESS_KEY_ID }}",
                "R2_SECRET_ACCESS_KEY": "${{ secrets.R2_SECRET_ACCESS_KEY }}",
            },
        )
        self.assertIn("repo-publish-r2.sh", str(plr_secret_steps[0].get("run", "")))
        post_step = plr["steps"][-1]
        self.assertFalse(step_uses_secret(post_step))
        post_run = str(post_step.get("run", ""))
        self.assertNotIn("--cleartext", post_run, "release.yml must remain compatible with Ubuntu 24.04 sqv 1.1.0")
        self.assertIn('"$D/Release.gpg" "$D/Release"', post_run)
        self.assertIn('gpgv --keyring "$D/keyring.gpg" "$D/InRelease"', post_run)
        self.assertIn('--decrypt --output "$D/InRelease.body" "$D/InRelease"', post_run)
        self.assertIn('cmp -s "$D/InRelease.body" "$D/Release"', post_run)
        self.assertIn('"$D/gpg.hdr"', post_run)
        self.assertIn("cf-cache-status", post_run)
        self.assertIn("DYNAMIC|BYPASS", post_run)
        self.assertIn('"$PUBLISHED" = "1"', post_run)
        self.assertIn('"$PUBLISHED" = "0"', post_run)
        reverify_step = next(s for s in plr["steps"] if "sha256sum -c --strict repo-sums.sha256" in str(s.get("run", "")))
        self.assertIn("find . -type f ! -path './repo-sums.sha256'", str(reverify_step.get("run", "")))

        # All third-party actions in new Linux release jobs pinned to 40-char SHAs + persist-credentials: false
        for jname in ("sign-linux", "verify-linux-repo", "publish-linux-repo"):
            for s in jobs[jname]["steps"]:
                uses = s.get("uses")
                if uses:
                    self.assertRegex(uses, FULL_SHA_USES_RE, f"release.{jname}: unpinned action {uses}")
                    if uses.startswith("actions/checkout@"):
                        self.assertIs((s.get("with") or {}).get("persist-credentials"), False)
                        self.assertIs((s.get("with") or {}).get("submodules"), False)

    # ---- build.sh host-env macOS/Linux portability, dry-run guard, and os-release assertion ----
    def test_build_sh_host_env_and_os_release_guards(self) -> None:
        base_env = {"PATH": os.environ["PATH"], "HOME": os.environ.get("HOME", "/tmp")}

        # 1. Default non-tag build (works natively on Apple Silicon macOS and Linux)
        r = subprocess.run(["bash", str(BUILD_SH_PATH), "host-env"], env=base_env, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, f"host-env failed: {r.stderr}")
        kv = dict(line.split("=", 1) for line in r.stdout.strip().splitlines())
        self.assertRegex(kv["VERSION"], r"^0~git[0-9]{8}\.[0-9a-f]{7}$")
        self.assertRegex(kv["DATA_VERSION"], r"^[0-9]{4}\.[0-9]{2}\.[0-9]{2}$")
        self.assertRegex(kv["SOURCE_DATE_EPOCH"], r"^[0-9]+$")
        self.assertRegex(kv["RUSTUP_SHA256"], r"^[0-9a-f]{64}$")

        # 2. Release tag build
        r_tag = subprocess.run(
            ["bash", str(BUILD_SH_PATH), "host-env"],
            env={**base_env, "GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/tags/v1.3.0"},
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_tag.returncode, 0, r_tag.stderr)
        self.assertIn("VERSION=1.3.0\n", r_tag.stdout)

        # 3. Valid dry-run strictly on workflow_dispatch + refs/heads/main
        r_dry = subprocess.run(
            ["bash", str(BUILD_SH_PATH), "host-env"],
            env={
                **base_env,
                "BOPOMOLA_RELEASE_DRY_RUN": "1",
                "GITHUB_EVENT_NAME": "workflow_dispatch",
                "GITHUB_REF": "refs/heads/main",
            },
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_dry.returncode, 0, r_dry.stderr)
        self.assertIn("VERSION=0.0.0\n", r_dry.stdout)

        # 4. Fail-closed refusals for BOPOMOLA_RELEASE_DRY_RUN on any other event/ref/value
        bad_cases = [
            {"BOPOMOLA_RELEASE_DRY_RUN": "1", "GITHUB_EVENT_NAME": "push", "GITHUB_REF": "refs/tags/v1.3.0"},
            {"BOPOMOLA_RELEASE_DRY_RUN": "1", "GITHUB_EVENT_NAME": "pull_request", "GITHUB_REF": "refs/pull/42/merge"},
            {"BOPOMOLA_RELEASE_DRY_RUN": "1", "GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_REF": "refs/heads/dev"},
            {"BOPOMOLA_RELEASE_DRY_RUN": "1"},
            {"BOPOMOLA_RELEASE_DRY_RUN": "true", "GITHUB_EVENT_NAME": "workflow_dispatch", "GITHUB_REF": "refs/heads/main"},
        ]
        for extra in bad_cases:
            rb = subprocess.run(
                ["bash", str(BUILD_SH_PATH), "host-env"],
                env={**base_env, **extra},
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(rb.returncode, 0, f"expected refusal for {extra}")

        # 5. check-os-release matches and mismatches
        with tempfile.TemporaryDirectory(prefix="os-rel-test-") as tmp:
            tp = pathlib.Path(tmp)
            deb_ok = tp / "os-deb-ok"
            deb_ok.write_text('ID=ubuntu\nVERSION_CODENAME=noble\n', encoding="utf-8")
            deb_bad = tp / "os-deb-bad"
            deb_bad.write_text('ID=ubuntu\nVERSION_CODENAME=jammy\n', encoding="utf-8")
            rpm_ok = tp / "os-rpm-ok"
            rpm_ok.write_text('ID=fedora\nVERSION_ID=45\n', encoding="utf-8")
            rpm_bad = tp / "os-rpm-bad"
            rpm_bad.write_text('ID=fedora\nVERSION_ID=44\n', encoding="utf-8")

            self.assertEqual(
                subprocess.run(["bash", str(BUILD_SH_PATH), "check-os-release", "ubuntu-24.04", str(deb_ok)], capture_output=True).returncode,
                0,
            )
            self.assertNotEqual(
                subprocess.run(["bash", str(BUILD_SH_PATH), "check-os-release", "ubuntu-24.04", str(deb_bad)], capture_output=True).returncode,
                0,
            )
            self.assertEqual(
                subprocess.run(["bash", str(BUILD_SH_PATH), "check-os-release", "fedora-45", str(rpm_ok)], capture_output=True).returncode,
                0,
            )
            self.assertNotEqual(
                subprocess.run(["bash", str(BUILD_SH_PATH), "check-os-release", "fedora-45", str(rpm_bad)], capture_output=True).returncode,
                0,
            )

    # ---- repo-publish-r2.sh --self-test ----
    def test_repo_publish_r2_self_test(self) -> None:
        proc = subprocess.run(
            ["bash", str(REPO_PUBLISH_R2_SH_PATH), "--self-test"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, f"repo-publish-r2.sh --self-test failed:\n{proc.stdout}\n{proc.stderr}")
        self.assertIn("SELF-TEST PASSED: all 10 R2 publish scenarios", proc.stdout)

    # ---- repo-build.sh version/tilde mode boundaries & real GPG sec#/Ed25519/FPR key policy ----
    def test_repo_build_mode_boundaries_and_gpg_key_policy(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rb-policy-") as tmp:
            tp = pathlib.Path(tmp)
            in_dir = tp / "in"
            in_dir.mkdir()
            sums = tp / "sums.sha256"
            sums.write_bytes(b"")
            zero_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
            dv = (REPO_ROOT / "packaging" / "linux" / "data-version").read_text(encoding="utf-8").strip()

            # 1. Production mode rejects `0~git...` version immediately
            r_prod_tilde = subprocess.run(
                [
                    "bash", str(REPO_BUILD_SH_PATH), "s0",
                    "--in", str(in_dir),
                    "--unsigned-sums", str(sums),
                    "--expected-unsigned-sums-sha256", zero_sha,
                    "--version", "0~git20261215.181a8f5",
                    "--data-version", dv,
                    "--source-date-epoch", "1797340670",
                    "--repo-out", str(tp / "repo-out"),
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(r_prod_tilde.returncode, 0)
            self.assertIn("invalid version", r_prod_tilde.stderr)

            # 2. --test-keyring mode accepts `0~git...` version (passes version check and reaches manifest check)
            r_test_tilde = subprocess.run(
                [
                    "bash", str(REPO_BUILD_SH_PATH), "--test-keyring", "s0",
                    "--in", str(in_dir),
                    "--unsigned-sums", str(sums),
                    "--expected-unsigned-sums-sha256", zero_sha,
                    "--version", "0~git20261215.181a8f5",
                    "--data-version", dv,
                    "--source-date-epoch", "1797340670",
                    "--repo-out", str(tp / "repo-out"),
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(r_test_tilde.returncode, 0)
            self.assertNotIn("invalid version", r_test_tilde.stderr)

            # 3. Production mode rejects `~` filename in input dir
            (in_dir / "bad~file.deb").write_bytes(b"x")
            r_bad_path = subprocess.run(
                [
                    "bash", str(REPO_BUILD_SH_PATH), "s0",
                    "--in", str(in_dir),
                    "--unsigned-sums", str(sums),
                    "--expected-unsigned-sums-sha256", zero_sha,
                    "--version", "1.3.0",
                    "--data-version", dv,
                    "--source-date-epoch", "1797340670",
                    "--repo-out", str(tp / "repo-out"),
                ],
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(r_bad_path.returncode, 0)
            self.assertIn("violates production allowlist", r_bad_path.stderr)

            # 4. Real GPG sec# / full-key / wrong-FPR / wrong-cap / bad-passphrase enforcement
            self.assertIsNotNone(shutil.which("gpg"), "gpg must be installed on PATH")
            gen_home = tp / "gen-gpg"
            gen_home.mkdir(mode=0o700)
            (gen_home / "gpg-agent.conf").write_text(
                "default-cache-ttl 0\nmax-cache-ttl 0\nallow-loopback-pinentry\nno-grab\n",
                encoding="ascii",
            )
            genv = {"PATH": os.environ["PATH"], "HOME": str(gen_home), "GNUPGHOME": str(gen_home)}
            passphrase = "unit-test-strong-passphrase"
            try:
                subprocess.run(
                    [
                        "gpg", "--batch", "--no-tty", "--passphrase", passphrase, "--pinentry-mode", "loopback",
                        "--quick-generate-key", "Unit Test <unit@invalid>", "ed25519", "cert", "never",
                    ],
                    env=genv,
                    check=True,
                    capture_output=True,
                )
                ls = subprocess.run(
                    ["gpg", "--batch", "--no-tty", "--with-colons", "--list-secret-keys", "--with-fingerprint"],
                    env=genv,
                    check=True,
                    capture_output=True,
                    text=True,
                )
                primary_fpr = next(l.split(":")[9] for l in ls.stdout.splitlines() if l.startswith("fpr:"))
                # Export primary-only keyring BEFORE adding the signing subkey so we can prove check-key rejects it.
                pub_primary_only_asc = tp / "pub-primary-only.asc"
                pub_primary_only_asc.write_bytes(
                    subprocess.run(["gpg", "--batch", "--no-tty", "--armor", "--export", primary_fpr], env=genv, check=True, capture_output=True).stdout
                )
                subprocess.run(
                    [
                        "gpg", "--batch", "--no-tty", "--passphrase", passphrase, "--pinentry-mode", "loopback",
                        "--quick-add-key", primary_fpr, "ed25519", "sign", "2y",
                    ],
                    env=genv,
                    check=True,
                    capture_output=True,
                )
                pub_asc = tp / "pub.asc"
                pub_asc.write_bytes(
                    subprocess.run(["gpg", "--batch", "--no-tty", "--armor", "--export", primary_fpr], env=genv, check=True, capture_output=True).stdout
                )
                full_sec = subprocess.run(
                    ["gpg", "--batch", "--no-tty", "--passphrase", passphrase, "--pinentry-mode", "loopback", "--export-secret-keys", "--armor", primary_fpr],
                    env=genv,
                    check=True,
                    capture_output=True,
                    text=True,
                ).stdout
                stub_sec = subprocess.run(
                    ["gpg", "--batch", "--no-tty", "--passphrase", passphrase, "--pinentry-mode", "loopback", "--export-secret-subkeys", "--armor", primary_fpr],
                    env=genv,
                    check=True,
                    capture_output=True,
                    text=True,
                ).stdout
            finally:
                subprocess.run(["gpgconf", "--kill", "gpg-agent"], env=genv, check=False, capture_output=True)

            base_env = {"PATH": os.environ["PATH"], "HOME": str(tp)}

            # 4a. Valid sec# Ed25519 sign-only subkey with expected keyring containing active signing subkey MUST PASS
            ok = subprocess.run(
                ["bash", str(REPO_BUILD_SH_PATH), "check-key", "--expected-primary-fpr", primary_fpr, "--expected-keyring", str(pub_asc)],
                env={**base_env, "LINUX_GPG_PRIVATE_KEY": stub_sec, "LINUX_GPG_PASSPHRASE": passphrase},
                capture_output=True,
                text=True,
            )
            self.assertEqual(ok.returncode, 0, f"valid sec# check-key failed: {ok.stderr}")
            self.assertIn("check-key ok", ok.stdout)

            # 4a2. Expected keyring with same primary [C] key WITHOUT active signing subkey MUST FAIL
            r_no_subkey = subprocess.run(
                ["bash", str(REPO_BUILD_SH_PATH), "check-key", "--expected-primary-fpr", primary_fpr, "--expected-keyring", str(pub_primary_only_asc)],
                env={**base_env, "LINUX_GPG_PRIVATE_KEY": stub_sec, "LINUX_GPG_PASSPHRASE": passphrase},
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(r_no_subkey.returncode, 0, "check-key must reject expected keyring missing the active signing subkey")
            self.assertIn("failed gpgv verification", r_no_subkey.stderr)

            # 4b. Full non-sec# primary key MUST FAIL
            r_full = subprocess.run(
                ["bash", str(REPO_BUILD_SH_PATH), "check-key", "--expected-primary-fpr", primary_fpr, "--expected-keyring", str(pub_asc)],
                env={**base_env, "LINUX_GPG_PRIVATE_KEY": full_sec, "LINUX_GPG_PASSPHRASE": passphrase},
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(r_full.returncode, 0)
            self.assertIn("sec#", r_full.stderr)

            # 4c. Wrong fingerprint MUST FAIL
            r_fpr = subprocess.run(
                ["bash", str(REPO_BUILD_SH_PATH), "check-key", "--expected-primary-fpr", "0" * 40, "--expected-keyring", str(pub_asc)],
                env={**base_env, "LINUX_GPG_PRIVATE_KEY": stub_sec, "LINUX_GPG_PASSPHRASE": passphrase},
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(r_fpr.returncode, 0)

            # 4d. Newline in passphrase and wrong passphrase MUST FAIL
            for bad_pw in ("", "line1\nline2", "wrong-passphrase"):
                r_pw = subprocess.run(
                    ["bash", str(REPO_BUILD_SH_PATH), "check-key", "--expected-primary-fpr", primary_fpr, "--expected-keyring", str(pub_asc)],
                    env={**base_env, "LINUX_GPG_PRIVATE_KEY": stub_sec, "LINUX_GPG_PASSPHRASE": bad_pw},
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(r_pw.returncode, 0, f"expected failure for passphrase={bad_pw!r}")

            # 4e. Non-memfd pipe fallback rejects passphrases exceeding MAX_FALLBACK_PASSPHRASE_BYTES before os.write
            rb = load_embedded_python(REPO_BUILD_SH_PATH)
            self.assertEqual(rb.MAX_FALLBACK_PASSPHRASE_BYTES, 4096)
            fake_sess = object.__new__(rb.EphemeralGpgSession)
            fake_sess.memfd = None
            fake_sess.pass_bytes = b"x" * (rb.MAX_FALLBACK_PASSPHRASE_BYTES + 1)
            err_buf = io.StringIO()
            with contextlib.redirect_stderr(err_buf):
                with self.assertRaises(SystemExit) as cm:
                    fake_sess.run_gpg(["--version"])
            self.assertNotEqual(cm.exception.code, 0)
            self.assertIn("non-memfd pipe fallback limit", err_buf.getvalue())

    # ---- rpm_needs_repeat_argv0 detection for Ubuntu 24.04 RPM 4.18.2 vs RPM 4.19+ ----
    def test_rpm_needs_repeat_argv0(self) -> None:
        rb = load_embedded_python(REPO_BUILD_SH_PATH)
        self.assertTrue(
            rb.rpm_needs_repeat_argv0(
                "'/usr/bin/gpg2' gpg --no-verbose --no-armor -u \"%{_gpg_name}\" "
                "-sbo %{__signature_filename} %{__plaintext_filename}"
            )
        )
        self.assertTrue(rb.rpm_needs_repeat_argv0("'/usr/bin/gpg' gpg --no-verbose --no-armor"))
        self.assertTrue(rb.rpm_needs_repeat_argv0("/usr/bin/gpg2 gpg --no-verbose"))
        self.assertFalse(rb.rpm_needs_repeat_argv0("/usr/bin/gpg --batch --no-verbose --no-armor"))
        self.assertFalse(rb.rpm_needs_repeat_argv0("'/usr/bin/gpg2' --batch --no-verbose"))
        self.assertFalse(rb.rpm_needs_repeat_argv0(""))
        self.assertFalse(rb.rpm_needs_repeat_argv0("/usr/bin/gpg"))

    # ---- Clearsigned InRelease + detached Release.gpg SHA-256/Ed25519 verification ----
    def test_clearsigned_inrelease_and_release_gpg_verification(self) -> None:
        self.assertIsNotNone(shutil.which("gpg"), "gpg must be installed on PATH")
        self.assertIsNotNone(shutil.which("gpgv"), "gpgv must be installed on PATH")
        rv = load_embedded_python(REPO_VERIFY_SH_PATH)

        with tempfile.TemporaryDirectory(prefix="rv-sig-test-") as tmp:
            tp = pathlib.Path(tmp)
            gh = tp / "gnupg"
            gh.mkdir(mode=0o700)
            (gh / "gpg-agent.conf").write_text(
                "default-cache-ttl 0\nmax-cache-ttl 0\nallow-loopback-pinentry\nno-grab\n",
                encoding="ascii",
            )
            genv = {"PATH": os.environ["PATH"], "HOME": str(gh), "GNUPGHOME": str(gh)}
            try:
                subprocess.run(
                    [
                        "gpg", "--batch", "--no-tty", "--passphrase", "", "--pinentry-mode", "loopback",
                        "--quick-generate-key", "Verify Unit <verify@invalid>", "ed25519", "cert", "never",
                    ],
                    env=genv,
                    check=True,
                    capture_output=True,
                )
                ls = subprocess.run(
                    ["gpg", "--batch", "--no-tty", "--with-colons", "--list-secret-keys", "--with-fingerprint"],
                    env=genv,
                    check=True,
                    capture_output=True,
                    text=True,
                )
                primary_fpr = next(l.split(":")[9] for l in ls.stdout.splitlines() if l.startswith("fpr:"))
                subprocess.run(
                    [
                        "gpg", "--batch", "--no-tty", "--passphrase", "", "--pinentry-mode", "loopback",
                        "--quick-add-key", primary_fpr, "ed25519", "sign", "1y",
                    ],
                    env=genv,
                    check=True,
                    capture_output=True,
                )
                pub_asc = tp / "pub.asc"
                pub_asc.write_bytes(
                    subprocess.run(
                        ["gpg", "--batch", "--no-tty", "--armor", "--export", primary_fpr],
                        env=genv,
                        check=True,
                        capture_output=True,
                    ).stdout
                )
                gpgv_kr = tp / "pubring.gpg"
                subprocess.run(
                    ["gpg", "--batch", "--no-tty", "--dearmor", "--output", str(gpgv_kr), str(pub_asc)],
                    env=genv,
                    check=True,
                    capture_output=True,
                )

                release = tp / "Release"
                release.write_text(
                    "Origin: BopoMola\nLabel: BopoMola\nSuite: noble\nCodename: noble\nAcquire-By-Hash: yes\n",
                    encoding="utf-8",
                )
                inrelease = tp / "InRelease"
                release_gpg = tp / "Release.gpg"
                subprocess.run(
                    [
                        "gpg", "--batch", "--no-tty", "--passphrase", "", "--pinentry-mode", "loopback",
                        "--digest-algo", "SHA256", "--cert-digest-algo", "SHA256",
                        "--clearsign", "--output", str(inrelease), str(release),
                    ],
                    env=genv,
                    check=True,
                    capture_output=True,
                )
                subprocess.run(
                    [
                        "gpg", "--batch", "--no-tty", "--passphrase", "", "--pinentry-mode", "loopback",
                        "--digest-algo", "SHA256", "--cert-digest-algo", "SHA256",
                        "--armor", "--detach-sign", "--output", str(release_gpg), str(release),
                    ],
                    env=genv,
                    check=True,
                    capture_output=True,
                )

                # Valid Ed25519/SHA-256 InRelease and Release.gpg MUST PASS
                rv.verify_openpgp_sig_sha256(
                    inrelease, release, pub_asc, gpgv_kr, clearsigned=True, expected_primary_fpr=primary_fpr
                )
                rv.verify_openpgp_sig_sha256(
                    release_gpg, release, pub_asc, gpgv_kr, clearsigned=False, expected_primary_fpr=primary_fpr
                )

                def assert_fails_with(expected_substr: str, fn) -> None:
                    buf = io.StringIO()
                    with contextlib.redirect_stderr(buf):
                        with self.assertRaises(SystemExit) as cm:
                            fn()
                    self.assertNotEqual(cm.exception.code, 0)
                    self.assertIn(expected_substr, buf.getvalue())

                # Tampered InRelease body MUST FAIL
                bad_body = tp / "InRelease.bad_body"
                bad_body.write_text(
                    inrelease.read_text(encoding="utf-8").replace("Origin: BopoMola", "Origin: BopoMolb", 1),
                    encoding="utf-8",
                )
                assert_fails_with(
                    "gpgv verification failed",
                    lambda: rv.verify_openpgp_sig_sha256(
                        bad_body, release, pub_asc, gpgv_kr, clearsigned=True, expected_primary_fpr=primary_fpr
                    ),
                )

                # Tampered InRelease signature MUST FAIL
                sig_lines = inrelease.read_text(encoding="utf-8").splitlines(keepends=True)
                sig_idx = next(i for i, l in enumerate(sig_lines) if l.startswith("-----BEGIN PGP SIGNATURE-----")) + 2
                ch = sig_lines[sig_idx][0]
                sig_lines[sig_idx] = ("B" if ch != "B" else "C") + sig_lines[sig_idx][1:]
                bad_sig = tp / "InRelease.bad_sig"
                bad_sig.write_text("".join(sig_lines), encoding="utf-8")
                assert_fails_with(
                    "error:",
                    lambda: rv.verify_openpgp_sig_sha256(
                        bad_sig, release, pub_asc, gpgv_kr, clearsigned=True, expected_primary_fpr=primary_fpr
                    ),
                )

                # Mismatched Release file against valid InRelease MUST FAIL payload parity check
                other_rel = tp / "Release.other"
                other_rel.write_text("Origin: BopoMola\nSuite: jammy\n", encoding="utf-8")
                assert_fails_with(
                    "clearsigned verified payload",
                    lambda: rv.verify_openpgp_sig_sha256(
                        inrelease, other_rel, pub_asc, gpgv_kr, clearsigned=True, expected_primary_fpr=primary_fpr
                    ),
                )

                # Duplicate signature block MUST FAIL closed
                dup_sig = tp / "InRelease.dup"
                blk = rv.extract_clearsign_sig_block(inrelease)
                dup_sig.write_text(inrelease.read_text(encoding="utf-8") + "\n" + blk + "\n", encoding="utf-8")
                assert_fails_with(
                    "must contain exactly 1 PGP SIGNATURE block",
                    lambda: rv.verify_openpgp_sig_sha256(
                        dup_sig, release, pub_asc, gpgv_kr, clearsigned=True, expected_primary_fpr=primary_fpr
                    ),
                )

                # Wrong expected primary FPR MUST FAIL
                assert_fails_with(
                    "VALIDSIG primary FPR",
                    lambda: rv.verify_openpgp_sig_sha256(
                        inrelease, release, pub_asc, gpgv_kr, clearsigned=True, expected_primary_fpr="0" * 40
                    ),
                )

                # Detached Release.gpg against tampered body MUST FAIL
                assert_fails_with(
                    "gpgv verification failed",
                    lambda: rv.verify_openpgp_sig_sha256(
                        release_gpg, other_rel, pub_asc, gpgv_kr, clearsigned=False, expected_primary_fpr=primary_fpr
                    ),
                )
            finally:
                subprocess.run(["gpgconf", "--kill", "gpg-agent"], env=genv, check=False, capture_output=True)

    # ---- StrictLoopbackHandler._resolve %7e / ~ allowlist in test vs prod modes ----
    def test_strict_loopback_resolve_tilde_and_percent_encoding(self) -> None:
        rv = load_embedded_python(REPO_VERIFY_SH_PATH)

        with tempfile.TemporaryDirectory(prefix="rv-loopback-") as tmp:
            root = pathlib.Path(tmp)
            pool_dir = root / "apt" / "pool" / "noble" / "main" / "b" / "bopomola"
            pool_dir.mkdir(parents=True)
            git_deb = pool_dir / "bopomola-engine_0~git20261215.181a8f5_amd64.deb"
            git_deb.write_bytes(b"deb-git")
            prod_deb = pool_dir / "bopomola-engine_1.3.0_amd64.deb"
            prod_deb.write_bytes(b"deb-prod")
            sym_deb = pool_dir / "link.deb"
            sym_deb.symlink_to(prod_deb)

            def resolve_via_handler(path: str, test_keyring: bool):
                h = object.__new__(rv.StrictLoopbackHandler)
                h.root_dir = root
                h.test_keyring = test_keyring
                h.path = path
                return h._resolve()

            # --test-keyring mode: %7e and %7E decode to ~ and resolve; all other % encodings & symlinks rejected
            self.assertEqual(
                resolve_via_handler("/apt/pool/noble/main/b/bopomola/bopomola-engine_0%7egit20261215.181a8f5_amd64.deb", True),
                git_deb,
            )
            self.assertEqual(
                resolve_via_handler("/apt/pool/noble/main/b/bopomola/bopomola-engine_0%7Egit20261215.181a8f5_amd64.deb", True),
                git_deb,
            )
            self.assertEqual(
                resolve_via_handler("/apt/pool/noble/main/b/bopomola/bopomola-engine_0~git20261215.181a8f5_amd64.deb", True),
                git_deb,
            )
            for forbidden in (
                "/apt/%2e%2e/etc/passwd",
                "/apt/pool%2fnoble",
                "/apt/pool/noble/foo%00.deb",
                "/apt/pool/noble/main/b/bopomola/bopomola-engine_0%257egit20261215.181a8f5_amd64.deb",
                "/apt/pool/noble/main/b/bopomola/link.deb",
            ):
                self.assertIsNone(resolve_via_handler(forbidden, True), f"expected None in test mode for {forbidden!r}")

            # Production mode: normal path resolves; %7e, %7E, and literal ~ ALL rejected
            self.assertEqual(
                resolve_via_handler("/apt/pool/noble/main/b/bopomola/bopomola-engine_1.3.0_amd64.deb", False),
                prod_deb,
            )
            for forbidden_prod in (
                "/apt/pool/noble/main/b/bopomola/bopomola-engine_0%7egit20261215.181a8f5_amd64.deb",
                "/apt/pool/noble/main/b/bopomola/bopomola-engine_0%7Egit20261215.181a8f5_amd64.deb",
                "/apt/pool/noble/main/b/bopomola/bopomola-engine_0~git20261215.181a8f5_amd64.deb",
            ):
                self.assertIsNone(resolve_via_handler(forbidden_prod, False), f"expected None in prod mode for {forbidden_prod!r}")

    # ---- Static hardening assertions across repo-build.sh & repo-verify.sh ----
    def test_script_security_primitives(self) -> None:
        for tok in (
            "os.memfd_create",
            "MAX_FALLBACK_PASSPHRASE_BYTES = 4096",
            'not k.startswith("LINUX_GPG_")',
            "default-cache-ttl 0",
            "max-cache-ttl 0",
            "allow-loopback-pinentry",
            "--passphrase-fd",
            "_gpg_digest_algo sha256",
            "--no-database",
            "--unique-md-filenames",
            "Acquire-By-Hash: yes",
            "Valid-Until:",
            "SHA512",
            "gpgconf",
        ):
            self.assertIn(tok, self.repo_build_src, f"repo-build.sh missing {tok!r}")

        for tok in (
            "127.0.0.1",
            "bopomola-sqv-",
            "duplicate member basename",
            "Acquire::AllowInsecureRepositories=false",
            "Acquire::AllowDowngradeToInsecureRepositories=false",
            "APT::Get::AllowUnauthenticated=false",
            "gpgcheck=1",
            "repo_gpgcheck=1",
            "skip_if_unavailable=0",
            "file:///etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola",
            "digests signatures OK",
            "Header V4 EdDSA/SHA256 Signature",
            "rpmsign",
            "--delsign",
            "PASS negative #1",
            "PASS negative #7",
        ):
            self.assertIn(tok, self.repo_verify_src, f"repo-verify.sh missing {tok!r}")

        for tok in (
            "If-None-Match",
            "x-amz-checksum-sha256",
            "x-amz-checksum-mode",
            "public, max-age=31536000, immutable",
            "no-cache, no-store, must-revalidate",
            "allow-gpg-rotation",
            "TLSv1_2",
        ):
            self.assertIn(tok, self.repo_publish_src, f"repo-publish-r2.sh missing {tok!r}")

    # ---- Committed production public keyring cryptographic validation ----
    def test_committed_linux_archive_keyring(self) -> None:
        self.assertIsNotNone(shutil.which("gpg"), "gpg must be installed on PATH")
        self.assertTrue(KEYRING_ASC_PATH.is_file(), f"missing {KEYRING_ASC_PATH}")
        self.assertFalse(KEYRING_ASC_PATH.is_symlink(), f"{KEYRING_ASC_PATH} must be a regular file")

        raw = KEYRING_ASC_PATH.read_bytes()
        self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), "keyring must not have UTF-8 BOM")
        self.assertNotIn(b"\r", raw, "keyring must be LF-only")
        self.assertNotIn(b"PRIVATE KEY", raw, "keyring must never contain private key material")
        self.assertIn(b"-----BEGIN PGP PUBLIC KEY BLOCK-----", raw)
        self.assertIn(b"-----END PGP PUBLIC KEY BLOCK-----", raw)

        info = parse_public_keyring_colons(KEYRING_ASC_PATH)
        self.assertEqual(info["secret_records"], [], "committed keyring must have zero sec:/ssb: records")

        self.assertEqual(len(info["pubs"]), 1, "committed keyring must contain exactly 1 primary public key")
        pub = info["pubs"][0]
        self.assertEqual(pub["algo"], "22", "primary key must be Ed25519 (OpenPGP algo 22)")
        self.assertNotIn(pub["validity"], {"e", "r", "d", "i"}, f"primary key invalid/expired/revoked: {pub}")
        now_ts = int(time.time())
        if pub["expiry"]:
            self.assertGreater(int(pub["expiry"]), now_ts, "primary key is expired")
        self.assertEqual(pub["fpr"], EXPECTED_PRODUCTION_PRIMARY_FPR)
        pub_own_caps = {ch for ch in pub["caps"] if ch.islower()}
        self.assertEqual(pub_own_caps, {"c"}, f"primary key must be certify-only ([C]), got caps={pub['caps']!r}")

        valid_uids = [u["uid"] for u in info["uids"] if u["validity"] not in {"e", "r", "d", "i"}]
        self.assertTrue(
            any(EXPECTED_PRODUCTION_UID in u for u in valid_uids),
            f"expected UID containing {EXPECTED_PRODUCTION_UID!r}, got {valid_uids!r}",
        )

        valid_sign_subs = []
        for sub in info["subs"]:
            if sub["validity"] in {"e", "r", "d", "i"}:
                continue
            if sub["expiry"] and int(sub["expiry"]) <= now_ts:
                continue
            sub_own_caps = {ch for ch in sub["caps"] if ch.islower()}
            if sub["algo"] == "22" and sub_own_caps == {"s"}:
                valid_sign_subs.append(sub)
        self.assertGreaterEqual(
            len(valid_sign_subs),
            1,
            f"keyring must contain at least one valid non-expired Ed25519 sign-only (s) subkey, got {info['subs']!r}",
        )

    # ---- Docs parity & SEC-02 local-only GPG key enforcement ----
    def test_linux_install_docs_parity_and_sec02(self) -> None:
        user_docs = (SITE_INSTALL_HTML_PATH, README_MD_PATH, README_EN_MD_PATH)
        required_user_tokens = (
            "https://pkg.bopomola.dev",
            EXPECTED_PRODUCTION_PRIMARY_FPR,
            "Signed-By: /usr/share/keyrings/bopomola.asc",
            "gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola",
            "repo_gpgcheck=1",
            "gpgcheck=1",
        )
        for doc_path in user_docs:
            text = doc_path.read_text(encoding="utf-8")
            for tok in required_user_tokens:
                self.assertIn(tok, text, f"{doc_path.relative_to(REPO_ROOT)} missing required token {tok!r}")
            self.assertNotIn("gpgkey=https://", text, f"SEC-02 violation in {doc_path.relative_to(REPO_ROOT)}")
            self.assertNotIn("gpgkey=http://", text, f"SEC-02 violation in {doc_path.relative_to(REPO_ROOT)}")
            self.assertIsNone(
                REMOTE_GPGKEY_RE.search(text),
                f"SEC-02 violation (remote gpgkey) in {doc_path.relative_to(REPO_ROOT)}",
            )

        spec_text = LINUX_SPEC_MD_PATH.read_text(encoding="utf-8")
        for tok in (
            "https://pkg.bopomola.dev",
            EXPECTED_PRODUCTION_PRIMARY_FPR,
            "/usr/share/keyrings/bopomola.asc",
            "file:///etc/pki/rpm-gpg/RPM-GPG-KEY-bopomola",
        ):
            self.assertIn(tok, spec_text, f"docs/spec/linux.md missing required token {tok!r}")
        self.assertNotIn("gpgkey=https://", spec_text, "SEC-02 violation in docs/spec/linux.md")
        self.assertNotIn("gpgkey=http://", spec_text, "SEC-02 violation in docs/spec/linux.md")
        self.assertIsNone(REMOTE_GPGKEY_RE.search(spec_text), "SEC-02 violation (remote gpgkey) in docs/spec/linux.md")

    # ---- Bash syntax, executable bits, LF-only, no UTF-8 BOM ----
    def test_shell_syntax_and_file_hygiene(self) -> None:
        scripts = (BUILD_SH_PATH, REPO_BUILD_SH_PATH, REPO_VERIFY_SH_PATH, REPO_PUBLISH_R2_SH_PATH)
        for sp in scripts:
            st = sp.stat()
            self.assertTrue(bool(st.st_mode & stat.S_IXUSR), f"{sp.name} must be executable")
            chk = subprocess.run(["bash", "-n", str(sp)], capture_output=True, text=True)
            self.assertEqual(chk.returncode, 0, f"bash -n failed for {sp.name}: {chk.stderr}")

        for path in (
            *scripts,
            RELEASE_YML_PATH,
            LINUX_PKGS_YML_PATH,
            CI_YML_PATH,
            MAKEFILE_PATH,
            DISTROS_JSON_PATH,
            KEYRING_ASC_PATH,
            pathlib.Path(__file__).resolve(),
        ):
            raw = path.read_bytes()
            self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), f"{path.name} must not have UTF-8 BOM")
            self.assertNotIn(b"\r", raw, f"{path.name} must be LF-only")


if __name__ == "__main__":
    unittest.main()
