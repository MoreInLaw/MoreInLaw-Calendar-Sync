#!/usr/bin/env bash
#
# Every check this crate must pass before a pull request merges. CI
# (.ngit/act/workflows/ci.yml) runs exactly this, so a laptop and the
# coordinator agree. From the repository root:
#
#   bash scripts/check.sh
#
# Stops at the first failure. Needs rustfmt and clippy (`rustup component add
# rustfmt clippy`) and, the first time, network access for crates.io.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

# The three feature sets the crate supports: none, the defaults, and all.
# An empty entry means "no flag".
FEATURE_SETS=("--no-default-features" "" "--all-features")

# -D warnings turns every warning into an error, rustdoc's included.
export RUSTFLAGS="${RUSTFLAGS:--D warnings}"
export RUSTDOCFLAGS="${RUSTDOCFLAGS:--D warnings}"
export CARGO_TERM_COLOR=never

step() { printf '\n==> %s\n' "$*"; }

step "cargo fmt --check"
cargo fmt --check

for features in "${FEATURE_SETS[@]}"; do
  label="${features:-default features}"

  step "cargo clippy ($label)"
  # shellcheck disable=SC2086  # $features is a flag or empty on purpose
  cargo clippy --locked --all-targets $features -- -D warnings

  step "cargo test ($label)"
  # shellcheck disable=SC2086
  cargo test --locked $features
done

step "cargo doc"
cargo doc --locked --no-deps --all-features

step "no ignored tests"
# A test marked #[ignore] passes silently, so it must be a deliberate choice.
if grep -rn '#\[ignore' src; then
  echo "an #[ignore]d test is in src/; remove it or fix it" >&2
  exit 1
fi

printf '\nAll checks passed.\n'
