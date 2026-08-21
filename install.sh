#!/bin/sh
# wtfsnip installer.
#
#   curl -fsSL https://raw.githubusercontent.com/timvi402/wtfsnip/main/install.sh | sh
#
# Environment:
#   WTFSNIP_VERSION      tag to install          (default: latest release)
#   WTFSNIP_INSTALL_DIR  install directory       (default: $HOME/.local/bin)
#   WTFSNIP_BIND         set to 1 to bind PrtSc on Hyprland
#
# Everything lives in a function and main runs on the last line, so a
# truncated download cannot execute a partial script.
set -eu

REPO="timvi402/wtfsnip"
API_URL="https://api.github.com/repos/$REPO"
DL_URL="https://github.com/$REPO/releases/download"

if [ -t 1 ]; then
  C_GREEN=$(printf '\033[1;32m'); C_YELLOW=$(printf '\033[1;33m')
  C_RED=$(printf '\033[1;31m');   C_OFF=$(printf '\033[0m')
else
  C_GREEN=''; C_YELLOW=''; C_RED=''; C_OFF=''
fi

info() { printf '%s==>%s %s\n' "$C_GREEN" "$C_OFF" "$1"; }
warn() { printf '%swarning:%s %s\n' "$C_YELLOW" "$C_OFF" "$1" >&2; }
die()  { printf '%serror:%s %s\n' "$C_RED" "$C_OFF" "$1" >&2; exit 1; }

have() { command -v "$1" >/dev/null 2>&1; }

detect_arch() {
  case "$(uname -m)" in
    x86_64 | amd64) echo "x86_64" ;;
    aarch64 | arm64) echo "aarch64" ;;
    *) return 1 ;;
  esac
}

asset_name() { # $1 = version tag, $2 = arch
  echo "wtfsnip-$1-$2-unknown-linux-gnu.tar.gz"
}

fetch() { # $1 = url, $2 = destination
  if have curl; then
    curl -fsSL "$1" -o "$2"
  elif have wget; then
    wget -qO "$2" "$1"
  else
    die "need curl or wget to download anything"
  fi
}

latest_version() { # $1 = scratch dir
  fetch "$API_URL/releases/latest" "$1/release.json" ||
    die "could not reach the GitHub API. Set WTFSNIP_VERSION=vX.Y.Z to skip this lookup."
  sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$1/release.json" |
    head -n 1
}

verify_checksum() { # $1 = file, $2 = SHA256SUMS
  vc_base=$(basename "$1")
  vc_want=$(awk -v f="$vc_base" '$2 == f || $2 == "*" f { print $1 }' "$2" | head -n 1)
  [ -n "$vc_want" ] || return 1
  if have sha256sum; then
    vc_got=$(sha256sum "$1" | awk '{ print $1 }')
  elif have shasum; then
    vc_got=$(shasum -a 256 "$1" | awk '{ print $1 }')
  else
    return 1
  fi
  [ "$vc_want" = "$vc_got" ]
}

install_binary() { # $1 = source binary, $2 = destination dir
  mkdir -p "$2" 2>/dev/null || return 1
  [ -w "$2" ] || return 1
  chmod 755 "$1" || return 1
  mv -f "$1" "$2/wtfsnip" || return 1
}

check_runtime_deps() { # $1 = install dir
  case ":$PATH:" in
    *":$1:"*) ;;
    *) warn "$1 is not on your PATH. Add it with:
    echo 'export PATH=\"\$PATH:$1\"' >> ~/.profile" ;;
  esac
  have wl-copy || warn "wl-copy not found — install wl-clipboard, or copying to the clipboard will fail."
  if have ldconfig && ! ldconfig -p 2>/dev/null | grep -q 'libxkbcommon\.so\.0'; then
    warn "libxkbcommon.so.0 not found — install libxkbcommon (Debian/Ubuntu: libxkbcommon0, Arch: libxkbcommon)."
  fi
  [ -n "${WAYLAND_DISPLAY:-}" ] || warn "WAYLAND_DISPLAY is unset — wtfsnip needs a Wayland session to run."
}

source_fallback() {
  if have cargo; then
    info "No prebuilt binary for this architecture; building from source."
    cargo install --git "https://github.com/$REPO" ||
      die "cargo install failed"
  else
    die "No prebuilt binary for this architecture and cargo is not installed.
Install Rust from https://rustup.rs and re-run, or build from source manually."
  fi
}

main() {
  [ "$(uname -s)" = "Linux" ] || die "wtfsnip is Linux/Wayland only."

  install_dir="${WTFSNIP_INSTALL_DIR:-$HOME/.local/bin}"
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT INT TERM

  arch=$(detect_arch) || { source_fallback; return; }

  version="${WTFSNIP_VERSION:-}"
  if [ -z "$version" ]; then
    info "Resolving the latest release..."
    version=$(latest_version "$tmp")
    [ -n "$version" ] || die "could not determine the latest version. Set WTFSNIP_VERSION=vX.Y.Z."
  fi

  asset=$(asset_name "$version" "$arch")
  info "Downloading wtfsnip $version ($arch)..."
  fetch "$DL_URL/$version/$asset" "$tmp/$asset" ||
    die "could not download $asset. Check that $version exists at https://github.com/$REPO/releases"
  fetch "$DL_URL/$version/SHA256SUMS" "$tmp/SHA256SUMS" ||
    die "could not download SHA256SUMS for $version"

  info "Verifying checksum..."
  verify_checksum "$tmp/$asset" "$tmp/SHA256SUMS" ||
    die "CHECKSUM MISMATCH for $asset — refusing to install. Nothing was written."

  tar -xzf "$tmp/$asset" -C "$tmp" || die "could not extract $asset"
  pkg_dir="$tmp/$(basename "$asset" .tar.gz)"
  [ -f "$pkg_dir/wtfsnip" ] || die "archive did not contain the expected wtfsnip binary"

  install_binary "$pkg_dir/wtfsnip" "$install_dir" ||
    die "cannot write to $install_dir. Pick another with:
    curl -fsSL https://raw.githubusercontent.com/$REPO/main/install.sh | WTFSNIP_INSTALL_DIR=\$HOME/bin sh"

  info "Installed wtfsnip $version to $install_dir/wtfsnip"
  check_runtime_deps "$install_dir"

  printf '\nBind it to PrtSc in Hyprland by adding this to ~/.config/hypr/hyprland.conf:\n\n'
  printf '    unbind = , PRINT\n'
  printf '    bindd = , PRINT, Screenshot region (wtfsnip), exec, wtfsnip\n\n'
}

[ "${WTFSNIP_LIB_ONLY:-0}" = "1" ] || main "$@"
