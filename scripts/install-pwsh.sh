#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Installs the PowerShell release pinned in scripts/tool-versions, checking its sha256, for scripts/test-install-ps1.sh. No sudo: the files go in
# <prefix>/pwsh (default ~/.local/pwsh) and a link in <bin dir> (default ~/.local/bin). PowerShell needs libicu on Linux (most systems have it).
# Idempotent: when that exact version is already there it does nothing.
#   bash scripts/install-pwsh.sh [--prefix DIR] [--bin DIR]
# Tests set PWSH_BASE_URL (a file:// or loopback URL) to avoid the network; the checksum is always checked.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/tool-versions
. "$here/tool-versions"

prefix="$HOME/.local/pwsh"
bindir="$HOME/.local/bin"
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) [ $# -ge 2 ] || { echo "install-pwsh: --prefix needs a directory" >&2; exit 2; }; prefix="$2"; shift 2 ;;
        --bin) [ $# -ge 2 ] || { echo "install-pwsh: --bin needs a directory" >&2; exit 2; }; bindir="$2"; shift 2 ;;
        *) echo "usage: install-pwsh.sh [--prefix DIR] [--bin DIR]" >&2; exit 2 ;;
    esac
done
base="${PWSH_BASE_URL:-https://github.com/PowerShell/PowerShell/releases/download/v$PWSH_VERSION}"

# shellcheck disable=SC2016 # a PowerShell expression, not ours to expand
have() { "$1" -NoProfile -Command '$PSVersionTable.PSVersion.ToString()' 2> /dev/null || true; }
if [ -x "$prefix/pwsh" ] && [ "$(have "$prefix/pwsh")" = "$PWSH_VERSION" ]; then
    echo "install-pwsh: PowerShell $PWSH_VERSION is already in $prefix; nothing to do"
    mkdir -p "$bindir"
    ln -sf "$prefix/pwsh" "$bindir/pwsh"
    exit 0
fi

case "$(uname -s)" in Linux) os=linux; osname=linux ;; Darwin) os=darwin; osname=osx ;; *) echo "install-pwsh: unsupported system $(uname -s)" >&2; exit 1 ;; esac
case "$(uname -m)" in x86_64 | amd64) arch=x86_64; archname=x64 ;; aarch64 | arm64) arch=aarch64; archname=arm64 ;; *) echo "install-pwsh: unsupported CPU $(uname -m)" >&2; exit 1 ;; esac
sum_var="PWSH_SHA256_${os}_${arch}"
want="${!sum_var}"
want="${PWSH_SHA256_OVERRIDE:-$want}" # test hook: a wrong checksum must fail and install nothing

tmp="$(mktemp -d "${TMPDIR:-/tmp}/install-pwsh.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
archive="powershell-$PWSH_VERSION-$osname-$archname.tar.gz"
curl -sSfL --retry 3 --max-time 300 -o "$tmp/$archive" "$base/$archive"
if command -v sha256sum > /dev/null 2>&1; then got="$(sha256sum "$tmp/$archive" | cut -d' ' -f1)"; else got="$(shasum -a 256 "$tmp/$archive" | cut -d' ' -f1)"; fi
if [ "$got" != "$want" ]; then
    echo "install-pwsh: checksum mismatch for $archive (got $got, want $want); nothing installed" >&2
    exit 1
fi

mkdir -p "$tmp/unpack"
tar -xzf "$tmp/$archive" -C "$tmp/unpack"
chmod +x "$tmp/unpack/pwsh"
rm -rf "$prefix.new"
mkdir -p "$(dirname "$prefix")"
mv "$tmp/unpack" "$prefix.new"
rm -rf "$prefix"
mv "$prefix.new" "$prefix"
mkdir -p "$bindir"
ln -sf "$prefix/pwsh" "$bindir/pwsh"
echo "install-pwsh: installed PowerShell $PWSH_VERSION in $prefix (link: $bindir/pwsh)"
case ":$PATH:" in *":$bindir:"*) ;; *) echo "install-pwsh: add $bindir to PATH (export PATH=\"$bindir:\$PATH\")" ;; esac
