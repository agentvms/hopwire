// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The peer list: the computers this one is paired with (`docs/pairing.md`, sections 5 and 6).
//!
//! `<config dir>/peers` is the device-list format (`<hex key> <name>` per line, 0600; `link_host::devices`). The pair secret of each
//! peer is in `<config dir>/peer-secrets`, never in the list. Both files change under an exclusive lock (`peers.lock`).
//!
//! Removing a peer here is the whole of unpairing: the list is read again at every decision (a handshake, a channel opened by the
//! peer, a channel opened toward it), so nothing waits for a restart or a tick.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use link_core::server::Allow;
use link_core::PublicKey;
use link_core::{Client, ClientConfig, KeyPair, Registry, Session, Stream};
use link_host::devices;
use link_host::grants::{self, Grant};

use crate::store::tidy_name;

pub const LIST: &str = "peers";
pub const SECRETS: &str = "peer-secrets";
const LOCK: &str = "peers.lock";
/// How long a pair or unpair waits for another one to finish with the files.
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// The channel on which an unpairing peer says so.
pub const NOTICE: &str = "unpair";
/// How long either side of the notice waits.
const NOTICE_WAIT: Duration = Duration::from_secs(5);

pub fn list_path(dir: &Path) -> PathBuf {
    dir.join(LIST)
}

/// The peers, in the file's order.
pub fn list(dir: &Path) -> Vec<(PublicKey, String)> {
    devices::read(&list_path(dir))
}

/// Is this key a peer right now? Reads the file.
pub fn allowed(dir: &Path, key: &PublicKey) -> bool {
    devices::allowed(&list_path(dir), key)
}

/// For `link_core::Server::bind`: the handshake lets in exactly the peers listed when it happens.
pub fn allow(dir: &Path) -> Allow {
    let path = list_path(dir);
    std::sync::Arc::new(move |k| devices::allowed(&path, k))
}

/// The file of what each peer may do here (`docs/anyend.md`).
pub fn grants_path(dir: &Path) -> PathBuf {
    dir.join(grants::FILE)
}

/// What this peer may do here, read from the files now: nothing for a key that is not paired, else its line.
pub fn grant_of(dir: &Path, key: &PublicKey) -> Grant {
    if !allowed(dir, key) {
        return Grant::default();
    }
    grants::get(&grants_path(dir), key)
}

/// `grant_of` for a host to hold: every call reads the files.
pub fn grant_fn(dir: &Path) -> link_host::peer::GrantOf {
    let dir = dir.to_path_buf();
    Arc::new(move |k| grant_of(&dir, k))
}

/// The peer called `name`, or an error that lists the names.
pub fn find(dir: &Path, name: &str) -> Result<(PublicKey, String), String> {
    let current = list(dir);
    current
        .iter()
        .find(|(_, n)| n == name)
        .cloned()
        .ok_or_else(|| unknown_peer(&current, name))
}

fn unknown_peer(current: &[(PublicKey, String)], name: &str) -> String {
    let names: Vec<&str> = current.iter().map(|(_, n)| n.as_str()).collect();
    if names.is_empty() {
        format!("no paired computer named \"{name}\"; this computer is paired with none")
    } else {
        format!(
            "no paired computer named \"{name}\"; paired with: {}",
            names.join(", ")
        )
    }
}

/// Change what the peer called `name` may do, under the lock. The new grant is in force for the next stream the peer opens.
pub fn change(
    dir: &Path,
    name: &str,
    f: impl FnOnce(&mut Grant),
) -> Result<(PublicKey, Grant), String> {
    let _lock = lock(dir)?;
    let (key, _) = find(dir, name)?;
    let now = grants::update(&grants_path(dir), &key, f)
        .map_err(|e| format!("cannot save what {name} may do: {e}"))?;
    Ok((key, now))
}

/// An exclusive lock on the two files, released when dropped.
pub struct Lock(std::fs::File);

impl Drop for Lock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: the descriptor is ours and open for the life of `self`.
            unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
        }
        #[cfg(not(unix))]
        {
            let _ = self.0.unlock();
        }
    }
}

/// Try to take the lock without waiting: `true` when it is ours now.
fn try_lock(f: &std::fs::File) -> bool {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is ours and open.
        unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
    }
    #[cfg(not(unix))]
    {
        f.try_lock().is_ok()
    }
}

