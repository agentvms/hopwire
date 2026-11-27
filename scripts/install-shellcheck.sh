#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Installs the shellcheck release pinned in scripts/tool-versions, checking its sha256.
# Idempotent: when that exact version is already first on PATH or in the prefix, it does nothing.
#   bash scripts/install-shellcheck.sh [--prefix DIR]     default prefix: ~/.local/bin (no sudo)
# Tests set SHELLCHECK_BASE_URL (a file:// or loopback URL) to avoid the network; the checksum is always checked.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/tool-versions
. "$here/tool-versions"

prefix="${SHELLCHECK_PREFIX:-$HOME/.local/bin}"
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) [ $# -ge 2 ] || { echo "install-shellcheck: --prefix needs a directory" >&2; exit 2; }; prefix="$2"; shift 2 ;;
        *) echo "usage: install-shellcheck.sh [--prefix DIR]" >&2; exit 2 ;;
    esac
done
base="${SHELLCHECK_BASE_URL:-https://github.com/koalaman/shellcheck/releases/download/v$SHELLCHECK_VERSION}"

version_of() { "$1" --version 2> /dev/null | sed -n 's/^version: //p'; }

if [ -x "$prefix/shellcheck" ] && [ "$(version_of "$prefix/shellcheck")" = "$SHELLCHECK_VERSION" ]; then
    echo "install-shellcheck: shellcheck $SHELLCHECK_VERSION is already in $prefix; nothing to do"
    exit 0
fi

case "$(uname -s)" in Linux) os=linux ;; Darwin) os=darwin ;; *) echo "install-shellcheck: unsupported system $(uname -s)" >&2; exit 1 ;; esac
case "$(uname -m)" in x86_64 | amd64) arch=x86_64 ;; aarch64 | arm64) arch=aarch64 ;; *) echo "install-shellcheck: unsupported CPU $(uname -m)" >&2; exit 1 ;; esac
sum_var="SHELLCHECK_SHA256_${os}_${arch}"
want="${!sum_var}"
# Test hook: a wrong checksum must fail and install nothing.
want="${SHELLCHECK_SHA256_OVERRIDE:-$want}"

tmp="$(mktemp -d "${TMPDIR:-/tmp}/install-shellcheck.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
archive="shellcheck-v$SHELLCHECK_VERSION.$os.$arch.tar.xz"
curl -sSfL --retry 3 --max-time 120 -o "$tmp/$archive" "$base/$archive"

if command -v sha256sum > /dev/null 2>&1; then got="$(sha256sum "$tmp/$archive" | cut -d' ' -f1)"; else got="$(shasum -a 256 "$tmp/$archive" | cut -d' ' -f1)"; fi
if [ "$got" != "$want" ]; then
    echo "install-shellcheck: checksum mismatch for $archive (got $got, want $want); nothing installed" >&2
    exit 1
fi

tar -xJf "$tmp/$archive" -C "$tmp"
mkdir -p "$prefix"
install -m 0755 "$tmp/shellcheck-v$SHELLCHECK_VERSION/shellcheck" "$prefix/shellcheck.new.$$"
mv -f "$prefix/shellcheck.new.$$" "$prefix/shellcheck"
echo "install-shellcheck: installed shellcheck $SHELLCHECK_VERSION in $prefix"
case ":$PATH:" in *":$prefix:"*) ;; *) echo "install-shellcheck: add $prefix to PATH (export PATH=\"$prefix:\$PATH\")" ;; esac
