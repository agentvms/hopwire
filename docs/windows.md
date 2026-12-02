# Hopwire on Windows

Windows is a computer you work from: `hopwire.exe` pairs with other computers (Linux, Mac, Raspberry Pi) and opens a shell on them, runs a command on them and
copies files both ways. It is also a computer others can reach: a paired computer whose owner here ran `allow <peer> shell` can open a shell on it, run commands and copy
files, and a folder shared from it can be mounted by a Mac or Linux peer (below). Mounting a peer's folder on Windows is not there yet.

Nothing is published for Windows yet. The program is built (`bash scripts/cross-build.sh x86_64-pc-windows-gnu`, target `x86_64-pc-windows-gnu`, with zig)
so the checks cover it, and `scripts/release-bins` marks it `:build`: it is built, not packed into a release. Every pull request is also linted for it
(`bash scripts/clippy-windows.sh`, part of `scripts/check.sh` when zig is installed).

## What works, what does not

| | Windows |
|---|---|
| `pair`, `unpair`, `status`, `machines`, `route` | yes |
| `shell` (the console in raw mode, size changes sent on), `run`, `cp` (both ways) | yes |
| `forward` and `expose` to a TCP port | yes (a Unix socket target is refused with a plain message) |
| sharing a folder with a peer, allowing a peer ports | yes |
| the background service | yes: a Task Scheduler task at logon (below) |
| allowing a peer a shell, commands and copies into this computer | yes: `allow <peer> shell`, at a terminal, as on every system (below) |
| `mount` | no: it says so (Linux and Mac only) |

## Windows as the far end

Nothing new listens: a Windows computer still only dials out, and a paired peer gets nothing until its owner runs `allow <peer> shell` (or `share <folder> --with <peer>`) at a terminal. The gate
is the same one every system uses (checked when a stream opens and again every tick; `deny` takes it back). Nothing changes for a Mac, Linux or Pi computer, and no pairing is redone.

