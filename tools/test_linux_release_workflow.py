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
import sys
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
ARCH_DISTRO_JSON_PATH = REPO_ROOT / "packaging" / "linux" / "arch-distro.json"
AUR_RENDER_PY_PATH = REPO_ROOT / "packaging" / "linux" / "aur-render.py"
KEYRING_ASC_PATH = REPO_ROOT / "packaging" / "linux" / "bopomola-archive-keyring.asc"
ALARM_KEYRING_ASC_PATH = REPO_ROOT / "packaging" / "linux" / "archlinuxarm-builder.asc"
ARCHARM_IMPORT_SH_PATH = REPO_ROOT / "packaging" / "linux" / "archarm-import.sh"
BUILD_SH_PATH = REPO_ROOT / "packaging" / "linux" / "build.sh"
INSTALL_TEST_SH_PATH = REPO_ROOT / "packaging" / "linux" / "install-test.sh"
E2E_INSTALLED_SH_PATH = REPO_ROOT / "linux" / "engine" / "e2e" / "e2e-installed.sh"
FCITX5_E2E_INSTALLED_SH_PATH = REPO_ROOT / "linux" / "fcitx5" / "e2e" / "fcitx5-e2e-installed.sh"
REPO_BUILD_SH_PATH = REPO_ROOT / "packaging" / "linux" / "repo-build.sh"
REPO_VERIFY_SH_PATH = REPO_ROOT / "packaging" / "linux" / "repo-verify.sh"
REPO_PUBLISH_R2_SH_PATH = REPO_ROOT / "packaging" / "linux" / "repo-publish-r2.sh"
SITE_INSTALL_HTML_PATH = REPO_ROOT / "site" / "install.html"
README_MD_PATH = REPO_ROOT / "README.md"
README_EN_MD_PATH = REPO_ROOT / "README.en.md"
LINUX_SPEC_MD_PATH = REPO_ROOT / "docs" / "spec" / "linux.md"

