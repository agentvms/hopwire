# SPDX-License-Identifier: FSL-1.1-ALv2
# Copyright 2026 Carsten Winsnes
#
# hopwire installer for Windows (PowerShell 5.1 or newer). Installs for the current user only: no administrator, no elevation, nothing outside your own folders.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -BaseUrl https://<where the files are>
#   powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -ReleaseFile .\hopwire-X.Y.Z-x86_64-pc-windows-gnu.zip
#   powershell -NoProfile -File .\install.ps1 -Help
#
# (-ExecutionPolicy Bypass applies to that one run of PowerShell only; it changes no setting on the computer.)
#
# What it does, in order:
#   1. takes the build from -BaseUrl (https only) or from -ReleaseFile, with its checksum file (SHA256SUMS-windows),
#   2. checks the zip against the checksum file and stops if it does not match: nothing is unpacked or run before that,
#   3. takes hopwire.exe out of the zip (that one file, by its exact name), checks that it reports the version the checksum file names,
#   4. puts it in %LOCALAPPDATA%\Programs\hopwire (or -InstallDir), replacing an older one in a way that works while it runs,
#   5. adds that folder to your PATH (your own settings, HKCU; never the machine's).
# It never asks for or takes a pairing code or any secret. After it, open a new PowerShell and run: hopwire pair
# The background service is not made here: hopwire makes its own sign-in task (a Task Scheduler task for you alone) when you pair or share a folder.
#
# Running it again is the update: it installs only when the newest listed build is newer than the one installed (-Force installs anyway).
# -DryRun does steps 1 to 3 on a temporary copy, prints what it would do and changes nothing else.
#
# This program is not signed: Windows SmartScreen may warn when it first runs ("More info", then "Run anyway").
[CmdletBinding()]
param(
    [string]$BaseUrl = '',
    [string]$ReleaseFile = '',
    [string]$SumsFile = '',
    [string]$InstallDir = '',
    [switch]$DryRun,
    [switch]$Force,
    [switch]$NoPath,
    [switch]$Help
)

Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Program = 'hopwire'
$Target = 'x86_64-pc-windows-gnu'
$SumsName = 'SHA256SUMS-windows'
$MaxExeBytes = 200MB

$HelpText = @'
hopwire installer for Windows

Usage:
  install.ps1 -BaseUrl https://<where the files are> [-InstallDir <folder>] [-NoPath] [-Force] [-DryRun]
  install.ps1 -ReleaseFile <hopwire-X.Y.Z-x86_64-pc-windows-gnu.zip> [-SumsFile <SHA256SUMS-windows>] [...]
  install.ps1 -Help

Options:
  -BaseUrl      the https:// address of the folder holding SHA256SUMS-windows and the zip. Any other kind of address is refused.
  -ReleaseFile  a zip you already have (no download). Its checksum file is -SumsFile, or SHA256SUMS-windows next to it.
  -InstallDir   where to put hopwire.exe (default: %LOCALAPPDATA%\Programs\hopwire).
  -NoPath       do not add the folder to your PATH.
  -Force        install even when the same or a newer version is already installed.
  -DryRun       check the download and say what would be done; install nothing, change nothing.
  -Help         this text.

It installs for you alone: no administrator, nothing in the system folders, nothing started. It never asks for a code or a password.
The zip is checked against the checksum file before anything is unpacked or run. Run it again to update.
hopwire is not signed, so Windows SmartScreen may warn the first time it runs: choose "More info", then "Run anyway".
After it: open a new PowerShell and run "hopwire pair".
'@

function Say([string]$Text) { Write-Output $Text }
function Stop-Install([string]$Text) { throw $Text }

function Test-OnWindows {
    return ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT)
}

# An https address and nothing else (not http, not file, not ftp; no name and password in front of the host).
function Assert-Https([string]$Address, [string]$What) {
    $u = $null
    if (-not [Uri]::TryCreate($Address, [UriKind]::Absolute, [ref]$u)) {
        Stop-Install "$What is not an address ($Address). It must start with https://"
    }
    if ($u.Scheme -ne 'https') {
        Stop-Install "$What must start with https:// (this one starts with $($u.Scheme)://), so it was not used."
    }
    if ($u.UserInfo -ne '' -or $u.Host -eq '') {
        Stop-Install "$What must be a plain https:// address with no name or password in it."
    }
    return $u
}

