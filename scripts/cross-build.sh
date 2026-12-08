#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# The release targets and what each builds, in one place (release-build.sh and the checks use it); the data is scripts/release-bins.
#   bash scripts/cross-build.sh --all | <target>...      needs scripts/install-cross-tools.sh first
#   bash scripts/cross-build.sh --list                   the targets
#   bash scripts/cross-build.sh --bins <target>          the programs built for it
#   bash scripts/cross-build.sh --packs <target>         the programs a release packs for it (top level of the release)
#   bash scripts/cross-build.sh --holds <target>         the programs it packs but holds back (<out>/held/, never uploaded)
# The FUSE mount is Linux only. The 32-bit Raspberry Pi target is armv7-unknown-linux-musleabihf.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

table="scripts/release-bins"
all_targets="$(awk '!/^#/ && NF { printf "%s%s", sep, $1; sep = " " }' "$table")"
# the <crate>:<binary>[:build] words of a target's line
words_for() { awk -v t="$1" '$1 == t { for (i = 2; i <= NF; i++) print $i }' "$table"; }
packages_for() {
    local w
    w="$(words_for "$1")"
    [ -n "$w" ] || return 1
    printf '%s\n' "$w" | sed 's/^\([^:]*\):.*/-p \1/' | tr '\n' ' '
}

case "${1:-}" in
--list) echo "$all_targets"; exit 0 ;;
--bins) words_for "${2:?--bins needs a target}" | cut -d: -f2; exit 0 ;;
--packs) words_for "${2:?--packs needs a target}" | awk -F: 'NF == 2 { print $2 }'; exit 0 ;;
--holds) words_for "${2:?--holds needs a target}" | awk -F: 'NF == 3 && $3 == "hold" { print $2 }'; exit 0 ;;
esac
[ $# -gt 0 ] || { echo "usage: cross-build.sh --all | <target>..." >&2; exit 2; }
if [ "$1" = "--all" ]; then
    [ $# -eq 1 ] || { echo "cross-build: --all takes no targets" >&2; exit 2; }
    # shellcheck disable=SC2086
    set -- $all_targets
fi
for t in "$@"; do
    packages_for "$t" > /dev/null || { echo "cross-build: unknown target $t (known: $all_targets)" >&2; exit 2; }
done

for t in "$@"; do
    printf '\n== cross-build %s\n' "$t"
    rustup target add "$t"
    # shellcheck disable=SC2046
    cargo zigbuild --release --locked $(packages_for "$t") --target "$t"
done
