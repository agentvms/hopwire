# Any paired computer can be the far end (step 4)

Status: **built** ("As built" at the end). Product words below are the placeholders `<bin>` / `<Product>` (`avr::PRODUCT_NAME`, `BINARY_NAME`).
Builds on step 3 (`docs/pairing.md`: the peer list, `peers::guarded/open/connect`) and step 2 (`docs/hub.md`: the relay, `Server::host`, `RendezvousId::derive`).

## What a person types
Two computers are paired (`<bin> pair`). Nothing else works until the owner of a computer says so, on that computer:

    <bin> share <folder> --with <peer> [--read-only]   # the peer may open this folder (read-write, or read-only)
    <bin> allow <peer> shell                           # the peer may open a shell, run commands and copy files here
    <bin> allow <peer> ports                           # the peer may forward ports to and from this computer
    <bin> deny  <peer> shell|ports|folder              # take it back (folder: stop sharing it)
    <bin> status                                       # lists each paired computer and what it may do here

And toward a peer, always allowed once paired (the far end decides what it lets through):

    <bin> mount <peer> [<folder>]      # open the folder the peer shares (default ~/from-<peer>; on Windows a drive letter, the first free one); <bin> unmount <peer> closes it
    <bin> shell <peer>   <bin> run <peer> -- <command>   <bin> cp <peer>:path . / <bin> cp file <peer>:
    <bin> forward -m <peer> <port>     <bin> expose -m <peer> <port>

A name the program knows as a machine (only a program with a hosted platform of its own has any; `hopwire` has none) is that machine; a name only in the peer list is a peer. Nothing changes for a computer with no peers.

