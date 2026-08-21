# wtfsnip Distribution Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship `wtfsnip` via tagged GitHub Releases and a checksum-verifying `curl | sh` installer, with CI gating every push.

**Architecture:** Two GitHub Actions workflows (`ci.yml` gates fmt/clippy/test/shellcheck; `release.yml` turns a `v*` tag into a two-architecture release) plus a single POSIX `install.sh` that downloads, verifies, and installs the matching binary. `install.sh` is written as a library of small functions with `main` called on the final line, so a truncated `curl` cannot execute a partial script and a test harness can source it and unit-test the risky parts offline.

**Tech Stack:** Rust 1.94 / cargo, GitHub Actions (`ubuntu-22.04` and `ubuntu-22.04-arm` runners), POSIX `sh`, `gh` CLI, `shellcheck`.

**Spec:** `docs/superpowers/specs/2026-08-21-wtfsnip-distribution-design.md`

## Global Constraints

Every task's requirements implicitly include these. Values are verbatim from the spec.

- **Repo:** `timvi402/wtfsnip` (public). Default branch `main`. Work happens on branch `distribution`.
- **Targets:** `x86_64-unknown-linux-gnu` on `ubuntu-22.04`; `aarch64-unknown-linux-gnu` on `ubuntu-22.04-arm`. No other platforms.
- **glibc floor:** 2.35. Never build release artifacts on a newer base image.
- **Asset naming:** `wtfsnip-<tag>-<target>.tar.gz` where `<tag>` keeps its leading `v` (e.g. `wtfsnip-v0.1.0-x86_64-unknown-linux-gnu.tar.gz`). Checksums in a single `SHA256SUMS`.
- **`install.sh` is POSIX `sh`.** No bashisms: no `[[`, no arrays, no `local`, no `$'…'`, no `source`. Starts with `set -eu`. Every statement lives inside a function; the final line is the only top-level call.
- **`install.sh` never runs `sudo` and never edits `PATH`.** Not writable → error with a fix, not escalation.
- **A checksum mismatch aborts and installs nothing.** This is the one failure that must never degrade to a warning.
- **Env vars:** `WTFSNIP_VERSION` (default: latest release), `WTFSNIP_INSTALL_DIR` (default: `$HOME/.local/bin`), `WTFSNIP_BIND` (unset; `1` enables the PrtSc binding). Plus `WTFSNIP_LIB_ONLY=1`, an internal flag that suppresses the final `main` call so tests can source the script.
- **Third-party actions** limited to `actions/checkout`, `actions/upload-artifact`, `actions/download-artifact`, `Swatinem/rust-cache`, each pinned to a major version tag. Releases are published with the `gh` CLI, not a release action.
- **Do not push a git tag.** Cutting `v0.1.0` is a separate step the maintainer authorises explicitly. No task in this plan pushes a tag.

---

### Task 1: Green the lint gates

CI will enforce `cargo fmt --check` and `clippy -D warnings`. The code currently fails both, so this is fixed before the gate exists. The reformat is committed on its own so it can be reverted independently of everything else.

**Files:**
- Modify: all of `src/` (mechanical reformat)
- Modify: `src/main.rs:282-283`
- Modify: `src/render.rs:52`

**Interfaces:**
- Consumes: nothing.
- Produces: a tree where `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` all exit 0. Task 3 depends on this.

- [ ] **Step 1: Confirm the gates currently fail**

```bash
cargo fmt --check; echo "fmt exit: $?"
cargo clippy --all-targets -- -D warnings; echo "clippy exit: $?"
```

Expected: both non-zero. fmt reports ~27 `Diff in …` blocks; clippy reports `too_many_arguments` and `field_reassign_with_default`.

- [ ] **Step 2: Reformat and commit alone**

```bash
cargo fmt
cargo test          # expect: all tests pass, formatting is not semantic
git add -u src/
git commit -m "style: cargo fmt"
```

- [ ] **Step 3: Fix `field_reassign_with_default`**

In `src/main.rs`, replace the two-line construct at 282-283:

```rust
let mut paint = PixmapPaint::default();
paint.quality = tiny_skia::FilterQuality::Bilinear;
```

with a struct literal:

```rust
let paint = PixmapPaint {
    quality: tiny_skia::FilterQuality::Bilinear,
    ..Default::default()
};
```

Note the dropped `mut` — if anything later mutates `paint`, keep `mut` and leave a comment saying why.

- [ ] **Step 4: Silence `too_many_arguments` with a stated reason**

