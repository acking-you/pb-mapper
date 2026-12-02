#!/usr/bin/env bash
# Install a pinned, checksum-verified huacnlee/cargo over the rustup cargo
# proxy for CI jobs. Release builds keep the stock Cargo.
set -euo pipefail

ver="0.103.0-2"
bin="${CARGO_HOME:-$HOME/.cargo}/bin"
case "${RUNNER_OS:-}-${RUNNER_ARCH:-}" in
  Linux-X64) asset="x86_64-unknown-linux-gnu.tar.gz"
    sha=7a5eb5296399fb78794c70b430ebef2ada53cc88eccbb020fab42417ed7118af ;;
  Linux-ARM64) asset="aarch64-unknown-linux-gnu.tar.gz"
    sha=15eacd248ad92bb040f059e5f247d434c194233e2ce0fbca16d17664ae57bbbc ;;
  macOS-ARM64) asset="aarch64-apple-darwin.tar.gz"
    sha=70107075c534d89d22c422974c32db9b8566d6669a067800b37a9a158c24341f ;;
  macOS-X64) asset="x86_64-apple-darwin.tar.gz"
    sha=7d1574659a66ebf179808ff371d89bc3be8ba67734b598029deeb7b3d01bfc8a ;;
  Windows-X64) asset="x86_64-pc-windows-msvc.zip"
    sha=08a4ee20632364c124eba82358d3cc22d5ebe8c107050f40687987615e3f4fdf ;;
  *) echo "::error::no huacnlee/cargo build for ${RUNNER_OS:-?}-${RUNNER_ARCH:-?}"; exit 1 ;;
esac

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
archive="$tmp/cargo-$ver-$asset"
curl --proto '=https' --tlsv1.2 -fsSL --retry 5 -o "$archive" \
  "https://github.com/huacnlee/cargo/releases/download/v$ver/cargo-$ver-$asset"
if command -v sha256sum >/dev/null; then sum=(sha256sum); else sum=(shasum -a 256); fi
echo "$sha  $archive" | "${sum[@]}" -c -

exe=""
if [ "$RUNNER_OS" = "Windows" ]; then
  exe=".exe"
  7z x -y "$archive" -o"$tmp" >/dev/null
else
  tar -xzf "$archive" -C "$tmp"
fi
# Copy beside the target, then rename over it: on Windows cargo.exe is a hard
# link to rustup.exe, which writing through it would overwrite.
mkdir -p "$bin"  # absent where rustup comes from Homebrew (macOS runners)
staged="$bin/.cargo-staged-$$$exe"
cp "$tmp/cargo$exe" "$staged"
chmod +x "$staged"
mv -f "$staged" "$bin/cargo$exe"

# macOS runners put Homebrew's cargo ahead of ~/.cargo/bin.
echo "$bin" >> "$GITHUB_PATH"
export PATH="$bin:$PATH"
cargo -V | grep huacnlee
