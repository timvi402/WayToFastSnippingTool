#!/bin/sh
# Build a fully static wtfsnip binary and stage release artifacts into $OUT.
#
# Driven by .github/workflows/release.yml, and reproducible locally:
#
#   mkdir -p /tmp/dist
#   docker run --rm -v "$PWD:/src:ro" -v /tmp/dist:/out -w /src \
#     alpine:3.23 ./.github/scripts/build-release.sh
#
# Static musl linkage means the artifact has no runtime dependencies at all —
# not even libxkbcommon — so a single binary runs on any glibc or musl distro.
set -eu

cd "$(dirname "$0")/../.."

OUT="${OUT:-/out}"
VERSION="${VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"

# Alpine's packaged Rust rather than rustup: rustup's host target here is
# x86_64-unknown-linux-musl, which is static-only and so cannot build the
# proc-macro crates in our dependency tree at all.
apk add --no-cache \
  rust cargo pkgconf binutils \
  libxkbcommon-dev libxkbcommon-static >/dev/null

HOST="$(rustc -vV | sed -n 's/^host: //p')"
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/tmp/wtfsnip-target}"
export CARGO_TARGET_DIR

echo "build-release: $(rustc --version), host=$HOST, version=$VERSION"

# The explicit --target is load-bearing. It makes cargo build host artifacts
# (the proc macros) as a separate unit, so RUSTFLAGS applies only to the final
# binary; without it, crt-static leaks into the proc-macro build and fails.
RUSTFLAGS="-C target-feature=+crt-static" \
  cargo build --release --locked --target "$HOST"

BIN="$CARGO_TARGET_DIR/$HOST/release/wtfsnip"

# Never ship something that quietly picked up a runtime dependency.
if readelf -d "$BIN" | grep -q NEEDED; then
  echo "build-release: binary is NOT static:" >&2
  readelf -d "$BIN" | grep NEEDED >&2
  exit 1
fi
if readelf -l "$BIN" | grep -qi interpreter; then
  echo "build-release: binary has a dynamic interpreter, expected static" >&2
  exit 1
fi

NAME="wtfsnip-${VERSION}-x86_64-linux-musl"
STAGE="$(mktemp -d)/$NAME"
mkdir -p "$STAGE" "$OUT"
install -m 755 "$BIN" "$STAGE/wtfsnip"
install -m 644 README.md "$STAGE/README.md"

tar -czf "$OUT/$NAME.tar.gz" -C "$(dirname "$STAGE")" "$NAME"
# 755, not 644: this one is downloaded and run directly.
install -m 755 "$BIN" "$OUT/wtfsnip-x86_64-linux-musl"
(cd "$OUT" && sha256sum "$NAME.tar.gz" wtfsnip-x86_64-linux-musl >SHA256SUMS)

# Prove the artifact actually executes before it ever reaches a release. With
# neither WAYLAND_DISPLAY nor DISPLAY set it reaches its own backend-selection
# error, which means the binary loaded and ran main() — enough to catch a
# broken static link without needing a display server here.
env -u WAYLAND_DISPLAY -u DISPLAY "$OUT/wtfsnip-x86_64-linux-musl" 2>&1 \
  | grep -q "no WAYLAND_DISPLAY or DISPLAY" || {
    echo "build-release: staged binary did not start as expected" >&2
    exit 1
  }

echo "build-release: staged in $OUT"
ls -l "$OUT"
