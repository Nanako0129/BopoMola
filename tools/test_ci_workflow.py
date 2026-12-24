#!/usr/bin/env python3
"""Offline regression tests for .github/workflows/ci.yml trusted runner routing."""

from __future__ import annotations

import math
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CI_YML = ROOT / ".github" / "workflows" / "ci.yml"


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
    ) -> dict:
        event: dict = {}
        if head_repo is not None:
            event["pull_request"] = {"head": {"repo": head_repo}}
        elif include_pr_head_null:
            event["pull_request"] = {"head": {"repo": None}}
        vars_ctx = {} if trusted_runner is None else {"MACOS_TRUSTED_RUNNER": trusted_runner}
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

    def test_untrusted_and_unset_cases_fall_back_to_macos26(self) -> None:
        cases = [
            ("PR fork=true", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "Nanako0129/BopoMola", "fork": True})),
            ("PR foreign head repo", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "attacker/BopoMola", "fork": False})),
            ("PR deleted fork head.repo null", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", include_pr_head_null=True)),
            ("PR empty event object", self._ctx(event_name="pull_request", ref="refs/pull/565/merge")),
            ("pull_request_target", self._ctx(event_name="pull_request_target", ref="refs/heads/main", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False})),
            ("PR fork base repository", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", repository="someone/BopoMola", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False})),
            ("PR empty MACOS_TRUSTED_RUNNER", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False}, trusted_runner="")),
            ("PR absent MACOS_TRUSTED_RUNNER", self._ctx(event_name="pull_request", ref="refs/pull/565/merge", head_repo={"full_name": "Nanako0129/BopoMola", "fork": False}, trusted_runner=None)),
            ("non-main push", self._ctx(event_name="push", ref="refs/heads/feat/test")),
            ("push on fork repository", self._ctx(event_name="push", ref="refs/heads/main", repository="someone/BopoMola")),
            ("push empty MACOS_TRUSTED_RUNNER", self._ctx(event_name="push", ref="refs/heads/main", trusted_runner="")),
            ("push absent MACOS_TRUSTED_RUNNER", self._ctx(event_name="push", ref="refs/heads/main", trusted_runner=None)),
        ]
        for label, ctx in cases:
            with self.subTest(label):
                self.assertEqual(eval_gha_expr(self.swift_runs_on, ctx), "macos-26")

    def test_shell_stays_on_macos26_in_slice1(self) -> None:
        self.assertEqual(self.shell_runs_on, "macos-26")


if __name__ == "__main__":
    unittest.main()
