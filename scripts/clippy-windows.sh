#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Clippy for the Windows build (x86_64-pc-windows-gnu), so a Unix-only call that slips into the shared code is caught on every machine, not only when
# somebody cross-builds. The C parts of the dependencies (ring) need a C compiler for the target: zig is used, as in scripts/cross-build.sh
# (install it with scripts/install-cross-tools.sh). Nothing is linked and nothing runs.
#   bash scripts/clippy-windows.sh
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

target="x86_64-pc-windows-gnu"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
python3 -m ziglang version > /dev/null 2>&1 || { echo "clippy-windows: zig is not installed (bash scripts/install-cross-tools.sh)" >&2; exit 1; }
# shellcheck disable=SC2016 # the wrappers are written as they are, $@ and all
# the cc crate adds --target=<rust triple>, which zig does not read: zig is told its own
printf '#!/bin/sh\nfor a; do shift; case "$a" in --target=*) ;; *) set -- "$@" "$a" ;; esac; done\nexec python3 -m ziglang cc -target x86_64-windows-gnu "$@"\n' > "$tmp/cc"
printf '#!/bin/sh\nexec python3 -m ziglang ar "$@"\n' > "$tmp/ar"
chmod +x "$tmp/cc" "$tmp/ar"
rustup target add "$target"
CC_x86_64_pc_windows_gnu="$tmp/cc" AR_x86_64_pc_windows_gnu="$tmp/ar" \
    cargo clippy --locked --target "$target" -p hopwire -- -D warnings
