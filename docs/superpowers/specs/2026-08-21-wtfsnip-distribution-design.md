# wtfsnip distribution: build pipeline + install script

**Date:** 2026-08-21
**Status:** Approved, pending implementation
**Repo:** https://github.com/timvi402/wtfsnip (public)

## Context

`wtfsnip` is a Linux/Wayland-only Rust binary with no distribution story. The
README tells users to clone and run `cargo build --release`. We want a tagged
release pipeline and a `curl | sh` installer so people can install it without a
Rust toolchain.

Three properties of the binary drive the design:

- **Not self-contained.** It dynamically links `libxkbcommon.so.0` (pulled in by
  `smithay-client-toolkit` via pkg-config) alongside glibc.
- **Built on Arch, it demands GLIBC_2.43.** `objdump -T target/release/wtfsnip`
  confirms it. A binary built on the maintainer's machine fails to start on
  Ubuntu 24.04 or Fedora 40, so the build baseline must be pinned to an older
  glibc.
- **Shells out at runtime** to `wl-copy` (required) and `hyprctl` (optional,
  for window targeting).

## Goals

1. `git push --tags` produces a GitHub Release with binaries for x86_64 and
   aarch64, plus checksums.
2. `curl -fsSL <url> | sh` installs the correct binary, verified, with no root
   and no interactive prompts.
3. Push and PR runs catch formatting, lint, test, and shell-script regressions.
4. Optionally bind PrtSc to `wtfsnip` on Hyprland, without corrupting anyone's
   config.

## Non-goals

- AUR and crates.io publishing. Deliberately deferred; both can be layered on
  top of GitHub Releases later without reworking anything here.
- macOS/Windows. The tool is Wayland-only.
- Automated version bumping or changelog generation. Versions are bumped by
  hand in `Cargo.toml`.
- musl / fully static builds. See "Decisions" below.

## Decisions

| Decision | Choice | Rationale |
|---|---|---|
| Install source | Prebuilt binary, source fallback | Fast install with no toolchain; `cargo install --git` covers unsupported arches. |
| Portability floor | glibc 2.35 (`ubuntu-22.04`) | Covers Ubuntu 22.04+, Debian 12+, Fedora 36+, Arch, openSUSE TW — every distro new enough for a modern Wayland compositor. |
| Architectures | x86_64 + aarch64, native runners | The repo is public, so `ubuntu-22.04-arm` runners are free. Native builds avoid a cross toolchain for the libxkbcommon C dependency. |
| Static musl | Rejected | Would require vendoring and static-linking libxkbcommon; meaningful CI complexity and a known source of subtle xkb/locale bugs, for users who mostly do not exist. |
| Channels | GitHub Releases only | One artifact store, nothing to keep in sync. |
| Release trigger | Push a `v*` tag | Explicit and reversible up to the point of publication. |
| Install dir | `$HOME/.local/bin`, no sudo | An installer piped to a shell should never need root. |
| Release action | `gh` CLI, not a third-party action | Minimises supply-chain surface for a tool people install via `curl \| sh`. |
| PrtSc binding | Opt-in, own file, `source` at end of `hyprland.conf` | See section 6. |

## Deliverables

| File | Status | Purpose |
|---|---|---|
| `.github/workflows/ci.yml` | new | fmt, clippy, test, shellcheck on push/PR |
| `.github/workflows/release.yml` | new | tag → build both arches → publish release |
| `install.sh` | new | the `curl \| sh` endpoint |
| `LICENSE` | new | MIT — `Cargo.toml` claims MIT but no file exists, and GitHub reports the repo as unlicensed |
| `README.md` | edit | install one-liner replaces the "Build" section |

No *functional* changes to `src/`. Enforcing the lint gates does require
mechanical ones: `cargo fmt` currently reports 27 diffs, and clippy reports
two warnings (`too_many_arguments` at `src/render.rs:52`,
`field_reassign_with_default` at `src/main.rs:282`). These are landed as their
own commits, separate from the pipeline work, so the reformat is easy to revert
or drop independently.

## 1. CI workflow

Triggers on push to `main` and on pull requests.

