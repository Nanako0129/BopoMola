#!/usr/bin/env python3
"""Offline regression tests for .github/workflows/ci.yml trusted runner routing."""

from __future__ import annotations

import json
import math
import os
import re
import shutil
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CI_YML = ROOT / ".github" / "workflows" / "ci.yml"
LINUX_PACKAGES_YML = ROOT / ".github" / "workflows" / "linux-packages.yml"
LINUX_CATALOG = ROOT / "tools" / "linux_ci_catalog.json"
LINUX_DOCKER_CATALOG = ROOT / "tools" / "linux_docker_ci_catalog.json"
DISTROS_JSON = ROOT / "packaging" / "linux" / "distros.json"
RESERVED_GITHUB_LABELS = frozenset({
    "self-hosted", "linux", "macos", "windows", "x64", "arm64", "ubuntu-24.04", "ubuntu-24.04-arm", "macos-26",
})


def extract_all_jobs_runs_on(workflow_text: str) -> dict[str, str]:
    """Extract `{job_id: runs_on_str}` for every top-level job in ci.yml."""
    lines = workflow_text.splitlines()
    in_jobs = False
    cur_job: str | None = None
    out: dict[str, str] = {}
    for line in lines:
        if not in_jobs:
            if line == "jobs:":
                in_jobs = True
            continue
        if re.match(r"^\S", line) and not line.startswith("#"):
            break
        m_job = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if m_job:
            cur_job = m_job.group(1)
            continue
        if cur_job is not None:
            m_ro = re.match(r"^    runs-on:\s*(.+?)\s*$", line)
            if m_ro and cur_job not in out:
                out[cur_job] = m_ro.group(1)
    return out


def extract_job_matrix_shards(workflow_text: str, job_name: str) -> list[str] | None:
    """Extract inline `shard: [...]` list for a matrix job from ci.yml, or None."""
    lines = workflow_text.splitlines()
    in_jobs = False
    in_job = False
    for line in lines:
        if not in_jobs:
            if line == "jobs:":
                in_jobs = True
            continue
        if re.match(r"^\S", line) and not line.startswith("#"):
            break
        m_job = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if m_job:
            if in_job:
                break
            in_job = m_job.group(1) == job_name
            continue
        if in_job:
            m_sh = re.match(r"^        shard:\s*\[([^\]]+)\]\s*$", line)
            if m_sh:
                return [x.strip().strip("'\"") for x in m_sh.group(1).split(",") if x.strip()]
    return None


def extract_job_timeout_minutes(workflow_text: str, job_name: str) -> int:
    """Extract the top-level `timeout-minutes:` integer of a named job from a workflow file."""
    lines = workflow_text.splitlines()
    in_jobs = False
    in_job = False
    for line in lines:
        if not in_jobs:
            if line == "jobs:":
                in_jobs = True
            continue
        if re.match(r"^\S", line) and not line.startswith("#"):
            break
        m_job = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if m_job:
            if in_job:
                break
            in_job = m_job.group(1) == job_name
            continue
        if in_job:
            m_to = re.match(r"^    timeout-minutes:\s*([0-9]+)\s*$", line)
            if m_to:
                return int(m_to.group(1))
    raise AssertionError(f"timeout-minutes not found for job {job_name!r}")


def extract_job_block(workflow_text: str, job_name: str) -> str:
    """Extract the full indented YAML block for a named job."""
    lines = workflow_text.splitlines()
    in_jobs = False
    in_job = False
    out: list[str] = []
    for line in lines:
        if not in_jobs:
            if line == "jobs:":
                in_jobs = True
            continue
        if re.match(r"^\S", line) and not line.startswith("#"):
            break
        m_job = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if m_job:
            if in_job:
                break
            if m_job.group(1) == job_name:
                in_job = True
                out.append(line)
            continue
        if in_job:
            out.append(line)
    if not out:
        raise AssertionError(f"job block not found for {job_name!r}")
    return "\n".join(out)


def extract_job_runs_on(workflow_text: str, job_name: str) -> str:
    """Extract the top-level `runs-on:` value of a named job from ci.yml."""
    lines = workflow_text.splitlines()
    in_jobs = False
    in_job = False
    for line in lines:
        if not in_jobs:
            if line == "jobs:":
                in_jobs = True
            continue
        if re.match(r"^\S", line) and not line.startswith("#"):
            break
        m_job = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if m_job:
            if in_job:
                break
            in_job = m_job.group(1) == job_name
            continue
        if in_job:
            m_ro = re.match(r"^    runs-on:\s*(.+?)\s*$", line)
            if m_ro:
                return m_ro.group(1)
    raise AssertionError(f"runs-on not found for job {job_name!r}")


def _tokenize_gha_expr(expr: str) -> list[str]:
    token_re = re.compile(
        r"\s*("
        r"&&|\|\||==|!=|[(),]"
        r"|'(?:''|[^'])*'"
        r"|[A-Za-z_][A-Za-z0-9_.-]*"
        r"|[0-9]+"
        r")"
    )
    tokens: list[str] = []
    pos = 0
    while pos < len(expr):
        if expr[pos].isspace():
            pos += 1
            continue
        m = token_re.match(expr, pos)
        if not m:
            raise ValueError(f"Unexpected token at {pos}: {expr[pos:]!r}")
        tokens.append(m.group(1))
        pos = m.end()
    return tokens


def gha_to_number(val: object) -> float:
    """GitHub Actions expression ToNumber coercion (matches actions/runner)."""
    if val is None:
        return 0.0
    if isinstance(val, bool):
        return 1.0 if val else 0.0
    if isinstance(val, (int, float)):
        return float(val)
    if isinstance(val, str):
        s = val.strip()
        if s == "":
            return 0.0
        try:
            return float(s)
        except ValueError:
            return math.nan
    return math.nan


def gha_equal(left: object, right: object) -> bool:
    """GitHub Actions expression == semantics (case-insensitive strings, numeric mixed coercion)."""
    if type(left) is type(right):
        if isinstance(left, str):
            return left.lower() == right.lower()
        if isinstance(left, (dict, list)):
            return left is right
        if isinstance(left, float) and math.isnan(left):
            return False
        return left == right
    if isinstance(left, (int, float)) and not isinstance(left, bool) and isinstance(right, (int, float)) and not isinstance(right, bool):
        return not math.isnan(float(left)) and not math.isnan(float(right)) and float(left) == float(right)
    a = gha_to_number(left)
    b = gha_to_number(right)
    return not math.isnan(a) and not math.isnan(b) and a == b


def _gha_truthy(val: object) -> bool:
    if val is None or val is False or val == "":
        return False
    if isinstance(val, (int, float)) and not isinstance(val, bool):
        return not math.isnan(float(val)) and float(val) != 0.0
    return True


