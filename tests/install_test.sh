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

echo "hypr_bind"
hyprctl() { :; }   # stub: never reload a real compositor from tests
hypr="$tmp/hypr"
mkdir -p "$hypr"
printf 'source = ~/.config/hypr/bindings.conf\n' > "$hypr/hyprland.conf"

if hypr_bind "$hypr" && [ -f "$hypr/wtfsnip.conf" ]; then
  ok "writes the snippet file"
else
  fail "writes the snippet file"
fi

if grep -q '^unbind = , PRINT$' "$hypr/wtfsnip.conf" &&
   grep -q '^bindd = , PRINT, Screenshot region (wtfsnip), exec, wtfsnip$' "$hypr/wtfsnip.conf"; then
  ok "snippet unbinds PRINT before binding it"
else
  fail "snippet unbinds PRINT before binding it"
fi

check "appends exactly one source line" \
  "$(grep -c 'wtfsnip\.conf' "$hypr/hyprland.conf")" "1"

if ls "$hypr"/hyprland.conf.wtfsnip.bak.* >/dev/null 2>&1; then
  ok "backs up hyprland.conf"
else
  fail "backs up hyprland.conf"
fi

hypr_bind "$hypr"
check "is idempotent on a second run" \
  "$(grep -c 'wtfsnip\.conf' "$hypr/hyprland.conf")" "1"

mkdir -p "$tmp/nohypr"
if hypr_bind "$tmp/nohypr" 2>/dev/null; then
  fail "fails when hyprland.conf is missing"
else
  ok "fails when hyprland.conf is missing"
fi

hypr2="$tmp/hypr2"
mkdir -p "$hypr2"
printf 'source = ~/.config/hypr/bindings.conf\n' > "$hypr2/hyprland.conf"
mkdir -p "$hypr2/wtfsnip.conf"   # pre-create as a directory so the snippet write fails
if hypr_bind "$hypr2" 2>/dev/null; then
  fail "fails when the snippet path cannot be written"
else
  ok "fails when the snippet path cannot be written"
fi
check "appends nothing to hyprland.conf when the snippet write fails" \
  "$(grep -c 'wtfsnip\.conf' "$hypr2/hyprland.conf")" "0"

hypr3="$tmp/hypr3"
mkdir -p "$hypr3"
printf '# I used to use wtfsnip.conf here\nsource = ~/.config/hypr/bindings.conf\n' > "$hypr3/hyprland.conf"
if hypr_bind "$hypr3" && [ -f "$hypr3/wtfsnip.conf" ]; then
  ok "still binds when hyprland.conf has an unrelated wtfsnip.conf mention"
else
  fail "still binds when hyprland.conf has an unrelated wtfsnip.conf mention"
fi
check "appends exactly one real source line despite the unrelated mention" \
  "$(grep -cE '^[[:space:]]*source[[:space:]]*=[[:space:]]*~/\.config/hypr/wtfsnip\.conf[[:space:]]*$' "$hypr3/hyprland.conf")" "1"

unset -f hyprctl

echo
if [ "$failures" -eq 0 ]; then
  echo "all tests passed"
else
  echo "$failures test(s) failed"
  exit 1
fi