**Job `check`** (`ubuntu-22.04`):
1. `actions/checkout`
2. `sudo apt-get update && sudo apt-get install -y libxkbcommon-dev pkg-config`
3. `Swatinem/rust-cache` for the cargo registry and `target/`
4. `cargo fmt --check`
5. `cargo clippy --all-targets -- -D warnings`
6. `cargo test`

**Job `shellcheck`** (`ubuntu-22.04`): `shellcheck install.sh`. The script runs
on other people's machines, so it is linted like source code.

`cargo fmt` and `cargo clippy` are to be run locally *before* writing this
workflow. If the existing code has warnings, they get fixed or the specific lint
gets an explicit `#[allow]` with a reason — the gate is not loosened to `-W` to
make CI pass.

## 2. Release workflow

Triggers on `push: tags: ['v*']`, with `permissions: contents: write`.

**Job `verify`** — extracts the version from `Cargo.toml` and compares it to the
tag with the leading `v` stripped. Mismatch fails the whole run before anything
is built, so a tag can never ship a differently-versioned binary.

**Job `build`** — matrix over:

| target | runner |
|---|---|
| `x86_64-unknown-linux-gnu` | `ubuntu-22.04` |
| `aarch64-unknown-linux-gnu` | `ubuntu-22.04-arm` |

Steps: install `libxkbcommon-dev` + `pkg-config`, `cargo build --release`
(the release profile already strips), then package

```
wtfsnip-<tag>-<target>.tar.gz   # contains: wtfsnip, README.md, LICENSE
```

and emit a `.sha256` next to it. Both are uploaded as workflow artifacts.

**Job `release`** — downloads the artifacts, concatenates the per-target sums
into a single `SHA256SUMS`, and publishes with
`gh release create "$TAG" --generate-notes` plus the three assets.

Third-party actions are limited to `actions/checkout`,
`actions/upload-artifact`, `actions/download-artifact`, and
`Swatinem/rust-cache`, each pinned to a major version tag.

## 3. install.sh

Published one-liner:

```sh
curl -fsSL https://raw.githubusercontent.com/timvi402/wtfsnip/main/install.sh | sh
```

### Structural requirements

- **POSIX `sh`**, no bashisms. `set -eu`.
- **Whole body inside `main() { … }`, called on the final line.** A `curl | sh`
  pipeline executes whatever bytes arrive; if the connection drops mid-transfer,
  a flat script runs its first half. Wrapping in a function means a truncated
  download defines an incomplete function and exits without running it.
- **Non-interactive.** stdin is the script itself, so no prompt can be read.
  Every decision is an environment variable with a default.

### Environment variables

| Variable | Default | Effect |
|---|---|---|
| `WTFSNIP_VERSION` | latest release | Install a specific tag. |
| `WTFSNIP_INSTALL_DIR` | `$HOME/.local/bin` | Where the binary lands. |
| `WTFSNIP_BIND` | unset | If `1`, configure the PrtSc binding (section 4). |

Passed as `curl -fsSL <url> | WTFSNIP_BIND=1 sh`.

### Sequence

1. **Platform check.** `uname -s` must be `Linux`; otherwise exit with a message.
2. **Arch detection.** `uname -m`: `x86_64|amd64` → `x86_64`,
   `aarch64|arm64` → `aarch64`. Anything else → source fallback (step 8).
3. **Version resolution.** `WTFSNIP_VERSION`, else the `tag_name` from
   `https://api.github.com/repos/timvi402/wtfsnip/releases/latest`.
4. **Download.** `mktemp -d` with an `EXIT` trap that removes it. Fetch the
   tarball and `SHA256SUMS` with `curl -fsSL` (fall back to `wget -qO` if curl
   is absent).
5. **Verify.** `sha256sum -c` against the entry for the downloaded file
   (`shasum -a 256 -c` as fallback). **A mismatch aborts without installing** —
   this is the one failure that must never degrade into a warning.
6. **Install.** `mkdir -p "$dir"`, extract into the temp dir, `chmod 755`, then
   `mv` onto the final path — a rename over the old binary, so a running
   instance is not corrupted mid-write.
7. **Post-install checks**, all *warnings*, never failures — someone may be
   installing over SSH or before a reboot:
   - install dir not on `PATH` → print the exact `export PATH=…` line
   - `wl-copy` missing → note that clipboard copy will fail
   - `libxkbcommon.so.0` not resolvable → note the package name
   - `WAYLAND_DISPLAY` unset → note that it needs a Wayland session
