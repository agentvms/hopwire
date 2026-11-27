# Pairing two computers with a short code (step 3)

Status: **built** ("As built" at the end). Product words below are the placeholders `<bin>` / `<Product>`
(`avr::PRODUCT_NAME`, `BINARY_NAME`); the wire labels do not contain the product name, so renaming it changes no wire byte.

## What a person does
- Computer A: `<bin> pair [--name NAME] [--hub URL]` prints a code such as `7-violet-anchor` and waits.
- Computer B: `<bin> pair 7-violet-anchor [--name NAME] [--hub URL]` (or `pair -`: the code is read from stdin).
- Both print "paired with <name>" and the peer's key fingerprint, and each has the other in its **peer list**. `<bin> unpair <name>` works from either side.
- Pairing needs a hub: the mailbox service of step 2. The protocol is `docs/mailbox.md`, **built against it exactly**
  (WebSocket `<hub>/v1/pair`). The hub is `--hub`, else the one line in `<config dir>/hub`, else the program's default hub (`hub.tnyforge.com` for `hopwire`; a program with a platform of its own has none and gives a plain error). `wss://` only, except `ws://` to a loopback address (tests). The hub is untrusted: it relays opaque bytes and learns nothing secret.
- Pairing adds no listener (outbound to the hub only). The peer sessions it prepares use the existing handshake, unchanged.
- **Scope, stated plainly:** the CLI's `unpair` is **local removal only** in step 3. The online unpair notice from the CLI is deferred to a follow-up (lead's scope cut); the library channel and its test are built, but the notice is **not** counted as delivered (section 6).

## 1. The code
`<n>-<word>-<word>`: `n` is the mailbox number the **hub assigns** (`Opened`; 1 to 99999 today, so at most five digits); the words are drawn uniformly and independently by A (ring CSPRNG) from a
list of **256** lower-case ASCII words of 3 to 8 letters, none a prefix of another (`crates/avr/src/pairwords.rs`; a test checks these properties). The words carry 16 bits; `n` is public.
Input is trimmed, lower-cased, and `-`, space or `_` separate the three parts; the canonical form `7-violet-anchor` is the PAKE password.
A word not in the list, or a shape that does not parse, is rejected by B locally, before the hub is contacted (no guess is spent). What 16 bits buy, and what they do not, is section 7.

## 2. The hub's mailbox protocol, as it is (`docs/mailbox.md` @ `dac232a`; the fake hub in the tests implements exactly that page)
One WebSocket per side to `<hub>/v1/pair`; each message is one binary frame `[type u8][body]`, at most 2048 bytes in all, whole numbers big-endian. Types: `1 Open` (A→hub), `2 Opened{n u32, ttl_s u32}`, `3 Claim{n u32}` (B→hub), `4 Claimed{ttl_s u32}`, `5 Joined` (hub→A),
`6 Msg{bytes}` (relayed unchanged, in order, only after `Joined`), `7 Close{reason u8}`, `8 Err{reason u8}`. Reasons: 1 unknown, 2 full, 3 expired, 4 closed by the other side, 5 malformed, 6 busy. The first frame must be `Open` or `Claim`. The honest hub gives a mailbox two sides at most (first claimer wins),
closes it when either side sends `Close` or drops, expires it 600 s after `Open` (never extended), does not reuse the number for 10 minutes, and keeps at most 16 messages / 32 KiB in flight.
- **The hub enforces nothing the client relies on.** Every guarantee in sections 4 and 7 is a client rule that holds against a hub that ignores all of the above.
- **What the hub learns:** the number `n` (it assigns it), both addresses, timing, message sizes (the sealed part is padded to a fixed size), the two PAKE messages and the confirmation MACs. Never the words, a static key, a name, or `K`. The number is public by design and not derived from the words.
- **Order.** Each side sends exactly three `Msg` in this order: `pake` (33 bytes), `confirm+data` (section 4), `done` (1 byte). A side reads the peer's messages **in order from one reader** and may receive the next before it has sent its own (the peer's pake and confirm+data can arrive together):
  it keeps what it has not used yet and processes it in turn; a message of the wrong size or order ends the attempt. Nothing is dropped or skipped because it arrived early.
- **Hub answers:** `Err unknown` → "no such code (it expired, was used, or was mistyped)"; `Err full` → "that code is in use by someone else, or the hub is full; start again"; `Err busy` → "the hub is busy; try again later"; `Err expired` → "the code expired";
  `Err malformed` or any frame we cannot parse → fail ("that is not a mailbox hub"). `Close` from the hub (reason 4 or 3) before the commit point ends the attempt. Nothing is retried: a dropped connection is the end of the attempt.
- The client sends `Close` and drops the connection on any failure and after the courtesy wait of section 4. A third party who claims first, or closes a mailbox, ends the attempt (denial, or at most one guess, section 7).

