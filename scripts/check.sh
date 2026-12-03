#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# The one check list: formatting, lints, tests, licence headers, no address literals, dependency licences and advisories, shell scripts.
# Needs the tools pinned in scripts/tool-versions: bash scripts/install-shellcheck.sh and bash scripts/install-audit-tools.sh, and python3.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
# shellcheck source=scripts/tool-versions
. scripts/tool-versions
step() { printf '\n== %s\n' "$*"; }

if ! command -v shellcheck > /dev/null 2>&1 || [ "$(shellcheck --version | sed -n 's/^version: //p')" != "$SHELLCHECK_VERSION" ]; then
    echo "check.sh: shellcheck $SHELLCHECK_VERSION is required: bash scripts/install-shellcheck.sh (puts it in ~/.local/bin; make sure that is first on PATH)" >&2
    exit 1
fi
deny_have="$(cargo deny --version 2> /dev/null | sed -n 's/^cargo-deny //p' | head -1 || true)"
audit_have="$(cargo audit --version 2> /dev/null | sed -n 's/^cargo-audit-audit //p; s/^cargo-audit //p' | head -1 || true)"
if [ "$deny_have" != "$CARGO_DENY_VERSION" ] || [ "$audit_have" != "$CARGO_AUDIT_VERSION" ]; then
    echo "check.sh: cargo-deny $CARGO_DENY_VERSION and cargo-audit $CARGO_AUDIT_VERSION are required: bash scripts/install-audit-tools.sh" >&2
    exit 1
fi
command -v python3 > /dev/null 2>&1 || { echo "check.sh: python3 is required (scripts/check-ips.py)" >&2; exit 1; }

step "Cargo.lock is in step with the manifests"
cargo metadata --locked --format-version 1 > /dev/null

step "licence headers, no address literal, no \"open source\""
bash scripts/check-tree.sh
bash scripts/test-check-tree.sh

step "secret-scan.sh bites (skipped with a notice when gitleaks and trufflehog are not installed)"
bash scripts/test-secret-scan.sh

step "install.ps1 tests (the Windows installer: static rules always, the running tests when pwsh is installed: bash scripts/install-pwsh.sh)"
bash scripts/test-install-ps1.sh

step "shellcheck"
git ls-files '*.sh' | xargs shellcheck -x

step "dependencies: licences, bans, sources, advisories"
cargo deny check licenses bans sources
cargo audit

step "cargo fmt"
cargo fmt --all --check

step "cargo clippy"
cargo clippy --workspace --all-targets --locked -- -D warnings

step "cargo clippy (the Windows build: x86_64-pc-windows-gnu, zig for the C parts; skipped with a notice when zig is not installed)"
if python3 -m ziglang version > /dev/null 2>&1; then
    bash scripts/clippy-windows.sh
else
    echo "check.sh: zig is not installed, so the Windows build is not linted here (bash scripts/install-cross-tools.sh installs it)"
fi

step "cargo test"
cargo test --workspace --locked

printf '\ncheck.sh: all checks passed\n'