8. **Source fallback.** Unsupported arch, or no matching asset: if `cargo`
   exists, run `cargo install --git https://github.com/timvi402/wtfsnip`;
   otherwise exit with instructions for installing Rust.
9. **Summary.** Print the installed path and version, and the Hyprland `bindd`
   snippet (or perform the binding, if `WTFSNIP_BIND=1`).

### Failure handling

| Condition | Behaviour |
|---|---|
| Non-Linux, unsupported arch, no cargo | Exit non-zero, explain |
| Checksum mismatch | Exit non-zero, **do not install**, keep nothing |
| Install dir not writable | Exit non-zero, suggest `WTFSNIP_INSTALL_DIR` |
| GitHub API unreachable / rate-limited | Exit non-zero, suggest `WTFSNIP_VERSION` |
| Missing `wl-copy` / libxkbcommon / Wayland | Warn, still install |

No path in the script uses `sudo`, and none modifies `PATH`.

## 4. PrtSc binding (opt-in)

**Default: print, do not write.** The installer detects the compositor and
prints a paste-ready snippet.

With `WTFSNIP_BIND=1` **and** Hyprland detected, it writes a file it fully owns:

```conf
# ~/.config/hypr/wtfsnip.conf — managed by the wtfsnip installer.
# To remove: delete this file and the matching `source =` line in hyprland.conf.
unbind = , PRINT
bindd = , PRINT, Screenshot region (wtfsnip), exec, wtfsnip
```

and appends exactly one line to the **end** of `~/.config/hypr/hyprland.conf`:

```conf
source = ~/.config/hypr/wtfsnip.conf
```

### Why this shape

Omarchy already binds PRINT — `o.bind("PRINT", "Screenshot",
"omarchy-capture-screenshot")` in
`~/.local/share/omarchy/default/hypr/bindings/utilities.lua`. Appending a bare
`bindd` would create a duplicate whose winner depends on source order. Omarchy
is also mid-migration from `.conf` to `.lua`, so "edit the user's bindings file"
has no single correct target.

Placing our own file's `source` at the end of `hyprland.conf` sidesteps both
problems: Hyprland's last binding wins, `hyprland.conf` remains the root config
in vanilla Hyprland and in both omarchy eras, and `unbind` cleanly displaces the
existing binding rather than racing it. One code path, no parsing of anyone's
config.

### Guard rails

- Opt-in only; never runs without `WTFSNIP_BIND=1`.
- Timestamped backup of `hyprland.conf` before the append.
- Idempotent: skips if the `source` line is already present.
- Exits with instructions if `~/.config/hypr/hyprland.conf` does not exist.
- `hyprctl reload` afterwards so the binding takes effect immediately.
- Non-Hyprland compositors get printed instructions even with `WTFSNIP_BIND=1`.

This overrides omarchy's PRINT → screenshot menu, which is the point. On the
maintainer's own machine the flag is redundant: `~/.config/hypr/bindings.conf`
already performs the same unbind/bind.

## Testing

| What | How |
|---|---|
| Script syntax | `shellcheck install.sh` in CI |
| Rust build/lint/test | `ci.yml` on every push and PR |
| Real install, clean distro | `docker run --rm ubuntu:22.04` running the published one-liner — proves the glibc floor and the download/verify path |
| Local install | Run the script on the dev machine; confirm the binary lands in `~/.local/bin` and reports its version |
| Corruption path | Point the script at a deliberately wrong checksum; confirm it aborts and installs nothing |
| Binding path | `WTFSNIP_BIND=1` in a scratch `HOME` with a synthetic `hyprland.conf`; confirm the file is written, the source line appended once, and a second run is a no-op |

## Rollout

1. Land all five files on a branch and merge to `main` — no release yet.
2. `install.sh` is only reachable from `main`, so it must be merged before the
   one-liner works.
3. **Cutting `v0.1.0` is a separate, explicitly authorised step.** Publishing a
   release is public and awkward to undo; the maintainer runs the tag push, or
   says so explicitly, before it happens.
4. Verify with the container test, then update the README one-liner if anything
   changed.

## Open items

- `Cargo.toml` has no `repository`/`homepage` metadata. Worth adding while we
  are here; not required by anything in this design.