# Download one file over https. The address the answer finally came from must be https too (a redirect to anything else is refused).
function Get-Https([string]$Address, [string]$OutFile, [int]$Seconds) {
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    } catch { }
    $r = Invoke-WebRequest -Uri $Address -OutFile $OutFile -UseBasicParsing -TimeoutSec $Seconds -PassThru
    $final = $null
    $b = $r.BaseResponse
    if ($null -ne $b) {
        if ($b.PSObject.Properties['ResponseUri']) { $final = $b.ResponseUri }
        elseif ($b.PSObject.Properties['RequestMessage']) { $final = $b.RequestMessage.RequestUri }
    }
    if ($null -eq $final -or $final.Scheme -ne 'https') {
        Remove-Item -LiteralPath $OutFile -Force -ErrorAction SilentlyContinue
        Stop-Install "The answer for $Address did not come over https, so it was not used."
    }
}

# The lines of the checksum file that name a build for this target: version, hash, file name. A line is "<64 hex>  <name>" (a space or * between).
function Read-Sums([string]$Path) {
    $found = @()
    foreach ($line in [IO.File]::ReadAllLines($Path)) {
        if ($line -match ('^([0-9a-fA-F]{64}) [ *](' + $Program + '-(\d+\.\d+\.\d+)-' + $Target + '\.zip)$')) {
            $found += [pscustomobject]@{ Hash = $Matches[1].ToLowerInvariant(); File = $Matches[2]; Version = [version]$Matches[3] }
        }
    }
    return $found
}

# The version a program file reports (hopwire X.Y.Z (protocol N)), or $null. Bounded in time; Windows only.
function Get-ProgramVersion([string]$Exe) {
    if (-not (Test-OnWindows) -or -not (Test-Path -LiteralPath $Exe)) { return $null }
    $out = Join-Path ([IO.Path]::GetTempPath()) ('hopwire-version-' + [Guid]::NewGuid().ToString('N') + '.txt')
    try {
        $p = Start-Process -FilePath $Exe -ArgumentList '--version' -NoNewWindow -PassThru -RedirectStandardOutput $out
        if (-not $p.WaitForExit(20000)) {
            try { $p.Kill() } catch { }
            return $null
        }
        $text = ''
        if (Test-Path -LiteralPath $out) { $text = (Get-Content -LiteralPath $out -TotalCount 1) }
        if ($text -match ('^' + $Program + ' (\d+\.\d+\.\d+)\b')) { return [version]$Matches[1] }
        return $null
    } catch {
        return $null
    } finally {
        Remove-Item -LiteralPath $out -Force -ErrorAction SilentlyContinue
    }
}

# Take hopwire.exe out of the zip, by its exact path inside the zip, and nothing else. Only called after the checksum matched.
function Expand-Program([string]$Zip, [string]$Version, [string]$Dest) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $want = "$Program-$Version-$Target/$Program.exe"
    $archive = [IO.Compression.ZipFile]::OpenRead($Zip)
    try {
        $entries = @($archive.Entries | Where-Object { $_.FullName -ceq $want })
        if ($entries.Count -ne 1) { Stop-Install "The download does not hold $want, so it was not installed." }
        $entry = $entries[0]
        if ($entry.Length -le 0 -or $entry.Length -gt $MaxExeBytes) { Stop-Install "$Program.exe in the download has an odd size, so it was not installed." }
        $in = $entry.Open()
        try {
            $out = [IO.File]::Create($Dest)
            try { $in.CopyTo($out) } finally { $out.Dispose() }
        } finally { $in.Dispose() }
    } finally {
        $archive.Dispose()
    }
}

