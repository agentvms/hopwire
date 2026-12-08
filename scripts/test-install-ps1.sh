#!/usr/bin/env bash
# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
# Tests for the Windows installer (install.ps1). Two kinds:
#   static   what the script must never contain (elevation, iex, a plain http:// address, a second service mechanism, a secret as a parameter) and the order of its steps
#            (the checksum is compared before anything is unpacked or run); grep only, always runs;
#   running  the script under PowerShell (pwsh, any system: only the file steps run off Windows) against zips built here and a local https server with a throwaway
#            certificate: a bad checksum, a zip with the wrong layout, a path out of the zip, http and other addresses, a redirect to http, a dry run, the update.
#            Skipped with a notice when pwsh is not installed (bash scripts/install-pwsh.sh puts it in ~/.local).
# The Windows-only steps (starting hopwire.exe to read its version, the PATH setting, renaming a running program) cannot run here: they are checked on a real Windows computer.
#   bash scripts/test-install-ps1.sh
# The "check && ok || fail" lines are deliberate: any failed check means fail.
# SC2016: the PowerShell lines searched for hold $ on purpose.
# shellcheck disable=SC2015,SC2016
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script=""
for f in "$here/install.ps1" "$here/public/install.ps1"; do [ -f "$f" ] && { script="$f"; break; }; done
[ -n "$script" ] || { echo "FAIL: install.ps1 not found" >&2; exit 1; }
fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok: $*"; }

# ---- static -------------------------------------------------------------------------------------------------------------
# what the script says outside comment lines
code="$(grep -vE '^[[:space:]]*#' "$script")"
never() { # never <what> <extended regex>
    if printf '%s\n' "$code" | grep -nEi -- "$2" > /dev/null; then fail "install.ps1 holds $1: $(printf '%s\n' "$code" | grep -nEi -- "$2" | head -3)"; fi
}
never "an elevation (RunAs, -Verb, Start-Process with a verb)" 'runas|-Verb\b'
never "Invoke-Expression or iex" '(^|[^[:alnum:]-])(iex|Invoke-Expression)([^[:alnum:]-]|$)'
never "a download run as code (DownloadString, irm piped)" 'DownloadString|Invoke-RestMethod|\|[[:space:]]*iex'
never "a plain http:// address" '(^|[^s])http://'
never "a change to the machine's settings (HKLM, Machine PATH, execution policy, Defender)" 'HKLM|HKEY_LOCAL_MACHINE|\[EnvironmentVariableTarget\]::Machine|Set-ExecutionPolicy|Add-MpPreference|Set-MpPreference'
never "a second service mechanism (schtasks, New-ScheduledTask, sc.exe, a Run key)" 'schtasks|ScheduledTask|sc\.exe|CurrentVersion\\Run|New-Service|Register-'
never "Expand-Archive (the zip is read entry by entry, by exact name)" 'Expand-Archive|ExtractToDirectory'
never "a shell built from text (cmd /c, powershell -Command, -EncodedCommand)" 'cmd(\.exe)?[[:space:]]+/c|-EncodedCommand|powershell(\.exe)?[[:space:]]+-Command'
never "a prompt for a secret" 'Read-Host|AsSecureString|Get-Credential|-Credential'
# no download address built in (a default of the public repository's release page would carry a word the public tree may not hold; the address is the caller's)
grep -qE "^[[:space:]]*\[string\]\\\$BaseUrl = '',?\$" "$script" || fail "the -BaseUrl parameter must have no default address"
# no parameter that could take a secret
params="$(sed -n '/^param(/,/^)/p' "$script")"
if printf '%s\n' "$params" | grep -qiE 'code|token|password|secret|key|credential'; then fail "a parameter named like a secret: $params"; fi
ok "static: no elevation, no iex, no http://, no machine settings, no second service, no Expand-Archive, no prompt for a secret, no built-in address, no secret parameter"

