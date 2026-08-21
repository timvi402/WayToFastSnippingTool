#!/bin/sh
# Unit tests for install.sh. Sources the script as a library and exercises
# every function that does not require network access.
set -u

# `unset CDPATH` on its own line rather than a `CDPATH= cd` prefix, so the cd
# below stays a plain command shellcheck can read.
unset CDPATH
script_dir=$(cd -- "$(dirname -- "$0")/.." && pwd)
failures=0

ok()   { printf '  ok   %s\n' "$1"; }
fail() { printf '  FAIL %s\n' "$1"; failures=$((failures + 1)); }

check() { # $1 = description, $2 = actual, $3 = expected
  if [ "$2" = "$3" ]; then ok "$1"; else
    fail "$1 (got '$2', want '$3')"
  fi
}

# install.sh's path is resolved at runtime; shellcheck can't statically follow
# it without -x, and the lint gate does not pass -x.
# shellcheck source=../install.sh
# shellcheck disable=SC1091
WTFSNIP_LIB_ONLY=1 . "$script_dir/install.sh"
set +e   # install.sh sets -e; the suite must survive a failed assertion

echo "detect_arch"
# shellcheck disable=SC2317,SC2329  # invoked indirectly, via detect_arch
uname() { echo "x86_64"; }
check "x86_64 maps to x86_64" "$(detect_arch)" "x86_64"
# shellcheck disable=SC2317,SC2329  # invoked indirectly, via detect_arch
uname() { echo "amd64"; }
check "amd64 maps to x86_64" "$(detect_arch)" "x86_64"
# Only x86_64 has a prebuilt musl artifact upstream; everything else must fall
# through to the source path rather than fetching an asset that does not exist.
# shellcheck disable=SC2317,SC2329  # invoked indirectly, via detect_arch
uname() { echo "aarch64"; }
if detect_arch >/dev/null 2>&1; then
  fail "aarch64 has no prebuilt asset and should return non-zero"
else
  ok "aarch64 returns non-zero (no prebuilt asset)"
fi
# shellcheck disable=SC2317,SC2329  # invoked indirectly, via detect_arch
uname() { echo "riscv64"; }
if detect_arch >/dev/null 2>&1; then
  fail "unsupported arch should return non-zero"
else
  ok "unsupported arch returns non-zero"
fi
unset -f uname

echo "asset_name"
check "names the bare static release binary" \
  "$(asset_name)" \
  "wtfsnip-x86_64-linux-musl"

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
verify_checksum "$tmp/pkg.tar.gz" "$tmp/SHA256SUMS"
check "reports a real mismatch as status 1" "$?" "1"
echo "abc123  other-file.tar.gz" > "$tmp/SHA256SUMS"
if verify_checksum "$tmp/pkg.tar.gz" "$tmp/SHA256SUMS"; then
  fail "rejects a file absent from SHA256SUMS"
else
  ok "rejects a file absent from SHA256SUMS"
fi

# A missing hash tool must be distinguishable from tampering, so the installer
# can say "install coreutils" instead of "CHECKSUM MISMATCH". The `have`
# override lives in a subshell so the real one survives.
(cd "$tmp" && sha256sum pkg.tar.gz > SHA256SUMS)
# shellcheck disable=SC2317,SC2329  # invoked indirectly, via verify_checksum
( have() { return 1; }; verify_checksum "$tmp/pkg.tar.gz" "$tmp/SHA256SUMS" )
check "reports a missing hash tool as status 2" "$?" "2"
if verify_checksum "$tmp/pkg.tar.gz" "$tmp/SHA256SUMS"; then
  ok "the have override did not leak out of the subshell"
else
  fail "the have override did not leak out of the subshell"
fi

echo "install_binary"
echo "#!/bin/sh" > "$tmp/wtfsnip"
mkdir -p "$tmp/bin"
if install_binary "$tmp/wtfsnip" "$tmp/bin" && [ -x "$tmp/bin/wtfsnip" ]; then
  ok "installs an executable into the target dir"
else
  fail "installs an executable into the target dir"
fi
check "leaves no temp file behind after a successful install" \
  "$(find "$tmp/bin" -maxdepth 1 -name '.wtfsnip.*' | wc -l | tr -d ' ')" "0"
echo "#!/bin/sh" > "$tmp/wtfsnip"
mkdir -p "$tmp/ro"
chmod 500 "$tmp/ro"
if install_binary "$tmp/wtfsnip" "$tmp/ro/sub" 2>/dev/null; then
  fail "fails on an unwritable target dir"
else
  ok "fails on an unwritable target dir"
fi
chmod 700 "$tmp/ro"

# The copy lands in the target dir first, so a failed rename (full disk) must
# still clean up after itself and write nothing to the destination name. The
# mv override lives in a subshell so the real one survives.
mkdir -p "$tmp/mvfail"
# shellcheck disable=SC2317,SC2329  # invoked indirectly, via install_binary
( mv() { return 1; }; install_binary "$tmp/wtfsnip" "$tmp/mvfail" 2>/dev/null )
check "reports failure when the rename fails" "$?" "1"
check "leaves no temp file behind when the rename fails" \
  "$(find "$tmp/mvfail" -maxdepth 1 -name '.wtfsnip.*' | wc -l | tr -d ' ')" "0"
if [ -e "$tmp/mvfail/wtfsnip" ]; then
  fail "writes nothing to the destination when the rename fails"
else
  ok "writes nothing to the destination when the rename fails"
fi

echo "is_hyprland"
mkdir -p "$tmp/home"
if ( export HYPRLAND_INSTANCE_SIGNATURE=abc123_0; is_hyprland ); then
  ok "detects Hyprland from HYPRLAND_INSTANCE_SIGNATURE"
else
  fail "detects Hyprland from HYPRLAND_INSTANCE_SIGNATURE"
fi
if ( HOME="$tmp/home"; unset HYPRLAND_INSTANCE_SIGNATURE; is_hyprland ); then
  fail "reports no Hyprland when neither signal is present"
else
  ok "reports no Hyprland when neither signal is present"
fi
mkdir -p "$tmp/home/.config/hypr"
: > "$tmp/home/.config/hypr/hyprland.conf"
if ( HOME="$tmp/home"; unset HYPRLAND_INSTANCE_SIGNATURE; is_hyprland ); then
  ok "detects Hyprland from a hyprland.conf under HOME"
else
  fail "detects Hyprland from a hyprland.conf under HOME"
fi

echo "hypr_bind"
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

echo
if [ "$failures" -eq 0 ]; then
  echo "all tests passed"
else
  echo "$failures test(s) failed"
  exit 1
fi