# The folder on your own PATH (HKCU\Environment), keeping what is there and its %NAME% parts as they are; then a note to open programs that the settings changed.
function Add-ToUserPath([string]$Dir) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    if ($null -eq $key) { Stop-Install 'Could not open your own settings (HKCU\Environment) to add the folder to your PATH. Add it yourself.' }
    try {
        $current = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $parts = @($current -split ';' | Where-Object { $_ -ne '' })
        $want = $Dir.TrimEnd('\')
        foreach ($p in $parts) {
            if ($p.TrimEnd('\') -ieq $want -or [Environment]::ExpandEnvironmentVariables($p).TrimEnd('\') -ieq $want) { return $false }
        }
        $key.SetValue('Path', ((@($parts) + $Dir) -join ';'), [Microsoft.Win32.RegistryValueKind]::ExpandString)
    } finally {
        $key.Dispose()
    }
    try {
        Add-Type -Namespace HopwireInstall -Name Native -MemberDefinition '[DllImport("user32.dll", SetLastError=true, CharSet=CharSet.Auto)] public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, UIntPtr wParam, string lParam, uint flags, uint timeout, out UIntPtr result);'
        $r = [UIntPtr]::Zero
        [void][HopwireInstall.Native]::SendMessageTimeout([IntPtr]0xffff, 0x1A, [UIntPtr]::Zero, 'Environment', 2, 5000, [ref]$r)
    } catch { }
    $env:Path = "$env:Path;$Dir"
    return $true
}

function Install-Hopwire {
    if ($Help) { Say $HelpText; return }
    if ($ReleaseFile -eq '' -and $BaseUrl -eq '') {
        Stop-Install "Say where the build is: -BaseUrl https://<where the files are>, or -ReleaseFile <the zip>. (install.ps1 -Help shows how.)"
    }
    if ($ReleaseFile -ne '' -and $BaseUrl -ne '') { Stop-Install 'Give -BaseUrl or -ReleaseFile, not both.' }
    if ($BaseUrl -ne '') { [void](Assert-Https $BaseUrl 'The -BaseUrl address') }

    if ($InstallDir -eq '') {
        if (-not $env:LOCALAPPDATA) { Stop-Install 'LOCALAPPDATA is not set here. Give -InstallDir <folder>.' }
        $InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\hopwire'
    }
    if (-not [IO.Path]::IsPathRooted($InstallDir)) { Stop-Install '-InstallDir must be a full path (a drive letter, then the folder).' }
    if ((-not (Test-OnWindows)) -and (-not $DryRun)) {
        # Not Windows: only the file steps run (this is how the tests run it); the PATH and the program's own version check are Windows things.
        Say 'Note: this is not Windows, so the program is not run and your PATH is not touched.'
    }

    $work = Join-Path ([IO.Path]::GetTempPath()) ('hopwire-install-' + [Guid]::NewGuid().ToString('N'))
    [void](New-Item -ItemType Directory -Path $work)
    try {
        # ---- 1. the checksum file and the zip -------------------------------------------------------------------------------
        if ($ReleaseFile -ne '') {
            if (-not (Test-Path -LiteralPath $ReleaseFile -PathType Leaf)) { Stop-Install "There is no file $ReleaseFile." }
            $zip = (Resolve-Path -LiteralPath $ReleaseFile).ProviderPath
            if ($SumsFile -eq '') { $SumsFile = Join-Path (Split-Path -Parent $zip) $SumsName }
            if (-not (Test-Path -LiteralPath $SumsFile -PathType Leaf)) { Stop-Install "There is no checksum file $SumsFile. Give it with -SumsFile." }
            $sumsPath = (Resolve-Path -LiteralPath $SumsFile).ProviderPath
            $sums = Read-Sums $sumsPath
            $entry = @($sums | Where-Object { $_.File -ceq (Split-Path -Leaf $zip) }) | Select-Object -First 1
            if ($null -eq $entry) { Stop-Install "$(Split-Path -Leaf $zip) is not listed in $SumsFile, so it was not installed." }
        } else {
            $base = $BaseUrl.TrimEnd('/')
            $sumsPath = Join-Path $work $SumsName
            try { Get-Https "$base/$SumsName" $sumsPath 60 } catch {
                Stop-Install "Could not download the list of builds from $base. Check your internet, then run this again. ($($_.Exception.Message))"
            }
            $sums = Read-Sums $sumsPath
            $entry = @($sums | Sort-Object -Property Version -Descending) | Select-Object -First 1
            if ($null -eq $entry) { Stop-Install "$SumsName lists no build of $Program for Windows." }
        }
        $version = $entry.Version.ToString()
        $exe = Join-Path $InstallDir "$Program.exe"

        # ---- already installed at this version (or a newer one)? -----------------------------------------------------------
        $have = Get-ProgramVersion $exe
        if ($null -ne $have -and $have -ge $entry.Version -and -not $Force) {
            Say "$Program $have is already installed in $InstallDir."
            if (-not $DryRun -and -not $NoPath -and (Test-OnWindows)) {
                if (Add-ToUserPath $InstallDir) { Say "Added $InstallDir to your PATH. Open a new PowerShell to use $Program." }
            }
            return
        }

        if ($ReleaseFile -eq '') {
            Say "Downloading $Program $version..."
            $zip = Join-Path $work $entry.File
            try { Get-Https "$base/$($entry.File)" $zip 300 } catch {
                Stop-Install "Could not download $($entry.File) ($($_.Exception.Message)). Check your internet, then run this again."
            }
        }

        # ---- 2. the check, before anything is unpacked or run ----------------------------------------------------------------
        $got = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($got -ne $entry.Hash) {
            Stop-Install 'The download does not match its check, so it was not installed. Run this again; if it fails twice, do not use the file.'
        }

        # ---- 3. the one file ---------------------------------------------------------------------------------------------------
        $staged = Join-Path $work "$Program.exe"
        Expand-Program $zip $version $staged
        if (Test-OnWindows) {
            # a dry run never starts the program
            if (-not $DryRun) {
                $reported = Get-ProgramVersion $staged
                if ($null -eq $reported -or $reported -ne $entry.Version) {
                    Stop-Install "The program in the download does not report version $version, so it was not installed."
                }
            }
        }

        if ($DryRun) {
            Say "Dry run: the download for $Program $version is checked (checksum and contents match). It would:"
            Say "  put $Program.exe in $InstallDir"
            if (-not $NoPath) { Say "  add $InstallDir to your PATH (your own settings)" }
            Say 'Nothing was installed or changed.'
            return
        }

        # ---- 4. install, replacing an older file even while it runs (a running program can be renamed, not overwritten) ------
        [void](New-Item -ItemType Directory -Force -Path $InstallDir)
        $new = Join-Path $InstallDir "$Program.exe.new"
        $old = Join-Path $InstallDir "$Program.exe.old"
        Copy-Item -LiteralPath $staged -Destination $new -Force
        $moved = $false
        try {
            if (Test-Path -LiteralPath $exe) {
                Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
                Move-Item -LiteralPath $exe -Destination $old -Force
                $moved = $true
            }
            Move-Item -LiteralPath $new -Destination $exe -Force
        } catch {
            if ($moved -and -not (Test-Path -LiteralPath $exe)) { Move-Item -LiteralPath $old -Destination $exe -Force }
            Remove-Item -LiteralPath $new -Force -ErrorAction SilentlyContinue
            Stop-Install "Could not put $Program.exe in $InstallDir ($($_.Exception.Message))."
        }
        Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
        Say "$Program $version installed in $InstallDir"
        if ($moved) { Say 'A copy of hopwire that is running keeps the old version until it restarts (sign out and in, or restart the computer).' }

        # ---- 5. found by a new PowerShell ---------------------------------------------------------------------------------------
        if (-not $NoPath -and (Test-OnWindows)) {
            if (Add-ToUserPath $InstallDir) { Say "Added $InstallDir to your PATH. Open a new PowerShell to use $Program." }
            else { Say "$InstallDir is already on your PATH." }
        }
        Say 'Next: open a new PowerShell and run: hopwire pair'
        Say 'hopwire is not signed, so Windows SmartScreen may warn the first time it runs: "More info", then "Run anyway".'
    } finally {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}

try {
    Install-Hopwire
} catch {
    [Console]::Error.WriteLine("hopwire install: $($_.Exception.Message)")
    exit 1
}
