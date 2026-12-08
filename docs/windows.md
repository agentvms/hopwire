# Hopwire on Windows

Windows is a computer you work from: `hopwire.exe` pairs with other computers (Linux, Mac, Raspberry Pi) and opens a shell on them, runs a command on them and
copies files both ways. It is also a computer others can reach: a paired computer whose owner here ran `allow <peer> shell` can open a shell on it, run commands and copy
files, and a folder shared from it can be mounted by a Mac, Linux or Windows peer (below). Windows can also open a paired computer's shared folder as a drive letter (`mount`, below).

Nothing for Windows is published yet. The program is built (`bash scripts/cross-build.sh x86_64-pc-windows-gnu`, with zig) and linted on every pull request
(`bash scripts/clippy-windows.sh`, part of `scripts/check.sh` when zig is installed). The release build packs it as a `.zip` that is held back from the files a release
uploads (next section). There is no Windows on ARM build.

## What works, what does not

| | Windows |
|---|---|
| `pair`, `unpair`, `status`, `machines`, `route` | yes |
| `shell` (the console in raw mode, size changes sent on), `run`, `cp` (both ways) | yes |
| `forward` and `expose` to a TCP port | yes (a Unix socket target is refused with a plain message) |
| sharing a folder with a peer, allowing a peer ports | yes |
| the background service | yes: a Task Scheduler task at logon (below) |
| allowing a peer a shell, commands and copies into this computer | yes: `allow <peer> shell`, at a terminal, as on every system (below) |
| `mount`, `unmount` | yes: a drive letter, through Windows' own WebDAV client (below), with limits |

## The Windows download (built, held back, not published)

`bash scripts/release-build.sh --out <dir>` builds `hopwire.exe` with the other targets (`x86_64-pc-windows-gnu`) and packs it as `hopwire-<version>-x86_64-pc-windows-gnu.zip`
(`hopwire.exe` and `README.md`) in `<dir>/held/windows/`, with `SHA256SUMS-windows` beside it. `scripts/release-bins` marks the target `:hold`: built and packed, but only into `held/`.
The files at the top of `<dir>` (the archives, `SHA256SUMS`), which a release uploads, are the same as before. The tests of `release-build.sh` check that the zip is built and
checksummed, that the top-level `SHA256SUMS` does not list it, and that the draft release names the top-level files one by one instead of taking all of `dist/`. The checksum file has its own name so that
it can sit next to `SHA256SUMS` in one release on the day a person moves the files out of `held/`. Until then nobody can download a Windows file and no install page links to one.

**Not signed.** The zip and `hopwire.exe` carry no signature, so Windows SmartScreen warns the first time the program runs ("Windows protected your PC"). Choose *More info*, then *Run anyway*.
Signing needs an account and money and is a separate decision. The notes of a Windows release must say this plainly, for example:
"The Windows version is not signed. Windows SmartScreen will warn when you first run it: choose More info, then Run anyway. Check the download against SHA256SUMS-windows first."

**`install.ps1`** (in the root of this repository; Windows PowerShell 5.1 or newer) installs the zip for the current user:

    powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -BaseUrl https://<where SHA256SUMS-windows and the zip are>
    powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1 -ReleaseFile .\hopwire-<version>-x86_64-pc-windows-gnu.zip     # a zip you already have, next to SHA256SUMS-windows
    powershell -NoProfile -File .\install.ps1 -Help

(`-ExecutionPolicy Bypass` is for that one run of PowerShell and changes no setting.) It puts `hopwire.exe` in `%LOCALAPPDATA%\Programs\hopwire` (`-InstallDir` picks another folder), adds that folder to the user's own PATH
(`-NoPath` does not), and says what to do next (`hopwire pair`). It starts nothing and makes no sign-in task: `hopwire` makes its own when a computer is paired or a folder is shared (below).
It takes no code or password. Running it again is the update: it reads the installed version (`hopwire --version`) and installs only a newer build, or any build with `-Force`. `-DryRun` checks the download and says what it would do.
There is no address built in: a public download page does not exist yet, so `-BaseUrl` is always given.