`Renderer::render` takes 10 arguments against clippy's threshold of 7. Bundling them into a params struct is a real refactor of drawing code with no test coverage, and this plan is about distribution — so allow the lint locally rather than restructuring rendering. In `src/render.rs`, directly above `pub fn render(` at line 52:

```rust
// Render takes the full frame state as flat arguments deliberately: it is
// called from exactly one place and a params struct would only move the
// argument list, not shorten it.
#[allow(clippy::too_many_arguments)]
```

- [ ] **Step 5: Verify both gates pass**

```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

Expected: exit 0, and the test output shows the 6 existing tests in `render.rs`/`selection.rs` passing.

- [ ] **Step 6: Commit**

```bash
git add -u src/
git commit -m "fix: resolve clippy warnings ahead of CI gate"
```

---

### Task 2: LICENSE and crate metadata

`Cargo.toml` declares `license = "MIT"` but there is no LICENSE file, so GitHub reports the repo as unlicensed and the release tarballs would ship without terms.

**Files:**
- Create: `LICENSE`
- Modify: `Cargo.toml`

**Interfaces:**
- Consumes: nothing.
- Produces: a `LICENSE` file at the repo root. Task 4 copies it into every release tarball — that path must exist or packaging fails.

- [ ] **Step 1: Write the MIT license**

Create `LICENSE` with the standard MIT text, `Copyright (c) 2026 Timmy Forslilja`. Copyright holder must match the repo owner; confirm with the maintainer if unsure.

- [ ] **Step 2: Add repository metadata**

In `Cargo.toml`, inside `[package]`, after the `license` line:

```toml
repository = "https://github.com/timvi402/wtfsnip"
homepage = "https://github.com/timvi402/wtfsnip"
readme = "README.md"
keywords = ["wayland", "screenshot", "hyprland", "wlroots"]
categories = ["command-line-utilities"]
```

- [ ] **Step 3: Verify the manifest still parses**

```bash
cargo metadata --no-deps --format-version 1 >/dev/null && echo OK
```

Expected: `OK`. A malformed manifest fails here rather than in CI.

- [ ] **Step 4: Commit**

```bash
git add LICENSE Cargo.toml
git commit -m "chore: add MIT LICENSE file and crate metadata"
```

---

### Task 3: CI workflow (Rust gates)

**Files:**
- Create: `.github/workflows/ci.yml`

**Interfaces:**
- Consumes: the green gates from Task 1.
- Produces: a workflow file with a `check` job. Task 5 appends `shellcheck` and `install-script` jobs to this same file.

- [ ] **Step 1: Write the workflow**

Create `.github/workflows/ci.yml`:

```yaml
name: ci

on:
  push:
    branches: [main]
  pull_request:

jobs:
  check:
    runs-on: ubuntu-22.04
    steps:
      - uses: actions/checkout@v4
      - name: Install build dependencies
        run: sudo apt-get update && sudo apt-get install -y libxkbcommon-dev pkg-config
      - uses: Swatinem/rust-cache@v2
      - run: cargo fmt --check
      - run: cargo clippy --all-targets --locked -- -D warnings
      - run: cargo test --locked
```

`libxkbcommon-dev` is not optional: `smithay-client-toolkit` resolves it through pkg-config at build time, and the build fails without it.

- [ ] **Step 2: Verify the workflow is valid YAML**

```bash
python3 -c "import yaml,sys; yaml.safe_load(open('.github/workflows/ci.yml')); print('OK')"
```

Expected: `OK`.

- [ ] **Step 3: Reproduce the CI steps locally**

```bash
cargo fmt --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked
```

Expected: exit 0. If `--locked` errors about a stale lockfile, run `cargo update -p wtfsnip --precise 0.1.0` or regenerate `Cargo.lock` and commit it — CI uses `--locked` and will fail the same way.

- [ ] **Step 4: Commit**

```bash
git add .github/workflows/ci.yml
git commit -m "ci: add fmt, clippy, and test workflow"
```

---

### Task 4: Release workflow

**Files:**
- Create: `.github/workflows/release.yml`

**Interfaces:**
- Consumes: `LICENSE` from Task 2 (copied into each tarball).
- Produces: release assets named `wtfsnip-<tag>-<target>.tar.gz` plus `SHA256SUMS`, where each tarball contains a top-level directory of the same name holding `wtfsnip`, `README.md`, `LICENSE`. Task 5's `install.sh` depends on exactly this layout.

- [ ] **Step 1: Write the workflow**

Create `.github/workflows/release.yml`:

```yaml
name: release

