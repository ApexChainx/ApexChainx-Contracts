#!/usr/bin/env bash
#
# run-all-checks.sh
#
# Single local entrypoint that mirrors the CI contract checks in a
# deterministic order. Fails fast on the first error.
#
# Usage:
#   ./scripts/run-all-checks.sh
#
# See docs/ONBOARDING.md for details.

set -euo pipefail

# Resolve the repository root from this script's location so the script can be
# invoked from any working directory.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

cd "${REPO_ROOT}"

step() {
  printf '\n==> %s\n' "$1"
}

step "cargo fmt --check"
cargo fmt --check

step "cargo clippy --all-targets -- -D warnings"
cargo clippy --all-targets -- -D warnings

step "cargo test --lib"
cargo test --lib

step "cargo build --release --target wasm32-unknown-unknown"
cargo build --release --target wasm32-unknown-unknown

step "scripts/check-wasm-size.ts"
if command -v deno >/dev/null 2>&1; then
  deno run --allow-read --allow-run "${REPO_ROOT}/scripts/check-wasm-size.ts"
elif command -v tsx >/dev/null 2>&1; then
  tsx "${REPO_ROOT}/scripts/check-wasm-size.ts"
elif command -v node >/dev/null 2>&1; then
  node --experimental-strip-types "${REPO_ROOT}/scripts/check-wasm-size.ts"
else
  echo "error: no TypeScript runtime found (need deno, tsx, or node)" >&2
  exit 1
fi

step "scripts/check-no-std.sh"
bash "${REPO_ROOT}/scripts/check-no-std.sh"

step "scripts/check-orphan-modules.sh"
bash "${REPO_ROOT}/scripts/check-orphan-modules.sh"

printf '\nAll contract checks passed.\n'