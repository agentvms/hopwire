# Hopwire

Hopwire connects your own computers. It shares a folder, opens a shell, copies files and forwards ports between two computers you control, with no open port on either and no VPN.
Both computers dial out to a small server called a hub. The hub joins the two connections and cannot read what passes through.

It is made for the Mac in front of you and the Linux box, Raspberry Pi or cloud server somewhere else. It is source available under the Functional Source License (a Fair Source licence):
read it, run it, change it, use it at work; see "Licence" below.

## How it works
- You pair two computers once with a short code. Pairing gives each one the other's public key.
- Each computer then keeps a connection to a hub (the free one at `hub.tnyforge.com`, or one you run). Nothing listens on either computer.
- Every connection is signed in with the two keys and encrypted from one computer to the other. The hub only sees that two programs are connected.
- When the network allows it, the two computers also open a direct connection (UDP), and the hub is only the fallback.
- A paired computer can do nothing on yours until you say so, one thing at a time: a folder, a shell, ports.
- The first time you pair or share, `hopwire` starts a small background service (a systemd user service on Linux, a launchd agent on a Mac) that keeps your computer reachable. Without one (a container, say), run `hopwire host` in a terminal instead; `--no-service` stops `hopwire` from touching the service.

## Install
Download the archive for your computer from the Releases page of this repository, check it and unpack it:

    sha256sum -c SHA256SUMS --ignore-missing      # shasum -a 256 -c on a Mac
    tar xzf hopwire-<version>-<target>.tar.gz
    install hopwire-<version>-<target>/hopwire ~/.local/bin/

| Target | Computer |
|---|---|
| `x86_64-unknown-linux-musl` | Linux on an Intel or AMD processor |
| `aarch64-unknown-linux-musl` | Linux on ARM (Raspberry Pi 4 and 5 with a 64-bit system, most cloud ARM servers) |
| `armv7-unknown-linux-musleabihf` | a 32-bit Raspberry Pi |
| `x86_64-apple-darwin` | a Mac with an Intel processor |
| `aarch64-apple-darwin` | a Mac with Apple silicon |

