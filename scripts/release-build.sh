#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Builds the targets (scripts/release-bins) at the current commit and packs them the way a release is published: one
# <program>-<version>-<target>.tar.gz per program and target, install.sh, and SHA256SUMS over the archives.
# A program marked :hold in scripts/release-bins (hopwire for Windows) is built too and packed as <program>-<version>-<target>.zip into
# <out>/held/<platform>/ with SHA256SUMS-<platform> beside it: held back, never at the top level that a release uploads.
#   bash scripts/release-build.sh [--out DIR] [--version X.Y.Z]      default out: dist/
# The version is the workspace version in Cargo.toml; --version (or a vX.Y.Z tag on HEAD) must equal it.
# A relative --out is taken from the caller's directory. An --out that exists and is not empty is refused; the script deletes nothing.
# Refuses a tree with uncommitted changes to tracked files other than CLAUDE.md (the build must be exactly the commit).
# Test seam: RELEASE_BUILD_FAKE_BIN_DIR=<dir> skips the cargo build and reads <dir>/<target>/release/<program> (<program>.exe for Windows) instead of target/.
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

# The held files: a .zip per program (Expand-Archive and the install script read it on a stock Windows) in <out>/held/<platform>/, and the checksums of
# that folder in SHA256SUMS-<platform> (a name that cannot clash with the top-level SHA256SUMS the day a person moves the files into a release).
held_count=0
held_expected=0
held_platforms=""
for t in $targets; do
    for bin in $(bash scripts/cross-build.sh --holds "$t"); do
        held_expected=$((held_expected + 1))
        case "$t" in
            *-windows-*) plat=windows; exe="$bin.exe" ;;
            *) echo "release-build: $bin for $t is held but no platform is known for it" >&2; exit 1 ;;
        esac
        f="$bin_root/$t/release/$exe"
        [ -f "$f" ] || continue
        command -v zip > /dev/null 2>&1 || { echo "release-build: zip is needed to pack $bin for $plat (apt install zip, or it is on a Mac already)" >&2; exit 1; }
        name="$bin-$ver-$t"
        mkdir "$stage/$name"
        cp "$f" README.md "$stage/$name/"
        mkdir -p "$out/held/$plat"
        (cd "$stage" && zip -q -X -D -r "$out/held/$plat/$name.zip" "$name")
        case " $held_platforms " in *" $plat "*) ;; *) held_platforms="$held_platforms $plat" ;; esac
        held_count=$((held_count + 1))
    done
done
if [ "$held_count" -ne "$held_expected" ]; then
    echo "release-build: expected $held_expected held files, built $held_count" >&2
    exit 1
fi

if [ -f install.sh ]; then cp install.sh "$out/install.sh"; fi
sums() { # sums <dir> <extension> <sums file name>: the checksums of the <dir>/*.<extension> files, a hash, two spaces and a bare name
    if command -v sha256sum > /dev/null 2>&1; then
        (cd "$1" && sha256sum -- *."$2" > "$3")
    else
        (cd "$1" && shasum -a 256 -- *."$2" > "$3")
    fi
}
sums "$out" tar.gz SHA256SUMS
cat "$out/SHA256SUMS"
echo "release-build: $count archives and SHA256SUMS in $out"
for plat in $held_platforms; do
    sums "$out/held/$plat" zip "SHA256SUMS-$plat"
    cat "$out/held/$plat/SHA256SUMS-$plat"
done
if [ "$held_count" -gt 0 ]; then
    echo "release-build: $held_count held file(s) in $out/held (checksummed there; NOT among the files to upload, nobody can get them until a person moves them)"
fi