EXPECTED_PRODUCTION_PRIMARY_FPR = "4B8BB98026FF13EF7843713890B6CBC9051F9E24"
EXPECTED_PRODUCTION_UID = "BopoMola Package Signing <noreply@bopomola.dev>"
EXPECTED_ALARM_PRIMARY_FPR = "68B3537F39A313B3E574D06777193F152BDBE6A6"
EXPECTED_ALARM_UID = "Arch Linux ARM Build System <builder@archlinuxarm.org>"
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

    # ---- distros.json suite / releasever / Arch pkg metadata ----
    def test_distros_json_suite_and_releasever(self) -> None:
        self.assertFalse(ARCH_DISTRO_JSON_PATH.exists(), "arch-distro.json must be removed after Slice A2 atomic merge")
        self.assertEqual(len(self.distros), 8)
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
            if cell["fmt"] == "deb":
                self.assertRegex(cell["image"], r"@sha256:[0-9a-f]{64}$")
                self.assertEqual(cell.get("suite"), expected_suites[cell["distro"]])
                self.assertNotIn("releasever", cell)
            elif cell["fmt"] == "rpm":
                self.assertRegex(cell["image"], r"@sha256:[0-9a-f]{64}$")
                self.assertEqual(cell.get("releasever"), expected_relvers[cell["distro"]])
                self.assertNotIn("suite", cell)
            elif cell["fmt"] == "pkg":
                self.assertEqual(cell["distro"], "archlinux")
                self.assertRegex(cell["image_x86_64"], r"^archlinux:base@sha256:[0-9a-f]{64}$")
                self.assertNotIn("image", cell)
                self.assertIs(cell.get("archarm_bootstrap"), True)
                self.assertIs(cell.get("repro"), True)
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
        for jname in ("data", "data-rpm", "data-pkg", "engine", "install", "unsigned-manifest"):
            job = self.linux_pkgs["jobs"][jname]
            host_env_steps = [s for s in job["steps"] if "build.sh host-env" in str(s.get("run", ""))]
            self.assertEqual(len(host_env_steps), 1, f"{jname} must have 1 host-env step")
            env = host_env_steps[0].get("env") or {}
            self.assertEqual(
                env.get("BOPOMOLA_RELEASE_DRY_RUN"),
                "${{ inputs.dry_run && '1' || '0' }}",
                f"{jname} must propagate inputs.dry_run to BOPOMOLA_RELEASE_DRY_RUN",
            )

        # unsigned-manifest depends on all build + install jobs (incl. data-pkg) and uploads linux-unsigned-sums (7-day retention)
        um = self.linux_pkgs["jobs"]["unsigned-manifest"]
        self.assertEqual(set(normalize_needs(um)), {"matrix", "data", "data-rpm", "data-pkg", "engine", "install"})
        self.assertEqual(um.get("permissions"), {"contents": "read"})
        self.assertNotIn("environment", um)
        self.assertNotIn("secrets.", json.dumps(um))
        um_uploads = [s for s in um["steps"] if str(s.get("uses", "")).startswith("actions/upload-artifact@")]
        self.assertEqual(len(um_uploads), 1)
        self.assertEqual(um_uploads[0]["with"]["name"], "linux-unsigned-sums")
        self.assertEqual(um_uploads[0]["with"]["retention-days"], 7)

        # The smoke job MUST be locked to pull requests and the daily run (release.yml calls for tags and by hand) and upload ZERO artifacts
        smoke = self.linux_pkgs["jobs"]["repo-smoke"]
        self.assertEqual(smoke.get("if"), "github.event_name == 'pull_request' || github.event_name == 'schedule'")
        self.assertEqual(normalize_needs(smoke), ["unsigned-manifest"])
        self.assertNotIn("environment", smoke)
        self.assertNotIn("secrets.", json.dumps(smoke))
        smoke_uploads = [s for s in smoke["steps"] if "upload-artifact" in str(s.get("uses", ""))]
        self.assertEqual(smoke_uploads, [], "PR repo-smoke job must upload zero artifacts")
        smoke_text = json.dumps(smoke)
        self.assertIn("repo-build.sh --test-keyring", smoke_text)
        self.assertIn("repo-verify.sh --test-keyring", smoke_text)
        self.assertIn("aur-render.py --test-keyring verify", smoke_text)
        self.assertIn("data-pkg", smoke_text)
        self.assertIn("docker pull", smoke_text)

        # All third-party actions pinned to 40-char SHAs + persist-credentials: false on every checkout
        for jname, job in self.linux_pkgs["jobs"].items():
            for s in job["steps"]:
                uses = s.get("uses")
                if uses:
                    self.assertRegex(uses, FULL_SHA_USES_RE, f"linux-packages.{jname}: unpinned action {uses}")
                    if uses.startswith("actions/checkout@"):
                        self.assertIs((s.get("with") or {}).get("persist-credentials"), False)

    # ---- release.yml 5-approval topology, step-level secret isolation, fail-closed checks, publish ordering ----
    def test_release_yml_linux_topology_and_secret_isolation(self) -> None:
        jobs = self.release["jobs"]
        tag_7_or_1 = "${{ github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v') && 7 || 1 }}"

        # Exact 5 environment: release jobs (F-APP-01); publish-linux-repo consolidated into publish
        env_release_jobs = {jname for jname, job in jobs.items() if job.get("environment") == "release"}
        self.assertEqual(
            env_release_jobs,
            {"sign", "sign-windows", "sign-windows-feed", "sign-linux", "publish"},
            f"release.yml must have exactly 5 environment: release jobs, got {sorted(env_release_jobs)}",
        )
        self.assertNotIn("publish-linux-repo", jobs)

        # F-APP-04 retention alignment: signed, windows-release, windows-feed, linux-repo-signed,
        # linux-release-assets, and aur-bopomola-bin all retain 7 days on v* tag / 1 day on dry-run.
        expected_aligned = {
            "sign": {"signed"},
            "sign-windows": {"windows-release"},
            "sign-windows-feed": {"windows-feed"},
            "sign-linux": {"linux-repo-signed", "linux-release-assets"},
            "verify-linux-repo": {"aur-bopomola-bin"},
        }
        for jname, want_arts in expected_aligned.items():
            seen = set()
            for s in jobs[jname]["steps"]:
                if str(s.get("uses", "")).startswith("actions/upload-artifact@"):
                    w = s.get("with") or {}
                    aname = w.get("name")
                    if aname in want_arts:
                        seen.add(aname)
                        self.assertEqual(
                            w.get("retention-days"),
                            tag_7_or_1,
                            f"release.{jname} artifact {aname} must use tag 7 / dry-run 1 retention",
                        )
            self.assertEqual(seen, want_arts, f"release.{jname} missing expected upload-artifact {want_arts}")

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
        self.assertIn("data-pkg", sl_dump)
        self.assertIn("docker pull", sl_dump)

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
            for forbidden in ("docker ", "createrepo_c", "tar ", "apt-get", "download-artifact", "upload-artifact"):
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

        # 3. verify-linux-repo: NO environment, ZERO secrets, outputs aur-sums-sha256, verifies Arch + AUR
        vl = jobs["verify-linux-repo"]
        self.assertEqual(normalize_needs(vl), ["sign-linux"])
        self.assertNotIn("environment", vl)
        self.assertNotIn("secrets.", json.dumps(vl))
        self.assertEqual(vl.get("permissions"), {"contents": "read"})
        self.assertEqual(
            (vl.get("outputs") or {}).get("aur-sums-sha256"),
            "${{ steps.aur.outputs.aur-sums-sha256 }}",
        )
        keyring_info = parse_public_keyring_colons(KEYRING_ASC_PATH)
        self.assertEqual(len(keyring_info["pubs"]), 1)
        committed_primary_fpr = keyring_info["pubs"][0]["fpr"]
        self.assertEqual(committed_primary_fpr, EXPECTED_PRODUCTION_PRIMARY_FPR)
        self.assertRegex(committed_primary_fpr, FPR_40_HEX_RE)
        for jname in ("sign-linux", "verify-linux-repo", "publish", "verify-live-publish"):
            pinned_fpr = (jobs[jname].get("env") or {}).get("EXPECTED_LINUX_GPG_PRIMARY_FPR")
            self.assertEqual(
                pinned_fpr,
                committed_primary_fpr,
                f"release.{jname} must pin EXPECTED_LINUX_GPG_PRIMARY_FPR to committed keyring FPR",
            )
            self.assertRegex(str(pinned_fpr), FPR_40_HEX_RE)
        release_yml_raw = RELEASE_YML_PATH.read_text(encoding="utf-8")
        self.assertNotIn("REPLACE_WITH_", release_yml_raw, "release.yml must not contain REPLACE_WITH_ placeholders")
        self.assertNotIn("StrictHostKeyChecking=accept-new", release_yml_raw, "release.yml must never use accept-new")
        vl_dump = json.dumps(vl)
        self.assertIn("repo-verify.sh", vl_dump)
        self.assertIn("aur-render.py verify", vl_dump)
        self.assertIn("docker pull", vl_dump)
        self.assertNotIn("--test-keyring", vl_dump)
        self.assertNotIn("--skip-containers", vl_dump)

        # 4. Consolidated publish: ubuntu-24.04, concurrency, zero job-level secrets, zero sudo apt-get,
        # strictly step-level disjoint secret domains, 21 Linux assets, pinned SSH host keys (GitHub + AUR).
        pub = jobs["publish"]
        pub_needs = set(normalize_needs(pub))
        self.assertTrue({"build", "sign", "sign-windows", "sign-windows-feed", "verify-windows-feed", "build-linux", "sign-linux", "verify-linux-repo"}.issubset(pub_needs))
        self.assertEqual(pub.get("runs-on"), "ubuntu-24.04")
        self.assertEqual(pub.get("environment"), "release")
        self.assertEqual(
            pub.get("concurrency"),
            {"group": "publish-release", "cancel-in-progress": False, "queue": "max"},
        )
        self.assertEqual(pub.get("if"), "github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')")
        self.assertEqual(
            (pub.get("outputs") or {}).get("r2-published"),
            "${{ steps.r2-upload.outputs.published }}",
        )
        self.assertNotIn("secrets.", json.dumps(pub.get("env") or {}))
        pub_env = pub.get("env") or {}
        self.assertEqual(pub_env.get("LINUX_VERSION"), "${{ needs.sign-linux.outputs.version }}")
        self.assertEqual(pub_env.get("LINUX_DATA_VERSION"), "${{ needs.sign-linux.outputs.data-version }}")
        self.assertEqual(pub_env.get("LINUX_REPO_SUMS_SHA256"), "${{ needs.sign-linux.outputs.repo-sums-sha256 }}")
        self.assertEqual(
            pub_env.get("LINUX_RELEASE_ASSETS_SUMS_SHA256"),
            "${{ needs.sign-linux.outputs.release-assets-sums-sha256 }}",
        )
        self.assertEqual(pub_env.get("AUR_SUMS_SHA256"), "${{ needs.verify-linux-repo.outputs.aur-sums-sha256 }}")

        pub_text = "\n".join(str(s.get("run", "")) for s in pub["steps"])
        self.assertNotIn("sudo apt-get", pub_text, "publish must never run sudo apt-get (F-APP-03)")
        self.assertIn("release-assets-sums.sha256", pub_text)
        self.assertIn("repo-sums.sha256", pub_text)
        self.assertIn("aur-sums.sha256", pub_text)
        self.assertIn("bopomola-linux-$VERSION-SHA256SUMS", pub_text)
        self.assertIn("expected 21 Linux assets", pub_text)
        self.assertIn('"$LINUX_VERIFIED" -eq 21', pub_text)
        self.assertIn('gh api "repos/${GITHUB_REPOSITORY}/releases/tags/${GITHUB_REF_NAME}"', pub_text)
        self.assertIn("^sha256:[0-9a-f]{64}$", pub_text)
        self.assertIn('gh release download "$GITHUB_REF_NAME" --repo "$GITHUB_REPOSITORY" -p "$name" -D "$TMP_VERIFY"', pub_text)
        self.assertIn('find . -type f ! -path \'./repo-sums.sha256\'', pub_text)

        # Verify strictly disjoint step-level secrets in publish (F-APP-03)
        def secret_domains(step: dict) -> set[str]:
            env = step.get("env") or {}
            blob = json.dumps(step)
            domains: set[str] = set()
            if "HOMEBREW_TAP_DEPLOY_KEY" in blob:
                domains.add("homebrew")
            if any(f"secrets.R2_{k}" in blob for k in ("ACCOUNT_ID", "BUCKET", "ACCESS_KEY_ID", "SECRET_ACCESS_KEY")):
                domains.add("r2")
            if "AUR_SSH_KEY" in blob:
                domains.add("aur")
            if "GH_TOKEN" in env:
                domains.add("gh_token")
            return domains

        seen_domains: set[str] = set()
        for step in pub["steps"]:
            doms = secret_domains(step)
            self.assertLessEqual(
                len(doms),
                1,
                f"publish step {step.get('name')!r} mixes multiple credential domains: {sorted(doms)}",
            )
            seen_domains |= doms
        self.assertEqual(seen_domains, {"gh_token", "homebrew", "r2", "aur"})

        # Verify Homebrew step hard-pins GitHub Ed25519 host key + StrictHostKeyChecking=yes
        hb_step = next(s for s in pub["steps"] if s.get("name") == "Bump the Homebrew cask")
        hb_run = str(hb_step.get("run", ""))
        self.assertIn("StrictHostKeyChecking=yes", hb_run)
        self.assertIn("SHA256:+DiY3wvvV6TuJJhbpZisF/zLDA0zPMSvHdkr4UvCOqU", hb_run)
        self.assertIn("ssh-keygen -lf", hb_run)
        self.assertNotIn("--force", hb_run)

        # Verify R2 upload step
        r2_step = next(s for s in pub["steps"] if s.get("id") == "r2-upload")
        self.assertEqual(
            r2_step.get("env") or {},
            {
                "R2_ACCOUNT_ID": "${{ secrets.R2_ACCOUNT_ID }}",
                "R2_BUCKET": "${{ secrets.R2_BUCKET }}",
                "R2_ACCESS_KEY_ID": "${{ secrets.R2_ACCESS_KEY_ID }}",
                "R2_SECRET_ACCESS_KEY": "${{ secrets.R2_SECRET_ACCESS_KEY }}",
            },
        )
        self.assertIn("repo-publish-r2.sh", str(r2_step.get("run", "")))

        # Verify AUR deploy-key preflight and push step hardening (F-AUR-03)
        aur_preflight = next(s for s in pub["steps"] if s.get("name") == "Check AUR deploy key")
        self.assertEqual(aur_preflight.get("env") or {}, {"AUR_SSH_KEY": "${{ secrets.AUR_SSH_KEY }}"})
        self.assertIn("::notice::", str(aur_preflight.get("run", "")))
        aur_step = next(s for s in pub["steps"] if s.get("name") == "Push AUR bopomola-bin")
        self.assertEqual(aur_step.get("env") or {}, {"AUR_SSH_KEY": "${{ secrets.AUR_SSH_KEY }}"})
        aur_run = str(aur_step.get("run", ""))
        for req in (
            "umask 077",
            "unset AUR_SSH_KEY",
            "SHA256:RFzBCUItH9LZS0cKB5UE6ceAYhBD5C8GeOBip8Z11+4",
            "StrictHostKeyChecking=yes",
            "ssh-keygen -lf",
            "git checkout -q -B master",
            "git push -q origin HEAD:refs/heads/master",
            "ssh://aur@aur.archlinux.org/bopomola-bin.git",
            '"$VERSION" != "0.0.0"',
            '"${AUR_SSH_KEY:-}"',
            "skipping AUR bopomola-bin push",
        ):
            self.assertIn(req, aur_run, f"Push AUR step missing {req!r}")
        self.assertNotIn("--force", aur_run)
        self.assertNotIn("source PKGBUILD", aur_run)
        self.assertNotIn(". PKGBUILD", aur_run)
        self.assertNotIn("source ./PKGBUILD", aur_run)

        # 5. Independent zero-secret verify-live-publish job (F-APP-03, F-PAC-03)
        aur_upload = [
            s for s in jobs["verify-linux-repo"]["steps"]
            if (s.get("with") or {}).get("name") == "aur-bopomola-bin"
        ]
        self.assertEqual(len(aur_upload), 1)
        self.assertIs((aur_upload[0].get("with") or {}).get("include-hidden-files"), True)

        vlp = jobs["verify-live-publish"]
        self.assertEqual(set(normalize_needs(vlp)), {"build", "publish"})
        self.assertEqual(
            vlp.get("if"),
            "${{ !cancelled() && github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v') "
            "&& needs.build.result == 'success' && (needs.publish.result == 'success' || needs.publish.outputs.r2-published == '1') }}",
        )
        self.assertEqual(vlp.get("runs-on"), "ubuntu-24.04")
        self.assertEqual(
            vlp.get("concurrency"),
            {"group": "publish-release", "cancel-in-progress": False, "queue": "max"},
        )
        self.assertNotIn("environment", vlp)
        self.assertNotIn("secrets.", json.dumps(vlp))
        self.assertEqual(vlp.get("permissions"), {"contents": "read"})
        self.assertEqual((vlp.get("env") or {}).get("PUBLISHED"), "${{ needs.publish.outputs.r2-published }}")
        vlp_run = "\n".join(str(s.get("run", "")) for s in vlp["steps"])
        self.assertNotIn("--cleartext", vlp_run, "release.yml must remain compatible with Ubuntu 24.04 sqv 1.1.0")
        for req in (
            'sqv --keyring packaging/linux/bopomola-archive-keyring.asc "$D/Release.gpg" "$D/Release"',
            'sqv --keyring packaging/linux/bopomola-archive-keyring.asc "$D/repomd.xml.asc" "$D/repomd.xml"',
            "bopomola.db.sig",
            "bopomola.files.sig",
            "gpgv --status-fd 1",
            '--decrypt --output "$D/InRelease.body" "$D/InRelease"',
            'cmp -s "$D/InRelease.body" "$D/Release"',
            "cf-cache-status",
            "DYNAMIC|BYPASS",
            '"$PUBLISHED" = "1"',
            '"$PUBLISHED" = "0"',
        ):
            self.assertIn(req, vlp_run, f"verify-live-publish missing {req!r}")

        # All third-party actions in Linux & publish jobs pinned to 40-char SHAs + persist-credentials/submodules: false
        for jname in ("sign-linux", "verify-linux-repo", "publish", "verify-live-publish"):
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
        # data-abi 1 builds are 0~git…; data-abi >= 2 builds start at the engine lower bound X~ (docs/spec/linux.md).
        # Same as build.sh abi()/abi_floor(): the first line that is not a # comment and not blank.
        abi = next(l.split() for l in (BUILD_SH_PATH.parent / "data-abi").read_text(encoding="utf-8").splitlines()
                   if l.split() and not l.startswith("#"))
        prefix = "0~" if abi[0] == "1" else re.escape(abi[1])
        self.assertRegex(kv["VERSION"], rf"^{prefix}git[0-9]{{8}}\.[0-9a-f]{{7}}$")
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

        # 4b. Tags that are all zeros (the dry run's 0.0.0 sentinel) or carry a leading zero (dpkg/rpm compare 0.0.00 equal to
        # 0.0.0 while the 0.0.0 guards compare strings) are refused, under both events that can build a tag ref (LINUX-DRYRUN-ABI2).
        for event in ("push", "workflow_dispatch"):
            for tag in ("v0.0.0", "v0.0.00", "v00.0.0", "v1.03.0"):
                rz = subprocess.run(
                    ["bash", str(BUILD_SH_PATH), "host-env"],
                    env={**base_env, "GITHUB_EVENT_NAME": event, "GITHUB_REF": f"refs/tags/{tag}"},
                    capture_output=True,
                    text=True,
                )
                self.assertNotEqual(rz.returncode, 0, f"expected refusal for {event} {tag}")
                self.assertIn("all-zero or leading-zero", rz.stderr)
            for tag, want in (("v1.3.0", "1.3.0"), ("v10.0.0", "10.0.0"), ("v0.0.1", "0.0.1")):
                ro = subprocess.run(
                    ["bash", str(BUILD_SH_PATH), "host-env"],
                    env={**base_env, "GITHUB_EVENT_NAME": event, "GITHUB_REF": f"refs/tags/{tag}"},
                    capture_output=True,
                    text=True,
                )
                self.assertEqual(ro.returncode, 0, ro.stderr)
                self.assertIn(f"VERSION={want}\n", ro.stdout)

        # 4c. The engine bound bopomola-data carries: data-abi's bound, except 0.0.0~ for the 0.0.0 dry run; VERSION is required.
        def data_floor(version: str | None) -> subprocess.CompletedProcess:
            env = dict(base_env)
            if version is not None:
                env["VERSION"] = version
            return subprocess.run(["bash", str(BUILD_SH_PATH), "data-floor"], env=env, capture_output=True, text=True)

        if abi[0] != "1":
            for version in ("1.3.0", f"{abi[1]}git20261217.abcdef0"):
                rf = data_floor(version)
                self.assertEqual(rf.returncode, 0, rf.stderr)
                self.assertEqual(rf.stdout, f"{abi[1]}\n")
            rf = data_floor("0.0.0")
            self.assertEqual(rf.returncode, 0, rf.stderr)
            self.assertEqual(rf.stdout, "0.0.0~\n")
        for missing in (None, ""):
            rf = data_floor(missing)
            self.assertNotEqual(rf.returncode, 0, f"data-floor ran with VERSION={missing!r}")
            self.assertIn("VERSION must be set", rf.stderr)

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
        self.assertIn("SELF-TEST PASSED: all 11 R2 publish scenarios", proc.stdout)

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
                # Primary [C] and signing subkey [S] in one step, not --quick-add-key: when gpg 2.4.4 adds a subkey it
                # rewrites the key's existing signatures and pads a number that is shorter than 32 bytes (about 1 key in
                # 128) with a zero byte. gpgv takes the padded self-signature; sqv 1.1.0 does not ("is not bound").
                subprocess.run(
                    ["gpg", "--batch", "--no-tty", "--generate-key"],
                    input=(
                        b"%no-protection\n"
                        b"Key-Type: EDDSA\nKey-Curve: ed25519\nKey-Usage: cert\n"
                        b"Subkey-Type: EDDSA\nSubkey-Curve: ed25519\nSubkey-Usage: sign\n"
                        b"Name-Real: Verify Unit\nName-Email: verify@invalid\nExpire-Date: 1y\n%commit\n"
                    ),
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
            "--no-armor",
            "--network=none",
            "repo-add --include-sigs bopomola.db.tar.zst *.pkg.tar.zst",
            "bopomola.db.tar.zst.sig",
            "bopomola.files.tar.zst.sig",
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
            "SigLevel = Required DatabaseRequired",
            "BOPOMOLA_LIBEXEC_DIR=/usr/lib/bopomola",
            "verify_arch_metadata",
            "%PGPSIG%",
            "digests signatures OK",
            "Header V4 EdDSA/SHA256 Signature",
            "rpmsign",
            "--delsign",
            "PASS negative #1",
            "PASS negative #7",
            "PASS negative #8 (Arch #1)",
            "PASS negative #12 (Arch #5)",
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
            "application/zstd",
            "application/pgp-signature",
            "ARCH_ROOT_ORDER",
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
            "https://pkg.bopomola.dev/arch/$arch",
            "SigLevel = Required DatabaseRequired",
            f"pacman-key --lsign-key {EXPECTED_PRODUCTION_PRIMARY_FPR}",
            "bopomola-bin",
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

    # ---- Slice A2 (ARCH-PKG-REPO-AUR-1): unified distros.json, ALARM keyring & mirror-loop gpgv, 51 pkgs ----
    def test_arch_slice_a2_unified_pipeline_and_alarm_keyring(self) -> None:
        # 1. distros.json has exact 8 entries (5 deb + 2 rpm + 1 pkg archlinux) and arch-distro.json is deleted
        self.assertEqual(len(self.distros), 8)
        self.assertFalse(ARCH_DISTRO_JSON_PATH.exists())
        arch_cells = [c for c in self.distros if c["fmt"] == "pkg"]
        self.assertEqual(len(arch_cells), 1)
        ac = arch_cells[0]
        self.assertEqual(ac["distro"], "archlinux")
        self.assertRegex(ac["image_x86_64"], r"^archlinux:base@sha256:[0-9a-f]{64}$")
        self.assertNotIn("image", ac)
        self.assertIs(ac["archarm_bootstrap"], True)
        self.assertIs(ac["repro"], True)

        # 2. Committed ALARM builder public key has exact primary fingerprint 68B3537F39A313B3E574D06777193F152BDBE6A6
        self.assertIsNotNone(shutil.which("gpg"), "gpg must be installed on PATH")
        self.assertTrue(ALARM_KEYRING_ASC_PATH.is_file())
        self.assertFalse(ALARM_KEYRING_ASC_PATH.is_symlink())
        raw_alarm = ALARM_KEYRING_ASC_PATH.read_bytes()
        self.assertNotIn(b"PRIVATE KEY", raw_alarm)
        self.assertIn(b"-----BEGIN PGP PUBLIC KEY BLOCK-----", raw_alarm)
        info = parse_public_keyring_colons(ALARM_KEYRING_ASC_PATH)
        self.assertEqual(info["secret_records"], [])
        self.assertEqual(len(info["pubs"]), 1)
        pub = info["pubs"][0]
        self.assertEqual(pub["fpr"], EXPECTED_ALARM_PRIMARY_FPR)
        self.assertNotIn(pub["validity"], {"e", "r", "d", "i"})
        valid_uids = [u["uid"] for u in info["uids"] if u["validity"] not in {"e", "r", "d", "i"}]
        self.assertTrue(any(EXPECTED_ALARM_UID in u for u in valid_uids), f"unexpected ALARM UIDs: {valid_uids!r}")

        # 3. archarm-import.sh security primitives: gpgv --status-fd 1 INSIDE the HTTPS mirror retry loop
        # with per-attempt cleanup and fail-closed verified check (CodeRabbit R2 deferred fix).
        import_src = ARCHARM_IMPORT_SH_PATH.read_text(encoding="utf-8")
        for tok in (EXPECTED_ALARM_PRIMARY_FPR, "gpgv --status-fd 1", "VALIDSIG", "docker import"):
            self.assertIn(tok, import_src)
        self.assertNotIn("tar -x", import_src)
        loop_start = import_src.index('for base in "${HTTPS_MIRRORS[@]}"; do')
        loop_end = import_src.index("\ndone\n", loop_start)
        loop_body = import_src[loop_start:loop_end]
        self.assertIn("gpgv --status-fd 1", loop_body, "gpgv must execute inside the HTTPS mirror retry loop")
        self.assertIn("VALIDSIG", loop_body)
        self.assertIn('rm -f "$tarball" "$sig"', loop_body)
        self.assertIn("verified=1", loop_body)
        self.assertIn('[ "$verified" -eq 1 ] || fail', import_src[loop_end:])

        # 4. linux-packages.yml Slice A2 unified wiring: engine-archlinux-*, data-pkg, 51 packages
        jobs = self.linux_pkgs["jobs"]
        self.assertIn("data-pkg", jobs)
        self.assertEqual(normalize_needs(jobs["data-pkg"]), ["data"])
        dp_uploads = [s for s in jobs["data-pkg"]["steps"] if str(s.get("uses", "")).startswith("actions/upload-artifact@")]
        self.assertEqual(len(dp_uploads), 1)
        self.assertEqual(dp_uploads[0]["with"]["name"], "data-pkg")

        for jname in ("engine", "install"):
            j = jobs[jname]
            import_steps = [s for s in j["steps"] if "archarm-import.sh" in str(s.get("run", ""))]
            self.assertEqual(len(import_steps), 1, f"linux-packages.{jname} must run archarm-import.sh")
            self.assertEqual(import_steps[0].get("if"), "env.ARCHARM_BOOTSTRAP == 'true'")

        eng_uploads = [s for s in jobs["engine"]["steps"] if str(s.get("uses", "")).startswith("actions/upload-artifact@")]
        self.assertEqual(len(eng_uploads), 1)
        self.assertEqual(eng_uploads[0]["with"]["name"], "engine-${{ matrix.cell.distro }}-${{ matrix.arch }}")
        self.assertNotIn("pkg-engine-", json.dumps(jobs))

        um_dump = json.dumps(jobs["unsigned-manifest"])
        self.assertIn("assert len(want) == 51", um_dump)
        self.assertIn("data-pkg", um_dump)

        # 5. build.sh ext-of & expected pkg lists
        for fmt, want_ext in (("deb", "deb"), ("rpm", "rpm"), ("pkg", "pkg.tar.zst")):
            r = subprocess.run(["bash", str(BUILD_SH_PATH), "ext-of", fmt], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(r.stdout.strip(), want_ext)
        self.assertNotEqual(
            subprocess.run(["bash", str(BUILD_SH_PATH), "ext-of", "unknown"], capture_output=True).returncode,
            0,
        )
        for pkg_name, must_contain in (
            ("bopomola-engine", "/usr/lib/bopomola/bopomola-engine elf"),
            ("bopomola-settings", "/usr/lib/bopomola/bopomola-settings elf"),
            ("bopomola-fcitx5", "/usr/lib/fcitx5/libbopomola.so elf-so"),
            ("bopomola-data", "/usr/share/licenses/bopomola-data/OpenCC-Apache-2.0.txt"),
        ):
            r = subprocess.run(["bash", str(BUILD_SH_PATH), "expected", "pkg", pkg_name], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, f"expected pkg {pkg_name} failed: {r.stderr}")
            self.assertIn(must_contain, r.stdout.splitlines())

    def test_load_derived_versions_and_data_abi_move_together(self) -> None:
        """An engine refuses a load-derived.sjld of another format or derivation version, and the data package is installed apart from the engine's: whoever
        changes one of the two adds one to data-abi and writes the three here (docs/spec/load-derived-binary.md §2, docs/spec/linux.md)."""
        source = (REPO_ROOT / "core" / "src" / "load_derived.rs").read_text(encoding="utf-8")
        versions = [re.search(r"^pub const %s: u32 = (\d+);$" % name, source, re.M) for name in ("VERSION", "DERIVE_VERSION")]
        self.assertNotIn(None, versions)
        abi = next(l.split()[0] for l in (REPO_ROOT / "packaging" / "linux" / "data-abi").read_text(encoding="utf-8").splitlines()
                   if l.strip() and not l.startswith("#"))
        self.assertEqual([int(m.group(1)) for m in versions] + [int(abi)], [1, 1, 7])

    # ---- aur-render.py strict validation & malicious input negatives (F-AUR-01, F-AUR-02, F-AUR-04) ----
    def test_aur_render_py_positive_and_malicious_negatives(self) -> None:
        dv = (REPO_ROOT / "packaging" / "linux" / "data-version").read_text(encoding="utf-8").strip()
        h1, h2, h3, h4, h5 = ("a" * 64, "b" * 64, "c" * 64, "d" * 64, "e" * 64)

        def run_render(extra_args: list[str], test_keyring: bool = False) -> subprocess.CompletedProcess:
            cmd = ["python3", "-I", str(AUR_RENDER_PY_PATH)]
            if test_keyring:
                cmd.append("--test-keyring")
            cmd.extend(["render", *extra_args])
            return subprocess.run(cmd, capture_output=True, text=True, check=False)

        base_args = [
            "--version", "1.3.2",
            "--data-version", dv,
            "--sums-sha256", h1,
            "--sums-asc-sha256", h2,
            "--data-pkg-sha256", h3,
            "--x86-64-tar-sha256", h4,
            "--aarch64-tar-sha256", h5,
        ]
        ok = run_render(base_args)
        self.assertEqual(ok.returncode, 0, f"aur-render.py valid render failed: {ok.stderr}")
        pb = ok.stdout
        for req in (
            "pkgbase=bopomola-bin",
            "pkgname=('bopomola-engine-bin' 'bopomola-settings-bin' 'bopomola-fcitx5-bin' 'bopomola-data-bin')",
            "pkgver=1.3.2",
            f"_dataver={dv}",
            "_data_abi=7",
            "_data_floor=1.4.1",
            f"validpgpkeys=('{EXPECTED_PRODUCTION_PRIMARY_FPR}')",
            "noextract=(",
            "sha256sum -c --strict",
            "--exclude='.PKGINFO'",
            "--exclude='.MTREE'",
            "--exclude='.BUILDINFO'",
            "unexpected .INSTALL scriptlet",
            "arch=('any')",
            'provides=("bopomola-engine=${pkgver}-${pkgrel}")',
            "conflicts=('bopomola-engine')",
            'provides=("bopomola-settings=${pkgver}-${pkgrel}")',
            "conflicts=('bopomola-settings')",
            'provides=("bopomola-fcitx5=${pkgver}-${pkgrel}")',
            "conflicts=('bopomola-fcitx5')",
            'provides=("bopomola-data=${_dataver}-${pkgrel}" "bopomola-data-abi-${_data_abi}")',
            "conflicts=('bopomola-data' \"bopomola-engine<${_data_floor}\")",
        ):
            self.assertIn(req, pb, f"rendered PKGBUILD missing {req!r}")
        self.assertNotIn("SKIP", pb)

        # Dry-run 0.0.0 offline render adjusts _data_floor to 0.0.0
        dry = run_render([*base_args[:1], "0.0.0", *base_args[2:]])
        self.assertEqual(dry.returncode, 0, dry.stderr)
        self.assertIn("_data_floor=0.0.0", dry.stdout)

        # --test-keyring accepts PR snapshot version and throwaway FPR
        alt_fpr = "F" * 40
        tk = run_render(
            [
                "--version", "1.2.3~git20261221.abcdef0",
                "--data-version", dv,
                "--validpgpkeys", alt_fpr,
                "--sums-sha256", h1,
                "--sums-asc-sha256", h2,
                "--data-pkg-sha256", h3,
                "--x86-64-tar-sha256", h4,
                "--aarch64-tar-sha256", h5,
            ],
            test_keyring=True,
        )
        self.assertEqual(tk.returncode, 0, tk.stderr)
        self.assertIn(f"validpgpkeys=('{alt_fpr}')", tk.stdout)

        # Malicious input negatives MUST all fail closed
        malicious_cases = [
            ("ver-semicolon", ["--version", "1.3.2;id", *base_args[2:]]),
            ("ver-cmdsubst", ["--version", "1.3.2$(id)", *base_args[2:]]),
            ("ver-backtick", ["--version", "1.3.2`id`", *base_args[2:]]),
            ("ver-newline", ["--version", "1.3.2\nevil=1", *base_args[2:]]),
            ("ver-leading-zero", ["--version", "01.3.2", *base_args[2:]]),
            ("ver-tilde-in-prod", ["--version", "1.2.3~git20261221.abcdef0", *base_args[2:]]),
            ("skip-sum", [*base_args[:-2], "--aarch64-tar-sha256", "SKIP"]),
            ("uppercase-sum", [*base_args[:-2], "--aarch64-tar-sha256", "A" * 64]),
            ("short-sum", [*base_args[:-2], "--aarch64-tar-sha256", "a" * 63]),
            ("inject-sum", [*base_args[:-2], "--aarch64-tar-sha256", "a" * 64 + "';id;'"]),
            ("wrong-prod-fpr", [*base_args, "--validpgpkeys", "0" * 40]),
            ("inject-fpr", [*base_args, "--validpgpkeys", f"{EXPECTED_PRODUCTION_PRIMARY_FPR}'$(id)"]),
            ("tilde-floor", [*base_args, "--data-floor", "1.2.3~"]),
            ("inject-floor", [*base_args, "--data-floor", "1.2.3;id"]),
            ("wrong-data-ver", ["--version", "1.3.2", "--data-version", "2020.01.01", *base_args[4:]]),
        ]
        for label, argv in malicious_cases:
            r = run_render(argv)
            self.assertNotEqual(r.returncode, 0, f"malicious case {label!r} unexpectedly succeeded")
            self.assertEqual(r.stdout, "", f"malicious case {label!r} emitted unexpected stdout")

    # ---- Simulated bare AUR repo tests (init.defaultBranch=main -> refs/heads/master, <, == identical, == drift, >, 0.0.0, injection) ----
    def test_aur_push_bare_repo_simulation(self) -> None:
        aur_step = next(s for s in self.release["jobs"]["publish"]["steps"] if s.get("name") == "Push AUR bopomola-bin")
        run_src = str(aur_step["run"])
        begin_mark = "# aur_push:begin\n"
        end_mark = "# aur_push:end"
        self.assertIn(begin_mark, run_src)
        self.assertIn(end_mark, run_src)
        snippet = run_src[run_src.index(begin_mark) + len(begin_mark) : run_src.index(end_mark)]

        with tempfile.TemporaryDirectory(prefix="aur-push-sim-") as tmp:
            tp = pathlib.Path(tmp)
            bare = tp / "bopomola-bin.git"
            # Initialize empty bare repo with init.defaultBranch=main to prove first push STILL creates refs/heads/master!
            subprocess.run(
                ["git", "-c", "init.defaultBranch=main", "init", "--bare", "-q", str(bare)],
                check=True,
                capture_output=True,
            )

            def make_stage(name: str, ver: str, extra_comment: str = "") -> pathlib.Path:
                d = tp / f"stage-{name}"
                d.mkdir(parents=True, exist_ok=True)
                (d / "PKGBUILD").write_text(
                    f"# test {extra_comment}\npkgbase=bopomola-bin\npkgver={ver}\npkgrel=1\n",
                    encoding="utf-8",
                )
                (d / ".SRCINFO").write_text(
                    f"pkgbase = bopomola-bin\n\tpkgver = {ver}\n\tpkgrel = 1\n",
                    encoding="utf-8",
                )
                return d

            def run_sync(stage_dir: pathlib.Path, ver: str, work_name: str) -> subprocess.CompletedProcess:
                work_dir = tp / f"work-{work_name}"
                script = (
                    "set -euo pipefail\n"
                    + snippet
                    + '\naur_sync_repo "$1" "$2" "$3" "$4"\n'
                )
                return subprocess.run(
                    ["bash", "-c", script, "_", str(bare), str(stage_dir), ver, str(work_dir)],
                    env={"PATH": os.environ["PATH"], "HOME": tmp, "GIT_CONFIG_NOSYSTEM": "1"},
                    capture_output=True,
                    text=True,
                    check=False,
                )

            def bare_master_rev() -> str:
                return subprocess.check_output(
                    ["git", "--git-dir", str(bare), "rev-parse", "refs/heads/master"],
                    text=True,
                ).strip()

            # 1. Empty bare repo (init.defaultBranch=main) first push of 1.3.2 -> creates refs/heads/master
            st_132 = make_stage("132", "1.3.2")
            r1 = run_sync(st_132, "1.3.2", "1")
            self.assertEqual(r1.returncode, 0, f"initial empty-repo push failed:\n{r1.stdout}\n{r1.stderr}")
            refs = subprocess.check_output(["git", "--git-dir", str(bare), "show-ref"], text=True)
            self.assertIn("refs/heads/master", refs)
            self.assertNotIn("refs/heads/main", refs)
            rev_132 = bare_master_rev()

            # 2. Older version (<): 1.3.1 < 1.3.2 -> warning + skip (exit 0), master unchanged
            st_131 = make_stage("131", "1.3.1")
            r2 = run_sync(st_131, "1.3.1", "2")
            self.assertEqual(r2.returncode, 0, r2.stderr)
            self.assertIn("skipping AUR push", r2.stdout)
            self.assertEqual(bare_master_rev(), rev_132)

            # 3. Same version (==) identical bytes -> idempotent exit 0, no new commit
            r3 = run_sync(st_132, "1.3.2", "3")
            self.assertEqual(r3.returncode, 0, r3.stderr)
            self.assertIn("identical PKGBUILD and .SRCINFO", r3.stdout)
            self.assertEqual(bare_master_rev(), rev_132)

            # 4. Same version (==) drifted PKGBUILD -> fail closed (non-zero), master unchanged
            st_132_drift = make_stage("132-drift", "1.3.2", extra_comment="drifted")
            r4 = run_sync(st_132_drift, "1.3.2", "4")
            self.assertNotEqual(r4.returncode, 0, "same-version drift must fail closed")
            self.assertIn("drifted", r4.stderr)
            self.assertEqual(bare_master_rev(), rev_132)

            # 5. Newer version (>): 1.10.0 > 1.3.2 (numeric SemVer: 10 > 3, even though "10" < "3" lexically!)
            st_1100 = make_stage("1100", "1.10.0")
            r5 = run_sync(st_1100, "1.10.0", "5")
            self.assertEqual(r5.returncode, 0, f"1.10.0 push failed:\n{r5.stdout}\n{r5.stderr}")
            rev_1100 = bare_master_rev()
            self.assertNotEqual(rev_1100, rev_132)

            # 6. Older 1.9.9 < 1.10.0 (numeric SemVer guard!) -> skip, master unchanged
            st_199 = make_stage("199", "1.9.9")
            r6 = run_sync(st_199, "1.9.9", "6")
            self.assertEqual(r6.returncode, 0, r6.stderr)
            self.assertIn("skipping AUR push", r6.stdout)
            self.assertEqual(bare_master_rev(), rev_1100)

            # 7. Dry-run 0.0.0 refused fail-closed
            st_000 = make_stage("000", "0.0.0")
            r7 = run_sync(st_000, "0.0.0", "7")
            self.assertNotEqual(r7.returncode, 0)
            self.assertEqual(bare_master_rev(), rev_1100)

            # 8. Malicious remote PKGBUILD with shell command substitution MUST NOT be sourced or executed
            pwn_marker = tp / "pwned"
            evil_clone = tp / "evil-clone"
            subprocess.run(["git", "clone", "-q", "-b", "master", str(bare), str(evil_clone)], check=True)
            (evil_clone / "PKGBUILD").write_text(
                f"pkgver=$(touch {pwn_marker}; echo 1.0.0)\n",
                encoding="utf-8",
            )
            subprocess.run(["git", "-C", str(evil_clone), "add", "PKGBUILD"], check=True)
            subprocess.run(
                [
                    "git", "-C", str(evil_clone),
                    "-c", "user.name=evil", "-c", "user.email=evil@invalid",
                    "commit", "-q", "-m", "inject",
                ],
                check=True,
            )
            subprocess.run(["git", "-C", str(evil_clone), "push", "-q", "origin", "HEAD:refs/heads/master"], check=True)
            st_200 = make_stage("200", "2.0.0")
            r8 = run_sync(st_200, "2.0.0", "8")
            self.assertNotEqual(r8.returncode, 0, "malformed remote PKGBUILD pkgver must fail closed")
            self.assertFalse(pwn_marker.exists(), "remote PKGBUILD was sourced/executed!")

    def test_check_os_release_stripped_path_no_python3(self) -> None:
        with tempfile.TemporaryDirectory(prefix="osr-stripped-") as tmp:
            tp = pathlib.Path(tmp)
            bin_dir = tp / "bin"
            bin_dir.mkdir()
            # Minimal POSIX PATH containing ONLY bash, awk, uname, dirname, pwd (strictly NO python3, NO jq).
            for tool in ("bash", "awk", "uname", "dirname", "pwd"):
                found = shutil.which(tool)
                self.assertIsNotNone(found, f"missing host tool {tool}")
                (bin_dir / tool).symlink_to(found)
            stripped_path = str(bin_dir)
            self.assertIsNone(shutil.which("python3", path=stripped_path))
            self.assertIsNone(shutil.which("python", path=stripped_path))
            self.assertIsNone(shutil.which("jq", path=stripped_path))

            base_env = {"PATH": stripped_path, "HOME": tmp}

            def run_osr(distro: str, osr_file: pathlib.Path, arch: str | None = None, extra_env: dict | None = None):
                cmd = ["bash", str(BUILD_SH_PATH), "check-os-release", distro, str(osr_file)]
                if arch is not None:
                    cmd.append(arch)
                env = dict(base_env)
                if extra_env:
                    env.update(extra_env)
                return subprocess.run(cmd, env=env, capture_output=True, text=True)

            os_ub_ok = tp / "os-ub-ok"
            os_ub_ok.write_text('ID=ubuntu\nVERSION_CODENAME=noble\n', encoding="utf-8")
            os_ub_bad = tp / "os-ub-bad"
            os_ub_bad.write_text('ID=ubuntu\nVERSION_CODENAME=jammy\n', encoding="utf-8")
            os_fed_ok = tp / "os-fed-ok"
            os_fed_ok.write_text('ID=fedora\nVERSION_ID=45\n', encoding="utf-8")
            os_fed_bad = tp / "os-fed-bad"
            os_fed_bad.write_text('ID=fedora\nVERSION_ID=44\n', encoding="utf-8")
            os_arch = tp / "os-arch"
            os_arch.write_text('NAME="Arch Linux"\nID=arch\n', encoding="utf-8")
            os_arch_quoted = tp / "os-arch-quoted"
            os_arch_quoted.write_text('ID="arch"\n', encoding="utf-8")
            os_archarm = tp / "os-archarm"
            os_archarm.write_text('NAME="Arch Linux ARM"\nID=archarm\n', encoding="utf-8")

            # Live repo distros.json + arch-distro.json
            self.assertEqual(run_osr("ubuntu-24.04", os_ub_ok).returncode, 0)
            self.assertNotEqual(run_osr("ubuntu-24.04", os_ub_bad).returncode, 0)
            self.assertEqual(run_osr("fedora-45", os_fed_ok).returncode, 0)
            self.assertNotEqual(run_osr("fedora-45", os_fed_bad).returncode, 0)

            # Arch x86_64 -> ID=arch; aarch64 -> ID=archarm (both positional arg and TARGET_ARCH env)
            self.assertEqual(run_osr("archlinux", os_arch, "x86_64").returncode, 0)
            self.assertEqual(run_osr("archlinux", os_arch_quoted, extra_env={"TARGET_ARCH": "x86_64"}).returncode, 0)
            self.assertNotEqual(run_osr("archlinux", os_archarm, "x86_64").returncode, 0)
            self.assertNotEqual(run_osr("archlinux", os_ub_ok, "x86_64").returncode, 0)

            self.assertEqual(run_osr("archlinux", os_archarm, "aarch64").returncode, 0)
            self.assertEqual(run_osr("archlinux", os_archarm, extra_env={"TARGET_ARCH": "aarch64"}).returncode, 0)
            self.assertNotEqual(run_osr("archlinux", os_arch, "aarch64").returncode, 0)
            self.assertNotEqual(run_osr("archlinux", os_ub_ok, "aarch64").returncode, 0)
            self.assertNotEqual(run_osr("archlinux", os_arch, "mips64").returncode, 0)

            # Multi-line formatted JSON fixture (pretty-printed, arbitrary key order, braces/colons in values)
            multiline_json = tp / "distros-multiline.json"
            multiline_json.write_text(
                json.dumps(
                    [
                        {
                            "note": "contains {braces} and : colons",
                            "suite": "noble",
                            "fmt": "deb",
                            "distro": "ubuntu-24.04",
                        },
                        {
                            "releasever": "45",
                            "distro": "fedora-45",
                            "fmt": "rpm",
                        },
                        {
                            "repro": True,
                            "archarm_bootstrap": True,
                            "fmt": "pkg",
                            "distro": "archlinux",
                        },
                    ],
                    indent=2,
                )
                + "\n",
                encoding="utf-8",
            )
            ml_env = {"DISTROS_JSON": str(multiline_json)}
            self.assertEqual(run_osr("ubuntu-24.04", os_ub_ok, extra_env=ml_env).returncode, 0)
            self.assertNotEqual(run_osr("ubuntu-24.04", os_ub_bad, extra_env=ml_env).returncode, 0)
            self.assertEqual(run_osr("fedora-45", os_fed_ok, extra_env=ml_env).returncode, 0)
            self.assertNotEqual(run_osr("fedora-45", os_fed_bad, extra_env=ml_env).returncode, 0)
            self.assertEqual(run_osr("archlinux", os_arch, "x86_64", extra_env=ml_env).returncode, 0)
            self.assertEqual(run_osr("archlinux", os_archarm, "aarch64", extra_env=ml_env).returncode, 0)
            self.assertNotEqual(run_osr("archlinux", os_archarm, "x86_64", extra_env=ml_env).returncode, 0)
            self.assertNotEqual(run_osr("archlinux", os_arch, "aarch64", extra_env=ml_env).returncode, 0)

    # ---- Bash syntax, executable bits, LF-only, no UTF-8 BOM ----
    def test_shell_syntax_and_file_hygiene(self) -> None:
        scripts = (
            BUILD_SH_PATH,
            INSTALL_TEST_SH_PATH,
            ARCHARM_IMPORT_SH_PATH,
            E2E_INSTALLED_SH_PATH,
            FCITX5_E2E_INSTALLED_SH_PATH,
            REPO_BUILD_SH_PATH,
            REPO_VERIFY_SH_PATH,
            REPO_PUBLISH_R2_SH_PATH,
        )
        for sp in scripts:
            st = sp.stat()
            self.assertTrue(bool(st.st_mode & stat.S_IXUSR), f"{sp.name} must be executable")
            chk = subprocess.run(["bash", "-n", str(sp)], capture_output=True, text=True)
            self.assertEqual(chk.returncode, 0, f"bash -n failed for {sp.name}: {chk.stderr}")

        self.assertTrue(bool(AUR_RENDER_PY_PATH.stat().st_mode & stat.S_IXUSR), "aur-render.py must be executable")
        py_chk = subprocess.run(["python3", "-I", "-W", "error", "-m", "py_compile", str(AUR_RENDER_PY_PATH)], capture_output=True, text=True)
        self.assertEqual(py_chk.returncode, 0, f"py_compile failed for aur-render.py: {py_chk.stderr}")

        for path in (
            *scripts,
            AUR_RENDER_PY_PATH,
            RELEASE_YML_PATH,
            LINUX_PKGS_YML_PATH,
            CI_YML_PATH,
            MAKEFILE_PATH,
            DISTROS_JSON_PATH,
            KEYRING_ASC_PATH,
            ALARM_KEYRING_ASC_PATH,
            pathlib.Path(__file__).resolve(),
        ):
            raw = path.read_bytes()
            self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), f"{path.name} must not have UTF-8 BOM")
            self.assertNotIn(b"\r", raw, f"{path.name} must be LF-only")


