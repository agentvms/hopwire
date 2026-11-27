#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Installs the cargo-deny and cargo-audit versions pinned in scripts/tool-versions (`cargo install --locked`: the crate checksums are checked).
# Idempotent: an exact match is left alone; another version is replaced by the pinned one (never a silent "close enough").
#   bash scripts/install-audit-tools.sh
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/tool-versions
. "$here/tool-versions"
cd "$here/.." # the repository's rust-toolchain.toml picks the toolchain that builds the tools

deny_have() { cargo deny --version 2> /dev/null | sed -n 's/^cargo-deny //p' | head -1 || true; }
audit_have() { cargo audit --version 2> /dev/null | sed -n 's/^cargo-audit-audit //p; s/^cargo-audit //p' | head -1 || true; }

if [ "$(deny_have)" = "$CARGO_DENY_VERSION" ]; then
    echo "install-audit-tools: cargo-deny $CARGO_DENY_VERSION already installed"
else
    cargo install cargo-deny --version "$CARGO_DENY_VERSION" --locked --force
fi
if [ "$(audit_have)" = "$CARGO_AUDIT_VERSION" ]; then
    echo "install-audit-tools: cargo-audit $CARGO_AUDIT_VERSION already installed"
else
    cargo install cargo-audit --version "$CARGO_AUDIT_VERSION" --locked --force
fi

[ "$(deny_have)" = "$CARGO_DENY_VERSION" ] || { echo "install-audit-tools: cargo-deny is not $CARGO_DENY_VERSION after install (found: $(deny_have))" >&2; exit 1; }
[ "$(audit_have)" = "$CARGO_AUDIT_VERSION" ] || { echo "install-audit-tools: cargo-audit is not $CARGO_AUDIT_VERSION after install (found: $(audit_have))" >&2; exit 1; }
echo "install-audit-tools: cargo-deny $CARGO_DENY_VERSION, cargo-audit $CARGO_AUDIT_VERSION"
