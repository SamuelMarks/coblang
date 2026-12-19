#!/usr/bin/env bash
# Runs workspace unit/integration tests, 2,586-test zero-XFAIL/zero-SKIP conformance ratchet, and 100% branch/region coverage.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

# shellcheck source=scripts/precommit-env.sh
source "$ROOT_DIR/scripts/precommit-env.sh"

echo "==> [1/3] Running workspace unit & integration tests..."
cargo test --workspace --all-targets --locked --quiet

echo "==> [2/3] Verifying 100% function, line & branch coverage (llvm-cov)..."
BASE_TGT="${CARGO_TARGET_DIR:-$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')}"
LLVM_COV_DIR="${CARGO_LLVM_COV_TARGET_DIR:-$BASE_TGT/llvm-cov-coblang}"
SUMMARY_JSON="$LLVM_COV_DIR/llvm-cov-summary.json"
export CARGO_LLVM_COV_TARGET_DIR="$LLVM_COV_DIR"
mkdir -p "$LLVM_COV_DIR"
printf 'Signature: 8a477f597d28d172789f06886806bc55\n' > "$LLVM_COV_DIR/CACHEDIR.TAG"

LLVM_COV_DIR="$LLVM_COV_DIR" SUMMARY_JSON="$SUMMARY_JSON" python3 - <<'PY'
import fcntl, json, os, subprocess, sys

cov_dir = os.environ["LLVM_COV_DIR"]
summary_json = os.environ["SUMMARY_JSON"]
lock_path = os.path.join(cov_dir, ".check-quality.lock")
with open(lock_path, "w", encoding="utf-8") as lock_file:
    fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX)
    subprocess.run(
        ["cargo", "+nightly", "llvm-cov", "clean", "--workspace"],
        check=True,
    )
    subprocess.run(
        [
            "cargo",
            "+nightly",
            "llvm-cov",
            "--workspace",
            "--branch",
            "--include-build-script",
            "--include-ffi",
            "--ignore-filename-regex",
            r"(/|\\)rustlib(/|\\)src(/|\\)rust(/|\\)library(/|\\)",
            "--quiet",
            "--json",
            "--summary-only",
            "--output-path",
            summary_json,
        ],
        check=True,
    )
    with open(summary_json, encoding="utf-8") as fh:
        report = json.load(fh)

totals = report["data"][0]["totals"]
for metric in ("functions", "lines", "branches", "regions"):
    info = totals[metric]
    count = info["count"]
    covered = info["covered"]
    pct = info["percent"]
    print(f"  {metric:10s}: {covered}/{count} ({pct:.2f}%)")
    if count > 0 and covered != count:
        print(f"Coverage gate failed: {metric} covered {covered}/{count}", file=sys.stderr)
        for f in report["data"][0].get("files", []):
            sm = f["summary"][metric]
            if sm["count"] > 0 and sm["covered"] != sm["count"]:
                print(f"  uncovered in {f['filename']}: {sm['covered']}/{sm['count']}", file=sys.stderr)
        sys.exit(1)
PY

echo "==> [3/3] Running 2,586-test conformance suite ratchet (0 XFAIL / 0 SKIP)..."
cargo build --quiet --locked -p coblang-rt-abi --lib
cargo build --quiet --locked -p coblang-scaffold-driver --bin coblang --bin cobc-shim --bin cobcrun-shim
TEST_JOBS="${COBLANG_TEST_JOBS:-$(python3 -c 'import os; n = os.cpu_count() or 4; print(max(1, min(8, n)))')}"
cargo run --quiet --locked -p coblang-test-runner --bin coblang-test -- run --bundle-dir tests --baseline tests/expectations/baseline.toml --ratchet --require-all-pass -j "$TEST_JOBS"
