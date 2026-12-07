#!/usr/bin/env bash
# Publish crates to crates.io in the order given, each version once.
#
#   scripts/release/publish-crates.sh <crate-dir>...
#
# A version already on crates.io is skipped when its published source matches
# this checkout, so a rerun picks up where a failed run stopped. A version
# published from different source fails the run instead: a pinned fork changed
# without a version bump would otherwise ship stale code to every SDK user.
set -euo pipefail

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

published() {
  cargo info --registry crates-io "$1@$2" >/dev/null 2>&1
}

# crates.io lets a few new crates through at once, then one every ten
# minutes, and refuses the rest with 429 until then. A release that adds
# several crates waits its turn here; any other refusal ends the run.
publish() {
  local log="$scratch/publish.log" attempt
  for attempt in $(seq 1 8); do
    if cargo publish --locked --registry crates-io --manifest-path "$1" 2>&1 | tee "$log"; then
      return 0
    fi
    # Cargo's own words for it, not a bare 429: the log also holds file
    # sizes and build output.
    grep -qiE 'status 429|too many requests|too many (new )?crates|try again after' "$log" || return 1
    [ "$attempt" -lt 8 ] || break
    echo "crates.io asks to wait before another new crate ($attempt/8)"
    sleep 610
  done
  return 1
}

for dir in "$@"; do
  manifest="$(realpath "$dir/Cargo.toml")"
  metadata="$(cargo metadata --no-deps --format-version 1 --manifest-path "$manifest")"
  read -r name version target < <(jq -r --arg manifest "$manifest" \
    '. as $m | .packages[] | select(.manifest_path == $manifest)
     | "\(.name) \(.version) \($m.target_directory)"' <<<"$metadata")

  if ! published "$name" "$version"; then
    publish "$manifest"
    for attempt in $(seq 1 30); do
      published "$name" "$version" && continue 2
      echo "Waiting for $name@$version in the crates.io index ($attempt/30)"
      sleep 10
    done
    echo "::error::$name@$version did not reach the crates.io index"
    exit 1
  fi

  # Compare the normalized manifest too: it carries what a member inherits from
  # its workspace, such as dependency versions. Skip only the commit Cargo
  # records and the lockfile, which follows the registry at packaging time.
  cargo package --locked --no-verify --registry crates-io --manifest-path "$manifest"
  rm -rf "$scratch/local" "$scratch/published"
  mkdir -p "$scratch/local" "$scratch/published"
  tar -xzf "$target/package/$name-$version.crate" -C "$scratch/local"
  curl -fsSL "https://static.crates.io/crates/$name/$name-$version.crate" | tar -xz -C "$scratch/published"
  if ! diff -r --exclude=.cargo_vcs_info.json --exclude=Cargo.lock \
    "$scratch/local/$name-$version" "$scratch/published/$name-$version"; then
    echo "::error::$name@$version is already on crates.io with different source or manifest; bump its version"
    exit 1
  fi
  echo "$name@$version is already on crates.io with this source"
done