on:
  push:
    tags: ['v*']

permissions:
  contents: write

jobs:
  verify:
    runs-on: ubuntu-22.04
    steps:
      - uses: actions/checkout@v4
      - name: Tag must match Cargo.toml version
        run: |
          tag="${GITHUB_REF_NAME#v}"
          crate=$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)".*/\1/')
          if [ "$tag" != "$crate" ]; then
            echo "tag $GITHUB_REF_NAME does not match Cargo.toml version $crate" >&2
            exit 1
          fi

  build:
    needs: verify
    strategy:
      fail-fast: false
      matrix:
        include:
          - target: x86_64-unknown-linux-gnu
            runner: ubuntu-22.04
          - target: aarch64-unknown-linux-gnu
            runner: ubuntu-22.04-arm
    runs-on: ${{ matrix.runner }}
    steps:
      - uses: actions/checkout@v4
      - name: Install build dependencies
        run: sudo apt-get update && sudo apt-get install -y libxkbcommon-dev pkg-config
      - uses: Swatinem/rust-cache@v2
      - run: cargo build --release --locked
      - name: Package
        run: |
          pkg="wtfsnip-${GITHUB_REF_NAME}-${{ matrix.target }}"
          mkdir -p "dist/$pkg"
          cp target/release/wtfsnip README.md LICENSE "dist/$pkg/"
          tar -C dist -czf "dist/$pkg.tar.gz" "$pkg"
          (cd dist && sha256sum "$pkg.tar.gz" > "$pkg.tar.gz.sha256")
      - uses: actions/upload-artifact@v4
        with:
          name: ${{ matrix.target }}
          path: |
            dist/*.tar.gz
            dist/*.sha256

  release:
    needs: build
    runs-on: ubuntu-22.04
    steps:
      - uses: actions/checkout@v4
      - uses: actions/download-artifact@v4
        with:
          path: artifacts
          merge-multiple: true
      - name: Assemble SHA256SUMS
        run: cat artifacts/*.sha256 > artifacts/SHA256SUMS
      - name: Publish release
        env:
          GH_TOKEN: ${{ github.token }}
        run: |
          gh release create "$GITHUB_REF_NAME" \
            --generate-notes \
            artifacts/*.tar.gz artifacts/SHA256SUMS
```

The release profile in `Cargo.toml` already sets `strip = true`, so no separate strip step is needed.

- [ ] **Step 2: Verify the workflow is valid YAML**

```bash
python3 -c "import yaml,sys; yaml.safe_load(open('.github/workflows/release.yml')); print('OK')"
```

Expected: `OK`.

- [ ] **Step 3: Dry-run the packaging logic locally**

The runner steps cannot be executed locally, but the packaging shell can. This proves the tarball layout `install.sh` expects:

```bash
cargo build --release
GITHUB_REF_NAME=v0.1.0 sh -c '
  pkg="wtfsnip-${GITHUB_REF_NAME}-x86_64-unknown-linux-gnu"
  mkdir -p "dist/$pkg"
  cp target/release/wtfsnip README.md LICENSE "dist/$pkg/"
  tar -C dist -czf "dist/$pkg.tar.gz" "$pkg"
  (cd dist && sha256sum "$pkg.tar.gz" > "$pkg.tar.gz.sha256")'
tar -tzf dist/wtfsnip-v0.1.0-x86_64-unknown-linux-gnu.tar.gz
```

Expected listing: `wtfsnip-v0.1.0-x86_64-unknown-linux-gnu/` containing `wtfsnip`, `README.md`, `LICENSE`.

- [ ] **Step 4: Verify the tag-mismatch guard rejects a bad tag**

```bash
GITHUB_REF_NAME=v9.9.9 sh -c '
  tag="${GITHUB_REF_NAME#v}"
  crate=$(grep -m1 "^version" Cargo.toml | sed "s/.*\"\(.*\)\".*/\1/")
  [ "$tag" = "$crate" ] || { echo "correctly rejected"; exit 0; }
  echo "GUARD FAILED"; exit 1'
