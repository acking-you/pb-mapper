#!/usr/bin/env bash
# Give Cargo a linker and runner, and cc-rs (ring and mimalloc build C) a
# compiler and archiver, for one release target, without apt-get: Windows
# links with rust-lld, macOS needs nothing, and a Linux target unpacks the
# prebuilt cross toolchain of ghcr.io/taiki-e/rust-cross-toolchain.
set -euo pipefail

target="${1:?target triple}"
upper="$(printf '%s' "$target" | tr 'a-z-' 'A-Z_')"
lower="$(printf '%s' "$target" | tr '-' '_')"
export_env() { printf '%s\n' "$@" >> "$GITHUB_ENV"; }

case "$target" in
  *-windows-msvc) export_env "CARGO_TARGET_${upper}_LINKER=rust-lld"; exit 0 ;;
  *-apple-darwin) exit 0 ;;
  *-linux-*) ;;
  *) echo "::error::no toolchain recipe for $target"; exit 1 ;;
esac

# The image's clang wrapper calls the runner's clang, which may carry only a
# versioned name.
if ! command -v clang >/dev/null; then
  newest="$(find /usr/bin -name 'clang-[0-9]*' | sort -V | tail -n 1)"
  sudo ln -sf "${newest:?no clang on this runner}" /usr/local/bin/clang
fi

case "$RUNNER_ARCH" in
  X64) arch=amd64 ;;
  ARM64) arch=arm64v8 ;;
  *) echo "::error::unsupported runner arch $RUNNER_ARCH"; exit 1 ;;
esac
image="ghcr.io/taiki-e/rust-cross-toolchain:$target-dev-$arch"
for attempt in 1 2 3; do
  docker pull -q "$image" && break
  [ "$attempt" = 3 ] && exit 1
  sleep 10
done
cid="$(docker create "$image")"
tmp="$(mktemp -d)"
trap 'docker rm -f "$cid" >/dev/null; rm -rf "$tmp"' EXIT
docker cp "$cid:/$target/." "$tmp/"

case "$target" in
  *-linux-gnu*)
    # The image's wrappers expect the toolchain at /<target>, its sysroot at
    # /<target>/<target> and the multiarch layout under /usr.
    sudo cp -a "$tmp" "/$target"
    sudo cp -rn "$tmp/." /usr/
    for dir in "/$target"/*-linux-gnu*; do
      [ -d "$dir" ] && [ ! -e "/$target/$target" ] && sudo ln -s "$dir" "/$target/$target"
    done
    for dir in "/$target/lib/gcc-cross"/*; do
      [ -d "$dir" ] && [ ! -e "/$target/lib/gcc-cross/$target" ] && sudo ln -s "$dir" "/$target/lib/gcc-cross/$target"
    done
    # The image's binutils load libraries shipped beside them, so the
    # compiler (through its ld) and the archiver run with them in reach.
    # No -B/usr/bin for clang: it would link with the host's x86_64 ld.
    wrap() {
      printf '%s\n' '#!/bin/sh' \
        "export LD_LIBRARY_PATH=\"/$target/lib/x86_64-linux-gnu:/$target/lib/aarch64-linux-gnu:/$target/lib\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}\"" \
        "exec \"/$target/bin/$target-$2\" \"\$@\"" | sudo tee "/usr/local/bin/$target-$1" >/dev/null
      sudo chmod +x "/usr/local/bin/$target-$1"
    }
    wrap cc clang
    wrap ar ar
    cc="$target-cc"
    runner="/$target/bin/$target-runner"
    # Under qemu the sysroot's glibc 2.27 loader would read the runner's
    # little-endian /etc/ld.so.cache (it predates the cache's byte-order
    # marker) and crash; qemu finds this empty one in the sysroot first.
    sudo mkdir -p "/$target/$target/etc"
    sudo touch "/$target/$target/etc/ld.so.cache"
    ;;
  *)
    # Statically linked musl-cross-make tools.
    sudo cp -r "$tmp/." /usr/local/
    cc="$target-gcc"
    runner="/usr/local/bin/$target-runner"
    ;;
esac

command -v "$cc" "$target-ar" >/dev/null
export_env "CARGO_TARGET_${upper}_LINKER=$cc" "CC_${lower}=$cc" "AR_${lower}=$target-ar"
if [ -x "$runner" ]; then export_env "CARGO_TARGET_${upper}_RUNNER=$runner"; fi
echo "$target: linker and CC $cc, AR $target-ar, runner ${runner}"