- **Off by default.** A fresh pair may do nothing here: no folder, no shell/run/cp, no ports. A channel the peer is not allowed gets its stream closed with no byte; the asking side says
  "<peer> has not allowed this. Its owner can run: <bin> allow <you> shell" (the name is the one this side knows; the far side's name for it may differ, so the words say "this computer").
- **`allow` asks, at a terminal.** "Let <peer> open a shell on this computer as <user>? (y/N)" (ports: "Let <peer> forward network ports to and from this computer? (y/N)"). Only `y`/`yes` turns it on.
  With no terminal on standard input it refuses ("allow needs you at a terminal to answer; nothing was changed") and changes nothing. `deny` and `share` ask nothing (`share` names a folder on the command line: that is the answer).
- **One switch each.** `shell` covers the three channels `shell`, `exec` (run) and `cp`; `ports` covers `fwd` and `rfwd`. The folder is `share`.
- **Unpair ends everything**: `<bin> unpair <peer>` removes the peer's permissions with its list line.

## The permission file
`<config dir>/grants`, 0600, written beside then renamed, changed under the same `peers.lock` flock as the peer list. One line per peer key, absent = everything off:

    <hex key> <flags> [<folder path>]        flags: "-" or a comma list of: shell, ports, folder-rw, folder-ro

The path is the rest of the line (it may hold spaces; a path with a line break is refused at `share`); it is there exactly when a `folder-*` flag is. A line whose key is not in the peer list grants nothing
(it is dropped at the next write). `link_host::grants` reads and writes it (no lock: the caller holds it); `avr::peers` takes the lock.

## The checks
A peer's permission is looked up in the files **again at every decision**, never cached: `grant_of(key)` = the peer list says paired, then the grants line, else nothing.
1. **The handshake** (existing): only a listed peer gets a session. 2. **Every stream open**: the gate asks `grant_of` for the stream's authenticated key and refuses (closes) without it.
3. **The liveness tick** (default 10 s; injected in tests): for every stream the gate let through, a task asks again each tick and closes **that stream** (not the session) when the permission is gone: a shell, a copy, a forward.
   Every folder stream is checked the same way, whatever it asks for (a stream opened before `deny` or `--read-only` cannot write later, and an upload begun then ends with its temp file removed). The session's own tick (existing) closes the whole session of an unpaired key.
4. **Read-only** is enforced where the request is served: `Put`, `Mkdir`, `Remove`, `Rename` answer `Denied` and change nothing. Every path still goes through `Root::resolve` (relative, normalised, symlink-safe, the ignore list); the config folder is hidden when it lies inside the shared folder.
Changing a grant (share again, `--read-only` on or off) takes effect at the next open of a stream; an open `Subscribe` re-checks the folder and read-only state at the tick and ends when they changed.

## The host service
`<bin> host` (hidden, what the unit runs) listens on **nothing**: it is `Server::host` toward the hub, one waiting connection per paired peer (id = `RendezvousId::derive(own key, peer key)`), asked again every 5 s so a new peer gets one and an unpaired peer loses it.
It registers: `mfs` (the shared folder, per peer), `shell`/`exec`/`cp` and `fwd`/`rfwd` behind the gate. Both sign-ins as always: the rendezvous id at the hub, then the Noise handshake against the peer list on both sides.
- **The hub**: the address `pair` was given is saved (`<config dir>/hub`, if there is none yet, `wss://` as given, the `/v1/pair` tail is not part of the base); the service reads that file. No hub: it says so plainly and exits with a message (the unit restarts it every 5 s: a plain line each time is the price).
- **Installed by the CLI** after `pair`, `share --with` and `allow` (not with `--no-service`): a systemd user unit `<prefix>host.service` (Linux, Pi) or a launchd agent `<label>.host` (Mac), through the existing `ServiceManager`; `Restart=on-failure`, `RestartSec=5`.
- **Reaching out** needs no service: `mount`, `shell`, `run`, `cp`, `forward`, `expose` dial the hub's `join` side once, like every command does today (`Conn::dial`), pinned to the peer's key, with the same waits and deadlines.

## Threats
| threat | answer |
|---|---|
| a peer asks for a channel it was not given | refused at open (closed, no byte); nothing runs, nothing is written |
| a permission taken away while a shell is open | the gate closes that stream at the next tick (10 s), and a new open is refused at once |
| an unpaired peer with a session open | the list is read at every open, and the session's tick closes it; `peers::close_sessions` for the same process |
| unpairing here while this computer has a command, copy, forward or open folder toward that peer | `Conn::open` reads the list at every open and answers "not paired"; a watch (1 s) closes every session with that key, so streams opened straight on the session pool (the mount) end too. A folder left open stays known to `unmount` as `unpaired-<id>` while its state folder holds a mount |
| a peer opens a path outside the shared folder | every path through `Root::resolve`; the host never joins a peer path itself |
| a peer-built command | `exec` runs an argv vector (`Command::new(argv[0]).args(..)`), never `sh -c`; the shell is the login shell, or `--shell` if listed in `/etc/shells` |
| a script answers the question for the owner | `allow` needs standard input to be a terminal; a pipe, a file or no input is refused |
| a hostile hub | sees ids and ciphertext only (`docs/hub.md`); cannot pass the handshake |
| a new listener | none: the service only dials out; the direct route's UDP socket is the existing one, only for an introduced peer |

## Rules that change, and the ones that do not
Only the computer opens `exec`/`shell`/`cp`; the program registers no handler for them toward a machine of a hosted platform, so the computer never runs anything such a machine sends.
For a **paired peer** that is reversed, only for what that computer's owner turned on with `allow` at a terminal. Credentials and keys stay out of argv, logs and `Debug`.

## Tests this spec promises
`crates/avr/tests/anyend.rs::any_end_both_ways` (fail-first: there is no `share`/`allow` on the base) on loopback port 0 with the real `link-hub`; one test each for: everything off after pairing; `allow` asks and refuses without a terminal;
`deny` ends an open shell at the next tick and refuses new opens at once; `--read-only` refuses writes, creates, renames, deletes and reads work; ports off until allowed; `status` lists each peer; an unpaired-since computer is refused every channel
including a session that was open; the unit and the plist; `scripts/anyend-check.sh` (the service: one waiting connection per peer, a new peer, an unpaired one, a restart) and `scripts/anyend-netns.sh` (two computers in network namespaces and a hub in a third, the real programs, both ways).

## As built (what the code settled where the text above left room)
- **Where it lives:** `link_host::grants` (the file), `link_host::peer` (registers the peer channels), `link_remote::gate` (the gate around `exec`, `shell`, `cp`, `fwd`, `rfwd`), `link_files::serve::serve_for` (the folder, per key, read-only, re-checked at the tick),
  `link_core::Stream::closer` (ends one stream from outside: the only thing `link-core` gained), `avr::anyend` (the commands, the service, the dial target of a peer), `avr::peers` (`grant_of`, `change`, grants removed with the pairing), `avr::service` (`HOST_ID`).
- **The gate refuses by closing.** A refused stream is dropped: the other side sees it close before any byte, and says "<peer> has not allowed <thing> (or its program is too old)". `link_remote::connect::set_far_end` names the peer for the whole process (one command talks to one far end).
- **The folder** is opened afresh at every stream (`Root::open_hiding`: the ignore file is read again), and a `Subscribe` starts a watcher of its own, so nothing watches a folder nobody follows. Read-only answers `Denied` before the body of a `Put` is read.
- **The direct route between peers (step 5).** The relay carries the introduction and is the fallback; a direct route between two paired computers is tried as for a machine (`docs/direct.md`, "Between paired computers"), `direct=off` in `<config dir>/peer-config` (or `AVR_DIRECT=off`) keeps everything on the relay, and `<bin> route <peer>` / `status --detail` show each connection with its route and byte counts.
- **`pair` keeps the hub** (`<config dir>/hub`, written only when there is none) and starts the service (not with `--no-service`); `share --with` and `allow` do the same. Nothing is installed by a command that did not change what a peer may do.
- **The service unit** is `<unit prefix>host.service` / `<label>.host`; `<bin> host` is hidden from `--help`. The unit and plist text are golden-tested.
- **Tests:** `crates/avr/tests/anyend.rs` (the real `link-hub` crate on loopback port 0; `any_end_both_ways` is the fail-first), unit tests beside `grants` and `peers`, `link-core/tests/connection.rs` (the closer),
  `scripts/anyend-check.sh` (the service on loopback: a loop stands in for the unit's restart, there is no user systemd the script may use) and `scripts/anyend-netns.sh` (sudo; three network namespaces, real programs, real FUSE mounts, both ways; **namespaces on one computer, not separate machines**).