```

Expected: `correctly rejected`.

- [ ] **Step 5: Clean up and commit**

```bash
rm -rf dist
git add .github/workflows/release.yml
git commit -m "ci: add tag-driven release workflow for x86_64 and aarch64"
```

---

### Task 5: install.sh — download, verify, install

Written test-first. The test harness sources the script with `WTFSNIP_LIB_ONLY=1` and exercises the functions that do not need the network — arch detection, asset naming, checksum verification, and binary installation. Checksum verification gets the most attention: it is the security boundary of the whole installer.

**Files:**
- Create: `install.sh`
- Create: `tests/install_test.sh`
- Modify: `.github/workflows/ci.yml` (append two jobs)

**Interfaces:**
- Consumes: the asset layout from Task 4.
- Produces these shell functions, which Task 6 extends and calls:
  - `detect_arch()` → prints `x86_64` or `aarch64`; returns 1 on anything else
  - `asset_name(version, arch)` → prints `wtfsnip-<version>-<arch>-unknown-linux-gnu.tar.gz`
  - `verify_checksum(file, sums_file)` → returns 0 if the file's sha256 matches its entry, 1 on mismatch or missing entry
  - `install_binary(src_path, dest_dir)` → returns 0 after placing an executable at `<dest_dir>/wtfsnip`, 1 if the directory is not writable
  - `info(msg)`, `warn(msg)`, `die(msg)` → output helpers; `die` exits 1
  - `main()` → the full flow, invoked only when `WTFSNIP_LIB_ONLY` is not `1`

- [ ] **Step 1: Write the failing test harness**

Create `tests/install_test.sh`:

```sh
#!/bin/sh
# Unit tests for install.sh. Sources the script as a library and exercises
# every function that does not require network access.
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
```

- [ ] **Step 2: Run the tests to verify they fail**

```bash
sh tests/install_test.sh
```

Expected: fails immediately — `install.sh` does not exist, so the `.` source line errors.

- [ ] **Step 3: Write install.sh**

Create `install.sh`:

```sh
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
```

- [ ] **Step 4: Run the tests to verify they pass**

```bash
chmod +x install.sh tests/install_test.sh
sh tests/install_test.sh
```

Expected: every line prefixed `ok`, ending in `all tests passed`. If `install_binary` on the unwritable dir passes when it should fail, check that the test is not running as root — `[ -w ]` is always true for root.

- [ ] **Step 5: Lint the script**

`shellcheck` is not installed on this machine; use the container image:

```bash
docker run --rm -v "$PWD:/mnt" -w /mnt koalaman/shellcheck:stable install.sh tests/install_test.sh
```

Expected: no output. Fix anything it reports — especially SC2086 (unquoted expansion) and SC3000-series bashism warnings, which are exactly the class of bug this gate exists to catch.

- [ ] **Step 6: Add the shell jobs to CI**

Append to `.github/workflows/ci.yml`, at the same indentation as the existing `check:` job:

```yaml
  shellcheck:
    runs-on: ubuntu-22.04
    steps:
      - uses: actions/checkout@v4
      - name: Install shellcheck
        run: sudo apt-get update && sudo apt-get install -y shellcheck
      - run: shellcheck install.sh tests/install_test.sh

  install-script:
    runs-on: ubuntu-22.04
    steps:
      - uses: actions/checkout@v4
      - run: sh tests/install_test.sh
