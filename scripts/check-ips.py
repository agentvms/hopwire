#!/usr/bin/env python3
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# The public tree names its hub and its servers by name and never by address. This reads a list of files (one path per line on stdin,
# relative to the root given as the one argument) and fails on an IPv4 or IPv6 literal that is not on the allowlist below.
#
# Allowlist (kept small on purpose):
#   everywhere:             loopback (127.0.0.0/8, ::1), unspecified (0.0.0.0, ::), the documentation ranges
#                           (192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24 of RFC 5737; 2001:db8::/32 of RFC 3849)
#   only in test fixtures:  private and local ranges (10/8, 172.16/12, 192.168/16, 169.254/16, 100.64/10, fc00::/7, fe80::/10).
#                           A test fixture is a file under tests/ or examples/, a script whose name starts with test- or has netns in it,
#                           or the lines of a Rust file from its top-level #[cfg(test)] on.
# Anything else, a real server's address above all, fails and is named with its file and line.
import ipaddress
import os
import re
import sys

V4 = re.compile(r"(?<![\w.])(?:\d{1,3}\.){3}\d{1,3}(?![\w.])")
V6 = re.compile(r"(?<![\w:.])(?:[0-9A-Fa-f]{0,4}:){2,7}[0-9A-Fa-f]{0,4}(?![\w:])")
DOC4 = [ipaddress.ip_network(n) for n in ("192.0.2.0/24", "198.51.100.0/24", "203.0.113.0/24")]
DOC6 = ipaddress.ip_network("2001:db8::/32")
LOCAL4 = [ipaddress.ip_network(n) for n in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16", "100.64.0.0/10")]
LOCAL6 = [ipaddress.ip_network(n) for n in ("fc00::/7", "fe80::/10")]
# The checker and its test are about address literals: they hold the ones they look for.
SELF = ("scripts/check-ips.py", "scripts/test-check-tree.sh")
FIXTURE_PATH = re.compile(r"(^|/)(tests|examples)/|(^|/)scripts/(test-[^/]*|[^/]*netns[^/]*)$")


def allowed(ip, fixture):
    if ip.is_loopback or ip.is_unspecified:
        return True
    if ip.version == 4:
        if any(ip in n for n in DOC4):
            return True
        return fixture and any(ip in n for n in LOCAL4)
    if ip in DOC6:
        return True
    return fixture and any(ip in n for n in LOCAL6)


def literals(line):
    for m in V4.finditer(line):
        try:
            yield m.group(0), ipaddress.IPv4Address(m.group(0))
        except ValueError:
            pass
    for m in V6.finditer(line):
        try:
            yield m.group(0), ipaddress.IPv6Address(m.group(0))
        except ValueError:
            pass


def main():
    root = sys.argv[1]
    bad = 0
    for rel in sys.stdin.read().split("\n"):
        if not rel or rel in SELF:
            continue
        try:
            with open(os.path.join(root, rel), "r", encoding="utf-8") as f:
                text = f.read()
        except (UnicodeDecodeError, IsADirectoryError, FileNotFoundError):
            continue  # not a text file
        fixture_file = bool(FIXTURE_PATH.search(rel))
        in_tests = False
        for n, line in enumerate(text.split("\n"), 1):
            if rel.endswith(".rs") and line.startswith("#[cfg(test)]"):
                in_tests = True
            for lit, ip in literals(line):
                if not allowed(ip, fixture_file or in_tests):
                    print("%s:%d: %s" % (rel, n, lit))
                    bad = 1
    if bad:
        sys.stderr.write("check-ips: an address literal outside the allowlist (lines above); name the host instead (scripts/check-ips.py)\n")
        return 1
    return 0


sys.exit(main())