**Shell.** A pseudo console (ConPTY, Windows 10 1809 or newer) starts Windows PowerShell from the system folder (`System32\WindowsPowerShell\v1.0\powershell.exe -NoLogo`) in the user's folder.
`--shell cmd` (or `powershell`) picks the other one; anything else must be the full path of an existing program that ends in `.exe` (a drive letter and a slash; not a share, not `\\?\`, no name Windows
would read as a device or a data stream, no batch file). There is no `/etc/shells` on Windows, and the shell is never found through a search path. The size is given at the start and every resize is passed on;
the shell's exit code comes back like the Unix pty's (a Windows code is 32 bits and arrives as the same 32 bits; `0xC000013A`, what Ctrl-C gives, arrives as -1073741510). Everything the shell started is in a job object and ends with it.
Every wait has a deadline: a stream that sends nothing is let go after 10 seconds, and output that does not end when the shell does is given 2 seconds.

**Run.** Windows has no argument vector, so `run <peer> -- prog a "b c"` writes one command line by the rules every Windows program reads it with (`crates/link-remote/src/wincmdline.rs`):
spaces, tabs and quotes get quotes, a quote gets a backslash, backslashes in front of a quote or at the end of a quoted argument are doubled, an empty argument is `""`. A table of 30 argument lists and the exact lines
written for them, and every short combination of space, tab, quote, backslash and a few letters, are read back by a reference reader of those rules and must give the same arguments. `cmd.exe` is never in the way: the
program named is the program started (`CreateProcessW` through `std::process::Command`, which writes `"program"` and a space in front of the line handed to it). Refused with a message rather than approximated:
a NUL anywhere, a quote in the program name, a line over 32,000 units, and **a batch file** (`.bat`, `.cmd`, any letter case, trailing dots and spaces ignored): `CreateProcess` runs those through `cmd.exe`, which reads
`& | ^ %` in an argument, and no quoting is safe for that. Run `cmd.exe` by name if that is what is wanted. `& | < > ^ %` and wildcards are passed as they are: `CreateProcess` gives them no meaning, the program may.
No console window opens for a command. Its end is a closed stream: the command and what it started are ended through the job object.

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
| devices | `CON`, `nul`, `COM0`..`COM9`, `LPT0`..`LPT9`, `COM¹ COM² COM³`, `CONIN# Hopwire on Windows

Windows is a computer you work from: `hopwire.exe` pairs with other computers (Linux, Mac, Raspberry Pi) and opens a shell on them, runs a command on them and
copies files both ways. It is also a computer others can reach: a paired computer whose owner here ran `allow <peer> shell` can open a shell on it, run commands and copy
files, and a folder shared from it can be mounted by a Mac or Linux peer (below). Mounting a peer's folder on Windows is not there yet.

Nothing is published for Windows yet. The program is built (`bash scripts/cross-build.sh x86_64-pc-windows-gnu`, target `x86_64-pc-windows-gnu`, with zig)
so the checks cover it, and `scripts/release-bins` marks it `:build`: it is built, not packed into a release. Every pull request is also linted for it
(`bash scripts/clippy-windows.sh`, part of `scripts/check.sh` when zig is installed).

## What works, what does not

| | Windows |
|---|---|
| `pair`, `unpair`, `status`, `machines`, `route` | yes |
| `shell` (the console in raw mode, size changes sent on), `run`, `cp` (both ways) | yes |
| `forward` and `expose` to a TCP port | yes (a Unix socket target is refused with a plain message) |
| sharing a folder with a peer, allowing a peer ports | yes |
| the background service | yes: a Task Scheduler task at logon (below) |
| allowing a peer a shell, commands and copies into this computer | yes: `allow <peer> shell`, at a terminal, as on every system (below) |
| `mount` | no: it says so (Linux and Mac only) |

, `CONOUT# Hopwire on Windows

Windows is a computer you work from: `hopwire.exe` pairs with other computers (Linux, Mac, Raspberry Pi) and opens a shell on them, runs a command on them and
copies files both ways. It is also a computer others can reach: a paired computer whose owner here ran `allow <peer> shell` can open a shell on it, run commands and copy
files, and a folder shared from it can be mounted by a Mac or Linux peer (below). Mounting a peer's folder on Windows is not there yet.

Nothing is published for Windows yet. The program is built (`bash scripts/cross-build.sh x86_64-pc-windows-gnu`, target `x86_64-pc-windows-gnu`, with zig)
so the checks cover it, and `scripts/release-bins` marks it `:build`: it is built, not packed into a release. Every pull request is also linted for it
(`bash scripts/clippy-windows.sh`, part of `scripts/check.sh` when zig is installed).

## What works, what does not

| | Windows |
|---|---|
| `pair`, `unpair`, `status`, `machines`, `route` | yes |
| `shell` (the console in raw mode, size changes sent on), `run`, `cp` (both ways) | yes |
| `forward` and `expose` to a TCP port | yes (a Unix socket target is refused with a plain message) |
| sharing a folder with a peer, allowing a peer ports | yes |
| the background service | yes: a Task Scheduler task at logon (below) |
| allowing a peer a shell, commands and copies into this computer | yes: `allow <peer> shell`, at a terminal, as on every system (below) |
| `mount` | no: it says so (Linux and Mac only) |

, `CLOCK# Hopwire on Windows

Windows is a computer you work from: `hopwire.exe` pairs with other computers (Linux, Mac, Raspberry Pi) and opens a shell on them, runs a command on them and
copies files both ways. It is also a computer others can reach: a paired computer whose owner here ran `allow <peer> shell` can open a shell on it, run commands and copy
files, and a folder shared from it can be mounted by a Mac or Linux peer (below). Mounting a peer's folder on Windows is not there yet.

Nothing is published for Windows yet. The program is built (`bash scripts/cross-build.sh x86_64-pc-windows-gnu`, target `x86_64-pc-windows-gnu`, with zig)
so the checks cover it, and `scripts/release-bins` marks it `:build`: it is built, not packed into a release. Every pull request is also linted for it
(`bash scripts/clippy-windows.sh`, part of `scripts/check.sh` when zig is installed).

## What works, what does not

| | Windows |
|---|---|
| `pair`, `unpair`, `status`, `machines`, `route` | yes |
| `shell` (the console in raw mode, size changes sent on), `run`, `cp` (both ways) | yes |
| `forward` and `expose` to a TCP port | yes (a Unix socket target is refused with a plain message) |
| sharing a folder with a peer, allowing a peer ports | yes |
| the background service | yes: a Task Scheduler task at logon (below) |
| allowing a peer a shell, commands and copies into this computer | yes: `allow <peer> shell`, at a terminal, as on every system (below) |
| `mount` | no: it says so (Linux and Mac only) |

, `NUL.txt`, `con.txt.bak` | the part before the first dot (trailing spaces cut) names a device. `con.txt.bak` is refused on purpose: Windows opens the console for it |
| NTFS system names | `$MFT`, `$Extend`, `$Recycle.Bin`, `System Volume Information` | a list, any letter case |
| 8.3 aliases | `PROGRA~1`, `NOTES~1.TXT` | a part shaped like an alias (up to 6 characters, `~`, digits, up to a 3-character extension) is refused unless the folder's listing holds exactly that name (a listing gives long names, never aliases). A new name in that shape is refused too |
| junctions, symbolic links, mount points, any reparse point | `link`, `link/f`, `link/new` | each part that exists is looked at without following it (`FILE_ATTRIBUTE_REPARSE_POINT`); the first one found stops the walk. So cloud placeholders (OneDrive files not on this computer) are refused too, until a later release lists the tags that are safe. As a last check the deepest existing part must really land inside the folder (canonical path), which also catches a link the attribute did not show (found with Wine, which serves symbolic links without the reparse attribute) |
| the ignore list under another spelling | `.SSH`, `Node_Modules`, `.LinkIgnore`, `.ſsh`, `.gıt-credentıals` | every line of the ignore list is matched without regard to letter case on NTFS, and letters that NTFS upper-cases to a plain ASCII letter (`ſ`, `ı`) are folded first |

Also hidden on every system now, beside the Unix and Mac names: the Windows places of browser profiles and saved logins (`AppData\Local\Google\Chrome*`, `Chromium`, `BraveSoftware`, `Microsoft\Edge*`, `AppData\Roaming\Mozilla`, `Opera*`,
`gnupg`, `Microsoft\Credentials`, `Protect`, `Vault`) and `NTUSER.DAT*`. The program's own settings folder, when it lies inside a shared folder, is hidden under its Windows path (the lines of the ignore list use `/`, not `\`).

What this does not cover, and says so: a part swapped for a junction between the check and the open (the same gap the Unix check has with a symbolic link; the other side has no request that makes a link, so only a process on
this computer could do it), and anything about a real NTFS volume that only a real Windows computer shows (it is not checked under Wine; see below).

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