pub fn lock(dir: &Path) -> Result<Lock, String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let f = opts
        .open(dir.join(LOCK))
        .map_err(|e| format!("cannot open {LOCK}: {e}"))?;
    let end = Instant::now() + LOCK_WAIT;
    loop {
        if try_lock(&f) {
            return Ok(Lock(f));
        }
        if Instant::now() >= end {
            return Err("another pair or unpair is using the peer list; try again".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The 32-byte pair secret of a peer, if one was stored.
pub fn secret_for(dir: &Path, key: &PublicKey) -> Option<[u8; 32]> {
    std::fs::read_to_string(dir.join(SECRETS))
        .ok()?
        .lines()
        .filter_map(|l| l.split_once(' '))
        .find(|(k, _)| PublicKey::from_hex(k).as_ref() == Some(key))
        .and_then(|(_, s)| from_hex32(s.trim()))
}

fn from_hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn read_secrets(dir: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(dir.join(SECRETS))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(k, s)| (k.to_string(), s.trim().to_string()))
        .collect()
}

fn write_secrets(dir: &Path, rows: &[(String, String)]) -> std::io::Result<()> {
    let text: String = rows.iter().map(|(k, s)| format!("{k} {s}\n")).collect();
    let path = dir.join(SECRETS);
    let tmp = path.with_extension("new");
    link_core::keys::write_private(&tmp, text.as_bytes(), false)?;
    std::fs::rename(tmp, path)
}

/// What `add` did.
#[derive(Debug)]
pub struct Stored {
    /// The name the peer is listed under.
    pub name: String,
    /// The key was already listed (a re-pair): its name and secret were replaced.
    pub replaced: bool,
    /// Things to tell the person; the pairing stands.
    pub notes: Vec<String>,
}

/// A name nobody else in the list has: the cleaned name, then `-2`, `-3`.
fn unique_name(list: &[(PublicKey, String)], key: &PublicKey, announced: &str) -> String {
    let base = if announced.trim().is_empty() {
        "computer".to_string()
    } else {
        tidy_name(announced)
    };
    let taken = |n: &str| list.iter().any(|(k, name)| name == n && k != key);
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|i| {
            let suffix = format!("-{i}");
            let keep: String = base.chars().take(32 - suffix.len()).collect();
            format!("{keep}{suffix}")
        })
        .find(|n| !taken(n))
        .expect("an unbounded range")
}

/// Write a new peer: the list entry first (from here the peer is authorised), then the secret. A failure of the first leaves both
/// files as they were; a failure of the second is a note and the pairing stands. A key equal to `own` is refused.
pub fn add(
    dir: &Path,
    own: &PublicKey,
    peer: &PublicKey,
    announced: &str,
    secret: &[u8; 32],
) -> Result<Stored, String> {
    add_gated(dir, own, peer, announced, secret, || Ok(()))
}

/// `add` with a last check made under the lock, right before the list is written: a pairing run passes "the code has not expired",
/// so waiting for the lock cannot carry a commit past the deadline.
pub fn add_gated(
    dir: &Path,
    own: &PublicKey,
    peer: &PublicKey,
    announced: &str,
    secret: &[u8; 32],
    gate: impl FnOnce() -> Result<(), String>,
) -> Result<Stored, String> {
    if peer == own {
        return Err("that computer has the same key as this one; nothing was saved".into());
    }
    let _lock = lock(dir)?;
    gate()?;
    let current = list(dir);
    let replaced = current.iter().any(|(k, _)| k == peer);
    let name = unique_name(&current, peer, announced);
    devices::upsert(&list_path(dir), peer, &name)
        .map_err(|e| format!("cannot save the peer list: {e}; nothing was saved"))?;
    let mut notes = Vec::new();
    let mut rows = read_secrets(dir);
    rows.retain(|(k, _)| PublicKey::from_hex(k).as_ref() != Some(peer));
    rows.push((peer.to_hex(), hex(secret)));
    if write_secrets(dir, &rows).is_err() {
        notes.push(format!(
            "paired, but the pair secret could not be stored; an unpair notice from or to {name} will not verify"
        ));
    }
    Ok(Stored {
        name,
        replaced,
        notes,
    })
}

/// Who was removed.
pub struct Unpaired {
    pub key: PublicKey,
    pub name: String,
    /// The pair secret, read before it was deleted: what a notice to the peer is signed with.
    pub secret: Option<[u8; 32]>,
    pub warning: Option<String>,
}

impl std::fmt::Debug for Unpaired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Unpaired")
            .field("key", &self.key)
            .field("name", &self.name)
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .field("warning", &self.warning)
            .finish()
    }
}

