#!/bin/sh
# Build and test wtfsnip on the running distro.
#
# Driven by .github/workflows/test.yml, and reproducible locally against any
# image in the matrix:
#
#   docker run --rm -v "$PWD:/src:ro" -w /src ubuntu:24.04 ./.github/scripts/ci-test.sh
#   docker run --rm -v "$PWD:/src:ro" -w /src alpine:3.23 ./.github/scripts/ci-test.sh
#
# The source mount is read-only on purpose: --locked plus an out-of-tree
# CARGO_TARGET_DIR means a passing run cannot have quietly rewritten Cargo.lock.
set -eu

cd "$(dirname "$0")/../.."
./.github/scripts/install-deps.sh

# rustup everywhere rather than each distro's packaged Rust, so the matrix
# varies the system libraries while holding the compiler constant. (Distro Rust
# also skews old: Alpine 3.21 ships 1.83, too old for our dependency tree.)
if ! command -v cargo >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --no-modify-path \
        --default-toolchain "${RUST_TOOLCHAIN:-stable}" >/dev/null
fi
PATH="$HOME/.cargo/bin:$PATH"
export PATH

# Out of tree so the read-only source mount stays untouched.
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/tmp/wtfsnip-target}"
export CARGO_TARGET_DIR

echo "ci-test: $(rustc --version)"
echo "ci-test: $(cargo --version)"

cargo test --release --locked