class DataVersionBaseTest(unittest.TestCase):
    """The step of linux-packages.yml that wants a new data-version for new data, run as it stands in a small repository: with which commit it compares."""

    LIST, VERSION = "packaging/linux/data-tree.sha256", "packaging/linux/data-version"

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = pathlib.Path(tmp.name)
        steps = [s for s in load_yaml(LINUX_PKGS_YML_PATH)["jobs"]["data"]["steps"] if "PR_BASE" in (s.get("env") or {})]
        self.assertEqual(len(steps), 1)
        self.assertEqual(steps[0]["env"], {"PR_BASE": "${{ github.event.pull_request.base.sha }}", "PR_HEAD": "${{ github.event.pull_request.head.sha }}"})
        self.step = steps[0]["run"]
        self.repo = self.dir / "repo"
        (self.repo / "packaging/linux").mkdir(parents=True)
        shutil.copy(REPO_ROOT / "packaging/linux/data-tree.sh", self.repo / "packaging/linux/")
        self.git("init", "-q", "-b", "main")
        self.old_main = self.commit("one", "2026.12.01")
        self.git("update-ref", "refs/remotes/origin/main", self.old_main)

    def git(self, *args):
        identity = {f"GIT_{who}_{what}": "t@example.com" for who in ("AUTHOR", "COMMITTER") for what in ("NAME", "EMAIL")}
        place = {"PATH": os.environ["PATH"], "HOME": str(self.dir), "GIT_CONFIG_NOSYSTEM": "1", **identity}
        return subprocess.run(["git", *args], cwd=self.repo, env=place, check=True, capture_output=True, text=True).stdout.strip()

    def write(self, data, version, note):
        """The data tree as built, with one file of this content, and in the repository its list and its version."""
        tree = self.dir / "w/stage/data"
        tree.mkdir(parents=True, exist_ok=True)
        (tree / "a.txt").write_text(data)
        listed = subprocess.run(["bash", "packaging/linux/data-tree.sh", "manifest", str(tree)], cwd=self.repo, check=True, capture_output=True, text=True).stdout
        (self.repo / self.LIST).write_text(listed)
        (self.repo / self.VERSION).write_text(version + "\n")
        (self.repo / note).write_text(note)
        self.git("add", "-A")

    def commit(self, data, version, note="x"):
        self.write(data, version, note)
        self.git("commit", "-q", "--allow-empty", "-m", "x")
        return self.git("rev-parse", "HEAD")

    def merged(self, into, head, data, version):
        """GitHub's merge of `head` into `into`: main is the first parent. This is the data and the version that it results in."""
        self.git("checkout", "-q", "--detach", into)
        self.write(data, version, "merge")
        merge = self.git("commit-tree", self.git("write-tree"), "-p", into, "-p", head, "-m", "x")
        self.git("reset", "-q", "--hard", merge)

    def passes(self, base="", head=""):
        place = {"PATH": os.environ["PATH"], "HOME": str(self.dir), "W": str(self.dir / "w"), "PR_BASE": base, "PR_HEAD": head}
        r = subprocess.run(["bash", "-e", "-c", self.step], cwd=self.repo, env=place, capture_output=True, text=True)
        if r.returncode:
            self.assertRegex(r.stderr, "changed since .* did not|went back since", "it is to fail for one of these reasons and no other")
        return r.returncode == 0

    def test_a_version_that_somebody_else_raised_is_not_the_pull_requests(self):
        self.git("checkout", "-q", "-b", "pr")
        head = self.commit("two", "2026.12.01")   # new data, no new version
        self.git("checkout", "-q", "main")
        new_main = self.commit("three", "2026.12.20")   # meanwhile
        self.merged(new_main, head, "two and three", "2026.12.20")
        self.assertFalse(self.passes(self.old_main, head))
        for earlier in ("2026.12.01", "2026.12.10"):   # a conflict resolved the wrong way
            self.merged(new_main, head, "two and three", earlier)
            self.assertFalse(self.passes(self.old_main, head))

    def test_new_data_with_a_new_version_passes_and_old_data_needs_none(self):
        self.git("checkout", "-q", "-b", "pr")
        head = self.commit("two", "2026.12.21")
        self.git("checkout", "-q", "main")
        new_main = self.commit("three", "2026.12.20")
        self.merged(new_main, head, "two and three", "2026.12.21")
        self.assertTrue(self.passes(self.old_main, head))
        self.git("checkout", "-q", "-f", "-B", "pr", self.old_main)
        head = self.commit("one", "2026.12.01", "code")   # no data in this one; main has new data and a new version meanwhile
        self.merged(new_main, head, "three", "2026.12.20")
        self.assertTrue(self.passes(self.old_main, head))

    def test_without_githubs_merge_the_merge_base_counts(self):
        head = self.commit("two", "2026.12.01")
        self.assertFalse(self.passes(self.old_main, head))
        self.assertFalse(self.passes(), "a release: compared with main")
        head = self.commit("two", "2026.12.02")
        self.assertTrue(self.passes(self.old_main, head))
        self.assertTrue(self.passes())
        # a head that is a merge commit itself is not GitHub's merge: its first parent is not main
        self.merged(self.commit("four", "2026.12.01"), self.old_main, "four", "2026.12.01")
        self.assertFalse(self.passes(self.old_main, self.git("rev-parse", "HEAD")))

    def test_the_events_base_counts_before_main_and_a_release_compares_with_main(self):
        middle = self.commit("two", "2026.12.02")
        self.commit("three", "2026.12.02")   # new data, no new version since `middle`; since the main of the test there is one
        self.assertFalse(self.passes(middle, "0" * 40))
        # a release: no pull request, and the commit before it on main is not what it is compared with
        self.assertTrue(self.passes())


