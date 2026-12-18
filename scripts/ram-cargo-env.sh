#!/usr/bin/env bash
# Source this file before building harness-agent. It keeps every cargo
# artifact in RAM (/dev/shm is tmpfs) so builds never grow the SSD:
#   source scripts/ram-cargo-env.sh
#   cargo test -p harness-agent
#   ram_cargo_clean          # free the RAM when done
#
# Debug info and incremental caches are off; they are most of the size of
# a normal target/ directory.
_ram_root="${OHMYFAVE_RAM_DIR:-/dev/shm/ohmyfave-build}"
if ! df -P "$(dirname "$_ram_root")" 2>/dev/null | tail -1 | grep -qE '^(tmpfs|shm|none)'; then
  echo "ram-cargo-env: $(dirname "$_ram_root") is not tmpfs; refusing to build on disk" >&2
  return 1 2>/dev/null || exit 1
fi
mkdir -p "$_ram_root/target" "$_ram_root/tmp"
export CARGO_TARGET_DIR="$_ram_root/target"
export TMPDIR="$_ram_root/tmp"
export CARGO_INCREMENTAL=0
export CARGO_PROFILE_DEV_DEBUG=0
export CARGO_PROFILE_TEST_DEBUG=0
export CARGO_PROFILE_RELEASE_DEBUG=0
export CARGO_PROFILE_DEV_SPLIT_DEBUGINFO=off
export CARGO_TERM_PROGRESS_WHEN=never
ram_cargo_clean() { rm -rf "$_ram_root"; echo "removed $_ram_root"; }
ram_cargo_usage() { du -sh "$_ram_root" 2>/dev/null; df -h /dev/shm | tail -1; }
