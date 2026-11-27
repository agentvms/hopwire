#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Runs gitleaks and trufflehog (the versions pinned in scripts/tool-versions, installed by scripts/install-scan-tools.sh) over a tree and a git history, and
# writes a REDACTED summary: the rule or detector, the file, the line and the short commit, never the secret, an address or a name. The raw reports
# stay in a private temporary folder (mode 0700) that is deleted before the script ends. trufflehog runs with --no-verification: a candidate secret is
# never sent to the service it might belong to.
#   bash scripts/secret-scan.sh --repo DIR --out OUTDIR [--tree] [--report-only]
# --repo DIR   a git repository (the export, or this repository): every commit of every branch is scanned
# --tree       also scan the files of DIR as they are now (not only the commits)
# --report-only  exit 0 even with findings (for a history that is looked at, not gated on)
# OUTDIR/gitleaks.txt and OUTDIR/trufflehog.txt: "<n> findings" first, then one "<rule> <file>:<line> <commit>" line each. Exit 1 when any is found (unless --report-only).
set -euo pipefail
repo=""
out=""
tree=0
report_only=0
while [ $# -gt 0 ]; do
    case "$1" in
        --repo) [ $# -ge 2 ] || exit 2; repo="$2"; shift 2 ;;
        --out) [ $# -ge 2 ] || exit 2; out="$2"; shift 2 ;;
        --tree) tree=1; shift ;;
        --report-only) report_only=1; shift ;;
        *) echo "usage: secret-scan.sh --repo DIR --out OUTDIR [--tree] [--report-only]" >&2; exit 2 ;;
    esac
done
[ -n "$repo" ] && [ -n "$out" ] || { echo "usage: secret-scan.sh --repo DIR --out OUTDIR [--tree] [--report-only]" >&2; exit 2; }
repo="$(cd "$repo" && pwd)"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/tool-versions
. "$here/tool-versions"
for t in gitleaks trufflehog; do
    command -v "$t" > /dev/null 2>&1 || { echo "secret-scan: $t is not installed: bash scripts/install-scan-tools.sh" >&2; exit 1; }
done
[ "$(gitleaks version | sed 's/^v//')" = "$GITLEAKS_VERSION" ] || { echo "secret-scan: gitleaks $GITLEAKS_VERSION is required (found $(gitleaks version))" >&2; exit 1; }
[ "$(trufflehog --version 2>&1 | sed -n 's/^trufflehog //p')" = "$TRUFFLEHOG_VERSION" ] || { echo "secret-scan: trufflehog $TRUFFLEHOG_VERSION is required" >&2; exit 1; }
mkdir -p "$out"

raw="$(mktemp -d "${TMPDIR:-/tmp}/secret-scan.XXXXXX")"
chmod 0700 "$raw"
trap 'rm -rf "$raw"' EXIT

# Reduce a JSON report (gitleaks: one array; trufflehog: one object a line) to "<rule> <file>:<line> <short commit>" lines. Only these fields are read.
reduce() { python3 -I -c '
import json, sys
kind = sys.argv[1]
prefix = sys.argv[2]
strip = lambda p: p.replace(prefix, "")
text = sys.stdin.read()
rows = []
if kind == "gitleaks":
    for f in (json.loads(text) if text.strip() else []):
        rows.append("%s %s:%s %s" % (f.get("RuleID", "?"), strip(f.get("File", "?")), f.get("StartLine", "?"), (f.get("Commit") or "-")[:10]))
else:
    for line in text.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        f = json.loads(line)
        if "DetectorName" not in f:
            continue
        g = (f.get("SourceMetadata") or {}).get("Data") or {}
        g = g.get("Git") or g.get("Filesystem") or {}
        rows.append("%s %s:%s %s" % (f.get("DetectorName", "?"), strip(g.get("file", "?")), g.get("line", "?"), (g.get("commit") or "-")[:10]))
rows = sorted(set(rows))
print("%d findings" % len(rows))
for r in rows:
    print(r)
' "$1" "$raw/tree/"; }

total=0
# gitleaks: the history of every branch, redacted; and, with --tree, the files as they are
gl_args=(--no-banner --redact --report-format json --exit-code 0 --no-color)
gitleaks git "${gl_args[@]}" --log-opts="--all" --report-path "$raw/gl-git.json" "$repo" > /dev/null 2> "$raw/gl.err" || { cat "$raw/gl.err" >&2; echo "secret-scan: gitleaks failed" >&2; exit 1; }
cp "$raw/gl-git.json" "$raw/gl.json"
# the files as they are now: a clean copy of HEAD (not the working folder, which may hold a build folder)
if [ "$tree" = 1 ]; then
    mkdir "$raw/tree"
    git -C "$repo" archive HEAD | tar -x -C "$raw/tree"
    gitleaks dir "${gl_args[@]}" --report-path "$raw/gl-dir.json" "$raw/tree" > /dev/null 2> "$raw/gl.err" || { cat "$raw/gl.err" >&2; echo "secret-scan: gitleaks failed" >&2; exit 1; }
    python3 -I -c 'import json,sys; a=json.load(open(sys.argv[1])) or []; b=json.load(open(sys.argv[2])) or []; json.dump(a+b, open(sys.argv[3],"w"))' "$raw/gl-git.json" "$raw/gl-dir.json" "$raw/gl.json"
fi
reduce gitleaks < "$raw/gl.json" > "$out/gitleaks.txt"

# trufflehog: the git history (all branches), and with --tree the files; no verification
th=(--json --no-verification --no-update --no-color)
trufflehog git "file://$repo" "${th[@]}" > "$raw/th.json" 2> "$raw/th.err" || { cat "$raw/th.err" >&2; echo "secret-scan: trufflehog failed" >&2; exit 1; }
if [ "$tree" = 1 ]; then
    trufflehog filesystem "$raw/tree" "${th[@]}" >> "$raw/th.json" 2>> "$raw/th.err" || { cat "$raw/th.err" >&2; echo "secret-scan: trufflehog failed" >&2; exit 1; }
fi
reduce trufflehog < "$raw/th.json" > "$out/trufflehog.txt"

for f in gitleaks trufflehog; do
    n="$(head -1 "$out/$f.txt" | cut -d' ' -f1)"
    echo "secret-scan: $f: $n findings ($out/$f.txt)"
    total=$((total + n))
done
if [ "$total" -gt 0 ] && [ "$report_only" = 0 ]; then exit 1; fi
exit 0