| threat | answer |
|---|---|
| the download goes over plain http, or is redirected to it | `-BaseUrl` must be `https://` with no name or password in it (anything else is refused before a request is made); the address the answer finally came from must be https too |
| the zip is not the one that was built | the zip's SHA-256 is compared with `SHA256SUMS-windows` before anything is unpacked or run; a mismatch installs nothing and leaves nothing behind |
| the checksum file and the zip come from the same address | the check protects against a damaged or swapped zip, not against someone who controls the address, as with `install.sh`; the address is the one trust decision |
| a zip with other files or paths in it (a path out of the folder, a second program) | one entry is read, by its exact name `hopwire-<version>-x86_64-pc-windows-gnu/hopwire.exe` (letter case counts); nothing else is unpacked, so no path in the zip is ever used to write a file |
| the program in the zip is not the version listed | the unpacked file is run once (`--version`, 20 seconds at most) and must report the version the checksum file names, before it is put in place |
| it asks for administrator rights, or changes the machine | it never elevates, writes only to the install folder, the user's own PATH (`HKCU`) and its own temporary folder, and never to `Program Files`, the machine's PATH or any policy |
| the old program is running while it is replaced | a running program can be renamed but not overwritten: the old file is renamed aside, the new one moved in, the old one deleted (or left for the next run when Windows still holds it); a copy that is running keeps the old version until it restarts |
| a pairing code or key ends up in a log | the script never asks for one and prints none; the pairing code goes to `hopwire pair -` on its standard input |
| a second way to start at sign-in | none: only `hopwire`'s own Task Scheduler task, made by `pair` and `share` |

The checks: `bash scripts/test-install-ps1.sh` reads `install.ps1` for what it must never contain (elevation, `Invoke-Expression`, an `http://` address, a machine-wide setting, a second service mechanism, a built-in address, a secret as a parameter) and for the order of its steps
(address check, download, checksum, comparison, unpack, run, install). With PowerShell installed (`bash scripts/install-pwsh.sh`) it also runs the script against zips built on the spot and a local https server with a throwaway certificate:
a wrong checksum, a zip changed after its checksum was made, a zip with the program at another path (top level, another folder, `..`, absolute, another letter case), http, ftp, file, share and no-scheme addresses, a name and password in the address,
an https address that answers with a redirect to http, a certificate nobody trusts, the install and the update, a checksum file with several builds. What cannot run off Windows is checked on a real Windows computer: starting the program for its version,
the PATH setting, renaming a running program.

## Windows as the far end

Nothing new listens: a Windows computer still only dials out, and a paired peer gets nothing until its owner runs `allow <peer> shell` (or `share <folder> --with <peer>`) at a terminal. The gate
is the same one every system uses (checked when a stream opens and again every tick; `deny` takes it back). Nothing changes for a Mac, Linux or Pi computer, and no pairing is redone.

