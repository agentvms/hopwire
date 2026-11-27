# The pairing mailbox (link-hub)

Two computers that share only a short code (pairing by code, step 3) swap a few small messages through the hub before they hold each other's
keys. The hub keeps a short-lived **mailbox** for the two of them. This page is the whole protocol; step 3's client and its fake hub are
built against it, so it does not change in place: a different protocol gets a new path (`/v2/pair`).

The hub never learns the code and does not read a message: what the two sides send is opaque bytes to it (step 3 puts a key exchange and
encryption in them). The hub is not trusted with anything.

## Connection
One WebSocket per side to `<hub>/v1/pair` (`wss://`; `ws://` on loopback in tests). Every message is **one binary WebSocket message**:
`[type u8][body]`, **at most 2048 bytes** in all. Whole numbers are big-endian. A text message, an unknown type, a body of the wrong
size or a message that is too long is answered `Err malformed` and the connection is closed.

| type | name | body | direction |
|---|---|---|---|
| 1 | `Open` | none | opener (A) to hub |
| 2 | `Opened` | `n u32`, `ttl_s u32` | hub to A: the mailbox number and the seconds it has left |
| 3 | `Claim` | `n u32` | claimer (B) to hub |
| 4 | `Claimed` | `ttl_s u32` | hub to B |
| 5 | `Joined` | none | hub to A: B has claimed the mailbox |
| 6 | `Msg` | bytes | either way: the hub passes it to the other side unchanged |
| 7 | `Close` | `reason u8` | either way: this side is done; the hub passes it on as reason 4 |
| 8 | `Err` | `reason u8` | hub to a side: what is wrong. The mailbox is untouched unless the reason says it closed |

Reasons: 1 unknown (no such mailbox, or it is closed), 2 full (it has its two sides already, or the hub holds as many mailboxes as it will),
3 expired, 4 closed by the other side, 5 malformed, 6 busy (too many tries from this address, or the hub is holding as many mailboxes as it will; try later).

## What happens
1. A sends `Open`; the hub picks a free number `n` (1 to 99999, at random) and answers `Opened{n, ttl_s}`. A tells B the number out of band.
2. B sends `Claim{n}`; the hub answers `Claimed{ttl_s}` and tells A `Joined`. A mailbox has **two sides at most**: the opener and the first
   claimer. A later `Claim` gets `Err full` and does not disturb the mailbox. A `Claim` for a number that is not open gets `Err unknown`.
3. From `Joined` on, each `Msg` goes to the other side unchanged and in order. A `Msg` before that gets `Err malformed`.
4. The mailbox is **closed** when either side sends `Close` or drops its connection (the other side is sent `Close{4}`), and when it expires.
   Its number is **not reused for 10 minutes** after it closes, so a late `Claim` finds `unknown`, never a stranger's mailbox.
5. The first message of a connection must be `Open` or `Claim`, within 10 seconds; anything else closes it.

## Limits (defaults; the hub's flags change them)
- A mailbox lives **10 minutes (600 s) from its `Open`**, never extended. At the end the hub sends both sides `Close` with reason 3 and forgets it.
- At most **16 messages and 32 KiB** wait in a mailbox for a side that is slow to read; past that the hub closes it (`Close` 4 to the other
  side, and to the slow one a plain close). The hub never waits for a side that does not read.
- At most **1024 mailboxes** at once on a hub (`--mailbox-max`), and **30 `Open` or `Claim` tries a minute from one address** (reason 6 past that).
- A connection counts against the hub's per-address connection cap like any other (`docs/hub.md`). Every wait has a deadline; the hub
  pings a connection that is quiet and drops one that does not answer.

## What the hub keeps
For a mailbox: its number, the two connections, and the (at most 16, 32 KiB of) messages that are in flight, in memory, until it closes.
For 10 minutes after: the number alone (no address, no content). Per address: a count of tries in the last minute, forgotten after it.
Nothing is written to disk or logged per mailbox or address; the hub's numbers (mailboxes open, messages passed) are totals.
