#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# scripts/secret-scan.sh bites: a planted token in one commit is found by both scanners, named by rule and file, and its value is in no output file; a clean
# repository reads 0. Needs gitleaks and trufflehog (scripts/install-scan-tools.sh); without them it says so and does nothing.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
for t in gitleaks trufflehog; do
    command -v "$t" > /dev/null 2>&1 || { echo "test-secret-scan.sh: SKIPPED, $t is not installed (bash scripts/install-scan-tools.sh)"; exit 0; }
done
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "test-secret-scan.sh: $*" >&2; exit 1; }
g() { git -C "$tmp/repo" -c user.name=t -c user.email=t@example.com "$@"; }

mkdir "$tmp/repo"
git -C "$tmp/repo" init -q
echo 'fn main() {}' >"$tmp/repo/main.rs"
g add -A && g commit -qm clean
bash scripts/secret-scan.sh --repo "$tmp/repo" --out "$tmp/out0" --tree >/dev/null 2>&1 || fail "a clean repository failed the scan"
[ "$(head -1 "$tmp/out0/gitleaks.txt")" = "0 findings" ] || fail "a clean repository has findings"

# a GitHub-token-shaped string, made up here: 36 random letters and digits after the prefix
token="ghp_$(LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom | head -c 36 || true)"
[ ${#token} = 40 ] || fail "no random token"
printf 'const TOKEN: &str = "%s";\n' "$token" >"$tmp/repo/leak.rs"
g add -A && g commit -qm leak
rm "$tmp/repo/leak.rs" && g add -A && g commit -qm "remove it (it stays in history)"
bash scripts/secret-scan.sh --repo "$tmp/repo" --out "$tmp/out1" >"$tmp/log" 2>&1 && fail "a token in history passed the scan"
for f in gitleaks trufflehog; do
    grep -q 'leak.rs' "$tmp/out1/$f.txt" || fail "$f did not name leak.rs: $(cat "$tmp/out1/$f.txt")"
done
bash scripts/secret-scan.sh --repo "$tmp/repo" --out "$tmp/out2" --report-only >/dev/null 2>&1 || fail "--report-only failed on findings"
if grep -rF "${token#ghp_}" "$tmp/out1" "$tmp/out2" "$tmp/log"; then fail "the secret is in an output file"; fi
echo "test-secret-scan.sh: ok"