def _parse_gha_ast(expr: str) -> tuple:
    tokens = _tokenize_gha_expr(expr)
    idx = 0

    def peek() -> str | None:
        return tokens[idx] if idx < len(tokens) else None

    def consume(expected: str | None = None) -> str:
        nonlocal idx
        tok = tokens[idx]
        if expected is not None and tok != expected:
            raise ValueError(f"Expected {expected!r}, got {tok!r}")
        idx += 1
        return tok

    def parse_or() -> tuple:
        node = parse_and()
        while peek() == "||":
            consume("||")
            node = ("or", node, parse_and())
        return node

    def parse_and() -> tuple:
        node = parse_eq()
        while peek() == "&&":
            consume("&&")
            node = ("and", node, parse_eq())
        return node

    def parse_eq() -> tuple:
        node = parse_atom()
        while peek() in ("==", "!="):
            op = consume()
            node = (op, node, parse_atom())
        return node

    def parse_atom() -> tuple:
        tok = peek()
        if tok == "(":
            consume("(")
            node = parse_or()
            consume(")")
            return node
        if tok is not None and tok.startswith("'"):
            consume()
            return ("lit", tok[1:-1].replace("''", "'"))
        if tok == "true":
            consume()
            return ("lit", True)
        if tok == "false":
            consume()
            return ("lit", False)
        if tok == "null":
            consume()
            return ("lit", None)
        if tok is not None and tok.isdigit():
            consume()
            return ("lit", int(tok))
        ident = consume()
        if peek() == "(":
            consume("(")
            args = []
            if peek() != ")":
                args.append(parse_or())
                while peek() == ",":
                    consume(",")
                    args.append(parse_or())
            consume(")")
            return ("call", ident, args)
        return ("var", ident)

    ast = parse_or()
    if idx != len(tokens):
        raise ValueError(f"Trailing tokens: {tokens[idx:]!r}")
    return ast


def _eval_ast(node: tuple, ctx: dict) -> object:
    tag = node[0]
    if tag == "lit":
        return node[1]
    if tag == "var":
        cur: object = ctx
        for part in node[1].split("."):
            if isinstance(cur, dict) and part in cur:
                cur = cur[part]
            else:
                return None
        return cur
    if tag == "or":
        left = _eval_ast(node[1], ctx)
        return left if _gha_truthy(left) else _eval_ast(node[2], ctx)
    if tag == "and":
        left = _eval_ast(node[1], ctx)
        return _eval_ast(node[2], ctx) if _gha_truthy(left) else left
    if tag == "==":
        return gha_equal(_eval_ast(node[1], ctx), _eval_ast(node[2], ctx))
    if tag == "!=":
        return not gha_equal(_eval_ast(node[1], ctx), _eval_ast(node[2], ctx))
    if tag == "call":
        ident, arg_nodes = node[1], node[2]
        args = [_eval_ast(a, ctx) for a in arg_nodes]
        if ident == "format":
            fmt = str(args[0])
            for i, a in enumerate(args[1:]):
                fmt = fmt.replace("{" + str(i) + "}", "" if a is None else str(a))
            return fmt
        raise ValueError(f"Unsupported GHA function: {ident}")
    raise ValueError(f"Unknown AST node: {tag!r}")


def eval_gha_expr(raw: str, ctx: dict) -> object:
    """Evaluate a restricted GitHub Actions ${{ ... }} expression against ctx."""
    m = re.fullmatch(r"\$\{\{\s*(.+?)\s*\}\}", raw)
    if not m:
        return raw.strip("'\"")
    return _eval_ast(_parse_gha_ast(m.group(1)), ctx)


class CiWorkflowTrustedRunnerTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.text = CI_YML.read_text(encoding="utf-8")
        cls.swift_runs_on = extract_job_runs_on(cls.text, "swift")
        cls.shell_runs_on = extract_job_runs_on(cls.text, "shell")

    def _ctx(
        self,
        *,
        event_name: str,
        ref: str = "refs/heads/main",
        repository: str = "Nanako0129/BopoMola",
        head_repo: dict | None = None,
        include_pr_head_null: bool = False,
        trusted_runner: str | None = "bopomola-m6",
        variable: str = "MACOS_TRUSTED_RUNNER",
    ) -> dict:
        event: dict = {}
        if head_repo is not None:
            event["pull_request"] = {"head": {"repo": head_repo}}
        elif include_pr_head_null:
            event["pull_request"] = {"head": {"repo": None}}
        vars_ctx = {} if trusted_runner is None else {variable: trusted_runner}
        return {
            "github": {
                "event_name": event_name,
                "ref": ref,
                "repository": repository,
                "run_id": "51699999999",
                "run_attempt": "1",
                "event": event,
            },
            "vars": vars_ctx,
        }

    def test_evaluator_matches_gha_coercion_and_catches_deleted_fork_regression(self) -> None:
        null_pr_ctx = self._ctx(
            event_name="pull_request",
            ref="refs/pull/565/merge",
            include_pr_head_null=True,
        )
        # In real GitHub Actions, null == false is true (0 == 0), and strings compare case-insensitively.
        self.assertTrue(eval_gha_expr("${{ github.event.pull_request.head.repo.fork == false }}", null_pr_ctx))
        self.assertFalse(eval_gha_expr("${{ github.event.pull_request.head.repo.full_name == 'Nanako0129/BopoMola' }}", null_pr_ctx))
        self.assertTrue(eval_gha_expr("${{ 'nanako0129/bopomola' == 'Nanako0129/BopoMola' }}", {}))
        # Short-circuit: false && unsupported() must not evaluate RHS.
        self.assertFalse(eval_gha_expr("${{ false && unknown_fn() }}", {}))
        self.assertTrue(eval_gha_expr("${{ true || unknown_fn() }}", {}))

        # Mutation probe: dropping head.repo.full_name MUST fail open on a deleted fork under true GHA semantics.
        broken_expr = (
            "${{ (((github.event_name == 'push' && github.ref == 'refs/heads/main') "
            "|| (github.event_name == 'pull_request' && github.event.pull_request.head.repo.fork == false)) "
            "&& github.repository == 'Nanako0129/BopoMola' && vars.MACOS_TRUSTED_RUNNER "
            "&& format('{0}-{1}-{2}', vars.MACOS_TRUSTED_RUNNER, github.run_id, github.run_attempt)) || 'macos-26' }}"
        )
        self.assertEqual(eval_gha_expr(broken_expr, null_pr_ctx), "bopomola-m6-51699999999-1")
        # Meanwhile the real ci.yml expression fails closed to macos-26.
        self.assertEqual(eval_gha_expr(self.swift_runs_on, null_pr_ctx), "macos-26")

    def test_main_push_routes_swift_to_trusted_runner(self) -> None:
        got = eval_gha_expr(self.swift_runs_on, self._ctx(event_name="push"))
        self.assertEqual(got, "bopomola-m6-51699999999-1")

    def test_same_repo_pr_routes_swift_to_trusted_runner(self) -> None:
        got = eval_gha_expr(
            self.swift_runs_on,
            self._ctx(
                event_name="pull_request",
                ref="refs/pull/565/merge",
                head_repo={"full_name": "Nanako0129/BopoMola", "fork": False},
            ),
        )
        self.assertEqual(got, "bopomola-m6-51699999999-1")

    def _fall_back_cases(self, variable: str) -> list:
        def ctx(**kw) -> dict:
            return self._ctx(variable=variable, **kw)

        return [
            ("PR fork=true", ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "Nanako0129/BopoMola", "fork": True})),
            ("PR foreign head repo", ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "attacker/BopoMola", "fork": False})),
            ("PR deleted fork head.repo null", ctx(event_name="pull_request", ref="refs/pull/565/merge", include_pr_head_null=True)),
            ("PR empty event object", ctx(event_name="pull_request", ref="refs/pull/565/merge")),
            ("pull_request_target", ctx(event_name="pull_request_target", ref="refs/heads/main", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False})),
            ("PR fork base repository", ctx(event_name="pull_request", ref="refs/pull/565/merge", repository="someone/BopoMola", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False})),
            ("PR empty variable", ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False}, trusted_runner="")),
            ("PR absent variable", ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False}, trusted_runner=None)),
            ("non-main push", ctx(event_name="push", ref="refs/heads/feat/test")),
            ("push on fork repository", ctx(event_name="push", ref="refs/heads/main", repository="someone/BopoMola")),
            ("push empty variable", ctx(event_name="push", ref="refs/heads/main", trusted_runner="")),
            ("push absent variable", ctx(event_name="push", ref="refs/heads/main", trusted_runner=None)),
            ("workflow_dispatch", ctx(event_name="workflow_dispatch", ref="refs/heads/main")),
        ]

    def test_untrusted_and_unset_cases_fall_back_to_macos26(self) -> None:
        for job, variable, runs_on in (
            ("swift", "MACOS_TRUSTED_RUNNER", self.swift_runs_on),
            ("shell", "MACOS_SHELL_TRUSTED_RUNNER", self.shell_runs_on),
        ):
            for label, ctx in self._fall_back_cases(variable):
                with self.subTest(f"{job}: {label}"):
                    self.assertEqual(eval_gha_expr(runs_on, ctx), "macos-26")

    def test_shell_and_swift_each_have_their_own_switch(self) -> None:
        pr = {"event_name": "pull_request", "ref": "refs/pull/565/merge", "head_repo": {"full_name": "Nanako0129/BopoMola", "fork": False}}
        for event in ({"event_name": "push"}, pr):
            only_swift = self._ctx(**event)
            only_shell = self._ctx(**event, variable="MACOS_SHELL_TRUSTED_RUNNER")
            with self.subTest(event["event_name"]):
                self.assertEqual(eval_gha_expr(self.shell_runs_on, only_swift), "macos-26")
                self.assertEqual(eval_gha_expr(self.swift_runs_on, only_shell), "macos-26")
                # one label for both: either of the run's two runners may take either job
                self.assertEqual(eval_gha_expr(self.shell_runs_on, only_shell), "bopomola-m6-51699999999-1")


class LinuxTrustedRunnerRoutingTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.text = CI_YML.read_text(encoding="utf-8")
        cls.catalog = json.loads(LINUX_CATALOG.read_text(encoding="utf-8"))
        cls.all_runs_on = extract_all_jobs_runs_on(cls.text)

    def _ctx(
        self,
        *,
        event_name: str,
        ref: str = "refs/heads/main",
        repository: str = "Nanako0129/BopoMola",
        head_repo: dict | None = None,
        include_pr_head_null: bool = False,
        trusted_runner: str | None = "bopomola-nv",
        shard: str | None = None,
    ) -> dict:
        event: dict = {}
        if head_repo is not None:
            event["pull_request"] = {"head": {"repo": head_repo}}
        elif include_pr_head_null:
            event["pull_request"] = {"head": {"repo": None}}
        vars_ctx = {} if trusted_runner is None else {"LINUX_TRUSTED_RUNNER": trusted_runner}
        matrix_ctx = {} if shard is None else {"shard": shard}
        return {
            "github": {
                "event_name": event_name,
                "ref": ref,
                "repository": repository,
                "run_id": "51699999999",
                "run_attempt": "1",
                "event": event,
            },
            "vars": vars_ctx,
            "matrix": matrix_ctx,
        }

    def test_catalog_schema_uniqueness_and_exhaustive_ubuntu_partition(self) -> None:
        cat = self.catalog
        self.assertEqual(cat["schema_version"], 1)
        self.assertEqual(cat["repository"], "Nanako0129/BopoMola")
        self.assertEqual(cat["workflow"], ".github/workflows/ci.yml")
        self.assertEqual(cat["runner_var"], "LINUX_TRUSTED_RUNNER")
        self.assertEqual(cat["fallback_runs_on"], "ubuntu-24.04")
        self.assertEqual(
            cat["excluded_ubuntu_jobs"],
            ["linux-engine", "linux-fcitx5-old", "linux-settings-old"],
        )

        jobs = cat["jobs"]
        self.assertEqual(len(jobs), 11)
        job_names = [j["job_name"] for j in jobs]
        slugs = [j["label_slug"] for j in jobs]
        self.assertEqual(len(set(job_names)), 11, "duplicate job_name in catalog")
        self.assertEqual(len(set(slugs)), 11, "duplicate label_slug in catalog")
        self.assertEqual(set(slugs) & RESERVED_GITHUB_LABELS, set())

        allow_job_ids = {j["github_job_id"] for j in jobs}
        excluded_ids = set(cat["excluded_ubuntu_jobs"])
        self.assertEqual(allow_job_ids & excluded_ids, set())

        # Exhaustive partition: every Ubuntu job in ci.yml must be either allowlisted or explicitly excluded.
        ubuntu_jobs = {
            jid
            for jid, ro in self.all_runs_on.items()
            if "ubuntu-" in ro or "LINUX_TRUSTED_RUNNER" in ro
        }
        self.assertEqual(ubuntu_jobs, allow_job_ids | excluded_ids)

        # Matrix shards in ci.yml must match catalog entries 1-to-1.
        for jid in sorted(allow_job_ids):
            ci_shards = extract_job_matrix_shards(self.text, jid)
            cat_shards = [j["matrix_shard"] for j in jobs if j["github_job_id"] == jid]
            if ci_shards is None:
                self.assertEqual(cat_shards, [None], jid)
            else:
                self.assertEqual(cat_shards, ci_shards, jid)

    def test_catalog_pattern_is_the_expression_of_every_routed_job(self) -> None:
        pattern = self.catalog["trust_boundary_predicate"]["runs_on_expression_pattern"]
        for entry in self.catalog["jobs"]:
            jid, extra = entry["github_job_id"], ", matrix.shard" if entry["matrix_shard"] else ""
            label = "{0}-{1}-{2}-" + (jid + "-{3}" if extra else entry["label_slug"])
            want = pattern.replace("{label_format}", label).replace("{extra_args}", extra)
            self.assertEqual(extract_job_runs_on(self.text, jid), want, entry["job_name"])

    def test_all_11_allowlisted_legs_route_uniquely_on_push_and_same_repo_pr(self) -> None:
        push_labels: list[str] = []
        pr_labels: list[str] = []
        for entry in self.catalog["jobs"]:
            ro = extract_job_runs_on(self.text, entry["github_job_id"])
            want = f"bopomola-nv-51699999999-1-{entry['label_slug']}"
            got_push = eval_gha_expr(ro, self._ctx(event_name="push", shard=entry["matrix_shard"]))
            got_pr = eval_gha_expr(
                ro,
                self._ctx(
                    event_name="pull_request",
                    ref="refs/pull/565/merge",
                    head_repo={"full_name": "Nanako0129/BopoMola", "fork": False},
                    shard=entry["matrix_shard"],
                ),
            )
            self.assertEqual(got_push, want, entry["job_name"])
            self.assertEqual(got_pr, want, entry["job_name"])
            push_labels.append(str(got_push))
            pr_labels.append(str(got_pr))
        self.assertEqual(len(set(push_labels)), 11)
        self.assertEqual(len(set(pr_labels)), 11)

    def test_all_11_allowlisted_legs_fail_closed_to_ubuntu2404_on_untrusted_and_deleted_fork(self) -> None:
        for entry in self.catalog["jobs"]:
            ro = extract_job_runs_on(self.text, entry["github_job_id"])
            shard = entry["matrix_shard"]
            cases = [
                ("PR fork=true", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "Nanako0129/BopoMola", "fork": True}, shard=shard)),
                ("PR foreign head repo", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "attacker/BopoMola", "fork": False}, shard=shard)),
                ("PR deleted fork head.repo null", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", include_pr_head_null=True, shard=shard)),
                ("PR empty event object", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", shard=shard)),
                ("pull_request_target", self._ctx(event_name="pull_request_target", ref="refs/heads/main", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False}, shard=shard)),
                ("PR fork base repository", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", repository="someone/BopoMola", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False}, shard=shard)),
                ("PR empty LINUX_TRUSTED_RUNNER", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False}, trusted_runner="", shard=shard)),
                ("PR absent LINUX_TRUSTED_RUNNER", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False}, trusted_runner=None, shard=shard)),
                ("non-main push", self._ctx(event_name="push", ref="refs/heads/feat/test", shard=shard)),
                ("push on fork repository", self._ctx(event_name="push", ref="refs/heads/main", repository="someone/BopoMola", shard=shard)),
                ("push empty LINUX_TRUSTED_RUNNER", self._ctx(event_name="push", ref="refs/heads/main", trusted_runner="", shard=shard)),
                ("push absent LINUX_TRUSTED_RUNNER", self._ctx(event_name="push", ref="refs/heads/main", trusted_runner=None, shard=shard)),
            ]
            for label, ctx in cases:
                with self.subTest(job=entry["job_name"], case=label):
                    self.assertEqual(eval_gha_expr(ro, ctx), "ubuntu-24.04")

        # Deleted-fork negative mutation probe on Linux expression
        null_pr_ctx = self._ctx(event_name="pull_request", ref="refs/pull/565/merge", include_pr_head_null=True)
        broken_expr = (
            "${{ (((github.event_name == 'push' && github.ref == 'refs/heads/main') "
            "|| (github.event_name == 'pull_request' && github.event.pull_request.head.repo.fork == false)) "
            "&& github.repository == 'Nanako0129/BopoMola' && vars.LINUX_TRUSTED_RUNNER "
            "&& format('{0}-{1}-{2}-debug', vars.LINUX_TRUSTED_RUNNER, github.run_id, github.run_attempt)) || 'ubuntu-24.04' }}"
        )
        self.assertEqual(eval_gha_expr(broken_expr, null_pr_ctx), "bopomola-nv-51699999999-1-debug")
        self.assertEqual(eval_gha_expr(extract_job_runs_on(self.text, "debug"), null_pr_ctx), "ubuntu-24.04")

    def test_excluded_ubuntu_jobs_stay_unconditionally_on_github_hosted(self) -> None:
        expected_excluded = {
            "linux-engine": "ubuntu-24.04",
        }
        for jid, want in expected_excluded.items():
            got = extract_job_runs_on(self.text, jid)
            self.assertEqual(got, want, jid)
            self.assertNotIn("LINUX_TRUSTED_RUNNER", got)
            self.assertNotIn("self-hosted", got)

    def test_python_sqv_install_is_conditional_and_verifies_binary(self) -> None:
        self.assertIn("if ! command -v sqv >/dev/null 2>&1; then", self.text)
        self.assertIn("sudo apt-get install -yq --no-install-recommends sqv", self.text)

    def test_macos_and_linux_runner_prefixes_are_mutually_non_prefixing(self) -> None:
        prefixes = (
            "bopomola-m6",
            "ephemeral-runner-",
            "bopomola-nv",
            "nv-runner-",
            "bopomola-gcp-dkr",
            "gcp-dkr-runner-",
        )
        for i, a in enumerate(prefixes):
            for j, b in enumerate(prefixes):
                if i == j:
                    continue
                self.assertFalse(a.startswith(b), f"{a!r} must not prefix {b!r}")
                self.assertFalse(b.startswith(a), f"{b!r} must not prefix {a!r}")
            for reserved in RESERVED_GITHUB_LABELS:
                self.assertFalse(a.startswith(reserved), f"{a!r} collides with reserved {reserved!r}")
                self.assertFalse(reserved.startswith(a), f"reserved {reserved!r} collides with {a!r}")


class LinuxDockerTrustedRunnerRoutingTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.text = LINUX_PACKAGES_YML.read_text(encoding="utf-8")
        cls.catalog = json.loads(LINUX_DOCKER_CATALOG.read_text(encoding="utf-8"))
        cls.other_ids = {jid for ids in cls.catalog["other_workflows"].values() for jid in ids}
        cls.package_jobs = [j for j in cls.catalog["jobs"] if j["github_job_id"] not in cls.other_ids]
        cls.distros = json.loads(DISTROS_JSON.read_text(encoding="utf-8"))
        cls.all_runs_on = extract_all_jobs_runs_on(cls.text)

    def _ctx(
        self,
        *,
        event_name: str,
        ref: str = "refs/pull/571/merge",
        repository: str = "Nanako0129/BopoMola",
        head_repo: dict | None = None,
        include_pr_head_null: bool = False,
        trusted_runner: str | None = "bopomola-gcp-dkr",
        distro: str | None = None,
        arch: str | None = None,
    ) -> dict:
        event: dict = {}
        if head_repo is not None:
            event["pull_request"] = {"head": {"repo": head_repo}}
        elif include_pr_head_null:
            event["pull_request"] = {"head": {"repo": None}}
        vars_ctx = {} if trusted_runner is None else {"LINUX_DOCKER_TRUSTED_RUNNER": trusted_runner}
        matrix_ctx: dict = {}
        if distro is not None:
            matrix_ctx["cell"] = {"distro": distro}
        if arch is not None:
            matrix_ctx["arch"] = arch
        return {
            "github": {
                "event_name": event_name,
                "ref": ref,
                "repository": repository,
                "run_id": "51699999999",
                "run_attempt": "1",
                "event": event,
            },
            "vars": vars_ctx,
            "matrix": matrix_ctx,
        }

    def test_catalog_bijection_builder_distros_and_timeout_invariants(self) -> None:
        cat = self.catalog
        self.assertEqual(cat["schema_version"], 1)
        self.assertEqual(cat["repository"], "Nanako0129/BopoMola")
        self.assertEqual(cat["workflow"], ".github/workflows/linux-packages.yml")
        self.assertEqual(cat["runner_var"], "LINUX_DOCKER_TRUSTED_RUNNER")
        self.assertEqual(cat["fallback_runs_on"], "ubuntu-24.04")
        self.assertEqual(cat["allowed_events"], ["pull_request"])
        self.assertEqual(cat["excluded_jobs"], ["repo-smoke"])
        self.assertEqual(cat["excluded_arches"], ["aarch64"])
        self.assertEqual(cat["pickup_seconds"], 180)

        jobs = self.package_jobs
        self.assertEqual(len(jobs), 21)
        job_names = [j["job_name"] for j in jobs]
        slugs = [j["label_slug"] for j in jobs]
        self.assertEqual(len(set(job_names)), 21, "duplicate job_name in docker catalog")
        self.assertEqual(len(set(slugs)), 21, "duplicate label_slug in docker catalog")
        self.assertEqual(set(slugs) & RESERVED_GITHUB_LABELS, set())

        routed_ids = {j["github_job_id"] for j in jobs}
        excluded_ids = set(cat["excluded_jobs"])
        self.assertEqual(routed_ids & excluded_ids, set())
        self.assertEqual(set(self.all_runs_on.keys()), routed_ids | excluded_ids)

        distro_names = [d["distro"] for d in self.distros]
        self.assertEqual(len(distro_names), 8)
        valid_distros = set(distro_names)

        # Verify 1-to-1 bijection for engine & install x86_64 legs against packaging/linux/distros.json
        for kind in ("engine", "install"):
            kind_entries = [j for j in jobs if j["github_job_id"] == kind]
            self.assertEqual(len(kind_entries), len(distro_names), kind)
            self.assertEqual([j["distro_template"] for j in kind_entries], distro_names, kind)
            for j in kind_entries:
                d = j["distro_template"]
                self.assertEqual(j["job_name"], f"{kind} ({d}, x86_64)")
                self.assertEqual(j["label_slug"], f"{kind}-{d}-x86_64")
                self.assertEqual(j["matrix_shard"], f"{d}-x86_64")
                self.assertNotIn("aarch64", j["job_name"])
                self.assertNotIn("aarch64", j["label_slug"])

        # Parse exact builder distros from linux-packages.yml for data, data-rpm, data-pkg
        by_name = {j["job_name"]: j for j in jobs}
        expected_builder_distros = {"data": "debian-12", "data-rpm": "fedora-45", "data-pkg": "archlinux"}
        for jid, want_distro in expected_builder_distros.items():
            block = extract_job_block(self.text, jid)
            m = re.search(r'select\(\.distro == "([^"]+)"\)', block)
            self.assertIsNotNone(m, f"could not parse distro selector from {jid}")
            parsed_distro = m.group(1)
            self.assertEqual(parsed_distro, want_distro, jid)
            self.assertEqual(by_name[jid]["distro_template"], parsed_distro, jid)
            self.assertIn(parsed_distro, valid_distros)

        self.assertIsNone(by_name["matrix"]["distro_template"])
        self.assertIsNone(by_name["unsigned-manifest"]["distro_template"])

        # Verify timeout_s >= timeout-minutes * 60 + pickup_seconds and <= 7200 for all 21 legs
        pickup = cat["pickup_seconds"]
        for entry in jobs:
            t_min = extract_job_timeout_minutes(self.text, entry["github_job_id"])
            self.assertGreaterEqual(
                entry["timeout_s"],
                t_min * 60 + pickup,
                f"{entry['job_name']} timeout_s {entry['timeout_s']} < {t_min}*60 + {pickup}",
            )
            self.assertLessEqual(entry["timeout_s"], 7200, entry["job_name"])
            if entry["distro_template"] is not None:
                self.assertIn(entry["distro_template"], valid_distros)

    def test_catalog_patterns_are_the_expressions_and_the_arches_are_two(self) -> None:
        about = self.catalog["trust_boundary_predicate"]
        for jid in {j["github_job_id"] for j in self.package_jobs}:
            if jid in ("engine", "install"):
                want = about["matrix_runs_on_pattern"].replace("<kind>", jid)
                # The label ends in a fixed x86_64: a third architecture would share it. PackageLegsTest looks at what `legs` holds.
                self.assertEqual(re.findall(r"^      matrix:\n((?:        .*\n)+)", extract_job_block(self.text, jid), re.M),
                                 ["        include: ${{ fromJSON(needs.matrix.outputs.legs) }}   # cell: an entry of distros.json; arch: x86_64 or aarch64\n"], jid)
            else:
                want = about["single_leg_runs_on_pattern"].replace("<slug>", jid)
            self.assertEqual(extract_job_runs_on(self.text, jid), want, jid)

    def test_the_old_distributions_of_ci_yml(self) -> None:
        self.assertEqual(self.catalog["other_workflows"], {".github/workflows/ci.yml": ["linux-fcitx5-old", "linux-settings-old"]})
        text = CI_YML.read_text(encoding="utf-8")
        script = (CI_YML.parents[2] / "linux/ci/old-distro.sh").read_text(encoding="utf-8")
        self.assertIn('\nset -euo pipefail\nbash /src/packaging/linux/build.sh check-os-release "${2:-}"\n', script)
        self.assertIn('echo "$RUSTUP_SHA256  /tmp/rustup-init" | sha256sum -c -\n', script)
        images = {d["distro"]: d["image"] for d in self.distros if d.get("image")}
        pr_head = {"full_name": "Nanako0129/BopoMola", "fork": False}
        pattern = self.catalog["trust_boundary_predicate"]["single_leg_runs_on_pattern"]
        labels = [j["label_slug"] for j in self.catalog["jobs"]]
        self.assertEqual(len(set(labels)), len(labels))
        for jid in sorted(self.other_ids):
            block, ro = extract_job_block(text, jid), extract_job_runs_on(text, jid)
            want = pattern.replace("<slug>", jid + "-{3}").replace("github.run_attempt))", "github.run_attempt, matrix.distro))")
            self.assertEqual(ro, want, jid)
            self.assertNotIn("container:", block)
            args = {"linux-fcitx5-old": (" ", "fcitx5"), "linux-settings-old": (" -e RUST_VERSION -e RUSTUP_VERSION -e RUSTUP_SHA256 ", "settings")}[jid]
            self.assertIn(f"""image="$(jq -er --arg d "$DISTRO" '.[] | select(.distro == $d) | .image' packaging/linux/distros.json)"\n""", block)
            self.assertIn(f"""docker run --rm -v "$PWD:/src:ro"{args[0]}"$image" bash /src/linux/ci/old-distro.sh {args[1]} "$DISTRO"\n""", block)
            self.assertIn("          DISTRO: ${{ matrix.distro }}\n", block)
            legs = [j for j in self.catalog["jobs"] if j["github_job_id"] == jid]
            found = re.findall(r"^        distro: \[(.*)\]$", block, re.M)
            self.assertEqual(found, [", ".join(j["matrix_shard"] for j in legs)], jid)
            for leg in legs:
                distro = leg["matrix_shard"]
                self.assertRegex(images[distro], "^" + re.escape(distro.replace("-", ":")) + "@sha256:[0-9a-f]{64}$")
                self.assertEqual((leg["job_name"], leg["label_slug"], leg["distro_template"]), (f"{jid} ({distro})", f"{jid}-{distro}", distro))
                self.assertGreaterEqual(leg["timeout_s"], extract_job_timeout_minutes(text, jid) * 60 + self.catalog["pickup_seconds"])

                def run(**about):
                    ctx = self._ctx(**about)
                    ctx["matrix"]["distro"] = distro
                    return eval_gha_expr(ro, ctx)

                self.assertEqual(run(event_name="pull_request", head_repo=pr_head), f"bopomola-gcp-dkr-51699999999-1-{leg['label_slug']}")
                for about in (
                    dict(event_name="push", ref="refs/heads/main"),
                    dict(event_name="workflow_dispatch", ref="refs/heads/main"),
                    dict(event_name="pull_request", head_repo=pr_head, trusted_runner=None),
                    dict(event_name="pull_request", head_repo=pr_head, trusted_runner=""),
                    dict(event_name="pull_request", head_repo={"full_name": "Nanako0129/BopoMola", "fork": True}),
                    dict(event_name="pull_request", head_repo={"full_name": "attacker/BopoMola", "fork": False}),
                    dict(event_name="pull_request", include_pr_head_null=True),
                    dict(event_name="pull_request", repository="someone/BopoMola", head_repo=pr_head),
                ):
                    self.assertEqual(run(**about), "ubuntu-24.04", (leg["job_name"], about))

    def test_only_release_calls_it_and_never_for_a_pull_request(self) -> None:
        # A called workflow sees the event of its caller: called for a pull request, it would go to the self-hosted runner.
        call = re.compile(r"^\s*uses:\s*\S*linux-packages\.ya?ml", re.M)
        callers = [p.name for p in sorted(LINUX_PACKAGES_YML.parent.glob("*.y*ml")) if call.search(p.read_text(encoding="utf-8"))]
        self.assertEqual(callers, ["release.yml"])
        release = (LINUX_PACKAGES_YML.parent / "release.yml").read_text(encoding="utf-8")
        on = re.search(r"^on:\n((?:(?: .*|#.*)?\n)+)", release, re.M)
        self.assertIsNotNone(on)
        self.assertEqual(sorted(re.findall(r"^  ([a-z_]+):", on.group(1), re.M)), ["push", "workflow_dispatch"])

    def test_all_21_routed_legs_and_16_aarch64_legs_on_same_repo_pr(self) -> None:
        routed_labels: list[str] = []
        pr_head = {"full_name": "Nanako0129/BopoMola", "fork": False}
        for entry in self.package_jobs:
            ro = extract_job_runs_on(self.text, entry["github_job_id"])
            want = f"bopomola-gcp-dkr-51699999999-1-{entry['label_slug']}"
            is_matrix = entry["github_job_id"] in ("engine", "install")
            ctx = self._ctx(
                event_name="pull_request",
                head_repo=pr_head,
                distro=entry["distro_template"] if is_matrix else None,
                arch="x86_64" if is_matrix else None,
            )
            got = eval_gha_expr(ro, ctx)
            self.assertEqual(got, want, entry["job_name"])
            routed_labels.append(str(got))
        self.assertEqual(len(set(routed_labels)), 21)

        # All 16 aarch64 legs MUST stay on ubuntu-24.04-arm even on a trusted PR with var set
        for kind in ("engine", "install"):
            ro = extract_job_runs_on(self.text, kind)
            for d in self.distros:
                ctx = self._ctx(
                    event_name="pull_request",
                    head_repo=pr_head,
                    distro=d["distro"],
                    arch="aarch64",
                )
                self.assertEqual(eval_gha_expr(ro, ctx), "ubuntu-24.04-arm", f"{kind} ({d['distro']}, aarch64)")

    def test_all_21_legs_fail_closed_and_repo_smoke_unconditionally_github_hosted(self) -> None:
        pr_head = {"full_name": "Nanako0129/BopoMola", "fork": False}
        for entry in self.package_jobs:
            ro = extract_job_runs_on(self.text, entry["github_job_id"])
            is_matrix = entry["github_job_id"] in ("engine", "install")
            distro = entry["distro_template"] if is_matrix else None
            arch = "x86_64" if is_matrix else None
            cases = [
                ("PR empty LINUX_DOCKER_TRUSTED_RUNNER", self._ctx(event_name="pull_request", head_repo=pr_head, trusted_runner="", distro=distro, arch=arch)),
                ("PR absent LINUX_DOCKER_TRUSTED_RUNNER", self._ctx(event_name="pull_request", head_repo=pr_head, trusted_runner=None, distro=distro, arch=arch)),
                ("push refs/heads/main", self._ctx(event_name="push", ref="refs/heads/main", distro=distro, arch=arch)),
                ("push refs/tags/v1.3.0", self._ctx(event_name="push", ref="refs/tags/v1.3.0", distro=distro, arch=arch)),
                ("workflow_dispatch", self._ctx(event_name="workflow_dispatch", ref="refs/heads/main", distro=distro, arch=arch)),
                ("called by release.yml, manual", self._ctx(event_name="workflow_dispatch", ref="refs/tags/v1.3.0", distro=distro, arch=arch)),
                ("PR fork=true", self._ctx(event_name="pull_request", head_repo={"full_name": "Nanako0129/BopoMola", "fork": True}, distro=distro, arch=arch)),
                ("PR foreign head repo", self._ctx(event_name="pull_request", head_repo={"full_name": "attacker/BopoMola", "fork": False}, distro=distro, arch=arch)),
                ("PR deleted fork head.repo null", self._ctx(event_name="pull_request", include_pr_head_null=True, distro=distro, arch=arch)),
                ("PR empty event object", self._ctx(event_name="pull_request", distro=distro, arch=arch)),
                ("PR fork base repository", self._ctx(event_name="pull_request", repository="someone/BopoMola", head_repo=pr_head, distro=distro, arch=arch)),
                ("pull_request_target", self._ctx(event_name="pull_request_target", ref="refs/heads/main", head_repo=pr_head, distro=distro, arch=arch)),
            ]
            for label, ctx in cases:
                with self.subTest(job=entry["job_name"], case=label):
                    self.assertEqual(eval_gha_expr(ro, ctx), "ubuntu-24.04")

        # All 16 aarch64 legs stay ubuntu-24.04-arm across non-PR/untrusted events too
        for kind in ("engine", "install"):
            ro = extract_job_runs_on(self.text, kind)
            for d in self.distros:
                for ev in ("push", "workflow_dispatch", "pull_request"):
                    ctx = self._ctx(event_name=ev, trusted_runner=None, distro=d["distro"], arch="aarch64")
                    self.assertEqual(eval_gha_expr(ro, ctx), "ubuntu-24.04-arm")

        # repo-smoke stays unconditionally GitHub-hosted ubuntu-24.04
        smoke_ro = extract_job_runs_on(self.text, "repo-smoke")
        self.assertEqual(smoke_ro, "ubuntu-24.04")
        self.assertNotIn("LINUX_DOCKER_TRUSTED_RUNNER", smoke_ro)
        self.assertNotIn("self-hosted", smoke_ro)

        # Negative deleted-fork mutation probe: omitting head.repo.full_name MUST fail open under GHA coercion
        null_pr_ctx = self._ctx(event_name="pull_request", include_pr_head_null=True, distro="ubuntu-24.04", arch="x86_64")
        broken_expr = (
            "${{ (matrix.arch == 'aarch64' && 'ubuntu-24.04-arm') || "
            "((github.event_name == 'pull_request' && github.event.pull_request.head.repo.fork == false "
            "&& github.repository == 'Nanako0129/BopoMola' && vars.LINUX_DOCKER_TRUSTED_RUNNER "
            "&& format('{0}-{1}-{2}-engine-{3}-x86_64', vars.LINUX_DOCKER_TRUSTED_RUNNER, github.run_id, github.run_attempt, matrix.cell.distro)) "
            "|| 'ubuntu-24.04') }}"
        )
        self.assertEqual(eval_gha_expr(broken_expr, null_pr_ctx), "bopomola-gcp-dkr-51699999999-1-engine-ubuntu-24.04-x86_64")
        for jid in ("matrix", "data", "engine", "install"):
            self.assertEqual(eval_gha_expr(extract_job_runs_on(self.text, jid), null_pr_ctx), "ubuntu-24.04")