## 3. PAKE and key schedule
- `spake2` (RustCrypto, 0.4), `Ed25519Group`, **asymmetric**: A is `start_a`, B is `start_b`; password = canonical code (utf-8); identities `link-pair/1 opener` and `link-pair/1 claimer`.
  (Decided: asymmetric, not symmetric: the mailbox already fixes the roles and it removes a reflection case.) A peer message equal to our own is rejected. Messages are 33 bytes, `K` is 32 bytes.
- Role bytes: `0x41` = A (opener), `0x42` = B (claimer); in every MAC and AAD below the role is the **sender's**.
- `T` = SHA-256 of `"link-pair/1 transcript" ‖ n (u32 BE) ‖ msgA ‖ msgB`.
- HKDF-SHA256 (ring), salt empty, ikm `K`, info `"link-pair/1 " ‖ label ‖ T`, labels `confirm-a`, `confirm-b`, `data-a`, `data-b`, `pair-secret` (32 bytes each).
- Confirmation MAC (HMAC-SHA256 under `confirm-x`, 32 bytes) over `"link-pair/1 confirm" ‖ role ‖ T`, sent in front of the sealed data. Data: ChaCha20-Poly1305 under `data-x`, nonce 12 zero bytes, AAD `"link-pair/1 data" ‖ role ‖ T`.
  **Each `data-x` key seals exactly one message and no code path seals twice** (no retry re-seals; a retry is a new run with new keys).
- `spake2` is the only new crate (pure Rust, avr only); HKDF, HMAC, AEAD and the CSPRNG come from `ring`. No OpenSSL, nothing native.
- Secrets (`K`, the derived keys, the SPAKE state, the code) live in types that redact themselves, are zeroed on drop and never reach argv (except the code on B, section 7), logs or `Debug`.

## 4. Message flow and the clock
1. A: `Open` → `Opened{n, ttl_s}`, prints the code and waits. B: `Claim{n}` → `Claimed`; A gets `Joined`. Each side then sends its `pake`; both compute `K`, `T` and the keys.
2. **Confirm + exchange, one message each way:** `MAC ‖ sealed`: the MAC proves the sender holds `K`; the sealed part carries `ver=1 | static public key (32) | name_len u8 | name (utf-8)`, zero-padded to 128 bytes.
   The static key is the computer's existing `device.key` public half (the Noise key the link handshake uses, in both roles). A wrong guesser cannot derive the key it is sealed under.
   The guarantee is exactly this: **the receiver verifies the MAC (constant time) before it decrypts anything, and nothing is decrypted, validated or persisted before that.**
3. A bad MAC → `Close`, drop the connection, print "pairing failed: the code did not match, or someone else tried first. Nothing was saved. Start again for a new code.", write nothing, exit.
4. **Commit point:** the peer's MAC verified, its data opened and validated (section 5), *and* the local deadline not passed. Only then are files written (section 5); then `done` is sent and the peer's is awaited for 3 s as a courtesy; then `Close`.
- **One attempt per invocation.** A run is one PAKE exchange; any failure, timeout or lost connection ends the process with nothing kept. No automatic retry, no reconnect, no resume. A person who runs it again gets a new code (A) or must use a new code (B, section 7).
- **Clocks (monotonic, local, absolute; injectable in tests).** A's deadline `D_A = t_open + 600 s`, where `t_open` is when A sent `Open` (not the `ttl_s` the hub reports). `D_A` caps **every** later step of A, including the commit: A checks `now < D_A` immediately before writing and writes nothing otherwise.
  A joined at 9:59 therefore has one second, not a fresh 60. B cannot know the code's age; the hub's `ttl_s` is unauthenticated, so B uses it only as a **local wait bound**: `D_B = t_claim + min(ttl_s, 600 s)`, never more, capping all of B's later steps.
  The code's real lifetime is A's `D_A` plus an honest hub's expiry.
- **Every wait has a deadline:** WebSocket connect 10 s; `Opened` 10 s after `Open`; `Claimed` 10 s after `Claim`; A waits for `Joined` until `D_A`; after `Joined`/`Claimed` each step completes within 15 s of the previous one and the whole run within 60 s;
  all clamped by `D_A` / `D_B`. The courtesy `done` wait is 3 s. A hub that stalls ends the attempt at that deadline.
- **What "nothing written" means:** any failure or deadline *before the commit point* writes nothing. *After* it nothing is undone; a missing `done` is a warning only (section 5). No other line claims more.

## 5. What is stored (and the rules for it)
- The **peer list** `<config dir>/peers`: the existing device-list format, `<hex key> <name>` per line, 0600, written beside then renamed (`link_host::devices`; a small `add`/`remove` is added there).
  Read-modify-write holds an exclusive `flock` on `peers.lock` (5 s deadline). Existing lines are untouched. The same key twice is one line (re-pairing updates the name). A key equal to our own is refused.
