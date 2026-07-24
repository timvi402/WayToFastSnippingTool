#!/bin/sh
# Install wtfsnip's build dependencies for whichever distro is running.
#
# The only real system dependency is libxkbcommon, pulled in by
# smithay-client-toolkit for keymap handling. libwayland is deliberately absent:
# wayland-backend uses its pure-Rust client, so the binary links nothing else
# beyond libc/libm/libgcc.
#
# Fonts are not required to build or run — the renderer degrades to a
# metrics-only fallback when it finds none — but the matrix installs DejaVu so
# the tests exercise the real glyph rasterisation path.
set -eu

# shellcheck disable=SC1091
. /etc/os-release
distro=" ${ID:-unknown} ${ID_LIKE:-} "

case "$distro" in
  *" debian "* | *" ubuntu "*)
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends \
      ca-certificates curl gcc libc6-dev pkg-config \
      libxkbcommon-dev fonts-dejavu-core
    ;;
  *" fedora "* | *" rhel "*)
    dnf install -y -q \
      curl gcc pkgconf-pkg-config \
      libxkbcommon-devel dejavu-sans-fonts
    ;;
  *" arch "*)
    pacman -Syu --noconfirm --needed --quiet \
      curl gcc pkgconf libxkbcommon ttf-dejavu >/dev/null
    ;;
  *" alpine "*)
    # libxkbcommon-static is not optional here: rustup's host target on Alpine
    # is x86_64-unknown-linux-musl, which links C libraries statically by
    # default, so even a plain `cargo test` needs the .a.
    apk add --no-cache \
      curl gcc musl-dev pkgconf \
      libxkbcommon-dev libxkbcommon-static font-dejavu >/dev/null
    ;;
  *)
    echo "install-deps: unsupported distro '${ID:-unknown}'" >&2
    exit 1
    ;;
esac

echo "install-deps: ${PRETTY_NAME:-$ID} ready"
