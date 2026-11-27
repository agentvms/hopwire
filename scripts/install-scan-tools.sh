#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Installs the gitleaks and trufflehog releases pinned in scripts/tool-versions, checking each tarball's sha256 first. Idempotent: an exact version
# already in the prefix is left alone.
#   bash scripts/install-scan-tools.sh [--prefix DIR]     default prefix: ~/.local/bin (no sudo)
# Tests set SCAN_TOOLS_BASE_URL (a file:// or loopback URL) to avoid the network; the checksum is always checked.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/tool-versions
. "$here/tool-versions"

prefix="${SCAN_TOOLS_PREFIX:-$HOME/.local/bin}"
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) [ $# -ge 2 ] || { echo "install-scan-tools: --prefix needs a directory" >&2; exit 2; }; prefix="$2"; shift 2 ;;
        *) echo "usage: install-scan-tools.sh [--prefix DIR]" >&2; exit 2 ;;
    esac
done

case "$(uname -s)" in Linux) os=linux ;; Darwin) os=darwin ;; *) echo "install-scan-tools: unsupported system $(uname -s)" >&2; exit 1 ;; esac
case "$(uname -m)" in x86_64 | amd64) arch=x86_64 ;; aarch64 | arm64) arch=aarch64 ;; *) echo "install-scan-tools: unsupported CPU $(uname -m)" >&2; exit 1 ;; esac

tmp="$(mktemp -d "${TMPDIR:-/tmp}/install-scan-tools.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$prefix"

sha() { if command -v sha256sum > /dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }

# install <program> <version> <url base> <archive name> <sha256>
install_one() {
    local prog="$1" ver="$2" base="$3" archive="$4" want="$5" have
    have="$("$prefix/$prog" version 2> /dev/null | head -1 | sed 's/^v//; s/^[a-z]* //' || true)"
    if [ "$have" = "$ver" ]; then
        echo "install-scan-tools: $prog $ver is already in $prefix; nothing to do"
        return 0
    fi
    curl -sSfL --retry 3 --max-time 300 -o "$tmp/$archive" "$base/$archive"
    local got
    got="$(sha "$tmp/$archive")"
    if [ "$got" != "$want" ]; then
        echo "install-scan-tools: checksum mismatch for $archive (got $got, want $want); nothing installed" >&2
        exit 1
    fi
    mkdir "$tmp/$prog"
    tar -xzf "$tmp/$archive" -C "$tmp/$prog"
    install -m 0755 "$tmp/$prog/$prog" "$prefix/$prog.new.$$"
    mv -f "$prefix/$prog.new.$$" "$prefix/$prog"
    echo "install-scan-tools: installed $prog $ver in $prefix"
}

sum_var="GITLEAKS_SHA256_${os}_${arch}"
case "$arch" in x86_64) gl_arch=x64 ;; aarch64) gl_arch=arm64 ;; esac
install_one gitleaks "$GITLEAKS_VERSION" "${SCAN_TOOLS_BASE_URL:-https://github.com/gitleaks/gitleaks/releases/download/v$GITLEAKS_VERSION}" \
    "gitleaks_${GITLEAKS_VERSION}_${os}_${gl_arch}.tar.gz" "${SCAN_TOOLS_SHA256_OVERRIDE:-${!sum_var}}"
sum_var="TRUFFLEHOG_SHA256_${os}_${arch}"
case "$arch" in x86_64) th_arch=amd64 ;; aarch64) th_arch=arm64 ;; esac
install_one trufflehog "$TRUFFLEHOG_VERSION" "${SCAN_TOOLS_BASE_URL:-https://github.com/trufflesecurity/trufflehog/releases/download/v$TRUFFLEHOG_VERSION}" \
    "trufflehog_${TRUFFLEHOG_VERSION}_${os}_${th_arch}.tar.gz" "${SCAN_TOOLS_SHA256_OVERRIDE:-${!sum_var}}"
case ":$PATH:" in *":$prefix:"*) ;; *) echo "install-scan-tools: add $prefix to PATH (export PATH=\"$prefix:\$PATH\")" ;; esac
