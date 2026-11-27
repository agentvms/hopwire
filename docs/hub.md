# link-hub: a meeting point and relay anyone can run

`link-hub` is one program for one server. Two computers that know each other's keys (a computer and a machine, or two peers) both dial **out** to it,
and it does three small jobs so they can reach each other when neither can listen:

1. **STUN** on UDP 3478: tells a program the public address it sent from (the direct route needs it, `docs/direct.md`).
2. **A relay**: two programs that present the same *rendezvous id* are joined, and the hub copies their WebSocket messages. The Noise handshake
   and everything above it (`docs/protocol.md`) run between the two programs, so the hub carries ciphertext and learns nothing else.
3. **A pairing mailbox** (`/v1/pair`): a short-lived place for two computers that share only a code to swap a few small messages (`docs/mailbox.md`).

It keeps counts only, nothing about who anyone is, and **writes nothing to disk** (the one exception is the certificate cache of `--domain`, below).

## Run it
    link-hub --domain hub.example.com

The name must point at the server, and **443/tcp and 3478/udp** must be reachable from the internet. The hub gets a certificate for the name from Let's Encrypt
by itself (TLS-ALPN-01 on port 443, rustls with the ring provider; no OpenSSL, no other program, no second port) and renews it. Other ways:

    link-hub --cert chain.pem --key key.pem [--bind 0.0.0.0:8443]    # a certificate you have
    link-hub --plain [--bind 127.0.0.1:8080]                         # no TLS here: only behind your own TLS proxy (see "Behind an existing reverse proxy")

As a service that survives a reboot, with the flags you gave it:

    link-hub --domain hub.example.com --print-systemd-unit | sudo tee /etc/systemd/system/link-hub.service
    sudo install -m 0755 link-hub /usr/local/bin/link-hub
    sudo systemctl daemon-reload && sudo systemctl enable --now link-hub

The unit runs it as a throwaway user (`DynamicUser`), with the one capability that binding a port below 1024 needs (granted when the port is one, such as the default 443, whichever way the certificate comes), a read-only system, no home folder, a private `/tmp`,
512 MB of memory at most, and `StateDirectory=link-hub` (the certificate cache, `/var/lib/link-hub`). Open the two ports in the host's firewall (`ufw allow 443/tcp`,
`ufw allow 3478/udp`) and the provider's. `journalctl -u link-hub` shows one line of totals a minute when anything changed: never an address, an id or a name.