- The **name** the peer announced is untrusted text: cleaned with the machine-name rule (`store::tidy_name`: lower-case letters, digits, `-`, `_`, `.`; at most 32; no line break or space can reach the file) and, if another peer has it, gets `-2`, `-3`.
- The **pair secret** (`pair-secret`, derived on both sides, never sent; Decided: equivalent to exchanging a random secret, one fewer thing on the wire) is in `<config dir>/peer-secrets`, `<hex peer key> <hex secret>`, 0600, never in the peer list. Its only use in step 3 is the unpair notice; it is **not** a relay or rendezvous id (section 7).
- **Write order, under the lock:** (1) the peer list entry (this is the local side's commit: from here the peer is authorised); (2) the secret. A failure at (1) leaves both files as they were and the pairing has failed.
  A failure at (2) is reported as "paired, but the pair secret could not be stored; an unpair notice from or to <name> will not verify" and the pairing stands. On a **re-pair** of a key already listed, (1) updates the name and (2) replaces the secret; if (2) fails the old secret stays (the notice then fails to verify; reported the same way).
- **Partial completion across two computers cannot be made all-or-nothing.** If a side commits and the other's "done" does not arrive in 3 s it prints "<name> did not confirm that it finished; check its peer list, or run unpair". A half pair is inert: a side that does not list the other refuses it on every channel and never dials it.

## 6. Unpair
- `<bin> unpair <name>`, under the same lock: (1) rewrite the peer list without the line (**authorisation ends here, before anything else**), (2) remove the secret. A failure at (2) is a warning; the peer is already out. Exact on the name; unknown name → error listing the names.
- **"Refuses every channel at once" means the list is re-read at every decision point, never cached and never waiting for a tick:**
  (a) every incoming handshake (`devices::allowed`, existing); (b) every **inbound channel open** on a peer session: the handlers `avr` registers for peers are wrapped (`peers::guarded`), the wrapper checks the stream's authenticated remote key in the file and,
  if gone, refuses the stream and **closes the session** (link-core gains a general `Session::close()`); (c) every **outbound open** through `peers::open` and every dial through `peers::connect`: the pinned key is looked up in the file each time; absent → "not paired", session closed;
  (d) in the same process, `unpair` also closes live sessions to that key at once. A stream **already open** and mid-flight ends at its next request or channel open, or at the existing liveness tick (default 10 s) at the latest, whichever comes first; nothing new can be opened from the moment the file changes.
- **Notice (library only in step 3):** channel `unpair`: the unpairing side sends `HMAC(pair-secret, "link-pair/1 unpair" ‖ my key ‖ your key)`; the receiver removes **only the session's own authenticated peer** (never a key or name taken from the message) if it verifies, answers ok; 5 s deadline.
  **Decided (lead, scope cut):** no command in step 3 keeps a peer session open, so the CLI sends no notice; its message is "removed; <name> is not told and will find out when it next connects". The follow-up lets the holder of a session read the secret into memory at session start and send the notice when the list changes. This is not counted as done.

## 7. Threats and decisions
- **One guess means one per honest endpoint invocation, not one per code, and nothing the hub does is relied on.** The honest hub's policy (two sides, first claimer wins, close on drop, number not reused) means a third party who learns `n` can claim before the real B and run **one** guess against A.
  A malicious hub can do more: run its own B against the real A with guess g1 *and* its own A against the real B with guess g2, never forwarding between them and ignoring every `Close`, collecting one confirmation from each. So a code withstands up to **two** guesses,
  success probability at most 2·2^-16 ≈ 3·10^-5 per code. **Decided and accepted** (the owner's design is a short code). What the client does about it:
  A runs one exchange and exits (a squatter who claims first costs the real pairing one failure: denial of service, not a leak; the person starts again with a new code). **B refuses to use a code twice**: it keeps SHA-256 of every code it tried in `<config dir>/pair-spent`
  (0600, entries older than 10 minutes dropped) and says "that code was already used; ask for a new one". There is no automatic retry anywhere (section 4). A different string typed by the person (a typo fixed) is a new guess by a person and is accepted.
  After a bad MAC each side sends a best-effort `Close`, drops its connection and sends nothing more, whatever the hub does.
- **A successful guess is not detected by the victim endpoint:** if the hub guesses right against A, A prints "paired with <attacker's name>". The other person's computer shows a failure or never finishes, and both print the peer's key fingerprint so the two people can compare it out of band. Accepted.
- **No relay identifier comes from pairing.** The pair secret defined in section 3 is used only for the unpair notice (section 6). Pairing defines no relay or rendezvous id and nothing in step 3 depends on the pair secret for one; the relay rendezvous id of a later step is an HMAC of the X25519 static DH of the pair's two keys (step 2's design),
  which both sides can compute from the peer list alone. If a later step wants a different use of the pair secret it must say so in its own spec.

| threat | answer |
|---|---|
| hub or network watcher reads | sees only PAKE messages, MACs and fixed-size ciphertext (section 2); the words never leave the two computers |
| offline brute force | the PAKE gives no offline test; a confirmation MAC made under a wrong guess tests nothing else |
| man in the middle | cannot pass the MAC without the code (up to two online guesses, above); static keys travel only sealed under keys derived from `K` |
| replay of an old session | fresh SPAKE scalars per run; `T` binds both messages and `n`; an old frame fails the MAC |
| late use of a code | A refuses to commit after `D_A` (10 min from its own `Open`); B's bound is local only; an honest hub also expires the mailbox at 600 s |
| stalled or lying hub | a deadline on every wait, clamped by `D_A`/`D_B`; nothing written before the commit point |
| a hostile name | tidied; cannot add a line or a path; the peer list's format is unchanged |
| code visible in `ps` on B | the code is given on B's command line, a narrow exception: single-use, 10 minutes, at most two guesses; `pair -` reads stdin instead. It extends to no key, credential or persistent secret. |
| a typo in `n` reaches someone else's mailbox | B claims it if it is open: A fails its MAC and starts again, B fails; accepted (denial, not a leak) |
| hub full, busy, gone, or too many tries | `Err` / no answer end the attempt with a plain message; nothing is written, nothing is retried |

## 8. Tests this spec promises (loopback port 0, a fake hub that implements exactly `docs/mailbox.md` @ `dac232a` and records every frame, injected clock)
`pair_then_session` (fail-first: no `pair` on the base); wrong code fails on both sides, nothing written, both close, the mailbox is gone and a later B with the right code gets `Err unknown`; B refuses a code it already used;
expired code fails; **B joining just before `D_A`**: A writes nothing after it; **a hub that never answers** `Open` or `Claim`, or goes silent after `Joined`, ends within the stated timeouts; **a hub reporting a huge `ttl_s`** cannot extend B past 600 s;
**batched delivery**: the peer's `pake` and `confirm+data` arriving back to back are both used, in order; the hub's recorded frames hold no static key, secret or code; a **malicious relay** that splits A and B (its own B against A with g1, its own A against B with g2) and ignores every `Close`:
each endpoint fails, sends nothing after the failure and writes nothing; `Err full`, `busy`, `unknown` and `expired` give their messages; unpair on either side refuses every channel, **tested while a session is serving traffic, with a one-hour liveness interval**
so only the per-open check can be the cause, and without advancing the clock; the in-process unpair closes the session at once; a never-paired computer is refused; the peer list stays in the device-list format (`link_host::devices::read` parses it, 0600);
the notice removes only the sender; `check-public.sh` stays green.

## As built (what the code settled where the text above left room)
- **One command name.** `<bin> pair` already meant "save a machine's address, key and credential" (`--machine`, `--machine-key`, `--credential-file`). With any of those flags it is still exactly that;
  with none of them it pairs by code (`[CODE]`, `--hub`, `--name`). The parser refuses a mix.
- **When the claimer spends a code:** right after `Claimed`, before its first PAKE message (`pair/run.rs`), as one check-and-mark under `peers.lock` (`spent::reserve`; the list is rewritten beside and renamed), so two runs with one code cannot both send a first message. A code the hub never answered for, or that was refused before that point, can be typed again.
- **The deadline is checked under the storage lock:** `peers::add_gated` asks "has the code expired?" after it holds `peers.lock` and right before the list is written, so waiting for the lock cannot carry a commit past it.
- **Fingerprints are labelled:** each side prints "its key fingerprint" (the peer's) and "this computer's"; the person checks that one matches the other's, both ways. (Section 7's "both print the peer's fingerprint" read as two different values; now each is told what it is.)
- **Debug never prints a secret:** `Unpaired` and `Code` redact themselves, like `Secret32`.
- **Where it lives:** `crates/avr/src/pair/` (`wire`, `code`, `crypto`, `exchange`, `run`, `hub`, `spent`, `cli`), `pairwords.rs`, `peers.rs`; `link_host::devices` gained `upsert` and `remove`; `link-core` gained `connect_ws` (a bare WebSocket, no
  credential, no handshake), `Session::close` and `Stream::session`. The exchange is generic over a `Wire`, which is how the tests put a hub that splits the pair under it.
- **Library, not CLI, in step 3:** `peers::guarded`/`handle` (the per-open check), `peers::open`, `peers::connect`, `peers::close_sessions`, and the unpair notice (`peers::send_notice`, `peers::serve_notice`). No command keeps a peer session open yet, so none calls them.
- **Tests:** `crates/avr/tests/pair.rs` (fake hub in `tests/common/hub.rs`), unit tests beside the modules.