/// Remove a peer by exact name: authorisation ends with the list rewrite, before anything else.
pub fn remove(dir: &Path, name: &str) -> Result<Unpaired, String> {
    let _lock = lock(dir)?;
    let current = list(dir);
    let Some((key, _)) = current.iter().find(|(_, n)| n == name).cloned() else {
        return Err(unknown_peer(&current, name));
    };
    remove_entry(dir, &current, &key)
}

/// The deletion itself, for a lock the caller holds: the list line first, then the secret (read before it goes).
fn remove_entry(
    dir: &Path,
    current: &[(PublicKey, String)],
    key: &PublicKey,
) -> Result<Unpaired, String> {
    let listed = current
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, n)| n.clone())
        .ok_or("that computer is not in the peer list")?;
    let secret = secret_for(dir, key);
    devices::remove(&list_path(dir), key).map_err(|e| format!("cannot save the peer list: {e}"))?;
    // what the peer may do goes with it (it grants nothing without the list line anyway)
    let _ = grants::remove(&grants_path(dir), key);
    let mut rows = read_secrets(dir);
    rows.retain(|(k, _)| PublicKey::from_hex(k).as_ref() != Some(key));
    let warning = write_secrets(dir, &rows)
        .err()
        .map(|e| format!("{listed} is removed, but its pair secret could not be deleted: {e}"));
    Ok(Unpaired {
        key: *key,
        name: listed,
        secret,
        warning,
    })
}

/// An unpair notice from `sender` (the session's authenticated key), checked and acted on under the lock: the sender's secret *as it
/// is now* must verify the MAC, and exactly that key is removed from both files. Nothing is looked up by name, and a notice signed
/// with a secret that has since been replaced (a re-pair) or whose sender is already gone removes nothing.
pub fn remove_verified_notice(dir: &Path, sender: &PublicKey, own: &PublicKey, mac: &[u8]) -> bool {
    let Ok(_lock) = lock(dir) else {
        return false;
    };
    let Some(secret) = secret_for(dir, sender) else {
        return false;
    };
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &secret);
    let msg = [b"link-pair/1 unpair".as_slice(), &sender.0, &own.0].concat();
    if ring::hmac::verify(&key, &msg, mac).is_err() {
        return false;
    }
    remove_entry(dir, &list(dir), sender).is_ok()
}

/// In the same process, end every live session with `key` at once (the sessions of a server or a client the caller holds).
pub fn close_sessions(key: &PublicKey, sessions: &[Session]) {
    for s in sessions.iter().filter(|s| s.remote_key() == *key) {
        s.close();
    }
}

/// Wrap a handler for a peer's channel: before it runs, the stream's authenticated key is looked up in the file again. A peer that is
/// gone gets nothing, and its session is closed.
pub fn guarded(
    dir: &Path,
    handler: impl Fn(Stream) + Send + Sync + 'static,
) -> impl Fn(Stream) + Send + Sync + 'static {
    let path = list_path(dir);
    move |s: Stream| {
        if devices::allowed(&path, &s.remote_key()) {
            handler(s);
        } else {
            s.session().close();
        }
    }
}

/// Register `handler` on `channel` of `registry`, guarded.
pub fn handle(
    registry: &Registry,
    dir: &Path,
    channel: &str,
    handler: impl Fn(Stream) + Send + Sync + 'static,
) {
    registry.handle(channel, guarded(dir, handler));
}

/// Open a channel toward a peer: the key is looked up in the file each time; a peer that is gone is "not paired" and its session
/// is closed.
pub async fn open(
    dir: &Path,
    session: &Session,
    channel: &str,
    control: bool,
) -> Result<Stream, String> {
    if !allowed(dir, &session.remote_key()) {
        session.close();
        return Err("not paired".into());
    }
    session
        .open(channel, control)
        .await
        .map_err(|e| e.to_string())
}

