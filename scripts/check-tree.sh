#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Checks that hold for the public tree, in a checkout and in the export alike (the export ships this script):
#   ips       no IPv4/IPv6 literal outside the allowlist in scripts/check-ips.py (the program names its hub, never an address)
#   headers   every source file (.rs .sh .py .mjs .ps1) starts with the SPDX line and a copyright line of the licensor named in LICENSE.md
#             (public/LICENSE.md in a checkout); the placeholder licensor (the word written LICENSOR, an underscore and TBD) fails
#   wording   no README, doc or crate calls the program "open source" (it is source available); the licence text is the one exception
#   bash scripts/check-tree.sh [ips|headers|wording|all] [--export] [DIR]     default: all, on this tree
# Without --export the files looked at are the public crates and files in scripts/public-list; with it, every file under DIR.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

what=all
export_mode=0
root="$here/.."
while [ $# -gt 0 ]; do
    case "$1" in
        ips | headers | wording | all) what="$1" ;;
        --export) export_mode=1 ;;
        -*) echo "usage: check-tree.sh [ips|headers|wording|all] [--export] [DIR]" >&2; exit 2 ;;
        *) root="$1" ;;
    esac
    shift
done
root="$(cd "$root" && pwd)"
# Without scripts/public-list (the export has none) every file under the root is in scope.
[ -f "$here/public-list" ] || export_mode=1

# The files in scope, one path per line, relative to the root.
scope() {
    if [ "$export_mode" = 1 ]; then
        (cd "$root" && find . -type f -not -path './.git/*' -not -path '*/target/*' | sed 's#^\./##' | sort)
    else
        local PUBLIC PUBLIC_EXTRA c f
        # The export has no list: it is checked whole (--export). In a checkout the list is next to this script.
        # shellcheck source=/dev/null disable=SC2034
        . "$here/public-list"
        for c in $PUBLIC; do
            if [ -d "$root/crates/$c" ]; then (cd "$root" && find "crates/$c" -type f -not -path '*/target/*'); fi
        done
        for f in $PUBLIC_EXTRA; do
            if [ -d "$root/$f" ]; then (cd "$root" && find "$f" -type f); elif [ -f "$root/$f" ]; then echo "$f"; fi
        done
    fi | sort -u
}

ips() {
    scope | python3 -I "$here/check-ips.py" "$root" || return 1
    echo "ips: no address literal outside the allowlist"
}

# The placeholder of a licensor nobody named. Written in two parts so that this script itself never holds it (the export refuses a tree that does).
PLACEHOLDER="LICENSOR""_TBD"

# The licensor the headers must name: the one in LICENSE.md ("Licensor: <name>"); in a checkout of the private repository it is the one in
# public/LICENSE.md (the file the export puts over the root). With neither, any name is taken.
licensor() {
    local f
    for f in "$root/LICENSE.md" "$root/public/LICENSE.md"; do
        if [ -f "$f" ]; then sed -n 's/^Licensor: *//p' "$f" | head -1; return 0; fi
    done
}

headers() {
    local f bad=0 want
    want="$(licensor)"
    case "$want" in
        *"$PLACEHOLDER"*)
            echo "LICENSE.md: the licensor is the placeholder $PLACEHOLDER"
            echo "check-tree: the licensor's name was never set" >&2
            return 1
            ;;
    esac
    while IFS= read -r f; do
        case "$f" in *.rs | *.sh | *.py | *.mjs | *.ps1) ;; *) continue ;; esac
        head -6 "$root/$f" | grep -q 'SPDX-License-Identifier: FSL-1.1-ALv2' || { echo "$f: no SPDX-License-Identifier: FSL-1.1-ALv2 line"; bad=1; continue; }
        if head -6 "$root/$f" | grep -qF "$PLACEHOLDER"; then
            echo "$f: the header holds the placeholder $PLACEHOLDER"
            bad=1
            continue
        fi
        if [ -n "$want" ]; then
            head -6 "$root/$f" | grep -qF "Copyright 2026 $want" || { echo "$f: no 'Copyright 2026 $want' line"; bad=1; }
        else
            head -6 "$root/$f" | grep -qE 'Copyright 20[0-9]{2} .+' || { echo "$f: no copyright line"; bad=1; }
        fi
    done < <(scope)
    if [ "$bad" = 1 ]; then
        echo "check-tree: a source file lacks its licence header (lines above)" >&2
        return 1
    fi
    echo "headers: every source file has its SPDX and copyright lines"
}

wording() {
    local hits
    # The text a person reads: not the licence (which may use the words), not the scripts (this one names them).
    hits=$(scope | grep -vE '^(LICENSE\.md|(public/)?scripts/.*)$' | while IFS= read -r f; do
        grep -InEi 'open[ -]source' "$root/$f" /dev/null 2> /dev/null | sed "s#^$root/##" || true
    done)
    if [ -n "$hits" ]; then
        printf '%s\n' "$hits"
        echo "check-tree: the program is source available, never \"open source\" (lines above)" >&2
        return 1
    fi
    echo "wording: no \"open source\" outside the licence text"
}

case "$what" in
ips) ips ;;
headers) headers ;;
wording) wording ;;
all) ips && headers && wording ;;
esac
