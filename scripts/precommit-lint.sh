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
python3 "$ROOT_DIR/scripts/check_quality.py" --policy-only
