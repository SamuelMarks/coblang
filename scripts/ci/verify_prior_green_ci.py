#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
"""Verifies that a tagged release commit already passed a green non-release `push` CI run.

Used by the `verify-green-ci` gate job in `.github/workflows/ci.yml` when `refs/tags/v*`
is pushed so release builds neither re-run the full CI test matrix nor proceed unless the
exact tagged commit (`GITHUB_SHA`) already completed a green (`conclusion == "success"`)
non-release `push` workflow run whose test and coverage jobs executed and succeeded.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import http.server
import io
import json
import os
import pathlib
import sys
import threading
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Callable, Mapping, Sequence

_SCRIPTS_DIR = str(pathlib.Path(__file__).resolve().parent.parent)
sys.path = [_SCRIPTS_DIR, *[p for p in sys.path if p != _SCRIPTS_DIR]]

from coblang_quality.errors import CoblangToolError, CoblangToolErrorCode


@dataclasses.dataclass(frozen=True)
class PriorGreenCiQuery:
    """Parameters identifying the repository, tagged commit SHA, and workflow to verify.

    Attributes:
        api_url: Base GitHub REST API URL (e.g. `"https://api.github.com"`).
        repository: `"owner/repo"` slug from `GITHUB_REPOSITORY`.
        commit_sha: 40-character target commit SHA from `GITHUB_SHA`.
        current_run_id: Numeric `GITHUB_RUN_ID` of the active release workflow run (`0` if unset).
        workflow_path: Repository-relative workflow YAML path (default `".github/workflows/ci.yml"`).
        token: Optional `GITHUB_TOKEN` bearer token for authenticated GitHub API requests.
    """

    api_url: str
    repository: str
    commit_sha: str
    current_run_id: int
    workflow_path: str = ".github/workflows/ci.yml"
    token: str = ""


def _urlopen_read_bytes(request: urllib.request.Request) -> bytes:
    """Executes `request` via `urllib.request.urlopen` with a 30-second timeout.

    Args:
        request: Prepared `urllib.request.Request` instance.

    Returns:
        Raw HTTP response body bytes.
    """
    with urllib.request.urlopen(request, timeout=30) as response:
        return bytes(response.read())


def fetch_github_api_json(
    url: str,
    token: str,
    raw_fetcher: Callable[[urllib.request.Request], bytes] = _urlopen_read_bytes,
) -> dict[str, object]:
    """Fetches and decodes a top-level JSON object from the GitHub REST API.

    Args:
        url: Fully-qualified GitHub REST API endpoint URL.
        token: Optional `GITHUB_TOKEN` bearer credential (omitted when empty).
        raw_fetcher: Injectable HTTP transport callable returning raw response bytes.

    Returns:
        Decoded top-level JSON dictionary.

    Raises:
        CoblangToolError: If the HTTP request fails, response bytes are invalid JSON,
            or the top-level JSON value is not an object.
    """
    headers: dict[str, str] = {
        "Accept": "application/vnd.github+json",
        "X-GitHub-Api-Version": "2022-11-28",
        "User-Agent": "coblang-verify-prior-green-ci",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers, method="GET")
    try:
        raw_bytes = raw_fetcher(req)
    except (urllib.error.URLError, OSError) as exc:
        raise CoblangToolError(
            CoblangToolErrorCode.SUBPROCESS_FAILED,
            "verify_prior_green_ci",
            f"GitHub API request failed for `{url}`: {exc}",
        ) from exc

    try:
        parsed: object = json.loads(raw_bytes.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise CoblangToolError(
            CoblangToolErrorCode.POLICY_VIOLATION,
            "verify_prior_green_ci",
            f"invalid JSON returned by `{url}`: {exc}",
        ) from exc

    if not isinstance(parsed, dict):
        raise CoblangToolError(
            CoblangToolErrorCode.POLICY_VIOLATION,
            "verify_prior_green_ci",
            f"expected JSON object from `{url}`, got {type(parsed).__name__}",
        )
    return parsed


def is_release_tag_branch(head_branch: object) -> bool:
    """Checks whether `head_branch` names a `v<digit>*` release tag ref rather than a branch.

    Args:
        head_branch: `head_branch` field from a GitHub Actions workflow run object.

    Returns:
        `True` if `head_branch` is a string starting with `'v'` followed by an ASCII digit.
    """
    return isinstance(head_branch, str) and len(head_branch) >= 2 and head_branch[0] == "v" and head_branch[1].isdigit()


def run_has_executed_green_test_jobs(jobs_payload: Mapping[str, object]) -> bool:
    """Verifies that a workflow run actually executed (not skipped) and passed CI test & coverage jobs.

    Args:
        jobs_payload: Decoded JSON response from `/repos/{owner}/{repo}/actions/runs/{id}/jobs`.

    Returns:
        `True` when zero jobs failed/cancelled and both `Test (` and
        `Quality Gate & 100% Coverage (` jobs completed with `conclusion == "success"`.
    """
    jobs_obj = jobs_payload.get("jobs")
    if not isinstance(jobs_obj, list):
        return False

    failed_conclusions = {"failure", "cancelled", "timed_out", "action_required", "startup_failure"}
    saw_test_job = False
    saw_coverage_job = False
    for entry in jobs_obj:
        if not isinstance(entry, dict):
            return False
        name = entry.get("name")
        conclusion = entry.get("conclusion")
        if conclusion in failed_conclusions:
            return False
        if isinstance(name, str) and conclusion == "success":
            if name.startswith("Test ("):
                saw_test_job = True
            if name.startswith("Quality Gate & 100% Coverage ("):
                saw_coverage_job = True
    return saw_test_job and saw_coverage_job


def find_verified_prior_green_run(
    query: PriorGreenCiQuery,
    fetch_json: Callable[[str, str], dict[str, object]] = fetch_github_api_json,
) -> dict[str, object]:
    """Finds a prior completed green non-release `push` CI workflow run for `query.commit_sha`.

    Args:
        query: `PriorGreenCiQuery` specifying repository, target SHA, and current run ID.
        fetch_json: Injectable JSON API fetcher `(url, token) -> dict[str, object]`.

    Returns:
        Matching GitHub Actions `workflow_run` dictionary whose test & coverage jobs succeeded.

    Raises:
        CoblangToolError: If `query` inputs are invalid, the API payload is malformed, or no
            completed green non-release `push` workflow run exists for `query.commit_sha`.
    """
    repo = query.repository.strip()
    sha = query.commit_sha.strip()
    if "/" not in repo or not sha:
        raise CoblangToolError(
            CoblangToolErrorCode.POLICY_VIOLATION,
            "verify_prior_green_ci",
            f"valid GITHUB_REPOSITORY (`owner/repo`) and GITHUB_SHA are required (got repo={repo!r}, sha={sha!r})",
        )

    api_base = query.api_url.rstrip("/")
    encoded_sha = urllib.parse.quote(sha, safe="")
    runs_url = f"{api_base}/repos/{repo}/actions/runs?head_sha={encoded_sha}&event=push&per_page=100"
    runs_payload = fetch_json(runs_url, query.token)
    runs_obj = runs_payload.get("workflow_runs")
    if not isinstance(runs_obj, list):
        raise CoblangToolError(
            CoblangToolErrorCode.POLICY_VIOLATION,
            "verify_prior_green_ci",
            f"missing `workflow_runs` list in response from `{runs_url}`",
        )

    observed: list[str] = []
    for run in runs_obj:
        if not isinstance(run, dict):
            continue
        run_id = run.get("id")
        if run_id == query.current_run_id:
            continue
        if run.get("path") != query.workflow_path or run.get("event") != "push":
            continue
        if run.get("head_sha") != sha:
            continue
        head_branch = run.get("head_branch")
        if is_release_tag_branch(head_branch):
            continue
        status = run.get("status")
        conclusion = run.get("conclusion")
        if status == "completed" and conclusion == "success" and isinstance(run_id, int):
            jobs_url = f"{api_base}/repos/{repo}/actions/runs/{run_id}/jobs?per_page=100"
            jobs_payload = fetch_json(jobs_url, query.token)
            if run_has_executed_green_test_jobs(jobs_payload):
                return run
            observed.append(
                f"id={run_id} branch={head_branch} status={status} conclusion={conclusion} (test jobs skipped)"
            )
        else:
            observed.append(f"id={run_id} branch={head_branch} status={status} conclusion={conclusion}")

    summary = ", ".join(observed) if observed else "none"
    raise CoblangToolError(
        CoblangToolErrorCode.POLICY_VIOLATION,
        "verify_prior_green_ci",
        f"release blocked: no completed green non-release push CI run found for commit {sha} in {repo} "
        f"(observed push runs: {summary})",
    )


def _run_loopback_http_self_test() -> None:
    """Exercises `_urlopen_read_bytes` and `fetch_github_api_json` over a local loopback HTTP server."""

    class _Handler(http.server.BaseHTTPRequestHandler):
        """Minimal loopback HTTP handler returning canned `200`, `500`, malformed, and list responses."""

        def do_GET(self) -> None:
            """Serves deterministic test payloads keyed by request path."""
            if self.path == "/ok":
                auth = self.headers.get("Authorization", "")
                body = json.dumps({"ok": True, "auth": auth}).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(body)
            elif self.path == "/bad-json":
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"{not-valid-json")
            elif self.path == "/list-json":
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"[1, 2, 3]")
            else:
                self.send_response(500)
                self.end_headers()
                self.wfile.write(b"server error")

        def log_message(self, fmt: str, *args: object) -> None:
            """Suppresses stderr access logging during `--self-test`.

            Args:
                fmt: Log format string.
                *args: Format positional arguments.
            """
            _ = (fmt, args)

    server = http.server.HTTPServer(("127.0.0.1", 0), _Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        base = f"http://127.0.0.1:{port}"
        res_no_tok = fetch_github_api_json(f"{base}/ok", "")
        assert res_no_tok == {"ok": True, "auth": ""}
        res_tok = fetch_github_api_json(f"{base}/ok", "secret-tok")
        assert res_tok == {"ok": True, "auth": "Bearer secret-tok"}

        for bad_path, expected_substr in (
            ("/err", "GitHub API request failed"),
            ("/bad-json", "invalid JSON returned"),
            ("/list-json", "expected JSON object"),
        ):
            raised = False
            try:
                fetch_github_api_json(f"{base}{bad_path}", "")
            except CoblangToolError as exc:
                raised = expected_substr in str(exc)
            assert raised
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def run_self_test() -> int:
    """Executes branch-complete unit and loopback HTTP tests for `verify_prior_green_ci`.

    Returns:
        Exit code `0` when all assertions pass.
    """
    _run_loopback_http_self_test()

    assert not is_release_tag_branch(None)
    assert not is_release_tag_branch("master")
    assert not is_release_tag_branch("v")
    assert not is_release_tag_branch("verify-branch")
    assert is_release_tag_branch("v0.1.0")

    assert not run_has_executed_green_test_jobs({"jobs": "invalid"})
    assert not run_has_executed_green_test_jobs({"jobs": [123]})
    assert not run_has_executed_green_test_jobs(
        {"jobs": [{"name": "Test (ubuntu-latest, LLVM/MLIR 20)", "conclusion": "failure"}]}
    )
    assert not run_has_executed_green_test_jobs(
        {
            "jobs": [
                {"name": "Test (ubuntu-latest, LLVM/MLIR 20)", "conclusion": "skipped"},
                {"name": "Quality Gate & 100% Coverage (ubuntu-latest)", "conclusion": "skipped"},
            ]
        }
    )
    green_jobs: dict[str, object] = {
        "jobs": [
            {"name": "Lint (ubuntu-latest, fmt, clippy, rustdoc, clean-room)", "conclusion": "success"},
            {"name": "Test (ubuntu-latest, LLVM/MLIR 20)", "conclusion": "success"},
            {"name": "Quality Gate & 100% Coverage (ubuntu-latest)", "conclusion": "success"},
            {"name": "Publish GitHub Release", "conclusion": "skipped"},
            {"name": 123, "conclusion": "skipped"},
        ]
    }
    assert run_has_executed_green_test_jobs(green_jobs)

    for bad_q in (
        PriorGreenCiQuery("https://api.github.com", "invalid_repo", "abc123", 1),
        PriorGreenCiQuery("https://api.github.com", "SamuelMarks/coblang", "   ", 1),
    ):
        bad_q_raised = False
        try:
            find_verified_prior_green_run(bad_q, lambda _u, _t: {})
        except CoblangToolError:
            bad_q_raised = True
        assert bad_q_raised

    malformed_raised = False
    try:
        find_verified_prior_green_run(
            PriorGreenCiQuery("https://api.github.com", "SamuelMarks/coblang", "sha1", 99),
            lambda _u, _t: {"workflow_runs": None},
        )
    except CoblangToolError:
        malformed_raised = True
    assert malformed_raised

    empty_raised = False
    try:
        find_verified_prior_green_run(
            PriorGreenCiQuery("https://api.github.com", "SamuelMarks/coblang", "sha1", 99),
            lambda _u, _t: {"workflow_runs": []},
        )
    except CoblangToolError as exc:
        empty_raised = "observed push runs: none" in str(exc)
    assert empty_raised

    def _mock_fetch_non_qualifying(url: str, _tok: str) -> dict[str, object]:
        """Returns synthetic runs exercising every filter and non-green rejection branch.

        Args:
            url: Requested GitHub REST API URL.
            _tok: Unused bearer token.

        Returns:
            Mock `/actions/runs` or `/jobs` JSON payload.
        """
        if "/jobs" in url:
            return {"jobs": [{"name": "Test (ubuntu-latest)", "conclusion": "skipped"}]}
        return {
            "workflow_runs": [
                "not-a-dict",
                {"id": 99, "path": ".github/workflows/ci.yml", "event": "push", "head_sha": "sha1"},
                {"id": 10, "path": ".github/workflows/other.yml", "event": "push", "head_sha": "sha1"},
                {"id": 101, "path": ".github/workflows/ci.yml", "event": "pull_request", "head_sha": "sha1"},
                {"id": 11, "path": ".github/workflows/ci.yml", "event": "push", "head_sha": "other_sha"},
                {
                    "id": 12,
                    "path": ".github/workflows/ci.yml",
                    "event": "push",
                    "head_sha": "sha1",
                    "head_branch": "v0.1.0",
                    "status": "completed",
                    "conclusion": "success",
                },
                {
                    "id": 13,
                    "path": ".github/workflows/ci.yml",
                    "event": "push",
                    "head_sha": "sha1",
                    "head_branch": "master",
                    "status": "in_progress",
                    "conclusion": None,
                },
                {
                    "id": 14,
                    "path": ".github/workflows/ci.yml",
                    "event": "push",
                    "head_sha": "sha1",
                    "head_branch": "master",
                    "status": "completed",
                    "conclusion": "success",
                },
            ]
        }

    err_buf = io.StringIO()
    with contextlib.redirect_stderr(err_buf):
        rc_fail = main(
            [
                "--api-url",
                "https://api.github.com",
                "--repo",
                "SamuelMarks/coblang",
                "--sha",
                "sha1",
                "--current-run-id",
                "99",
            ],
            fetch_json=_mock_fetch_non_qualifying,
        )
    assert rc_fail == 1
    assert "id=13 branch=master status=in_progress" in err_buf.getvalue()
    assert "id=14 branch=master status=completed conclusion=success (test jobs skipped)" in err_buf.getvalue()

    def _mock_fetch_green(url: str, _tok: str) -> dict[str, object]:
        """Returns a synthetic green `master` push run with passing test & coverage jobs.

        Args:
            url: Requested GitHub REST API URL.
            _tok: Unused bearer token.

        Returns:
            Mock `/actions/runs` or `/jobs` JSON payload.
        """
        if "/jobs" in url:
            return green_jobs
        return {
            "workflow_runs": [
                {
                    "id": 42,
                    "path": ".github/workflows/ci.yml",
                    "event": "push",
                    "head_sha": "sha_green",
                    "head_branch": "master",
                    "status": "completed",
                    "conclusion": "success",
                    "html_url": "https://github.com/SamuelMarks/coblang/actions/runs/42",
                }
            ]
        }

    out_buf = io.StringIO()
    with contextlib.redirect_stdout(out_buf):
        rc_ok = main(
            [
                "--api-url",
                "https://api.github.com",
                "--repo",
                "SamuelMarks/coblang",
                "--sha",
                "sha_green",
                "--current-run-id",
                "",
            ],
            fetch_json=_mock_fetch_green,
        )
    assert rc_ok == 0
    assert "runs/42" in out_buf.getvalue()
    print("verify_prior_green_ci.py: self-test passed.")
    return 0


def main(
    argv: Sequence[str] | None = None,
    *,
    fetch_json: Callable[[str, str], dict[str, object]] = fetch_github_api_json,
) -> int:
    """CLI entry point verifying a prior green non-release `push` CI run for `GITHUB_SHA`.

    Args:
        argv: Optional CLI argument sequence excluding `sys.argv[0]`.
        fetch_json: Injectable JSON API fetcher `(url, token) -> dict[str, object]`.

    Returns:
        Exit status `0` when a qualifying green non-release `push` run is verified, `1` otherwise.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run branch-complete unit and loopback HTTP tests.",
    )
    parser.add_argument(
        "--api-url",
        default=os.environ.get("GITHUB_API_URL", "https://api.github.com"),
        help="Base GitHub REST API URL (defaults to $GITHUB_API_URL).",
    )
    parser.add_argument(
        "--repo",
        default=os.environ.get("GITHUB_REPOSITORY", ""),
        help="Repository `owner/repo` slug (defaults to $GITHUB_REPOSITORY).",
    )
    parser.add_argument(
        "--sha",
        default=os.environ.get("GITHUB_SHA", ""),
        help="Target commit SHA to verify (defaults to $GITHUB_SHA).",
    )
    parser.add_argument(
        "--current-run-id",
        default=os.environ.get("GITHUB_RUN_ID", "0"),
        help="Active workflow run ID excluded from matching (defaults to $GITHUB_RUN_ID).",
    )
    parser.add_argument(
        "--workflow-path",
        default=".github/workflows/ci.yml",
        help="Repository-relative workflow path required on the green push run.",
    )
    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()

    raw_run_id = str(args.current_run_id).strip()
    current_run_id = int(raw_run_id) if raw_run_id.isdigit() else 0
    query = PriorGreenCiQuery(
        api_url=str(args.api_url),
        repository=str(args.repo),
        commit_sha=str(args.sha),
        current_run_id=current_run_id,
        workflow_path=str(args.workflow_path),
        token=os.environ.get("GITHUB_TOKEN", ""),
    )
    try:
        matched = find_verified_prior_green_run(query, fetch_json=fetch_json)
    except CoblangToolError as exc:
        print(f"verify_prior_green_ci.py: {exc}", file=sys.stderr)
        return 1

    print(
        f"Verified prior green non-release push CI run id={matched.get('id')} "
        f"(branch={matched.get('head_branch')}, sha={query.commit_sha}): {matched.get('html_url', '')}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