```

- [ ] **Step 7: Verify the workflow still parses**

```bash
python3 -c "import yaml; yaml.safe_load(open('.github/workflows/ci.yml')); print('OK')"
```

Expected: `OK`.

- [ ] **Step 8: Commit**

```bash
git add install.sh tests/install_test.sh .github/workflows/ci.yml
git commit -m "feat: add checksum-verifying install script"
```

---

### Task 6: install.sh — opt-in PrtSc binding

**Files:**
- Modify: `install.sh`
- Modify: `tests/install_test.sh`

**Interfaces:**
- Consumes: `info`/`warn`/`die` and `main` from Task 5.
- Produces: `hypr_bind(hypr_config_dir)` → returns 0 after writing `<dir>/wtfsnip.conf` and ensuring exactly one `source` line in `<dir>/hyprland.conf`; returns 1 if `hyprland.conf` is absent. Idempotent across repeated calls.

- [ ] **Step 1: Write the failing tests**

Append to `tests/install_test.sh`, immediately before the final `echo` and summary block:

```sh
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
unset -f hyprctl
```

- [ ] **Step 2: Run the tests to verify they fail**

```bash
sh tests/install_test.sh
```

Expected: the `hypr_bind` block fails with `hypr_bind: not found` — the function does not exist yet.

- [ ] **Step 3: Implement hypr_bind**

In `install.sh`, add after `check_runtime_deps`:

```sh
# Writes a config file we fully own and sources it from the END of
# hyprland.conf. Hyprland's last binding wins, so this overrides whatever
# already owns PRINT (omarchy binds it to omarchy-capture-screenshot) without
# parsing anyone else's bindings file — which matters because omarchy is
# mid-migration from .conf to .lua and has no single stable target.
hypr_bind() { # $1 = hypr config dir
  hb_conf="$1/hyprland.conf"
  hb_snippet="$1/wtfsnip.conf"
  [ -f "$hb_conf" ] || return 1

  cat > "$hb_snippet" <<'SNIPPET'
# Managed by the wtfsnip installer.
# To remove: delete this file and the matching `source =` line in hyprland.conf.
unbind = , PRINT
bindd = , PRINT, Screenshot region (wtfsnip), exec, wtfsnip
SNIPPET

  if grep -q 'wtfsnip\.conf' "$hb_conf"; then
    return 0
  fi

  cp "$hb_conf" "$hb_conf.wtfsnip.bak.$(date +%s)" || return 1
  printf '\n# Added by the wtfsnip installer\nsource = ~/.config/hypr/wtfsnip.conf\n' >> "$hb_conf"
}
```

- [ ] **Step 4: Wire it into main**

In `install.sh`, replace the closing block of `main` — the three `printf` lines that print the binding instructions — with:

```sh
  if [ "${WTFSNIP_BIND:-0}" = "1" ]; then
    if [ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] || [ -f "$HOME/.config/hypr/hyprland.conf" ]; then
      if hypr_bind "$HOME/.config/hypr"; then
        info "Bound PrtSc to wtfsnip via ~/.config/hypr/wtfsnip.conf"
        # Not `have hyprctl && hyprctl reload` — under set -e a missing
        # hyprctl would make this branch exit non-zero after a good install.
        if have hyprctl; then hyprctl reload >/dev/null 2>&1 || true; fi
      else
        warn "~/.config/hypr/hyprland.conf not found — skipping the PrtSc binding."
      fi
    else
      warn "WTFSNIP_BIND=1 only works on Hyprland. Bind it manually in your compositor's config."
    fi
  else
    printf '\nBind it to PrtSc in Hyprland by adding this to ~/.config/hypr/hyprland.conf:\n\n'
    printf '    unbind = , PRINT\n'
    printf '    bindd = , PRINT, Screenshot region (wtfsnip), exec, wtfsnip\n\n'
    printf 'Or re-run with WTFSNIP_BIND=1 to have the installer do it.\n\n'
  fi
```

- [ ] **Step 5: Run the tests to verify they pass**

```bash
sh tests/install_test.sh
```

Expected: `all tests passed`.

- [ ] **Step 6: Re-lint**

```bash
docker run --rm -v "$PWD:/mnt" -w /mnt koalaman/shellcheck:stable install.sh tests/install_test.sh
```

Expected: no output.

- [ ] **Step 7: Commit**

```bash
git add install.sh tests/install_test.sh
git commit -m "feat: opt-in PrtSc binding for Hyprland"
```

---

### Task 7: README install docs

**Files:**
- Modify: `README.md` (the `## Build` section, and the `bindd` line under "Bind it")

**Interfaces:**
- Consumes: the env var names from Tasks 5 and 6.
- Produces: nothing other tasks read.

- [ ] **Step 1: Replace the Build section**

Swap the current `## Build` section for:

````markdown
## Install

```sh
curl -fsSL https://raw.githubusercontent.com/timvi402/wtfsnip/main/install.sh | sh
```

Downloads the release binary for your architecture, verifies its SHA-256, and
installs it to `~/.local/bin`. No root, and it never edits your `PATH`.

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

Prebuilt binaries are built against glibc 2.35 for x86_64 and aarch64, and need
`libxkbcommon` at runtime. On any other architecture the script falls back to
`cargo install`.

To uninstall: `rm ~/.local/bin/wtfsnip`, plus `rm ~/.config/hypr/wtfsnip.conf`
and its `source =` line if you used `WTFSNIP_BIND=1`.

## Build from source

```sh
cargo build --release
# binary at target/release/wtfsnip
```
````

- [ ] **Step 2: Match the Hyprland snippet to what the installer writes**

Under "Bind it", the README shows only a `bindd` line. Omarchy and many configs already bind PRINT, so add the `unbind` above it, matching `wtfsnip.conf` exactly:

```
unbind = , PRINT
bindd = , PRINT, Region screenshot, exec, wtfsnip
```

- [ ] **Step 3: Verify the one-liner URL resolves**