`--domain` takes an optional `--acme-email you@example.com` (Let's Encrypt writes to it before a certificate runs out). STUN answers on UDP 3478 on every address (`--stun-bind ADDR` moves it, `--no-stun` turns it off).

### What it writes
Nothing, in `--cert` and `--plain` mode: a test runs the real program with empty working, home and temp folders and a file-size limit of zero and checks they stay empty.
With `--domain` the only thing written is the hub's own certificate and its Let's Encrypt account key, under `--acme-cache` (default `/var/lib/link-hub`), because asking again on
every restart would hit Let's Encrypt's rate limits. Nothing about a visitor is in it. `--acme-test-directory` uses Let's Encrypt's test directory (certificates nobody trusts) for trying the setup.

## The rendezvous id (what the two programs present)
A pair is a computer's device key and a machine's key. Each side holds its own private key and the other's public key, so each can compute the same secret and
nobody else can:

    secret = X25519(own private key, other's public key)          (the same value on both sides)
    id     = hex( HMAC-SHA256(key = secret, message = "link/rendezvous-1") )     (64 lowercase hex characters)

Nothing new has to be set up and nothing is stored: it works for computers already set up and for peers paired by code (pairing yields the same two keys). The id is a
fingerprint of a secret the hub does not have. Anyone who learns an id (say from a log) can wait at the hub under it, but cannot get past the handshake: the machine
checks the device's key against its list, the computer checks the machine's key against the one it pinned.
(`link_core::RendezvousId::derive`.) A hub cannot tell a wrong id from an unknown one, and does not need to.

## The relay
Both sides open a WebSocket to the hub:

| Address | Who | What happens |
|---|---|---|
| `<hub>/relay/<id>/host` | the side that waits (the machine: `link_core::Server::host`) | Upgraded at once, then it waits cheaply: the hub pings it every minute and drops it if a ping goes unanswered a whole interval. |
| `<hub>/relay/<id>/join` | the side that arrives (the computer: a `link_core::Client` with a `RelayDialer`) | Held, **before** the upgrade, for up to 10 seconds for a host of that id; then joined, or answered `503` (`Retry-After: 10`). |

Messages are copied both ways, unread, in order, one at a time per direction. A host that has several waiting connections (the computer keeps three sessions up) is joined to
one joiner per connection, first come first served. A host never receives a joiner of another id.
An id that is not 64 lowercase hex characters is `404`, like any other address the hub does not know.

Answers a client can get at the door (plain words in the body, and `link_core::Error::Hub(words)` for a `429`): `404` no such address; `429` this pair used its month, too many
connections from this address, or too many waiting for this pair; `503` nobody there, or the hub is full. In the middle of a session a limit closes both connections with the same
words in the WebSocket close reason.

### What the machine does
`Server::host(HostConfig, ...)` listens on **nothing**. For each device it lists it dials out and waits (3 connections per id by default, one attempt at a time per connection, the existing
back-off, every wait with a deadline). When a computer arrives the usual handshake runs on that connection and the connection becomes a session; the program dials a new waiting one at once.
`Server::bind` is unchanged and still binds 127.0.0.1 only. Both give a `Server` with the same sessions, handlers and `enable_direct`: the direct route is introduced **inside** a relayed
session exactly as inside a platform one, and a relayed pair moves to a direct route when one comes up.

### The two sign-ins
A relayed connection is signed in twice, as every connection is: the rendezvous id at the hub (it stands where the platform's front-door credential stands: it gets a connection to the other
program and nothing more), then the device-key handshake, checked by both sides before any channel opens. The hub never sees plaintext.

## Limits
Each is a flag and each has a test. The fair-use ones are **off** unless set, so a self-hosted hub is not limited; `--hosted-limits` sets the numbers a hosted hub starts from.

| Limit | Flag | Default | Past it |
|---|---|---|---|
| relayed data per pair per calendar month (UTC), both directions | `--monthly-bytes N` | none (`--hosted-limits`: 20 GB) | the close reason / the `429` body say so in plain words |
| speed per pair, both directions, a burst of a tenth of a second allowed | `--rate-mbit N` | none (`--hosted-limits`: 10 Mbit/s) | messages are held back, the pair slows down |
| open connections from one address (an IPv6 address counts as its /64) | `--max-per-address N` | 256 | `429`, in words |
| open connections in all | `--max-connections N` | 20000 | the connection is dropped at the door |
| a relayed pair that passes nothing | `--idle-secs N` | 300 | closed, in words |
| ping of a waiting connection | `--ping-secs N` | 60 | dropped when a ping goes unanswered a whole interval |
| how long a joiner is held for a host | `--join-wait-secs N` | 10 | `503` |
| pairing mailboxes at once | `--mailbox-max N` | 1024 | `Err busy` |
| a request head (and the TLS handshake before it) | fixed | 10 s | closed |
| one message | fixed | 128 KiB | closed |
| handing one message to a side that does not read | fixed | 30 s | the pair is closed |

Memory is bounded without reading anything: the hub holds **one message per direction** of a pair (a side that does not read stops the other from sending, then the pair is closed after the
deadline; `stats().buffered_peak` shows it in a test), at most 16 messages (32 KiB) per mailbox, and counts per address and per pair that exist only while a connection of theirs does.
Pairs the month's cap has been used on are remembered until the month turns, **in memory**: a restart forgets the month. Speed and month are per pair, shared by all its connections.

With `--plain` every connection comes from the proxy's address, so `--max-per-address` counts the proxy: raise it, and limit by address at the proxy (see below).

## Behind an existing reverse proxy
The server may already have something on 443 (Caddy, nginx). Then the hub does no TLS and no ACME: the proxy holds the certificate and passes the hub's traffic through.

    link-hub --plain --bind 127.0.0.1:8080 --max-per-address 100000 [--hosted-limits]

Nothing but the proxy can reach the hub (it listens on loopback). The proxy must (1) pass WebSocket upgrades, (2) not buffer the stream, and (3) allow connections that
last hours: a waiting machine or computer stays connected until its pair arrives. The hub does not read `X-Forwarded-For`, so every connection comes from the proxy's
address: raise `--max-per-address` and limit by address in the proxy if you want a limit. Caddy passes WebSocket upgrades by itself; turn flushing on so nothing waits in a buffer:

    hub.example.com {
        reverse_proxy 127.0.0.1:8080 {
            flush_interval -1
        }
    }

nginx needs the upgrade headers spelled out, no buffering and a long read timeout:

    server {
        listen 443 ssl;
        server_name hub.example.com;
        # ssl_certificate and ssl_certificate_key as usual
        location / {
            proxy_pass http://127.0.0.1:8080;
            proxy_http_version 1.1;
            proxy_set_header Upgrade $http_upgrade;
            proxy_set_header Connection "upgrade";
            proxy_buffering off;
            proxy_read_timeout 1d;
            proxy_send_timeout 1d;
        }
    }

**STUN** (UDP 3478) cannot go through a proxy that speaks HTTP. Let one program answer on that port, never two (the second one fails to bind): either `link-hub` itself (the default; open
3478/udp on the server) or a `link-stun` (the small STUN-only program of this repository) that is already running there, in which case start the hub with `--no-stun`. The programs ask the **same name** for STUN as for the hub,
so the name must point at the server whose port 3478 answers.

## Point the programs at your hub
`hopwire` meets its paired computers at `hub.tnyforge.com` unless it is told another hub:

    hopwire pair --hub wss://hub.example.com/v1/pair        # the first time, on both computers; the hub is written down as one line in <config dir>/hub
    echo wss://hub.example.com > ~/.config/link/hub           # or write the line yourself, before the first `pair`

Every later command reads that one line, so both computers must name the same hub. `wss://` is required, except `ws://` to this very computer (a hub on loopback, for trying it).
STUN comes from the hub's name on UDP 3478 (`AVR_STUN=host:port`, or the `stun` setting, names another; `stun=off` offers host addresses only, `docs/direct.md`).

## What the hub keeps
In memory, while a connection exists: how many connections each address has; for each rendezvous id its waiting connections, its pace and, when a monthly cap is set, the bytes used this
month; for each pairing mailbox its number, its two connections and the (at most 16) messages in flight, then the number alone for 10 minutes. No name, no key, no address next to an id,
nothing in a log, nothing on disk. `link-hub`'s own numbers (`Hub::stats()`, the one line a minute) are totals.

## Future options
- Cloudflare Durable Object relay + stun.cloudflare.com.

## Decided (hub behaviour; the mailbox frames in `docs/mailbox.md` do not change)
- The hub never gives a mailbox a number that an open mailbox holds or that is still in its 10-minute cooldown (a test opens thousands and checks no number repeats).
- No claim token: it would change the `Claim` frame step 3 already speaks. Instead the hub limits **per source** how often it will `Open` or `Claim` (30 tries a minute by default, one bucket for both; past
  it `Err busy`) and counts every mailbox connection against the per-address cap. A test sprays `Claim` over numbers from one source and is cut off.
- The hub is a server program, not a customer's computer or machine, so it listens on a public TCP port and a UDP port by design. Customer-side rules are unchanged: the programs on a person's
  computers still listen on nothing beyond loopback (plus the brief direct-route UDP socket), and in host mode they dial out.
- The relay id derives from the static-static Diffie-Hellman of the two keys (above), not from a stored secret: nothing for existing users to set up, and the pair secret step 3 keeps for `unpair` is not involved.
- The fair-use limits are configuration, off unless set; nothing here deploys or publishes anything.