class PackageLegsTest(unittest.TestCase):
    """The job `matrix` of linux-packages.yml, run as it stands in a small repository: which distributions and architectures a run builds."""

    SOME = ["debian-12", "fedora-45", "archlinux"]

    def setUp(self) -> None:
        self.repo = ChangedPathsTest("test_no_base_runs_everything")
        self.repo.setUp()
        self.addCleanup(self.repo.doCleanups)
        self.text = LINUX_PACKAGES_YML.read_text(encoding="utf-8")
        block = extract_job_block(self.text, "matrix")
        self.assertIn("          fetch-depth: 2 ", block)
        self.step = textwrap.dedent(block.split("        run: |\n", 1)[1])
        self.own_pr = re.search(r"^          OWN_PR: (.*)$", block, re.M)[1]
        self.distros = json.loads(DISTROS_JSON.read_text(encoding="utf-8"))

    def legs(self, sha: str, *, event: str = "pull_request", head_repo: str | None = "Nanako0129/BopoMola", head: str | None = None) -> tuple[bool, list[str]]:
        pr = {"pull_request": {"head": {"repo": {"full_name": head_repo} if head_repo else None}}} if event == "pull_request" else {}
        own = eval_gha_expr(self.own_pr, {"github": {"event_name": event, "repository": "Nanako0129/BopoMola", "event": pr}})
        self.repo.git("checkout", "-q", "--detach", sha)
        where = Path(self.repo.dir, "packaging/linux")
        where.mkdir(parents=True, exist_ok=True)
        shutil.copy(DISTROS_JSON, where)
        out = Path(self.repo.dir, ".git/output")
        out.write_text("")
        place = {"PATH": os.environ["PATH"], "HOME": self.repo.dir, "GITHUB_OUTPUT": str(out), "OWN_PR": str(own).lower(),
                 "PR_HEAD": (self.repo.head if head is None else head) if pr else ""}
        r = subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", self.step], cwd=self.repo.dir, env=place, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        got = dict(line.split("=", 1) for line in out.read_text().splitlines())
        found = json.loads(got["legs"])
        for leg in found:
            self.assertIn(leg["cell"], self.distros)
        names = [f"{leg['cell']['distro']} {leg['arch']}" for leg in found]
        self.assertEqual(len(set(names)), len(names))
        self.repo.git("reset", "-q", "--hard")
        self.repo.git("clean", "-qfd")
        return {"true": True, "false": False}[got["full"]], sorted(names)

    def everything(self) -> tuple[bool, list[str]]:
        return True, sorted(f"{d['distro']} {a}" for d in self.distros for a in ("x86_64", "aarch64"))

    def fewer(self) -> tuple[bool, list[str]]:
        return False, sorted([f"{d['distro']} x86_64" for d in self.distros] + [f"{n} aarch64" for n in self.SOME])

    def test_a_pull_request_of_our_own_builds_one_aarch64_of_each_format(self) -> None:
        self.assertEqual(sorted(d["fmt"] for d in self.distros if d["distro"] in self.SOME), sorted({d["fmt"] for d in self.distros}))
        self.assertEqual(self.legs(self.repo.merge(self.repo.new_main)), self.fewer())

    def test_what_changes_the_packaging_builds_everything(self) -> None:
        for path in ("packaging/linux/repo-build.sh", "packaging/linux/說明 \"1\".md", ".github/workflows/linux-packages.yml"):   # git quotes the second
            self.repo.git("checkout", "-q", "pr")
            self.repo.head = self.repo.commit(path)
            self.assertEqual(self.legs(self.repo.merge(self.repo.new_main)), self.everything(), path)
            self.repo.git("checkout", "-q", "pr")
            self.repo.git("reset", "-q", "--hard", "HEAD^")

    def test_everything_else_builds_everything(self) -> None:
        merge = self.repo.merge(self.repo.new_main)
        for event in ("schedule", "push", "workflow_dispatch"):   # daily, tags, by hand, called by release.yml
            self.assertEqual(self.legs(merge, event=event), self.everything())
        self.assertEqual(self.legs(merge, head_repo="attacker/BopoMola"), self.everything())
        self.assertEqual(self.legs(merge, head_repo=None), self.everything())
        self.assertEqual(self.legs(merge, head="1" * 40), self.everything())   # not GitHub's merge of this pull request
        self.assertEqual(self.legs(self.repo.head), self.everything())

    def test_the_jobs_that_need_every_package(self) -> None:
        self.assertIn("\n    if: needs.matrix.outputs.full == 'true'\n", extract_job_block(self.text, "unsigned-manifest"))
        smoke = extract_job_block(self.text, "repo-smoke")
        self.assertIn("\n    needs: [unsigned-manifest]\n", smoke)   # skipped with it
        condition = "${{ " + re.search(r"^    if: (.*)$", smoke, re.M)[1] + " }}"
        for event, ref, want in (("pull_request", "refs/pull/5/merge", True), ("schedule", "refs/heads/main", True), ("push", "refs/tags/v1.4.0", False),
                                 ("workflow_dispatch", "refs/heads/main", False), ("workflow_dispatch", "refs/tags/v1.4.0", False)):
            self.assertEqual(bool(eval_gha_expr(condition, {"github": {"event_name": event, "ref": ref}})), want, (event, ref))

    def test_a_file_moved_out_of_the_packaging_builds_everything(self) -> None:
        self.repo.git("checkout", "-q", "main")
        self.repo.new_main = self.repo.commit("packaging/linux/old.sh")
        self.repo.git("checkout", "-q", "-b", "move")
        self.repo.git("mv", "packaging/linux/old.sh", "scripts/new.sh")
        self.repo.git("commit", "-q", "-m", "x")
        self.repo.head = self.repo.git("rev-parse", "HEAD")
        self.assertEqual(self.legs(self.repo.merge(self.repo.new_main)), self.everything())

    def test_the_wiring(self) -> None:
        """What only GitHub evaluates. Without `full` a release would stop after its approval; without the trigger the daily run would never come."""
        block = extract_job_block(self.text, "matrix")
        self.assertIn("\n    outputs:\n      legs: ${{ steps.read.outputs.legs }}\n      full: ${{ steps.read.outputs.full }}\n", block)
        self.assertIn("\n      - id: read\n", block)
        self.assertIn("\n          PR_HEAD: ${{ github.event.pull_request.head.sha }}\n", block)
        on = re.search(r"^on:\n((?:(?: .*|#.*)?\n)+)", self.text, re.M)[1]
        self.assertEqual(sorted(re.findall(r"^  ([a-z_]+):", on, re.M)), ["pull_request", "push", "schedule", "workflow_call", "workflow_dispatch"])
        self.assertEqual(re.search(r"^  push:\n((?:    .*\n)+)", on, re.M)[1], "    tags: ['v*']\n")
        self.assertEqual(re.findall(r"^    - cron: '(.*)'$", on, re.M), ["23 19 * * *"])