The programs are single static files; there is nothing else to install. The Mac builds are not signed yet: the first time, right-click the program and choose Open (or run
`xattr -d com.apple.quarantine hopwire`). To mount a folder on Linux you need FUSE (`sudo apt install fuse3`); on a Mac and on Windows nothing is needed (on Windows the folder opens as a drive letter through the system's own WebDAV client, with limits: `docs/windows.md`).

`link-hub` is a program for a server, so its archives are for the three Linux targets only; there is no Mac build of it.

Windows: the program is built and checked with every release, but no Windows download is published yet. The build is packed as a `.zip` that is kept apart from the files above, and `install.ps1` installs it for one user with no administrator. `docs/windows.md` has the details, including that the program is not signed.

To build it yourself you need [rustup](https://rustup.rs); the repository picks the right Rust version:

    cargo build --release --locked -p hopwire -p link-hub      # programs in target/release/

## Pair two computers
On the first computer:

    hopwire pair

It shows a code such as `7-violet-anchor` and waits. The code works once, for 10 minutes. On the second computer:

    hopwire pair 7-violet-anchor

Both print the other's key fingerprint. Read them out loud to each other: what one calls "its" the other must call "this computer's". Each computer lists the other under the name it gave
(`--name` sets yours; the default is the computer's host name). `hopwire unpair <name>` removes a computer again.

Both computers must use the same hub. `hopwire` uses `hub.tnyforge.com` unless you say otherwise (`--hub wss://hub.example.com/v1/pair`, or one line in the `hub` file of the settings folder; see "Run your own hub").

## Share a folder
On the computer that has the folder (say it paired with a computer it calls `bob`):

    hopwire share ~/notes --with bob            # add --read-only if bob must not change anything

On the other computer (it knows the first as `alice`):

    hopwire mount alice                          # opens it at ~/from-alice; hopwire mount alice ~/somewhere to choose the place
    hopwire unmount alice                        # sends unsent changes first

Files are fetched when you open them. If both sides changed a file, the owner's copy stays and yours is kept next to it as `name (conflict from ...)`.
`hopwire deny bob folder` stops sharing.

## Shell, commands, copies and ports
These are off until the owner of the computer being reached allows them, at a terminal, for one paired computer at a time:

    hopwire allow bob shell        # a shell, `run` and `cp`
    hopwire allow bob ports        # port forwards

Then, from `bob`:

    hopwire shell alice                          # a shell on alice
    hopwire run alice -- uname -a                # one command; its exit code comes back
    hopwire cp notes.txt alice:work/             # copy to alice;  hopwire cp alice:build.log .  copies back
    hopwire forward -m alice 3000                # alice's port 3000 on your 127.0.0.1:3000, like ssh -L
    hopwire expose -m alice 3000                 # your port 3000 on alice's 127.0.0.1:3000, like ssh -R

Commands are run as a list of arguments and never through `sh -c`. `hopwire deny bob shell` (or `ports`) takes a permission back; what is open ends within seconds.
`hopwire status` lists each paired computer and what it may do here; `hopwire route alice` shows whether a connection is direct or through the hub and how many bytes went over it.

## Run your own hub
The hub is one program, `link-hub`, for any small server. It does three jobs: it tells a program its public address (STUN), it joins two programs that dial out to it, and it holds a pairing mailbox for a few minutes.

    link-hub --domain hub.example.com

The name must point at the server, and 443/tcp and 3478/udp must be open. The hub gets its own certificate from Let's Encrypt. To keep it running after a reboot: `link-hub --domain hub.example.com --print-systemd-unit | sudo tee /etc/systemd/system/link-hub.service`.

If something else already holds port 443 (Caddy, nginx), run the hub behind it with no TLS of its own:

    link-hub --plain --bind 127.0.0.1:8080

and pass WebSocket traffic to that port without buffering; `docs/hub.md` has Caddy and nginx examples, the limits (a monthly cap and a speed limit per pair are off unless you set them) and every flag.
To try it on one computer: `link-hub --plain --no-stun`, then use `ws://127.0.0.1:8080/v1/pair` as the hub (a `ws://` address is accepted for this computer only) and a separate `--config-dir` for each of two `hopwire` runs.

Tell both computers about your hub with `hopwire pair --hub wss://hub.example.com/v1/pair`. After that, the address is remembered.

## What the hub sees
- It sees that two programs are connected, when, from which network addresses, and how many bytes pass. The hub holds this in memory only while a connection exists, and writes nothing to disk (the one exception is its certificate, if you let it get one).
- It never sees file names, file contents, commands or keys: everything above the hub's own connection is encrypted between your two computers, and each side checks the other's key before anything is served.
- A pair is identified at the hub by a fingerprint of a secret that only the two computers can work out. A hub, or anyone who learns that fingerprint, can wait for a connection but cannot get past the key check.
- The hub also relays the few messages of pairing. They carry a key exchange that a hub cannot read or forge; the code itself never leaves the two computers.
- The hosted hub at `hub.tnyforge.com` is free and has fair-use limits (today 20 GB a month and 10 Mbit/s per pair). Your own hub has none unless you set them.

## Licence
Hopwire is licensed under the [Functional Source License, Version 1.1, ALv2 Future License](LICENSE.md) (FSL-1.1-ALv2). In plain words:
- You can use it for anything, at home and at work, read it, change it, and give copies to others.
- You may not use it to offer a competing product or a hosted service that replaces it.
- Two years after each version is released, that version becomes available under the Apache License 2.0.

Only the text of [LICENSE.md](LICENSE.md) counts. Hopwire is source available software under a Fair Source licence.

## In this repository
- `crates/hopwire`: the program on your computers. `crates/link-hub`: the hub. `crates/link-stun`: a STUN-only responder, if you do not run the hub's.
- `crates/link-core`: the connection layer (sign-in, frames, relay, direct route). `link-files`, `link-mount`, `link-remote`, `link-host`, `avr`: folders, mounts, shell and ports, the part that answers, and the commands.
- `docs/`: how it works (`protocol.md`, `pairing.md`, `anyend.md`, `direct.md`) and how to run a hub (`hub.md`, `mailbox.md`).
- `bash scripts/check.sh` runs every check: formatting, lints, tests, licence headers, dependency licences and advisories.