**Shell.** A pseudo console (ConPTY, Windows 10 1809 or newer) starts Windows PowerShell from the system folder (`System32\WindowsPowerShell\v1.0\powershell.exe -NoLogo`) in the user's folder.
`--shell cmd` (or `powershell`) picks the other one; anything else must be the full path of an existing program that ends in `.exe` (a drive letter and a slash; not a share, not `\\?\`, no name Windows
would read as a device or a data stream, no batch file). There is no `/etc/shells` on Windows, and the shell is never found through a search path. The size is given at the start and every resize is passed on;
the shell's exit code comes back like the Unix pty's (a Windows code is 32 bits and arrives as the same 32 bits; `0xC000013A`, what Ctrl-C gives, arrives as -1073741510). The shell is created suspended, put in its job object, and only then allowed to run, so nothing it starts is outside the job; if the job cannot be made or the shell cannot join it, the shell is ended and the start fails (it never runs uncontained). Everything the shell started ends with it. Output goes to the computer from a task of its own, so a computer that stops reading cannot keep an exited shell's console open past the drain deadline; input credit is returned only after the shell took the keys, so a shell that reads nothing stalls the sender at the stream window; a start that hangs is given up after a deadline and a shell that comes late is ended.
Every wait has a deadline: a stream that sends nothing is let go after 10 seconds, and output that does not end when the shell does is given 2 seconds.

**Run.** Windows has no argument vector, so `run <peer> -- prog a "b c"` writes one command line by the rules every Windows program reads it with (`crates/link-remote/src/wincmdline.rs`):
spaces, tabs and quotes get quotes, a quote gets a backslash, backslashes in front of a quote or at the end of a quoted argument are doubled, an empty argument is `""`. A table of 30 argument lists and the exact lines
written for them, and every short combination of space, tab, quote, backslash and a few letters, are read back by a reference reader of those rules and must give the same arguments. `cmd.exe` is never in the way: the
program named is the program started (`CreateProcessW` through `std::process::Command`, which writes `"program"` and a space in front of the line handed to it). Refused with a message rather than approximated:
a NUL anywhere, a quote in the program name, a line over 32,000 units, and **a batch file** (`.bat`, `.cmd`, any letter case, trailing dots and spaces ignored): `CreateProcess` runs those through `cmd.exe`, which reads
`& | ^ %` in an argument, and no quoting is safe for that. Run `cmd.exe` by name if that is what is wanted. `& | < > ^ %` and wildcards are passed as they are: `CreateProcess` gives them no meaning, the program may.
No console window opens for a command. The command is created suspended and joins its job object before it runs (a command that starts a child as its first act has the child in the job); if that cannot be done the command is ended and the request fails with 126. Its end is a closed stream: the command and what it started are ended through the job object.

**Copy.** A path for a Windows computer is `C:\Users\Ann\f.txt` or `C:/Users/Ann/f.txt` (a drive, then the path) or a name relative to the user's folder. Refused with a reason: a share (`\\server\x`), a device path
(`\\?\`, `\\.\`), a path with a root and no drive (`\x`, `/x`), a drive-relative one (`C:x`, a bare `C:`), a NUL, and any part Windows would read as something else (`NUL`, `COM1.txt`, `file:stream`, a trailing dot or space). Names inside a copied
folder go through the same checks as before and are skipped and reported when Windows cannot hold them.

**A shared folder.** `Root::resolve` has an NTFS mode (on for every folder shared from Windows; `crates/link-files/src/ntfs.rs`). The other side's path is split on `/` only, each part is judged on its own, and the folder is
walked from its root one part at a time. Refused, whether or not the name exists (answer: denied):

| class | examples | how |
|---|---|---|
| not a plain relative path | `..`, `/x`, `a\b`, `\\?\C:\x`, `\\.\PhysicalDrive0`, `\\server\share`, `C:\x`, `C:`, a NUL | split on `/`; `..`, a leading `/`, a backslash or a NUL; a colon is in each of the drive forms |
| data streams, forbidden characters | `f:s`, `name::$DATA`, `d:$I30:$INDEX_ALLOCATION`, `a<b`, `a?b`, `a*b`, a control character | any of `: < > " | ? *` or a control character in a part |
| trailing dots and spaces | `.ssh.`, `notes.txt ` | a part that ends in `.` or a space (Windows would open the name without it) |
| devices | `CON`, `nul`, `COM0`..`COM9`, `LPT0`..`LPT9`, `COM¹ COM² COM³`, `CONIN$`, `CONOUT$`, `CLOCK$`, `NUL.txt`, `con.txt.bak` | the part before the first dot (trailing spaces cut) names a device. `con.txt.bak` is refused on purpose: Windows opens the console for it |
| NTFS system names | `$MFT`, `$Extend`, `$Recycle.Bin`, `System Volume Information` | a list, any letter case |
| 8.3 aliases | `PROGRA~1`, `NOTES~1.TXT` | a part shaped like an alias (up to 6 characters, `~`, digits, up to a 3-character extension) is refused unless the folder's listing holds exactly that name (a listing gives long names, never aliases). A new name in that shape is refused too |
| junctions, symbolic links, mount points, any reparse point | `link`, `link/f`, `link/new` | each part that exists is looked at without following it (`FILE_ATTRIBUTE_REPARSE_POINT`); the first one found stops the walk. So cloud placeholders (OneDrive files not on this computer) are refused too, until a later release lists the tags that are safe. As a last check the deepest existing part must really land inside the folder (canonical path), which also catches a link the attribute did not show (found with Wine, which serves symbolic links without the reparse attribute) |
| the ignore list under another spelling | `.SSH`, `Node_Modules`, `.LinkIgnore`, `.ſsh`, `.gıt-credentıals` | every line of the ignore list is matched without regard to letter case on NTFS, and letters that NTFS upper-cases to a plain ASCII letter (`ſ`, `ı`) are folded first |

Also hidden on every system now, beside the Unix and Mac names: the Windows places of browser profiles and saved logins (`AppData\Local\Google\Chrome*`, `Chromium`, `BraveSoftware`, `Microsoft\Edge*`, `AppData\Roaming\Mozilla`, `Opera*`,
`gnupg`, `Microsoft\Credentials`, `Protect`, `Vault`) and `NTUSER.DAT*`. The program's own settings folder, when it lies inside a shared folder, is hidden under its Windows path (the lines of the ignore list use `/`, not `\`).

Confinement while a path is in use: the folders of a resolved path (the share's root and every folder above the last part) are opened without following a link, judged again through the open handle (reparse point or not), and held open without delete sharing until the request is done, so on Windows no one can rename, replace or delete them in between; the last part is opened without following a link (`FILE_FLAG_OPEN_REPARSE_POINT`) and the open handle is asked whether it is a reparse point. This relies on Windows' sharing rules and is checked here only with a stand-in file system and, for the last part, a real symbolic link on Linux; it is checked on a real Windows computer in W-4. What it does not cover, and says so: a process on the same computer that holds delete rights on a folder and swaps the last part for a link after the open handle was judged (the open file is the file that was judged).
this computer could do it), and anything about a real NTFS volume that only a real Windows computer shows (it is not checked under Wine; see below).

## Opening a peer's folder (mount)

`hopwire mount <peer> [X:]` opens the folder a paired Mac, Linux, Raspberry Pi or Windows computer shares with this one as a drive letter (the letter asked for, or the first free one from `Z` down to `E`); `hopwire unmount [<peer>|X:]` takes it away.
Nothing is installed and no administrator is needed: it is the same small WebDAV server a Mac opens with `mount_webdav` (`crates/link-mount/src/webdav.rs`), opened with the system's own `net use`. Nothing changes for a Mac, Linux or Pi computer, and no pairing is redone.

* **What runs.** `mount` starts itself again in the background (our own program and arguments, started detached, with no console), which dials the peer like every command, lists the folder, starts the server on `127.0.0.1` (a port the system picks, a random secret as the first part of every address; a request whose `Host` is not that address is refused;
  nothing else listens), and runs `net.exe use X: http://127.0.0.1:<port>/<secret>/ /persistent:no` from the Windows system folder (never found through a search path, never `cmd`, one argument each, no password, no prompt). `/persistent:no`: the drive is not made again at the next sign-in, when the server behind it is gone.
  The program also asks `sc.exe query WebClient` whether the WebClient service is there. The program lists `net use` to see that the drive is there and to find the drives it made: a drive is its own only when it is that letter, on that port, on 127.0.0.1 (a network drive, or another letter, is never taken away).
* **Close.** `unmount` asks the background process to close the folder by making the file `mount.close` in the computer's settings folder (Windows has no signal to send to a process with no console; the process looks for the file four times a second and takes it away), and waits. The process sends what is unsent to the peer, then runs
  `net use X: /delete`; with files open in the drive it says so ("X: is in use; close what is open in it") and leaves it open. `--discard` drops unsent changes as on every system. A process that keeps a folder open holds `mount.lock`, shared with no one, so another process can see it is still there; if it was killed, `unmount` finds the drive in `net use`, takes it away with `/delete /y` and clears what the process left.
  Closing the drive from another window (`net use X: /delete`) ends the process and its server within a few seconds.
* **A lost connection.** The peer going away, or this computer sleeping, is what a Mac and a Linux computer see too: files already opened keep opening, the others fail within 10 seconds, the listing stays, and it comes back by itself ("cannot reach <peer>; reconnects by itself" in `status`/`mount`). Every call to `net` and `sc` has a deadline (30 seconds to connect or disconnect, 10 for a list or a query), so a Windows that does not answer is said plainly and never waited for.
* **The limits, said when a folder opens and in `hopwire mount --help`.** (1) The WebClient service must be running; Windows usually starts it when a folder is opened (unless it is disabled); if it is not there, the words say how to start it (`Start-Service WebClient` in a PowerShell opened as administrator, or `net start webclient`) and, on Windows Server, how to install it (`Install-WindowsFeature WebDAV-Redirector`).
  (2) Windows refuses files over 50 MB by default (a copy fails with "The file size exceeds the limit allowed and cannot be saved"; an administrator can raise `FileSizeLimitInBytes` of the WebClient service); `hopwire cp` moves big files. (3) A big folder is slow: Windows asks for every listing and fetches a file whole when it opens it. (4) Microsoft has marked WebDAV in Windows as deprecated: it works today and may be taken out of a later Windows.
* **What it does not change.** The shared folder's rules hold through WebDAV: the request goes to the same `Vfs` the Mac and Linux mounts use, and from there to the peer's folder, where `Root::resolve` (relative, normalised, no symbolic link, the ignore list, the NTFS rules above when the folder is on a Windows computer) answers for every path; nothing outside the shared folder is reachable, and a folder is shared only after its owner ran `share` (and with a peer only after `share --with`).
* **The secret in the address.** `net.exe` gets the address in its argument list, which any program of the same user can read while it runs, as `mount_webdav`'s is on a Mac (another user cannot reach a loopback port with a secret path it does not know; the same user could read the files anyway). The address is never printed or logged: whatever `net` says is cleaned of it, and a second time before it is shown. It lasts as long as the folder is open and is new for every mount. No address without a secret is used (anything else on the loopback port could then open the folder).
* **Not checked on a real Windows computer.** What `net use` and `sc query` print, and how Windows' WebDAV client talks to the server (it may ask for things the Mac does not), are written from Microsoft's documentation and are checked here only with stand-in tools and a WebDAV client run by hand. The real check is W-4.

## Where things are kept

Settings and keys live in `%APPDATA%\<name>` (for example `C:\Users\Ann\AppData\Roaming\hopwire`), not under `.config`. If `APPDATA` is not set to a full path the program
stops and says so; it never guesses a folder for keys. Unix and Mac keep `~/.config/<name>` as before. A path typed as `C:\Users\Ann\notes.txt` to `cp` is a file on that
drive, not a machine called `C`; a copy from a Unix computer refuses names Windows cannot hold (`:`, `<`, `>`, `"`, `|`, `?`, `*`, a trailing dot or space, and the reserved
device names `CON`, `NUL`, `COM1` ...) and says which it skipped.

## Key files

On Unix a key file is made mode 0600. Windows has no modes, so the same promise is kept with an access list (`crates/link-core/src/acl.rs`, `winacl.rs`):

* A new file is created already carrying a list that names the signed-in user alone, with full control and inheritance cut off (`D:P(A;;FA;;;<user's SID>)`).
  No byte of a key is written before the list is on the file (`CreateFileW` with the security descriptor; a file that was there gets the list set before anything is written).
* Loading a key file first reads its owner and access list and refuses, with the file's name, the reason and the `icacls` command that fixes it, a file that
  has no list (everyone gets in), takes its access from its folder, lists anyone but the user, SYSTEM or the Administrators group, or is owned by someone else.
  SYSTEM and Administrators are allowed because they can take the file anyway, as root can on Unix.
* The Unix side has no such check on load; its protection is the mode at creation. Windows is stricter here because a file moved or restored from a backup keeps whatever list it had.

## The background service

`hopwire host` (the service for paired computers) runs from a Task Scheduler task made by the same commands that start the service on a Mac or Linux
(`pair`, `share`, ...) and removed by the commands that stop it (`unpair`, `stop`, `remove`). The task is per user, needs no administrator, stores no password
(`InteractiveToken`, `LeastPrivilege`), starts at that user's logon, is started again a minute after it stops, and never runs twice at once.

* **No command removes this task.** `unpair` ends a peer's access but not the service, and neither does `stop` (that is for a cloud machine). The task stays until it is deleted in Task Scheduler (`schtasks /Query` lists it,
  `schtasks /Delete /TN <name> /F` removes it); the same is true of the unit on Linux and the agent on a Mac. The real-machine check removes the task it made itself.
