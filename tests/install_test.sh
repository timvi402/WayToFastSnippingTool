#!/bin/sh
# Unit tests for install.sh. Sources the script as a library and exercises
# every function that does not require network access.
#
# shellcheck disable=SC1007,SC1091,SC2329
# SC1007: `CDPATH=` intentionally scopes the cd call, not a mistaken assignment.
# SC1091: install.sh's path is resolved at runtime; shellcheck can't statically
#         follow it without -x, and CI does not pass -x.
# SC2329: the uname() overrides below are invoked indirectly, through
#         detect_arch() in the sourced install.sh.
set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
failures=0

ok()   { printf '  ok   %s\n' "$1"; }
fail() { printf '  FAIL %s\n' "$1"; failures=$((failures + 1)); }

check() { # $1 = description, $2 = actual, $3 = expected
  if [ "$2" = "$3" ]; then ok "$1"; else
    fail "$1 (got '$2', want '$3')"
  fi
}

# shellcheck source=../install.sh
WTFSNIP_LIB_ONLY=1 . "$script_dir/install.sh"
set +e   # install.sh sets -e; the suite must survive a failed assertion

echo "detect_arch"
uname() { echo "x86_64"; }
check "x86_64 maps to x86_64" "$(detect_arch)" "x86_64"
uname() { echo "aarch64"; }
check "aarch64 maps to aarch64" "$(detect_arch)" "aarch64"
uname() { echo "arm64"; }
check "arm64 maps to aarch64" "$(detect_arch)" "aarch64"
uname() { echo "riscv64"; }
if detect_arch >/dev/null 2>&1; then
  fail "unsupported arch should return non-zero"
else
  ok "unsupported arch returns non-zero"
fi
unset -f uname

echo "asset_name"
check "builds the release asset name" \
  "$(asset_name v0.1.0 x86_64)" \
  "wtfsnip-v0.1.0-x86_64-unknown-linux-gnu.tar.gz"

echo "verify_checksum"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
echo "payload" > "$tmp/pkg.tar.gz"
(cd "$tmp" && sha256sum pkg.tar.gz > SHA256SUMS)
if verify_checksum "$tmp/pkg.tar.gz" "$tmp/SHA256SUMS"; then
  ok "accepts a matching checksum"
else
  fail "accepts a matching checksum"
fi
echo "tampered" > "$tmp/pkg.tar.gz"
if verify_checksum "$tmp/pkg.tar.gz" "$tmp/SHA256SUMS"; then
  fail "rejects a tampered file"
else
  ok "rejects a tampered file"
fi
echo "abc123  other-file.tar.gz" > "$tmp/SHA256SUMS"
if verify_checksum "$tmp/pkg.tar.gz" "$tmp/SHA256SUMS"; then
  fail "rejects a file absent from SHA256SUMS"
else
  ok "rejects a file absent from SHA256SUMS"
fi

echo "install_binary"
echo "#!/bin/sh" > "$tmp/wtfsnip"
mkdir -p "$tmp/bin"
if install_binary "$tmp/wtfsnip" "$tmp/bin" && [ -x "$tmp/bin/wtfsnip" ]; then
  ok "installs an executable into the target dir"
else
  fail "installs an executable into the target dir"
fi
echo "#!/bin/sh" > "$tmp/wtfsnip"
mkdir -p "$tmp/ro"
chmod 500 "$tmp/ro"
if install_binary "$tmp/wtfsnip" "$tmp/ro/sub" 2>/dev/null; then
  fail "fails on an unwritable target dir"
else
  ok "fails on an unwritable target dir"
fi
chmod 700 "$tmp/ro"

echo
if [ "$failures" -eq 0 ]; then
  echo "all tests passed"
else
  echo "$failures test(s) failed"
  exit 1
fi
