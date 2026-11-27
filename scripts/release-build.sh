#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Builds the targets (scripts/release-bins) at the current commit and packs them the way a release is published: one
# <program>-<version>-<target>.tar.gz per program and target, install.sh, and SHA256SUMS over the archives.
#   bash scripts/release-build.sh [--out DIR] [--version X.Y.Z]      default out: dist/
# The version is the workspace version in Cargo.toml; --version (or a vX.Y.Z tag on HEAD) must equal it.
# A relative --out is taken from the caller's directory. An --out that exists and is not empty is refused; the script deletes nothing.
# Refuses a tree with uncommitted changes to tracked files other than CLAUDE.md (the build must be exactly the commit).
# Test seam: RELEASE_BUILD_FAKE_BIN_DIR=<dir> skips the cargo build and reads <dir>/<target>/release/<program> instead of target/.
set -euo pipefail
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
caller="$PWD"
cd "$repo"

out="$repo/dist"
want=""
while [ $# -gt 0 ]; do
    case "$1" in
        --out) [ $# -ge 2 ] || { echo "release-build: --out needs a directory" >&2; exit 2; }; out="$2"; case "$out" in /*) ;; *) out="$caller/$out" ;; esac; shift 2 ;;
        --version) [ $# -ge 2 ] || { echo "release-build: --version needs X.Y.Z" >&2; exit 2; }; want="${2#v}"; shift 2 ;;
        *) echo "usage: release-build.sh [--out DIR] [--version X.Y.Z]" >&2; exit 2 ;;
    esac
done

have="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
if [ -z "$want" ]; then
    tag="$(git tag --points-at HEAD 2> /dev/null | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | head -1 || true)"
    want="${tag#v}"
fi
if [ -n "$want" ] && [ "$want" != "$have" ]; then
    echo "release-build: version $want requested but Cargo.toml says $have" >&2
    exit 1
fi
ver="$have"

# CLAUDE.md is not an input to any binary or archive (a tool may append to it in a working copy), so it does not count.
if [ -n "$(git status --porcelain --untracked-files=no -- . ':!CLAUDE.md')" ]; then
    echo "release-build: tracked files have uncommitted changes; commit or stash them first" >&2
    exit 1
fi
if [ -e "$out" ] && { [ ! -d "$out" ] || [ -n "$(ls -A -- "$out")" ]; }; then
    echo "release-build: $out exists and is not an empty directory; give an empty or new --out (nothing is deleted)" >&2
    exit 1
fi
bin_root="target"
if [ -n "${RELEASE_BUILD_FAKE_BIN_DIR:-}" ]; then
    bin_root="$RELEASE_BUILD_FAKE_BIN_DIR"
else
    bash scripts/cross-build.sh --all
fi

targets="$(bash scripts/cross-build.sh --list)"
# Only this script'"'"'s own outputs are replaced; anything else already in --out is left alone.
mkdir -p "$out"
rm -f -- "$out"/*.tar.gz "$out/SHA256SUMS" "$out/install.sh"
stage="$(mktemp -d "${TMPDIR:-/tmp}/release-build.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
count=0
expected=0
for t in $targets; do
    for bin in $(bash scripts/cross-build.sh --packs "$t"); do
        expected=$((expected + 1))
        f="$bin_root/$t/release/$bin"
        [ -f "$f" ] || continue
        name="$bin-$ver-$t"
        mkdir "$stage/$name"
        cp "$f" README.md "$stage/$name/"
        tar -czf "$out/$name.tar.gz" -C "$stage" "$name"
        count=$((count + 1))
    done
done
if [ "$count" -ne "$expected" ]; then
    echo "release-build: expected $expected archives, built $count" >&2
    exit 1
fi

if [ -f install.sh ]; then cp install.sh "$out/install.sh"; fi
if command -v sha256sum > /dev/null 2>&1; then
    (cd "$out" && sha256sum -- *.tar.gz > SHA256SUMS)
else
    (cd "$out" && shasum -a 256 -- *.tar.gz > SHA256SUMS)
fi
cat "$out/SHA256SUMS"
echo "release-build: $count archives and SHA256SUMS in $out"
