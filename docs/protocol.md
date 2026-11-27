# How two computers talk (protocol version 1)

Two layers: a general connection layer (`link-core`) and what runs on it: files (`link-files`), commands, a shell, copies and port forwards (`link-remote`). Pairing and the hub are in `docs/pairing.md` and `docs/hub.md`; who may do what is in `docs/anyend.md`.

## Route
```
computer A  --wss-->  hub (hub.example.com)  <--wss--  computer B          the relay: both dial out, the hub copies messages
computer A  <========= UDP, QUIC, only between the two ==========>  computer B     the direct route (docs/direct.md), tried after the relay is up
```
Both computers dial out; nothing listens on them (but the brief UDP socket of the direct route, `docs/direct.md`). TLS ends at the hub, so everything inside
the WebSocket is encrypted end to end between the two programs (below): the hub carries bytes it cannot read.

## Sign-in (end to end, inside the WebSocket or the QUIC stream)
- `Noise_XX_25519_ChaChaPoly_BLAKE2s`, three binary messages, prologue `agentvms-link/protocol-1` (a fixed label, kept so that every installed program still speaks it).
- Each computer holds a Curve25519 key pair (a file, mode 0600, made once and never replaced). Pairing (`docs/pairing.md`) is how two computers learn each other's public keys.
- Both sides check the other's static key against the list they hold: a computer the other has not paired with is refused before anything is sent or served.
- Removing a peer closes its open connections within one liveness interval and refuses it afterwards; other peers are untouched.
- Every later message is one Noise transport message with a counter per direction: a gap or a replay fails decryption and drops the connection.
- The hub's rendezvous id (`docs/hub.md`) only gets a connection to the other program; the key check above is the sign-in that counts.

## Frames (`link-core::frame`)
`[type u8][stream u32 BE][body]`, all binary, data bodies at most 32 KiB.

| type | name | body |
|---|---|---|
| 1 | Open | `control u8`, channel name (utf-8). Opens `stream` on a named channel. |
| 2 | Data | bytes |
| 3 | Credit | `u32` bytes the receiver consumed |
| 4 | Close | none; travels in the same lane as the stream's data, so it arrives after it |
| 5/6 | Ping/Pong | `u64` |
| 7 | GoingAway | none; the sender is leaving on purpose |

The side that dialled uses odd stream ids, the side that listened even ones. Either side can open streams.

## Sessions, lanes, flow control
- A session is one authenticated connection. A client keeps a few (3 by default); a stream lives on one session for its whole life, which keeps its order.
- Each session has two bounded outbound lanes: `control` is drained first; bulk data is cut into 32 KiB frames, so a control message waits behind at most one.
- Flow control is credit based, a 4 MiB window per stream. A slow reader stops its sender, so memory stays bounded.
- Liveness: a ping every 10 s; a session closes after 30 s with no frame. Every wait on the other side has a deadline.
- Reconnect: for ever, one attempt at a time, exponential back-off with jitter (0.5 s to 60 s). `GoingAway` tells a clean stop from a failure.

## Channels
A channel exists on a session only if a program registered a handler for it, and a session exists only after the sign-in above. A peer that does not know a channel
refuses the `Open`.

| channel | what | who may open it |
|---|---|---|
| `mfs` | the folder protocol: one stream per request; paths are relative, `/`-separated, never absolute, never `..`, `\`, or NUL; the sharing side re-checks every path (symlinks included) against the shared folder (`link_files::Root::resolve`); ignored paths (`.linkignore`, `node_modules/`) do not exist for the other side. `mount` is its client | a paired peer, only after the owner ran `share <folder> --with <peer>` |
| `exec`, `shell`, `cp` | run a command (an argument list, never a shell string), open a login shell on a pty, copy files with a SHA-256 check | a paired peer, only after the owner ran `allow <peer> shell` at a terminal |
| `fwd`, `rfwd` | port forwards, like `ssh -L` and `-R` (loopback only) | a paired peer, only after `allow <peer> ports` |
| `direct` | the introduction of the direct route (candidates, certificate pins) | the computer that dials |

- `exec`: the program is started as `Command::new(argv[0]).args(rest)` in its own process group; no shell reads the text. The exit code is the program's, 128+N for a signal.
  Closing the stream kills the process group.
- `shell`: an openpty pair; the shell is a login shell with no arguments, the person's own or one named only if `/etc/shells` lists it. `TERM` is taken only if it is a plain terminal name.
- `cp`: each file goes to a temporary name beside its place and is renamed after the receiver re-computed the SHA-256 and the size; a mismatch deletes the partial file and fails the copy.
  Names from the other side are cleaned and resolved with `Root::resolve`; an unsafe name ends the copy; always-hidden names (`.ssh`, `.env*`) are skipped and reported.
- `fwd`: the program listens on `127.0.0.1` only for as long as the command runs; each connection is one stream. `rfwd`: the other side binds `127.0.0.1:<port>` (never another address,
  never below 1024) only while the control stream is open. At most 128 connections per forward.
- The permission is checked when each stream opens and again on every liveness tick; `deny` takes it back and ends what is open.

## Folder conflicts
`Put.base` is the version an edit started from. If the receiver's file is no longer that version, its file stays and the other bytes are stored next to it as
`name (conflict from <peer> YYYYMMDD-HHMMSS).ext`. An edit beats a delete: nothing is lost.

## Not in version 1
Full-copy mode, Windows, persisting the index and cache across a restart.
