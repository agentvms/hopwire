# Hopwire on Windows

Windows is a computer you work from: `hopwire.exe` pairs with other computers (Linux, Mac, Raspberry Pi) and opens a shell on them, runs a command on them and
copies files both ways. A Windows computer is not yet something others can shell into, and folders are not yet mounted on it.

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
| allowing a peer a shell, commands and copies into this computer | no: `allow <peer> shell` says so |
| `mount` | no: it says so (Linux and Mac only) |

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
running `hopwire.exe` under Wine where that works. The real calls (`SetConsoleMode`, the access list, `schtasks.exe`) are checked on a real Windows computer before a release.

Under Wine 10 (on an Arm computer, through box64) `hopwire.exe` pairs with a Linux `hopwire` through a hub on loopback, runs commands there (exit codes come back) and copies files both ways.
Wine cannot stand in for the key-file check: it rebuilds a file's access list from its Unix mode and never keeps the "protected" mark, so the released program refuses the key file
there (as it should: it cannot tell the file is safe). That one test was switched off in a throwaway build to run the rest. The console modes and `schtasks.exe` have no Wine stand-in at all.