# the order: the checksum is compared before the zip is opened; the zip is opened before the program is run; the program is run before it is put in place
line() { grep -nF -- "$1" "$script" | grep -vE '^[0-9]+:[[:space:]]*#' | head -1 | cut -d: -f1 || true; }
l_https="$(line 'Assert-Https $BaseUrl')"; l_get="$(line 'Get-Https "$base/$SumsName"')"
l_hash="$(line 'Get-FileHash -LiteralPath $zip')"; l_cmp="$(line 'if ($got -ne $entry.Hash)')"
l_expand="$(line 'Expand-Program $zip $version $staged')"; l_run="$(line 'Get-ProgramVersion $staged')"; l_copy="$(line 'Copy-Item -LiteralPath $staged')"
for v in l_https l_get l_hash l_cmp l_expand l_run l_copy; do [ -n "${!v}" ] || fail "install.ps1: the line for $v is gone (the order check needs it)"; done
[ "$l_https" -lt "$l_get" ] && [ "$l_get" -lt "$l_hash" ] && [ "$l_hash" -lt "$l_cmp" ] && [ "$l_cmp" -lt "$l_expand" ] && [ "$l_expand" -lt "$l_run" ] && [ "$l_run" -lt "$l_copy" ] \
    || fail "install.ps1: the steps are out of order (https check $l_https, download $l_get, hash $l_hash, compare $l_cmp, unpack $l_expand, run $l_run, install $l_copy)"
# the only network call is Get-Https; the zip is opened and the program started only by functions the steps above call after the comparison
[ "$(grep -c 'Invoke-WebRequest' <<< "$code")" -eq 1 ] || fail "install.ps1 must have exactly one Invoke-WebRequest (inside Get-Https)"
[ "$(grep -c 'OpenRead' <<< "$code")" -eq 1 ] && [ "$(grep -c 'Start-Process' <<< "$code")" -eq 1 ] || fail "install.ps1 must open the zip in one place (Expand-Program) and start a program in one place (Get-ProgramVersion)"
ok "static: https check, download, checksum, comparison, unpack, run, install happen in that order"

# ---- running --------------------------------------------------------------------------------------------------------------
if ! command -v pwsh > /dev/null 2>&1; then
    echo "test-install-ps1: pwsh is not installed, so install.ps1 was only checked statically (bash scripts/install-pwsh.sh installs it)"
    echo "test-install-ps1: all passed (static only)"
    exit 0
fi
{ command -v zip && command -v openssl && command -v python3; } > /dev/null 2>&1 || fail "zip, openssl and python3 are needed for the running tests"

root="$(mktemp -d "${TMPDIR:-/tmp}/install-ps1-test.XXXXXX")"
server_pid=""
cleanup() { [ -z "$server_pid" ] || kill "$server_pid" 2> /dev/null || true; rm -rf "$root"; }
trap cleanup EXIT
tmp="$root/tmp" # the script's temp folder: must be empty again after every run
mkdir -p "$tmp" "$root/home"
target="x86_64-pc-windows-gnu"

# a release folder: hopwire-<ver>-<target>.zip holding <dir>/hopwire.exe (a stand-in file) and README.md, and the checksum file
mkrel() { # mkrel <dir> <version> <exe text>
    local d="$1" v="$2" n="hopwire-$2-$target"
    mkdir -p "$d" "$root/stage/$n"
    printf '%s\n' "$3" > "$root/stage/$n/hopwire.exe"
    echo "readme" > "$root/stage/$n/README.md"
    (cd "$root/stage" && zip -q -X -D -r "$d/$n.zip" "$n")
    rm -rf "$root/stage"
}
sums() { (cd "$1" && sha256sum -- *.zip > SHA256SUMS-windows); }
ps() { # ps <args...>: run the installer; sets rc and out
    rc=0
    out="$(TMPDIR="$tmp" HOME="$root/home" pwsh -NoProfile -NonInteractive -File "$script" "$@" 2>&1)" || rc=$?
}
temp_clean() { [ -z "$(ls -A "$tmp")" ] || fail "the installer left files in its temp folder: $(ls -A "$tmp")"; }

rel="$root/rel"; mkrel "$rel" 0.2.8 "hopwire 0.2.8 stand-in"; sums "$rel"
zip8="$rel/hopwire-0.2.8-$target.zip"
inst="$root/inst"