The install URL points at `main`, so it 404s until this branch merges. Confirm the path is right:

```bash
git ls-files install.sh
```

Expected: `install.sh` at the repo root — the URL is `.../main/install.sh`, so any other location breaks the documented command.

- [ ] **Step 4: Commit**

```bash
git add README.md
git commit -m "docs: document the install script"
```

---

### Task 8: End-to-end verification

Nothing before this proves an installed binary actually runs on a stock distro. This task is a gate, not a code change, and it is the last thing done before asking the maintainer to authorise a tag.

**Files:** none — verification only.

**Interfaces:**
- Consumes: everything above.
- Produces: a go/no-go for cutting `v0.1.0`.

- [ ] **Step 1: Confirm the whole local gate is green**

```bash
cargo fmt --check && \
cargo clippy --all-targets --locked -- -D warnings && \
cargo test --locked && \
sh tests/install_test.sh && \
docker run --rm -v "$PWD:/mnt" -w /mnt koalaman/shellcheck:stable install.sh tests/install_test.sh && \
echo "ALL GREEN"
```

Expected: `ALL GREEN`.

- [ ] **Step 2: Prove the glibc floor on a stock Ubuntu 22.04**

The release binary is built on `ubuntu-22.04`; this checks that such a binary loads there. Build inside the container and inspect its glibc requirement:

```bash
docker run --rm -v "$PWD:/src" -w /src ubuntu:22.04 sh -c '
  apt-get update -qq && apt-get install -y -qq curl build-essential pkg-config libxkbcommon-dev >/dev/null &&
  curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal >/dev/null 2>&1 &&
  . "$HOME/.cargo/env" &&
  cargo build --release --target-dir /tmp/t --locked &&
  objdump -T /tmp/t/release/wtfsnip | grep -oE "GLIBC_[0-9.]+" | sort -Vu | tail -1'
```

Expected: `GLIBC_2.34` or lower — comfortably under the 2.35 floor. Anything above 2.35 means the floor claim in the README is wrong and must be corrected.

- [ ] **Step 3: Report to the maintainer and stop**

Summarise: local gate status, the glibc figure from Step 2, and the fact that CI has not yet run (the workflows only execute once this branch is pushed). Then **stop**. Merging to `main` and pushing a `v0.1.0` tag are the maintainer's calls — the tag publishes a public release, and this plan does not push one.

- [ ] **Step 4: After a tag exists (only when authorised), test the real one-liner**

```bash
docker run --rm ubuntu:22.04 sh -c '
  apt-get update -qq && apt-get install -y -qq curl ca-certificates >/dev/null &&
  curl -fsSL https://raw.githubusercontent.com/timvi402/wtfsnip/main/install.sh | sh &&
  ~/.local/bin/wtfsnip --version 2>&1 | head -1'
```

Then repeat it unsandboxed on this machine, which is the case the spec's
"local install" row covers — Arch, glibc 2.44, a real Wayland session:

```bash
curl -fsSL https://raw.githubusercontent.com/timvi402/wtfsnip/main/install.sh | sh
ls -l ~/.local/bin/wtfsnip
```

Expected there: no warnings at all, since `wl-copy`, `libxkbcommon`, and
`WAYLAND_DISPLAY` are all present. Note this overwrites any `wtfsnip` you
already have in `~/.local/bin`.

Expected in the container: the install succeeds, the checksum verifies, and warnings appear for `wl-copy` and `WAYLAND_DISPLAY` (correct — a container has no Wayland session). Note: if `wtfsnip` has no `--version` flag, substitute `ls -l ~/.local/bin/wtfsnip` — the point is to prove the binary landed and is executable.

- [ ] **Step 5: Test the corruption path against the live release**

```bash
docker run --rm ubuntu:22.04 sh -c '
  apt-get update -qq && apt-get install -y -qq curl ca-certificates >/dev/null &&
  curl -fsSL -o /tmp/i.sh https://raw.githubusercontent.com/timvi402/wtfsnip/main/install.sh &&
  sed -i "s/verify_checksum \"\$tmp\/\$asset\"/verify_checksum \/etc\/hostname/" /tmp/i.sh &&
  sh /tmp/i.sh; echo "exit: $?"; ls ~/.local/bin/ 2>&1'
```

Expected: `CHECKSUM MISMATCH … refusing to install`, a non-zero exit, and **no** `wtfsnip` in `~/.local/bin`. If a binary is installed anyway, the security boundary is broken — stop and fix before announcing the installer anywhere.
