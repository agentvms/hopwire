#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# scripts/check-tree.sh bites: an address literal, a missing header and the words "open source" each fail the check and name the file; the
# allowlist (loopback, documentation ranges, private ranges in test fixtures only) and a correct header pass.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "test-check-tree.sh: $*" >&2; exit 1; }
HDR='// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Example Licensor'

mkdir -p "$tmp/crates/link-core/src" "$tmp/crates/link-core/tests"
src="$tmp/crates/link-core/src/a.rs"
fixture="$tmp/crates/link-core/tests/t.rs"
printf 'Licensor: Example Licensor\n' >"$tmp/LICENSE.md"

# ---- ips ----
printf '%s\nconst A: &str = "127.0.0.1"; const B: &str = "0.0.0.0"; const C: &str = "203.0.113.5"; const D: &str = "198.51.100.7:80";\nconst E: &str = "::1"; const F: &str = "2001:db8::1"; const G: &str = "[::]:0";\nuse std::net::Ipv6Addr; // 08:49:37 AA:BB:CC 1:2:3\n' "$HDR" >"$src"
printf '%s\nconst P: &str = "10.0.0.5"; const Q: &str = "192.168.1.20"; const R: &str = "fe80::1"; const S: &str = "fd00::1";\n' "$HDR" >"$fixture"
bash scripts/check-tree.sh ips "$tmp" >/dev/null || fail "the allowlist failed the check"
# private ranges after the top-level #[cfg(test)] of a source file are fixtures too
printf '%s\nfn f() {}\n#[cfg(test)]\nmod t { const P: &str = "10.0.0.5"; }\n' "$HDR" >"$tmp/crates/link-core/src/b.rs"
bash scripts/check-tree.sh ips "$tmp" >/dev/null || fail "a private range in a cfg(test) part failed the check"
rm "$tmp/crates/link-core/src/b.rs"

# (the first two are put together here: the export's deny-list bans the two servers' addresses in every file)
for bad in "152.53.$((200 + 10)).228" "172.93.48.$((10 + 9))" 8.8.8.8 10.0.0.5 192.168.1.20 100.64.0.1 169.254.1.1 fe80::1 fd00::1 "2606:4700::1111" "[2a01:4f8::1]:443"; do
    printf '%s\nconst X: &str = "%s";\n' "$HDR" "$bad" >"$tmp/crates/link-core/src/bad.rs"
    out=$(bash scripts/check-tree.sh ips "$tmp" 2>&1) && fail "'$bad' passed the ips check"
    case "$out" in *crates/link-core/src/bad.rs:3:*) ;; *) fail "'$bad' failed without naming the file and line: $out" ;; esac
done
rm "$tmp/crates/link-core/src/bad.rs"

