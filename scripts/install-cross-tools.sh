#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Installs the cross-build tools pinned in scripts/tool-versions: zig (the `ziglang` pip wheel, user site) and cargo-zigbuild.
# Idempotent: an exact match is left alone; another version is replaced by the pinned one (never a silent "close enough").
#   bash scripts/install-cross-tools.sh
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/tool-versions
. "$here/tool-versions"

zig_have() { python3 -m ziglang version 2> /dev/null || true; }
zb_have() { cargo-zigbuild --version 2> /dev/null | sed -n 's/^cargo-zigbuild //p' | head -1 || true; }

if [ "$(zig_have)" = "$ZIG_VERSION" ]; then
    echo "install-cross-tools: zig $ZIG_VERSION already installed"
else
    python3 -m pip install --user --quiet "ziglang==$ZIG_VERSION"
fi
if [ "$(zb_have)" = "$CARGO_ZIGBUILD_VERSION" ]; then
    echo "install-cross-tools: cargo-zigbuild $CARGO_ZIGBUILD_VERSION already installed"
else
    cargo install cargo-zigbuild --version "$CARGO_ZIGBUILD_VERSION" --locked --force
fi

[ "$(zig_have)" = "$ZIG_VERSION" ] || { echo "install-cross-tools: zig is not $ZIG_VERSION after install (found: $(zig_have))" >&2; exit 1; }
[ "$(zb_have)" = "$CARGO_ZIGBUILD_VERSION" ] || { echo "install-cross-tools: cargo-zigbuild is not $CARGO_ZIGBUILD_VERSION after install" >&2; exit 1; }
echo "install-cross-tools: zig $ZIG_VERSION, cargo-zigbuild $CARGO_ZIGBUILD_VERSION"