class ConcurrencyTest(unittest.TestCase):
    """Which runs cancel one another (docs/spec/release-and-ci.md, section 1.1)."""

    def group(self, path: Path, *, event: str, ref: str, number: int | None = None, run_id: str = "7") -> tuple[str, bool]:
        block = re.search(r"^concurrency:\n  group: (.*)\n  cancel-in-progress: (.*)\n", path.read_text(encoding="utf-8"), re.M)
        self.assertIsNotNone(block)
        github = {"event_name": event, "ref": ref, "run_id": run_id, "event": {"pull_request": {"number": number}} if number else {}}
        prefix, expression = re.fullmatch(r"([a-z-]+)(\$\{\{.*\}\})", block[1]).groups()
        cancel = block[2] == "true" if block[2] in ("true", "false") else bool(eval_gha_expr(block[2], {"github": github}))
        return prefix + str(eval_gha_expr(expression, {"github": github})), cancel

    def test_ci_yml(self) -> None:
        self.assertEqual(self.group(CI_YML, event="push", ref="refs/heads/main", run_id="1"), ("ci-main", True))
        self.assertEqual(self.group(CI_YML, event="push", ref="refs/heads/main", run_id="2"), ("ci-main", True))
        self.assertEqual(self.group(CI_YML, event="pull_request", ref="refs/pull/5/merge", number=5), ("ci-5", True))
        self.assertEqual(self.group(CI_YML, event="pull_request", ref="refs/pull/6/merge", number=6), ("ci-6", True))

    def test_linux_packages(self) -> None:
        def group(**kw):
            return self.group(LINUX_PACKAGES_YML, **kw)
        self.assertEqual(group(event="pull_request", ref="refs/pull/5/merge", number=5), ("linux-packages-5", True))
        # the daily run, tags, manual runs and the calls of release.yml (which see release.yml's event): each on its own, never cancelled
        for event, ref in (("schedule", "refs/heads/main"), ("push", "refs/tags/v1.4.0"), ("workflow_dispatch", "refs/heads/main"), ("workflow_dispatch", "refs/tags/v1.4.0")):
            self.assertEqual(group(event=event, ref=ref), ("linux-packages-7", False))

    def test_the_groups_of_the_workflows_are_apart(self) -> None:
        # One group name in two workflows: they would cancel one another.
        names = {}
        for path in sorted(CI_YML.parent.glob("*.y*ml")):
            for name in re.findall(r"^\s*group: ([^\s$]+)", path.read_text(encoding="utf-8"), re.M):
                names.setdefault(name, set()).add(path.name)
        self.assertIn("ci-", names)
        self.assertEqual({n: f for n, f in names.items() if len(f) > 1}, {})
        self.assertFalse([(a, b) for a in names for b in names if a != b and a.endswith("-") and b.startswith(a)])

    def test_a_cancelled_run_before_it_switches_everything_on(self) -> None:
        case = ChangedPathsTest("test_no_base_runs_everything")
        case.setUp()
        self.addCleanup(case.doCleanups)
        case.git("checkout", "-q", "--detach", case.new_main)
        document = case.commit("docs/x.md")
        self.assertEqual(case.flags("push", document, case.new_main, previous_run="success")["run"], "false")
        for previous in ("cancelled", "none", "failure"):   # none: still running, so about to be cancelled by this very run
            self.assertEqual(case.flags("push", document, case.new_main, previous_run=previous), case.ALL, previous)


