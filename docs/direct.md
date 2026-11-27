# The direct route

Two paired computers first meet through the hub (`docs/hub.md`): that relayed session is always the fallback. Once it is up, they try to open a direct route: UDP, QUIC, straight between
the two programs. Everything above the transport (the sign-in, frames, lanes, credit, the channels of `docs/protocol.md`) is the same code on both routes. Which route a connection
uses, and how many bytes went over it, is what `hopwire route <peer>` prints.

## Shape
```
signalling:  A <-- relayed session (Noise end to end; the hub sees ciphertext) --> B
data:        A <== UDP, QUIC, one self-signed certificate per side per attempt ==> B
```
A direct session is a relayed session with a different byte pipe: the WebSocket framing runs (without TLS) on one QUIC stream, then the same Noise XX sign-in and frame layer. QUIC supplies congestion
control and loss recovery; Noise supplies the sign-in and the encryption. A peer that does not know the `direct` channel refuses the `Open`; the other side stays on the relay and asks again after 10 minutes.

## Flow
1. The computer that reaches out binds a UDP socket on an ephemeral port, gathers candidate addresses, and sends an `offer` (an attempt id, the SHA-256 of its QUIC certificate, a random token, the candidates) over the relayed session.
2. The other computer binds its own ephemeral socket and answers with its candidates, certificate hash and token, or `no` with a short reason.
3. Both send small probe datagrams (`LINKPUNCH` plus the other side's token) to every candidate of the other every 100 ms for up to 8 s. That opens each router's mapping.
4. The caller starts a QUIC client toward the candidates. Each side pins the other's certificate hash: QUIC completes only with the introduced peer.
5. On the first QUIC stream the usual Noise XX sign-in runs, and the key must be the one that sent the `offer` over the relayed session, or the connection is closed and nothing is served.
6. Probing stops once QUIC is up. An attempt with no signed-in session after 8 s closes its socket and everything it made.

Candidates: the address the computer would use to reach the internet, any address named in `AVR_ADVERTISE`, and one address a STUN server sees (an RFC 5389 binding request from the same socket).
The STUN server is the hub's, on UDP 3478 (`link-hub` answers there unless started with another `--stun-bind`); `AVR_STUN=host:port[,host:port]` or `stun=` in `peer-config` name others,
`stun=off` offers host addresses only. A second STUN server is used only to see whether the router picks one outside port per inside socket (good) or one per destination (symmetric). A hub on this very
computer (loopback) means there is no router in between: no attempt is made unless a server was named.

## What listens
Only a UDP socket, on an ephemeral port, created for an attempt toward an introduced peer and closed when the attempt fails or the direct session ends. Nothing listens when the program has nothing to do or
`direct=off`. No TCP, no fixed port. At most four attempts are set up at once; others are answered `no (busy)` and retry with back-off. A datagram reaches QUIC only if its source is one of the peer's offered
candidates or an address a valid probe came from; everything else is dropped first. Then QUIC demands the pinned certificate; then Noise demands the peer's key. Three checks; none replaces another.

## Route choice and switching
- Each session is on the `relay` or the `direct` route. New streams go to a live direct session when there is one. A stream stays on its session for its whole life, so a switch never breaks a stream in flight.
- Direct liveness: a ping every second, dead after 5 s. On loss the next stream already uses the relay; while on the relay the program retries direct with back-off 1 s, 2 s, ... up to 30 s.
- A command that wants a direct route waits at most 4 s for it before it uses the relay; a mount keeps the relay until the direct route is up, then moves new streams to it.

## Which networks fall back to the relay
Direct works when each side's router keeps one outside port per inside socket (what home routers usually do) or when a side has a public address. It falls back, automatically, when:
- both sides are behind symmetric routers, or one is symmetric and the other port-restricted;
- UDP is blocked on either side (a firewall, a hotel or office network);
- neither side has an address the other can reach and no STUN server is configured.
`hopwire route <peer>` then says `relay (direct not possible: <reason>)` for a network that cannot do it, or `relay (direct failed: <what>)` when something broke.

## Counters and the route command
Every session counts the encrypted bytes it wrote and read (frame headers, the 16-byte tag and what is above them; nothing of WebSocket, TLS, QUIC or IP), from zero when it is made, and knows its two addresses.
Programs that hold sessions write them every half second to `<config dir>/live/` (mode 0600, replaced whole, removed when the program stops); `route` and `status` are other processes that read those files:

      bob: 2 live connections
        route   way  local            remote            sent   received  up
        direct  out  192.0.2.5:51820  203.0.113.7:4000  1894   25186691  12s
        relay   out  127.0.0.1:45426  127.0.0.1:8080    300    290       13s

`way` is `out` (this computer reached out) or `in` (the peer reached this one). `status --detail` adds the same table for every paired computer.

## Settings
`<config dir>/peer-config`, `key=value` lines: `stun=host:port[,host:port]` or `stun=off`; `direct=off` keeps every stream on the relay on this computer (the other end may still try).
Environment: `AVR_STUN`, `AVR_DIRECT=off`, `AVR_ADVERTISE=<ip,...>` to offer extra addresses.

## Trying it on two real computers
The checks in this repository run on one computer. To see the direct route for real: pair two computers through a hub, share a folder both ways, mount it, read a known number of bytes, run a command and open a shell,
then read `route` for each way; repeat with `direct=off` in both, which must show no direct connection.

## Not in this design
Port prediction for symmetric routers, IPv6 privacy-address handling beyond listing the addresses, UPnP and NAT-PMP.