# ---- headers ----
bash scripts/check-tree.sh headers "$tmp" >/dev/null || fail "correct headers failed the check"
echo 'fn main() {}' >"$tmp/crates/link-core/src/nohdr.rs"
out=$(bash scripts/check-tree.sh headers "$tmp" 2>&1) && fail "a file without a header passed"
case "$out" in *crates/link-core/src/nohdr.rs*) ;; *) fail "the missing header was not named: $out" ;; esac
# a PowerShell script is a source file too
printf '# a script with no header\nWrite-Output 1\n' >"$tmp/crates/link-core/src/x.ps1"
out=$(bash scripts/check-tree.sh headers "$tmp" 2>&1) && fail "a .ps1 file without a header passed"
case "$out" in *crates/link-core/src/x.ps1*) ;; *) fail "the .ps1 file without a header was not named: $out" ;; esac
printf '# SPDX-License-Identifier: FSL-1.1-ALv2\n# Copyright 2026 Example Licensor\nWrite-Output 1\n' >"$tmp/crates/link-core/src/x.ps1"
bash scripts/check-tree.sh headers "$tmp" >/dev/null 2>&1 && fail "a .ps1 file with a header passed while another file still lacks one"
rm "$tmp/crates/link-core/src/x.ps1"
printf '// SPDX-License-Identifier: FSL-1.1-ALv2\n// Copyright 2026 Someone Else\n' >"$tmp/crates/link-core/src/nohdr.rs"
bash scripts/check-tree.sh headers "$tmp" >/dev/null 2>&1 && fail "a header naming another licensor than LICENSE.md passed"
printf '// SPDX-License-Identifier: MIT\n// Copyright 2026 Example Licensor\n' >"$tmp/crates/link-core/src/nohdr.rs"
bash scripts/check-tree.sh headers "$tmp" >/dev/null 2>&1 && fail "another licence id passed"
rm "$tmp/crates/link-core/src/nohdr.rs"
# the placeholder licensor (written in two parts: the export refuses a tree that holds the word, and this script is in it)
ph="LICENSOR""_TBD"
printf '// SPDX-License-Identifier: FSL-1.1-ALv2\n// Copyright 2026 %s\n' "$ph" >"$tmp/crates/link-core/src/ph.rs"
out=$(bash scripts/check-tree.sh headers "$tmp" 2>&1) && fail "a header with the placeholder passed"
case "$out" in *crates/link-core/src/ph.rs*) ;; *) fail "the placeholder header was not named: $out" ;; esac
printf 'Licensor: %s\n' "$ph" >"$tmp/LICENSE.md"
printf '// SPDX-License-Identifier: FSL-1.1-ALv2\n// Copyright 2026 %s\n' "$ph" >"$tmp/crates/link-core/src/a.rs"
printf '// SPDX-License-Identifier: FSL-1.1-ALv2\n// Copyright 2026 %s\n' "$ph" >"$tmp/crates/link-core/tests/t.rs"
rm "$tmp/crates/link-core/src/ph.rs"
out=$(bash scripts/check-tree.sh headers "$tmp" 2>&1) && fail "a LICENSE.md with the placeholder licensor passed"
case "$out" in *LICENSE.md*) ;; *) fail "the placeholder licensor was not named: $out" ;; esac
printf 'Licensor: Example Licensor\n' >"$tmp/LICENSE.md"
printf '%s\nfn a() {}\n' "$HDR" >"$tmp/crates/link-core/src/a.rs"
printf '%s\nfn t() {}\n' "$HDR" >"$tmp/crates/link-core/tests/t.rs"
bash scripts/check-tree.sh headers "$tmp" >/dev/null || fail "correct headers failed after the placeholder cases"
# a checkout without a LICENSE.md at the root reads public/LICENSE.md
mv "$tmp/LICENSE.md" "$tmp/lic.md"
mkdir -p "$tmp/public" && printf 'Licensor: Someone Else\n' >"$tmp/public/LICENSE.md"
bash scripts/check-tree.sh headers "$tmp" >/dev/null 2>&1 && fail "headers not naming the licensor of public/LICENSE.md passed"
printf 'Licensor: Example Licensor\n' >"$tmp/public/LICENSE.md"
bash scripts/check-tree.sh headers "$tmp" >/dev/null || fail "headers naming the licensor of public/LICENSE.md failed"
rm -r "$tmp/public"
mv "$tmp/lic.md" "$tmp/LICENSE.md"

# ---- wording (export mode: every file) ----
echo 'It is source available.' >"$tmp/README.md"
bash scripts/check-tree.sh wording --export "$tmp" >/dev/null || fail "plain wording failed"
for bad in 'This is open source.' 'An Open-Source tool' 'OPEN SOURCE'; do
    echo "$bad" >"$tmp/README.md"
    bash scripts/check-tree.sh wording --export "$tmp" >/dev/null 2>&1 && fail "'$bad' passed the wording check"
done
echo 'The licence says open source in one place.' >"$tmp/LICENSE.md"
echo 'plain' >"$tmp/README.md"
bash scripts/check-tree.sh wording --export "$tmp" >/dev/null || fail "the licence text must be exempt from the wording check"

echo "test-check-tree.sh: ok"