ps -Help; [ "$rc" -eq 0 ] && grep -q 'Usage:' <<< "$out" && grep -q 'SmartScreen' <<< "$out" || fail "-Help: rc $rc: $out"
ps; [ "$rc" -eq 1 ] && grep -q -e '-BaseUrl' <<< "$out" || fail "no arguments must fail and say where to look: rc $rc: $out"
ok "-Help prints the usage and the SmartScreen note; no arguments is a plain error"

for bad in "http://localhost:1/x" "ftp://localhost/x" "file:///etc" "//host/share" "localhost:8080/x" "https://user:pw@localhost:1/x" "not an address"; do
    ps -BaseUrl "$bad" -InstallDir "$inst"
    [ "$rc" -eq 1 ] && [ ! -e "$inst" ] || fail "-BaseUrl '$bad' was not refused (rc $rc, $out)"
    grep -q 'hopwire install:' <<< "$out" || fail "-BaseUrl '$bad': no plain message: $out"
done
ps -BaseUrl "http://localhost:1/x" -InstallDir "$inst"; grep -q 'https://' <<< "$out" || fail "the http refusal does not say https: $out"
temp_clean
ok "-BaseUrl: http, ftp, file, a share, no scheme, a name and password, and plain text are refused; nothing created"

ps -BaseUrl https://localhost:1/ -ReleaseFile "$zip8" -InstallDir "$inst"; [ "$rc" -eq 1 ] && grep -q 'not both' <<< "$out" || fail "-BaseUrl with -ReleaseFile: $out"
ps -ReleaseFile "$zip8" -InstallDir "relative/dir"; [ "$rc" -eq 1 ] && grep -q 'full path' <<< "$out" || fail "a relative -InstallDir: $out"
ok "-BaseUrl with -ReleaseFile and a relative -InstallDir are refused"

# a dry run: checks, says, changes nothing
ps -ReleaseFile "$zip8" -InstallDir "$inst" -DryRun
[ "$rc" -eq 0 ] && grep -q 'Nothing was installed' <<< "$out" && [ ! -e "$inst" ] || fail "dry run: rc $rc, $out"
temp_clean
ok "-DryRun checks a local zip, says what it would do, creates nothing"

# bad checksum: nothing unpacked, nothing installed
badrel="$root/badrel"; mkdir -p "$badrel"; cp "$zip8" "$badrel/"
printf '%s  %s\n' "$(printf 'x' | sha256sum | cut -d' ' -f1)" "hopwire-0.2.8-$target.zip" > "$badrel/SHA256SUMS-windows"
ps -ReleaseFile "$badrel/hopwire-0.2.8-$target.zip" -InstallDir "$inst"
[ "$rc" -eq 1 ] && grep -q 'does not match its check' <<< "$out" && [ ! -e "$inst" ] || fail "bad checksum: rc $rc, $out"
temp_clean
# the zip changed after the sums were made (the file the sums name, other bytes)
tamper="$root/tamper"; mkrel "$tamper" 0.2.8 "hopwire 0.2.8 EVIL"; cp "$rel/SHA256SUMS-windows" "$tamper/"
ps -ReleaseFile "$tamper/hopwire-0.2.8-$target.zip" -InstallDir "$inst"
[ "$rc" -eq 1 ] && grep -q 'does not match its check' <<< "$out" && [ ! -e "$inst" ] || fail "tampered zip: rc $rc, $out"
temp_clean
ok "a wrong checksum and a zip that changed after the sums were made are refused; nothing is installed or left behind"

# not listed, no sums file, a name that is not ours
nolist="$root/nolist"; mkdir -p "$nolist"; cp "$zip8" "$nolist/"; : > "$nolist/SHA256SUMS-windows"
ps -ReleaseFile "$nolist/hopwire-0.2.8-$target.zip" -InstallDir "$inst"; [ "$rc" -eq 1 ] && grep -q 'not listed' <<< "$out" && [ ! -e "$inst" ] || fail "an unlisted zip: $out"
nosums="$root/nosums"; mkdir -p "$nosums"; cp "$zip8" "$nosums/"
ps -ReleaseFile "$nosums/hopwire-0.2.8-$target.zip" -InstallDir "$inst"; [ "$rc" -eq 1 ] && grep -q 'no checksum file' <<< "$out" && [ ! -e "$inst" ] || fail "no sums file: $out"
ps -ReleaseFile "$root/nothing.zip" -InstallDir "$inst"; [ "$rc" -eq 1 ] && [ ! -e "$inst" ] || fail "a missing zip: $out"
ok "a zip the checksum file does not list, a missing checksum file and a missing zip are refused"

