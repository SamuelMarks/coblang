#!/usr/bin/env bash
# Runs strict Clippy, Rustdoc, 5-way documentation, error-policy, and GPLv3 clean-room lints.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

# shellcheck source=scripts/precommit-env.sh
source "$ROOT_DIR/scripts/precommit-env.sh"

echo "==> [1/4] Checking strict Clippy lints (workspace, all targets)..."
cargo clippy --workspace --all-targets --locked -- -D warnings

echo "==> [2/4] Checking Rustdoc (including private items)..."
RUSTDOCFLAGS="-D warnings -D missing_docs -D rustdoc::broken_intra_doc_links -D rustdoc::private_intra_doc_links" cargo doc --workspace --no-deps --document-private-items --quiet

echo "==> [3/4] Checking 5-way file, module, item & function-argument doc coverage..."
python3 scripts/update-readme-shields.py --metric doc --verify-strict-100

echo "==> [4/4] Checking workspace members, unified error policy, no-push policy & GPLv3 clean-room boundary..."
python3 - <<'PY'
import pathlib, re, sys

cargo_text = pathlib.Path("Cargo.toml").read_text(encoding="utf-8")
members_match = re.search(r"(?ms)^\[workspace\]\s.*?^members\s*=\s*\[(.*?)\]", cargo_text)
configured_members = set(re.findall(r'"([^"]+)"', members_match.group(1))) if members_match else set()
discovered_members = {"."}
for container in (pathlib.Path("crates"), pathlib.Path("tools")):
    if container.is_dir():
        for child in sorted(container.iterdir()):
            if child.is_dir() and (child / "Cargo.toml").is_file():
                discovered_members.add(child.as_posix())
if configured_members != discovered_members:
    missing = sorted(discovered_members - configured_members)
    stale = sorted(configured_members - discovered_members)
    print(f"Workspace member mismatch in Cargo.toml: missing={missing}, stale={stale}", file=sys.stderr)
    sys.exit(1)

forbidden_deps_re = re.compile(r"^\s*(?:anyhow|thiserror|eyre|miette|snafu)\b", re.M)
for toml_path in [pathlib.Path("Cargo.toml"), *sorted(pathlib.Path("crates").glob("*/Cargo.toml")), *sorted(pathlib.Path("tools").glob("*/Cargo.toml"))]:
    if toml_path.is_file() and forbidden_deps_re.search(toml_path.read_text(encoding="utf-8")):
        print(f"Policy violation in {toml_path}: forbidden error crate detected (use unified CoblangError with derive_more)", file=sys.stderr)
        sys.exit(1)

no_push_re = re.compile(r"\bgit" + r"\s+" + r"push\b")
for wf_path in [*sorted(pathlib.Path("scripts").glob("*")), *sorted(pathlib.Path(".github/workflows").glob("*.yml"))]:
    if wf_path.is_file() and no_push_re.search(wf_path.read_text(encoding="utf-8")):
        print(f"Policy violation in {wf_path}: forbidden push command detected", file=sys.stderr)
        sys.exit(1)

forbidden = re.compile(r'include_(?:str|bytes)!\s*\([^)]*ported/')
dyn_err_re = re.compile(r"Box<\s*dyn\s+(?:std::error::|core::error::)?Error\b")
res_str_re = re.compile(r"\bResult\s*<\s*[^<>]+,\s*String\s*>")
for base in (pathlib.Path("src"), pathlib.Path("tools"), pathlib.Path("crates")):
    if not base.exists():
        continue
    for path in sorted(base.rglob("*.rs")):
        content = path.read_text(encoding="utf-8")
        if forbidden.search(content):
            print(f"Clean-room violation in {path}: compiler/tooling embeds ported GPLv3 test data", file=sys.stderr)
            sys.exit(1)
        for line_no, raw_ln in enumerate(content.splitlines(), 1):
            if raw_ln.lstrip().startswith("//"):
                continue
            if dyn_err_re.search(raw_ln) or res_str_re.search(raw_ln):
                print(f"Error-policy violation in {path}:{line_no}: use CoblangError instead of Box<dyn Error> or Result<T, String>", file=sys.stderr)
                sys.exit(1)
PY