class ChangedPathsTest(unittest.TestCase):
    """The step `diff` of ci.yml's `changes` job, run as it stands in a small repository: which commits it compares (docs/spec/release-and-ci.md §1.2)."""

    ALL = {k: "true" for k in ("run", "core", "mac_app", "win", "win_msi", "linux", "linux_fcitx5_old", "python")}
    LINUX = dict(ALL, core="false", mac_app="false", win="false", win_msi="false", linux_fcitx5_old="false", python="false")

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = tmp.name
        root = Path(__file__).resolve().parents[1]
        text = (root / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        step = text.split("      - id: diff\n", 1)[1].split("\n  core:\n", 1)[0]
        self.assertIn("\n          PR_HEAD: ${{ github.event.pull_request.head.sha }}\n", step)
        self.script = textwrap.dedent(step.split("        run: |\n", 1)[1])
        self.git("init", "-q", "-b", "main")
        os.makedirs(self.dir + "/scripts")
        shutil.copy(root / "scripts/ci-changes.sh", self.dir + "/scripts/")
        self.old_main = self.commit("README.md")
        self.git("checkout", "-q", "-b", "pr")
        self.head = self.commit("linux/engine/src/socket.rs")
        self.git("checkout", "-q", "main")
        self.new_main = self.commit("core/src/lib.rs", "macos/Sources/x.swift")

    def git(self, *args: str) -> str:
        identity = {f"GIT_{who}_{what}": "t@example.com" for who in ("AUTHOR", "COMMITTER") for what in ("NAME", "EMAIL")}
        place = {"PATH": os.environ["PATH"], "HOME": self.dir, "GIT_CONFIG_NOSYSTEM": "1", **identity}
        return subprocess.run(["git", *args], cwd=self.dir, env=place, check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, *paths: str) -> str:
        for p in paths:
            full = Path(self.dir, p)
            full.parent.mkdir(parents=True, exist_ok=True)
            full.write_text(full.read_text() + "x\n" if full.exists() else "x\n")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "x")
        return self.git("rev-parse", "HEAD")

    def merge(self, into: str) -> str:
        """What GitHub does for refs/pull/N/merge: main first, the pull request second."""
        self.git("checkout", "-q", "--detach", into)
        self.git("merge", "-q", "--no-ff", "-m", "x", self.head)
        return self.git("rev-parse", "HEAD")

    def flags(self, event: str, sha: str, base: str, head: str = "", previous_run: str = "none") -> dict[str, str]:
        gh = Path(self.dir, ".git/bin/gh")   # asked only for the previous run on main
        gh.parent.mkdir(exist_ok=True)
        gh.write_text(f"#!/bin/sh\necho {previous_run}\n")
        gh.chmod(0o755)
        out = Path(self.dir, ".git", "output")   # like gh above not in the tree: a file that no rule knows would switch every job on
        out.write_text("")
        place = {"PATH": f"{gh.parent}:{os.environ['PATH']}", "HOME": self.dir, "GITHUB_EVENT_NAME": event, "GITHUB_SHA": sha, "BASE": base, "PR_HEAD": head, "GITHUB_OUTPUT": str(out), "GITHUB_REPOSITORY": "x/x"}
        r = subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", self.script], cwd=self.dir, env=place, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        return dict(line.split("=", 1) for line in out.read_text().splitlines())

    def test_a_stale_base_does_not_count_what_others_merged(self) -> None:
        self.assertEqual(self.flags("pull_request", self.merge(self.new_main), self.old_main, self.head), self.LINUX)

    def test_the_pull_request_itself_still_counts_in_full(self) -> None:
        self.assertEqual(self.flags("pull_request", self.merge(self.old_main), self.old_main, self.head), self.LINUX)
        self.git("checkout", "-q", "pr")
        self.head = self.commit("core/src/other.rs")
        self.assertEqual(self.flags("pull_request", self.merge(self.new_main), self.old_main, self.head), dict(self.ALL, win_msi="false", linux_fcitx5_old="false"))

    def test_main_merged_into_the_branch_is_not_the_pull_requests(self) -> None:
        self.git("checkout", "-q", "pr")
        self.git("merge", "-q", "--no-ff", "-m", "x", "main")
        self.head = self.git("rev-parse", "HEAD")
        self.assertEqual(self.flags("pull_request", self.merge(self.new_main), self.old_main, self.head), self.LINUX)

    def test_without_githubs_merge_the_merge_base_counts(self) -> None:
        self.assertEqual(self.flags("pull_request", self.head, self.new_main, self.head), self.LINUX)
        # a head that is a merge commit itself is not GitHub's merge: its first parent says nothing about main
        self.git("checkout", "-q", "pr")
        self.commit("windows/x.rs")
        self.git("merge", "-q", "--no-ff", "-m", "x", "main")
        self.head = self.git("rev-parse", "HEAD")
        self.assertEqual(self.flags("pull_request", self.head, self.new_main, self.head), dict(self.LINUX, win="true", win_msi="true"))

    def test_no_base_runs_everything(self) -> None:
        for base in ("0" * 40, "1" * 40):
            self.assertEqual(self.flags("pull_request", self.head, base, self.head), self.ALL)
            self.assertEqual(self.flags("push", self.new_main, base), self.ALL)

    def test_a_push_to_main_compares_both_trees(self) -> None:
        self.assertEqual(self.flags("push", self.new_main, self.old_main, previous_run="success"), self.ALL)
        # a force push: the commit with the core is gone, one with a document took its place. Only the two trees show that the core has changed.
        self.git("checkout", "-q", "--detach", self.old_main)
        document = self.commit("docs/x.md")
        self.assertEqual(self.flags("push", document, self.old_main, previous_run="success")["run"], "false")
        self.assertEqual(self.flags("push", document, self.new_main, previous_run="success"), self.ALL)

if __name__ == "__main__":
    unittest.main()