/// Dial a peer by name: the pinned key is the one in the list now. Nothing is dialled for a name that is not listed.
pub fn connect(
    dir: &Path,
    name: &str,
    url: &str,
    key: KeyPair,
    registry: std::sync::Arc<Registry>,
) -> Result<Client, String> {
    let Some((peer, _)) = list(dir).into_iter().find(|(_, n)| n == name) else {
        return Err("not paired".into());
    };
    let mut cfg = ClientConfig::new(url, key);
    cfg.machine_key = Some(peer);
    cfg.pool_size = 1; // one session to one peer
    Ok(Client::start(cfg, registry))
}

fn notice_mac(secret: &[u8; 32], sender: &PublicKey, receiver: &PublicKey) -> Vec<u8> {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret);
    let msg = [b"link-pair/1 unpair".as_slice(), &sender.0, &receiver.0].concat();
    ring::hmac::sign(&key, &msg).as_ref().to_vec()
}

/// Tell a peer, over a session to it, that this computer removed it: `HMAC(pair secret, "link-pair/1 unpair" ‖ my key ‖ your key)`.
/// The caller took the secret from `remove` before it was deleted.
pub async fn send_notice(
    session: &Session,
    own: &PublicKey,
    secret: &[u8; 32],
) -> Result<(), String> {
    let mut s = session
        .open(NOTICE, true)
        .await
        .map_err(|e| e.to_string())?;
    s.send(&notice_mac(secret, own, &session.remote_key()))
        .await
        .map_err(|e| e.to_string())?;
    match tokio::time::timeout(NOTICE_WAIT, s.recv()).await {
        Ok(Some(b)) if &b[..] == b"ok" => Ok(()),
        Ok(Some(_)) => Err("the other computer did not accept the notice".into()),
        Ok(None) => Err("the other computer closed without answering".into()),
        Err(_) => Err("the other computer did not answer in time".into()),
    }
}