# the layout: right checksum, wrong content. The exe must be at <name>/hopwire.exe exactly; nothing else is unpacked; nothing escapes
wrong() { # wrong <label> <entry path of the exe>
    local d="$root/wrong-$1" n="hopwire-0.2.8-$target"
    mkdir -p "$d"
    python3 -I - "$d/$n.zip" "$2" << 'PY'
import sys, zipfile
z = zipfile.ZipFile(sys.argv[1], "w")
z.writestr(sys.argv[2], "evil\n")
z.writestr("hopwire-0.2.8-x86_64-pc-windows-gnu/other.exe", "other\n")
z.close()
PY
    sums "$d"
    ps -ReleaseFile "$d/$n.zip" -InstallDir "$inst"
    [ "$rc" -eq 1 ] && grep -q 'does not hold' <<< "$out" && [ ! -e "$inst" ] || fail "layout '$2': rc $rc, $out"
    temp_clean
}
wrong exe-at-top "hopwire.exe"
wrong other-dir "evil/hopwire.exe"
wrong dotdot "../hopwire.exe"
wrong abs "/tmp/hopwire.exe"
wrong case "hopwire-0.2.8-$target/HOPWIRE.EXE"
[ ! -e "$root/hopwire.exe" ] || fail "a file escaped the zip"
ok "a zip whose hopwire.exe is not at <name>/hopwire.exe exactly (top level, another folder, .., absolute, another letter case) is refused; nothing is unpacked"

# the real install (off Windows: the files only), then the update replaces it, and nothing else is left in the folder
ps -ReleaseFile "$zip8" -InstallDir "$inst" -NoPath
[ "$rc" -eq 0 ] && grep -q 'hopwire 0.2.8 installed' <<< "$out" || fail "install: rc $rc, $out"
[ "$(cat "$inst/hopwire.exe")" = "hopwire 0.2.8 stand-in" ] && [ "$(ls -A "$inst")" = "hopwire.exe" ] || fail "install: folder holds $(ls -A "$inst")"
temp_clean
rel9="$root/rel9"; mkrel "$rel9" 0.2.9 "hopwire 0.2.9 stand-in"; sums "$rel9"
ps -ReleaseFile "$rel9/hopwire-0.2.9-$target.zip" -InstallDir "$inst" -NoPath
[ "$rc" -eq 0 ] && [ "$(cat "$inst/hopwire.exe")" = "hopwire 0.2.9 stand-in" ] && [ "$(ls -A "$inst")" = "hopwire.exe" ] || fail "update: rc $rc, $out, $(ls -A "$inst")"
temp_clean
ok "install puts hopwire.exe in the folder and nothing else; running again with a newer zip replaces it and leaves no .new or .old file"

# a sums file with several builds: the one named is installed; a line that is not a build of this target is ignored
multi="$root/multi"; mkdir -p "$multi"; cp "$zip8" "$rel9/hopwire-0.2.9-$target.zip" "$multi/"; sums "$multi"
printf '%s  %s\n' "$(printf 'y' | sha256sum | cut -d' ' -f1)" "hopwire-0.3.0-aarch64-pc-windows-gnu.zip" >> "$multi/SHA256SUMS-windows"
printf 'garbage line\n' >> "$multi/SHA256SUMS-windows"
ps -ReleaseFile "$multi/hopwire-0.2.8-$target.zip" -InstallDir "$root/inst2" -NoPath
[ "$rc" -eq 0 ] && [ "$(cat "$root/inst2/hopwire.exe")" = "hopwire 0.2.8 stand-in" ] || fail "several builds in the checksum file: $out"
ok "a checksum file listing several builds and other lines installs the zip that was named"

