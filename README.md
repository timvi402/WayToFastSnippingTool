# wtfsnip

A snappy region-screenshot tool for **Wayland and X11**, styled after the
[illogical-impulse](https://github.com/end-4/dots-hyprland) (ii) region selector
— minus the shape toggle. Rectangle selection only.

Freezes the screen, shows a fullscreen overlay (dimmed frozen frame + hairline
selection border with corner brackets + a rounded `W × H` chip), lets you pick a
rectangle with the mouse or keyboard, then crops the region and copies it to the
clipboard as PNG. On Wayland it uses `wlr-screencopy` + `wlr-layer-shell`; on
X11 it uses root-window capture + an override-redirect overlay + MIT-SHM. The
backend is chosen at runtime from `WAYLAND_DISPLAY` / `DISPLAY`.

Built directly on `wayland-client` / `smithay-client-toolkit` and pure-Rust
`x11rb` with `tiny-skia` for drawing — no GTK/Qt, no libX11/libxcb, single
self-contained binary, fast cold start.

## Features

- **Frozen backdrop** — captures each output up front so the selection is stable.
  Each overlay is raised as soon as its own capture lands, so a slow output
  doesn't hold up the rest.
- **Incremental repaint** — each frame repairs only what moved (this frame's
  chrome, last frame's chrome, and wherever the bright/dim split shifted) and
  damages just those rects, instead of recompositing the whole screen. At 4K
  that's ~0.14 ms per drag frame against ~45 ms for a full recomposite; see
  `cargo test --release render::tests::bench`.
- **Mouse**: click-drag a rectangle; release to copy. Right-click cancels.
- **Window targeting** (Hyprland): hover a window to highlight it (border + label),
  then click without dragging to grab that window's bounds. Or press **Tab** to
  pick a window from the keyboard — it highlights each window in turn (Shift+Tab
  cycles backwards); **Enter** grabs the highlighted one. Uses `hyprctl -j`;
  gracefully disabled on other compositors.
- **Keyboard**:
  - Arrows **move** the box (hold two for diagonal). First press spawns a
    centered box.
  - **Shift** + arrows **resize** (moves the bottom-right corner; hold two
    for diagonal resize).
  - **Ctrl** = fine 1px steps, **Alt** = 5× faster. Combine e.g.
    **Shift** + **Alt** + Right + Down to resize diagonally in big steps.
  - **Tab** / **Shift+Tab** cycle through targetable windows; **Enter** grabs the
    highlighted one.
  - **Enter** confirms & copies, **Esc** cancels.
- **Themed** — reads `~/.local/state/quickshell/user/generated/colors.json`, so
  the border, window-outline and chip colors follow your current
  omarchy/material theme (falls back to a sensible dark palette).
- **Fractional-scale aware** — selection is in logical pixels; the crop is taken
  from the full-resolution captured frame.
- Multi-monitor: every output gets an overlay; the selection lives on the output
  you interact with.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/timvi402/wtfsnip/main/install.sh | sh
```

Downloads the latest release binary, **verifies it against the published
`SHA256SUMS`**, and installs it to `~/.local/bin`. No root, and it never edits
your `PATH`.

To also bind it to PrtSc (Hyprland only — writes `~/.config/hypr/wtfsnip.conf`
and sources it from `hyprland.conf`, backing that file up first):

```sh
curl -fsSL https://raw.githubusercontent.com/timvi402/wtfsnip/main/install.sh | WTFSNIP_BIND=1 sh
```

| Variable | Default | Effect |
| --- | --- | --- |
| `WTFSNIP_VERSION` | latest release | Install a specific tag, e.g. `v0.1.0`. |
| `WTFSNIP_INSTALL_DIR` | `~/.local/bin` | Where the binary goes. |
| `WTFSNIP_BIND` | unset | `1` binds PrtSc on Hyprland. |

Each release carries a fully static `x86_64` binary — no runtime dependencies at
all, not even libxkbcommon — so it runs on any glibc or musl distro. On any
other architecture the script falls back to `cargo install`, which builds the
latest `main` into `~/.cargo/bin` and ignores the variables above.

To uninstall: `rm ~/.local/bin/wtfsnip`. If you used `WTFSNIP_BIND=1`, also
remove `~/.config/hypr/wtfsnip.conf` and its `source =` line; the timestamped
backup left at `~/.config/hypr/hyprland.conf.wtfsnip.bak.<timestamp>` is safe to
delete once you are happy with your config.

<details>
<summary>Installing manually instead</summary>

```sh
curl -fsSLO https://github.com/timvi402/wtfsnip/releases/latest/download/wtfsnip-x86_64-linux-musl
install -Dm755 wtfsnip-x86_64-linux-musl ~/.local/bin/wtfsnip
```

`SHA256SUMS` is published alongside it — verify against it before running the
binary.

</details>

## Build

```sh
cargo build --release
# binary at target/release/wtfsnip
```

The only system build dependency is **libxkbcommon** (`libxkbcommon-dev` /
`libxkbcommon-devel` / `libxkbcommon`), plus a C toolchain to link it.
`wayland-backend` uses its pure-Rust client, so libwayland is *not* needed —
the resulting binary links only libxkbcommon, libc, libm and libgcc.

## Usage

```sh
wtfsnip
```

The result lands on the clipboard as `image/png` (via `wl-copy`). Paste it
anywhere, or pipe it to a file:

```sh
wl-paste --type image/png > shot.png
```

By default it **also** saves each shot to `~/Pictures/Screenshots` as
`wtfsnip_<timestamp>.png` (the directory is created if missing).

### Configuration

Optional, at `$XDG_CONFIG_HOME/wtfsnip/config.json` (i.e.
`~/.config/wtfsnip/config.json`). Every field is optional:

```json
{
  "save": true,
  "save_dir": "~/Pictures/Screenshots"
}
```

- **`save_dir`** — where auto-saved screenshots go. `~` and `$HOME` are expanded.
- **`save`** — set to `false` to disable auto-save and keep clipboard-only.

### Bind it

Hyprland, to put it on PrtSc. The `unbind` matters if something already owns
PRINT — omarchy binds it by default:

```
unbind = , PRINT
bindd = , PRINT, Screenshot region (wtfsnip), exec, wtfsnip
```

This is exactly what `WTFSNIP_BIND=1` writes for you.

## Requirements

- **Wayland**: a `wlr-layer-shell` + `wlr-screencopy` compositor (Hyprland,
  sway, river, …). **X11**: any server with the MIT-SHM extension (universal).
- A clipboard helper on `PATH`: `wl-copy` (wl-clipboard) on Wayland, or `xclip`
  / `xsel` on X11 — whichever is present is used. Without one, the crop is still
  saved to disk, just not copied.
- A font for the dimension label (tries Rubik, then Liberation Sans / DejaVu).

## Architecture

The display server is confined to one module. `render.rs`, `selection.rs`,
`theme.rs` and `config.rs` contain no windowing types at all, and `app.rs` — the
whole selector state machine — talks only to a normalised event stream:

```
main.rs        picks a backend from the environment, runs the loop
app.rs         selection, targeting, repaint bookkeeping, crop/copy   (no protocol types)
render.rs      tiny-skia compositing + damage accounting              (no protocol types)
platform/
  mod.rs       Backend trait, Output, Event
  wayland.rs   wlr-screencopy + wlr-layer-shell + wl_shm
  x11.rs       root GetImage + override-redirect overlay + MIT-SHM
```

`Backend` is pull-based: a backend buffers its native events and drains them on
`poll`, which keeps callback-driven toolkits (SCTK dispatches into handler
traits) on their own side of the boundary. `App`'s methods are generic over the
backend, so the usual path is statically dispatched.

The X11 backend reports a single output covering the whole root window, so a
selection there may span monitors (the Wayland side confines each selection to
one output). Window targeting uses `hyprctl` on Wayland and EWMH
`_NET_CLIENT_LIST_STACKING` on X11; both are best-effort and degrade to "no
targeting" when unavailable.

## Continuous integration

Two workflows, both driving the scripts in `.github/scripts/`, so anything CI
does is reproducible locally:

- **`test.yml`** — on push to `main`. Runs the suite on Ubuntu, Debian, Fedora,
  Arch and Alpine (musl), plus `clippy -D warnings`, an X11 end-to-end smoke
  test under Xvfb, and a dry run of the release build. Reproduce a matrix leg:

  ```sh
  docker run --rm -v "$PWD:/src:ro" -w /src fedora:latest ./.github/scripts/ci-test.sh
  ```

  The X11 backend can't be reached by unit tests (it needs a live server), so
  `x11-smoke.sh` drives a real drag, a keyboard selection and a cancel against a
  headless Xvfb and checks the resulting crops.

- **`release.yml`** — when a GitHub release is published. Builds the static musl
  binary, refuses to ship it if it picked up any runtime dependency, checks it
  starts on glibc, then attaches the tarball, the bare binary and `SHA256SUMS`.

  ```sh
  mkdir -p /tmp/dist
  docker run --rm -v "$PWD:/src:ro" -v /tmp/dist:/out -w /src \
    alpine:3.23 ./.github/scripts/build-release.sh
  ```

`cargo fmt` is deliberately *not* enforced — parts of this codebase are laid out
by hand (the band tables in `render.rs`, for one) in ways rustfmt would undo.

## Dependencies

`smithay-client-toolkit`, `wayland-client`, `wayland-protocols-wlr`, `tiny-skia`,
`fontdue`, `memmap2`, `serde`/`serde_json`.

## Not (yet) implemented

- Save-to-file / annotate / OCR hand-off (clipboard only for now).
- Cross-monitor drag (each selection is confined to one output).