/// Answer an unpair notice: a notice whose MAC verifies removes the session's own authenticated peer (`remove_verified_notice`), never a
/// key or name taken from the message. The handler is a channel of its own, so it is not behind `guarded`: a peer already gone has no
/// secret to sign with.
pub fn serve_notice(registry: &Registry, dir: &Path, own: PublicKey) {
    let dir = dir.to_path_buf();
    registry.handle(NOTICE, move |mut s| {
        let dir = dir.clone();
        tokio::spawn(async move {
            let sender = s.remote_key();
            let Ok(Some(mac)) = tokio::time::timeout(NOTICE_WAIT, s.recv()).await else {
                return;
            };
            if remove_verified_notice(&dir, &sender, &own, &mac) {
                let _ = s.send(b"ok").await;
                s.session().close();
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("avr-peers-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn k() -> PublicKey {
        KeyPair::generate().public()
    }

    #[test]
    fn a_peer_is_added_in_the_list_format_and_removed_by_exact_name() {
        let d = dir("add");
        let own = k();
        let (a, b) = (k(), k());
        let sa = add(&d, &own, &a, "My Laptop!", &[1; 32]).unwrap();
        assert_eq!(sa.name, "my-laptop");
        let sb = add(&d, &own, &b, "my-laptop", &[2; 32]).unwrap();
        assert_eq!(sb.name, "my-laptop-2", "another peer's name gets a suffix");
        assert_eq!(
            list(&d),
            vec![(a, "my-laptop".into()), (b, "my-laptop-2".into())]
        );
        assert_eq!(secret_for(&d, &a), Some([1; 32]));
        assert!(
            !std::fs::read_to_string(d.join(LIST))
                .unwrap()
                .contains("0101"),
            "the secret is not in the list"
        );
        use std::os::unix::fs::PermissionsExt;
        for f in [LIST, SECRETS] {
            assert_eq!(
                std::fs::metadata(d.join(f)).unwrap().permissions().mode() & 0o777,
                0o600,
                "{f}"
            );
        }
        let again = add(&d, &own, &a, "renamed", &[3; 32]).unwrap();
        assert!(again.replaced);
        assert_eq!(list(&d).len(), 2, "the same key twice is one line");
        assert_eq!(secret_for(&d, &a), Some([3; 32]));
        assert!(
            add(&d, &own, &own, "me", &[0; 32]).is_err(),
            "never ourselves"
        );
        assert!(
            remove(&d, "nobody").unwrap_err().contains("renamed"),
            "the error lists the names"
        );
        let gone = remove(&d, "renamed").unwrap();
        assert_eq!((gone.key, gone.secret), (a, Some([3; 32])));
        assert!(!allowed(&d, &a) && allowed(&d, &b));
        assert_eq!(secret_for(&d, &a), None);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_notice_removes_only_its_own_sender_even_when_the_list_changed_under_it() {
        let d = dir("notice");
        let own = k();
        let (b, c) = (k(), k());
        add(&d, &own, &b, "shared-name", &[7; 32]).unwrap();
        let mac_b = notice_mac(&[7; 32], &b, &own);
        // between the notice arriving and being acted on, B is removed and C takes B's name
        remove(&d, "shared-name").unwrap();
        add(&d, &own, &c, "shared-name", &[8; 32]).unwrap();
        assert!(
            !remove_verified_notice(&d, &b, &own, &mac_b),
            "B is gone: nothing to remove"
        );
        assert_eq!(
            list(&d),
            vec![(c, "shared-name".to_string())],
            "C keeps the name and its place"
        );
        assert_eq!(secret_for(&d, &c), Some([8; 32]));
        // a notice signed with a secret that a re-pair has replaced removes nothing
        let mac_c_old = notice_mac(&[8; 32], &c, &own);
        add(&d, &own, &c, "shared-name", &[9; 32]).unwrap();
        assert!(!remove_verified_notice(&d, &c, &own, &mac_c_old));
        assert!(allowed(&d, &c));
        // the current secret does remove exactly that key, from both files
        assert!(remove_verified_notice(
            &d,
            &c,
            &own,
            &notice_mac(&[9; 32], &c, &own)
        ));
        assert!(list(&d).is_empty() && secret_for(&d, &c).is_none());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn what_holds_a_pair_secret_does_not_print_it() {
        let d = dir("debug");
        // fixed keys: the whole output is known, nothing random is scanned for secret substrings
        let (own, a) = (PublicKey([0x22; 32]), PublicKey([0x11; 32]));
        add(&d, &own, &a, "x", &[0xAB; 32]).unwrap();
        let gone = remove(&d, "x").unwrap();
        assert_eq!(gone.secret, Some([0xAB; 32]), "the secret is really held");
        assert_eq!(
            format!("{gone:?}"),
            format!(
                "Unpaired {{ key: PublicKey({}), name: \"x\", secret: Some(\"<redacted>\"), warning: None }}",
                "11".repeat(32)
            )
        );
        assert_eq!(
            format!("{:?}", crate::pair::code::Code::generate(5)),
            "Code(5-<redacted>)"
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn what_a_peer_may_do_is_read_from_the_files_and_ends_with_the_pairing() {
        let d = dir("grants");
        let own = k();
        let (a, stranger) = (k(), k());
        add(&d, &own, &a, "a", &[1; 32]).unwrap();
        assert!(grant_of(&d, &a).is_none(), "off right after pairing");
        let (key, g) = change(&d, "a", |g| g.shell = true).unwrap();
        assert_eq!(key, a);
        assert!(g.shell && grant_of(&d, &a).shell);
        assert!(change(&d, "nobody", |g| g.ports = true)
            .unwrap_err()
            .contains("paired with: a"));
        // a line for a key that is not paired grants nothing
        grants::update(&grants_path(&d), &stranger, |g| g.shell = true).unwrap();
        assert!(grant_of(&d, &stranger).is_none());
        // the pairing ends: so does what it allowed (and nothing is granted by a line that is left over)
        remove(&d, "a").unwrap();
        assert!(grant_of(&d, &a).is_none());
        assert!(grants::read(&grants_path(&d)).iter().all(|(k, _)| *k != a));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_second_writer_waits_for_the_lock() {
        let d = dir("lock");
        let first = lock(&d).unwrap();
        let d2 = d.clone();
        let t = std::thread::spawn(move || lock(&d2).map(|_| ()));
        std::thread::sleep(Duration::from_millis(100));
        drop(first);
        assert!(t.join().unwrap().is_ok());
        let _ = std::fs::remove_dir_all(d);
    }
}