class LinuxAppIconTest(unittest.TestCase):
    """docs/spec/linux.md §9: the committed hicolor icons are the generated ones, and every place that names or ships them agrees."""

    SIZES = (16, 22, 24, 32, 48, 64, 128, 256)
    GEN = REPO_ROOT / "packaging" / "linux" / "gen-icons.py"

    def check(self, *args):
        return subprocess.run([sys.executable, str(self.GEN), "--check", *args], capture_output=True, text=True, check=False)

    def test_committed_icons_are_the_generated_ones(self):
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_check_sees_a_changed_missing_or_extra_icon(self):
        src = REPO_ROOT / "packaging" / "linux" / "icons" / "hicolor"
        path = {n: f"{n}x{n}/apps/bopomola.png" for n in self.SIZES}

        def swap(out, a, b):
            (out / path[a]).write_bytes((out / path[b]).read_bytes())

        cases = {
            "pixels differ": lambda out: swap(out, 16, 22),
            "not a copy of the official PNG": lambda out: swap(out, 64, 128),
            "missing: 24x24": lambda out: (out / path[24]).unlink(),
            "not generated: 512x512": lambda out: shutil.copytree(out / "256x256", out / "512x512"),
        }
        for want, change in cases.items():
            with self.subTest(want), tempfile.TemporaryDirectory() as tmp:
                out = pathlib.Path(tmp) / "hicolor"
                shutil.copytree(src, out)
                change(out)
                r = self.check("--out", str(out))
                self.assertEqual(r.returncode, 1)
                self.assertIn(want, r.stderr)

    def test_expected_lists_name_every_size(self):
        for fmt in ("deb", "rpm", "pkg"):
            text = (REPO_ROOT / "packaging" / "linux" / "expected" / fmt / "bopomola-engine.txt").read_text(encoding="utf-8")
            got = re.findall(r"^\.?/usr/share/icons/hicolor/(\d+)x\1/apps/bopomola\.png$", text, re.M)
            self.assertEqual(sorted(map(int, got)), list(self.SIZES), fmt)

    def test_every_entry_point_names_the_icon(self):
        linux = REPO_ROOT / "linux"
        component = (linux / "engine" / "data" / "bopomola.xml.in").read_text(encoding="utf-8")
        self.assertEqual(re.findall(r"<icon>(.*?)</icon>", component), ["bopomola"])
        # With this property IBus's own panel draws the 中/英 text instead of the icon.
        self.assertNotIn("</icon_prop_key>", component)
        for f in ("fcitx5/data/bopomola-im.conf", "settings/data/dev.bopomola.Settings.desktop", "settings/data/ibus-setup-bopomola.desktop"):
            self.assertEqual(re.findall(r"^Icon=(.*)$", (linux / f).read_text(encoding="utf-8"), re.M), ["bopomola"], f)


if __name__ == "__main__":
    unittest.main()