* `schtasks.exe` is run from the Windows system folder with fixed arguments (`/Create /TN <name> /XML <file> /F`, `/Run`, `/End`, `/Delete`, `/Query`). The task itself is an XML file the program
  writes (UTF-16, with a byte order mark), so no path is ever pasted into a command line the Task Scheduler reads as text.
* The program path and the settings folder are written XML-escaped; the arguments are quoted the way Windows splits a command line. A path holding a control character
  or a `%` (the Task Scheduler would expand it as an environment variable) is refused with a message.
* The task starts the program with `--service`, which gives up the console window the Task Scheduler opens.
* `status` asks `schtasks /Query`; its answer is in the language of Windows, so only the English words are read and any other is shown as it is.

## Not yet checked on a real Windows computer

The Windows build is exercised off Windows by unit tests (the settings place, paths, the key-file decision, the service files and commands, the console flags) and by
running `hopwire.exe` under Wine where that works. The real calls (`SetConsoleMode`, the access list, `schtasks.exe`, `CreatePseudoConsole`, the job object, an NTFS volume's own behaviour) are checked on a real Windows computer before a release.

Under Wine 10 (on an Arm computer, through box64) `hopwire.exe` pairs with a Linux `hopwire` through a hub on loopback, runs commands there (exit codes come back) and copies files both ways.
Wine cannot stand in for the key-file check: it rebuilds a file's access list from its Unix mode and never keeps the "protected" mark, so the released program refuses the key file
there (as it should: it cannot tell the file is safe). That one test was switched off in a throwaway build to run the rest. The console modes and `schtasks.exe` have no Wine stand-in at all.
