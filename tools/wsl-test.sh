#!/bin/bash
# Run by tools/wsl-test.ps1 inside WSL: unpack the tree, then run cargo with the given arguments.
# Usage: wsl-test.sh <tar> <worktree name> <cargo args...>
set -u
tar_file=$1; name=$2; shift 2
w=~/oe-wsl/$name
rm -rf "$w/src" && mkdir -p "$w/src" && tar -xf "$tar_file" -C "$w/src" || exit 1
cd "$w/src" || exit 1
export CARGO_TARGET_DIR="$w/target"
# Through WSLg a window a test opens would show on the maintainer's screen.
unset DISPLAY WAYLAND_DISPLAY
echo "cargo $* (in $w/src, $(cargo --version))"
exec cargo "$@"