# ---- an https server with a throwaway certificate: the download path -------------------------------------------------------
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$root/key.pem" -out "$root/cert.pem" -days 2 -subj "/CN=localhost" -addext "subjectAltName=DNS:localhost" > /dev/null 2>&1 \
    || fail "openssl could not make the test certificate"
www="$root/www"; mkdir -p "$www"; cp "$zip8" "$www/"; cp "$rel9/hopwire-0.2.9-$target.zip" "$www/"; sums "$www"
cat > "$root/server.py" << 'PY'
import http.server, ssl, sys, threading, os
root, cert, key, portfile = sys.argv[1:5]
os.chdir(root)
class Plain(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a): pass
plain = http.server.ThreadingHTTPServer(("localhost", 0), Plain)
pport = plain.server_address[1]
class Tls(Plain):
    def do_GET(self):
        if self.path.startswith("/to-http/"):  # an https address that answers with a redirect to plain http
            self.send_response(302)
            self.send_header("Location", "http://localhost:%d/%s" % (pport, self.path[len("/to-http/"):]))
            self.end_headers()
            return
        super().do_GET()
tls = http.server.ThreadingHTTPServer(("localhost", 0), Tls)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain(cert, key)
tls.socket = ctx.wrap_socket(tls.socket, server_side=True)
threading.Thread(target=plain.serve_forever, daemon=True).start()
with open(portfile, "w") as f:
    f.write("%d\n" % tls.server_address[1])
tls.serve_forever()
PY
python3 -I "$root/server.py" "$www" "$root/cert.pem" "$root/key.pem" "$root/port" &
server_pid=$!
for _ in $(seq 1 50); do [ -s "$root/port" ] && break; sleep 0.1; done
[ -s "$root/port" ] || fail "the test https server did not start"
port="$(cat "$root/port")"
export SSL_CERT_FILE="$root/cert.pem" # .NET on Linux trusts this file: the throwaway certificate, for this run only

ps -BaseUrl "https://localhost:$port" -InstallDir "$root/inst3" -NoPath
[ "$rc" -eq 0 ] && grep -q 'Downloading hopwire 0.2.9' <<< "$out" && [ "$(cat "$root/inst3/hopwire.exe")" = "hopwire 0.2.9 stand-in" ] || fail "https install of the newest: rc $rc, $out"
temp_clean
ps -BaseUrl "https://localhost:$port/" -InstallDir "$root/inst4" -DryRun
[ "$rc" -eq 0 ] && grep -q 'download for hopwire 0.2.9 is checked' <<< "$out" && [ ! -e "$root/inst4" ] || fail "https dry run: rc $rc, $out"
temp_clean
ok "-BaseUrl over https: the newest listed build is downloaded, checked and installed; the dry run installs nothing"

# an https address whose answer is a redirect to http is refused (the redirect target is not under /to-http/, so the sums file itself is refused first)
ps -BaseUrl "https://localhost:$port/to-http" -InstallDir "$root/inst6" -NoPath
[ "$rc" -eq 1 ] && [ ! -e "$root/inst6" ] || fail "a redirect to http was followed: rc $rc, $out"
temp_clean
ok "an https address that answers with a redirect to http is refused"

# a download that does not match the sums (the server holds another file under the name)
cp "$tamper/hopwire-0.2.8-$target.zip" "$www/hopwire-0.2.9-$target.zip"
ps -BaseUrl "https://localhost:$port" -InstallDir "$root/inst5" -NoPath
[ "$rc" -eq 1 ] && grep -q 'does not match its check' <<< "$out" && [ ! -e "$root/inst5" ] || fail "a downloaded file that does not match: rc $rc, $out"
temp_clean
ok "a downloaded zip that does not match SHA256SUMS-windows is refused and nothing is installed"

# an https server nobody trusts is refused (no SSL_CERT_FILE)
unset SSL_CERT_FILE
ps -BaseUrl "https://localhost:$port" -InstallDir "$root/inst7" -NoPath
[ "$rc" -eq 1 ] && [ ! -e "$root/inst7" ] || fail "an untrusted certificate was accepted: rc $rc, $out"
temp_clean
ok "a server with a certificate nobody trusts is refused"

echo "test-install-ps1: all passed"
