#!/usr/bin/env bash
# Drive the X11 backend end to end against a headless Xvfb server: freeze,
# overlay, grab, MIT-SHM present, crop, copy and save. Assumes the crate is
# already built (release) and the X test tools are installed — the `x11` CI job
# handles both. Reproduce locally:
#
#   sudo apt-get install -y xvfb x11-apps x11-xserver-utils xdotool \
#     imagemagick fonts-dejavu-core openbox libxkbcommon-dev
#   cargo build --release
#   ./.github/scripts/x11-smoke.sh
set -eu

BIN="${BIN:-target/release/wtfsnip}"
[ -x "$BIN" ] || { echo "x11-smoke: $BIN not built" >&2; exit 1; }
BIN="$(readlink -f "$BIN")"

export DISPLAY=:99
Xvfb :99 -screen 0 1280x800x24 +extension MIT-SHM >/tmp/xvfb.log 2>&1 &
XVFB=$!
cleanup() { kill "$XVFB" 2>/dev/null || true; }
trap cleanup EXIT
sleep 2

# A window manager so EWMH targeting has a populated client list, plus a couple
# of windows and a known backdrop to freeze.
openbox >/tmp/openbox.log 2>&1 &
sleep 1
xsetroot -solid '#204060'
xclock -geometry 300x200+100+120 >/dev/null 2>&1 &
xclock -geometry 260x180+700+400 >/dev/null 2>&1 &
sleep 2

# Stub clipboard tool so confirm() has a sink; record what it received.
mkdir -p /tmp/bin
cat >/tmp/bin/wl-copy <<'EOF'
#!/bin/sh
cat >/tmp/clip.png
EOF
chmod +x /tmp/bin/wl-copy
export PATH="/tmp/bin:$PATH"
export XDG_CONFIG_HOME=/tmp/cfg   # no user config; auto-save stays on

fail() { echo "x11-smoke: FAIL: $1" >&2; exit 1; }

# --- 1: mouse drag selects an area, releases, copies + saves ---------------
rm -f /tmp/clip.png
(
  sleep 1.5
  xdotool mousemove 200 200
  xdotool mousedown 1
  for x in 260 380 500 620 760; do xdotool mousemove "$x" $((x / 2 + 120)); sleep 0.1; done
  xdotool mouseup 1
  sleep 0.5
) &
timeout 20 "$BIN" >/tmp/wtf1.log 2>&1 || fail "drag run exited non-zero ($(cat /tmp/wtf1.log))"
wait 2>/dev/null || true
[ -f /tmp/clip.png ] || fail "drag selection copied nothing"
size=$(identify -format '%wx%h' /tmp/clip.png 2>/dev/null || echo "?")
echo "drag selection -> $size PNG copied and saved"
[ "$size" = "560x300" ] || fail "expected a 560x300 crop, got $size"

# --- 2: keyboard selection (centered box, resize, Enter) -------------------
rm -f /tmp/clip.png
(
  sleep 1.5
  xdotool key Right                     # spawn the centered box
  for _ in 1 2 3 4 5; do xdotool key shift+Right shift+Down; done
  xdotool key Return
  sleep 0.5
) &
timeout 20 "$BIN" >/tmp/wtf2.log 2>&1 || fail "keyboard run exited non-zero ($(cat /tmp/wtf2.log))"
wait 2>/dev/null || true
[ -f /tmp/clip.png ] || fail "keyboard selection copied nothing"
echo "keyboard selection -> $(identify -format '%wx%h' /tmp/clip.png) PNG copied"

# --- 3: Esc cancels without copying ----------------------------------------
rm -f /tmp/clip.png
( sleep 1.5; xdotool key Escape; ) &
timeout 20 "$BIN" >/tmp/wtf3.log 2>&1 || fail "cancel run exited non-zero ($(cat /tmp/wtf3.log))"
wait 2>/dev/null || true
[ -f /tmp/clip.png ] && fail "Esc still copied something"
echo "Esc cancelled cleanly, nothing copied"

echo "x11-smoke: all checks passed"
