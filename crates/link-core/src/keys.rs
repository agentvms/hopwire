// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Device and machine key pairs (Curve25519, for the Noise handshake) and the platform credential.

use std::fmt;
use std::path::Path;

/// The Noise pattern both sides speak. TLS ends at the platform, so this is the end-to-end layer.
pub const NOISE_PARAMS: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey(pub [u8; 32]);

impl PublicKey {
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The short fingerprint people compare: first 8 bytes of SHA-256 over the 32 key bytes, lowercase hex,
    /// four groups of four joined by `-` (`3f2a-91bc-0d44-7e18`). The platform shows the same format.
    pub fn fingerprint(&self) -> String {
        let d = ring::digest::digest(&ring::digest::SHA256, &self.0);
        let hex: String = d.as_ref()[..8].iter().map(|b| format!("{b:02x}")).collect();
        hex.as_bytes()
            .chunks(4)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join("-")
    }

    pub fn from_hex(s: &str) -> Option<PublicKey> {
        let s = s.trim();
        if s.len() != 64 || !s.is_ascii() {
            return None;
        }
        let mut out = [0u8; 32];
        for (i, o) in out.iter_mut().enumerate() {
            *o = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
        }
        Some(PublicKey(out))
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({})", self.to_hex())
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// A key pair. The private half never shows in Debug or logs.
#[derive(Clone)]
pub struct KeyPair {
    private: [u8; 32],
    public: PublicKey,
}

impl fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "KeyPair {{ public: {}, private: [redacted] }}",
            self.public
        )
    }
}

impl KeyPair {
    pub fn generate() -> KeyPair {
        let builder = snow::Builder::new(NOISE_PARAMS.parse().expect("static params"));
        let kp = builder.generate_keypair().expect("keypair");
        KeyPair::from_private(kp.private.try_into().expect("32 bytes"), kp.public)
    }

    pub(crate) fn from_private(private: [u8; 32], public: Vec<u8>) -> KeyPair {
        KeyPair {
            private,
            public: PublicKey(public.try_into().expect("32 bytes")),
        }
    }

    pub fn public(&self) -> PublicKey {
        self.public
    }

    pub(crate) fn private_bytes(&self) -> &[u8; 32] {
        &self.private
    }

    /// X25519 of this key's private half and `other`'s public half; the same value on both sides of a pair. `None` for a
    /// public key of low order (the result would not depend on the private key).
    pub(crate) fn dh(&self, other: &PublicKey) -> Option<[u8; 32]> {
        let out = curve25519_dalek::montgomery::MontgomeryPoint(other.0)
            .mul_clamped(self.private)
            .to_bytes();
        (out != [0u8; 32]).then_some(out)
    }

    /// Load from a file of two hex lines: private key, then public key. On Windows a file that other people can open is refused first (`acl.rs`).
    pub fn load(path: &Path) -> std::io::Result<KeyPair> {
        #[cfg(windows)]
        match std::fs::symlink_metadata(path) {
            Ok(_) => crate::acl::verify(&crate::winacl::System, path)?,
            Err(e) => return Err(e),
        }
        let text = std::fs::read_to_string(path)?;
        let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "bad key file");
        let mut lines = text.lines();
        let PublicKey(private) =
            PublicKey::from_hex(lines.next().ok_or_else(bad)?).ok_or_else(bad)?;
        let public = PublicKey::from_hex(lines.next().ok_or_else(bad)?).ok_or_else(bad)?;
        Ok(KeyPair { private, public })
    }

    /// Save with owner-only permissions (0600), never overwriting an existing file.
    pub fn save_new(&self, path: &Path) -> std::io::Result<()> {
        let text = format!("{}\n{}\n", PublicKey(self.private).to_hex(), self.public);
        write_private(path, text.as_bytes(), true)
    }

    /// Load the key at `path`, generating and saving one on first use. Safe for concurrent first use
    /// (threads or processes): the key is written whole to a private temp file and hard-linked into place,
    /// so the final path never shows a partial file and an existing key is never replaced or truncated.
    /// A damaged key is an error; the file is left as it is.
    pub fn load_or_create(path: &Path) -> std::io::Result<KeyPair> {
        match KeyPair::load(path) {
            Ok(k) => Ok(k),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let k = KeyPair::generate();
                if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(dir)?;
                }
                match k.publish_new(path) {
                    Ok(()) => Ok(k),
                    // someone else created it first: theirs wins
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        KeyPair::load(path).map_err(|e| damaged(path, e))
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(damaged(path, e)),
        }
    }

    /// Write to a fresh temp file beside `path`, then link it to `path` (fails with AlreadyExists, never replaces).
    /// The temp name is random; a name that already exists (a leftover from a dead process) is never touched,
    /// another name is tried. Only a temp this call created is removed.
    fn publish_new(&self, path: &Path) -> std::io::Result<()> {
        use rand::RngExt;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        let text = format!("{}\n{}\n", PublicKey(self.private).to_hex(), self.public);
        let mut attempts = 0;
        let tmp = loop {
            let tmp =
                path.with_file_name(format!(".{name}.tmp-{:016x}", rand::rng().random::<u64>()));
            match write_private(&tmp, text.as_bytes(), true) {
                Ok(()) => break tmp,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 8 => {
                    attempts += 1;
                }
                Err(e) => return Err(e),
            }
        };
        // Windows refuses to flush a handle that was opened for reading only (error 5), so it is opened for writing there.
        #[cfg(windows)]
        let synced = std::fs::OpenOptions::new().write(true).open(&tmp);
        #[cfg(not(windows))]
        let synced = std::fs::File::open(&tmp);
        let result = synced
            .and_then(|f| f.sync_all())
            .and_then(|()| std::fs::hard_link(&tmp, path));
        let _ = std::fs::remove_file(&tmp);
        result
    }
}

fn damaged(path: &Path, e: std::io::Error) -> std::io::Error {
    if e.kind() == std::io::ErrorKind::InvalidData {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "key file {} is unreadable or damaged; it was not changed",
                path.display()
            ),
        )
    } else {
        e
    }
}

/// Write a file readable by its owner only. Unix: mode 0600 at creation. Windows: created with an access list for the person alone, with inheritance
/// cut off, before any byte is written (`acl.rs`).
pub fn write_private(path: &Path, data: &[u8], create_new: bool) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(windows)]
    {
        let mut f = crate::winacl::create_private(path, create_new)?;
        f.write_all(data)
    }
    #[cfg(not(windows))]
    {
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt;
        let mut o = std::fs::OpenOptions::new();
        o.write(true);
        if create_new {
            o.create_new(true);
        } else {
            o.create(true).truncate(true);
        }
        #[cfg(unix)]
        o.mode(0o600);
        let mut f = o.open(path)?;
        f.write_all(data)
    }
}

/// The platform's per-device credential. It never shows in Debug or logs.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(s: impl Into<String>) -> Secret {
        Secret(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([redacted])")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leftover_temp_file_does_not_break_first_start() {
        let dir = std::env::temp_dir().join(format!("keys-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("machine.key");
        // what an earlier version left behind when a process died before linking
        let stale = dir.join(format!(".machine.key.tmp-{}-0", std::process::id()));
        std::fs::write(&stale, b"leftover").unwrap();
        let k = KeyPair::load_or_create(&path).expect("first start with a leftover temp");
        assert_eq!(KeyPair::load(&path).unwrap().public, k.public);
        assert_eq!(std::fs::read(&stale).unwrap(), b"leftover");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_halves_never_print() {
        let k = KeyPair::generate();
        let shown = format!("{k:?}");
        assert!(shown.contains("[redacted]"));
        assert!(!shown.contains(&PublicKey(k.private).to_hex()));
        assert_eq!(
            format!("{:?}", Secret::new("abc_secret")),
            "Secret([redacted])"
        );
    }

    #[test]
    fn key_file_round_trips_with_0600() {
        let dir = std::env::temp_dir().join(format!("link-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("device.key");
        let _ = std::fs::remove_file(&p);
        let k = KeyPair::load_or_create(&p).unwrap();
        let again = KeyPair::load_or_create(&p).unwrap();
        assert_eq!(k.public(), again.public());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(PublicKey::from_hex(&k.public().to_hex()), Some(k.public()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn fresh_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("link-key-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn concurrent_first_loads_agree_on_one_key() {
        let dir = fresh_dir("race");
        let path = dir.join("machine.key");
        for round in 0..20 {
            let path = path.with_file_name(format!("machine{round}.key"));
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(12));
            let handles: Vec<_> = (0..12)
                .map(|_| {
                    let (b, p) = (barrier.clone(), path.clone());
                    std::thread::spawn(move || {
                        b.wait();
                        KeyPair::load_or_create(&p)
                    })
                })
                .collect();
            let keys: Vec<KeyPair> = handles
                .into_iter()
                .map(|h| h.join().unwrap().expect("every first load succeeds"))
                .collect();
            assert!(keys.iter().all(|k| k.public() == keys[0].public()));
            assert_eq!(KeyPair::load(&path).unwrap().public(), keys[0].public());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
        }
        // only the 20 key files, no temp files left behind
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 20);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn existing_valid_key_is_read_not_replaced() {
        let dir = fresh_dir("keep");
        let path = dir.join("machine.key");
        KeyPair::generate().save_new(&path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let k = KeyPair::load_or_create(&path).unwrap();
        assert_eq!(k.public(), KeyPair::load(&path).unwrap().public());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn damaged_key_is_an_error_and_left_as_is() {
        for (tag, bytes) in [
            ("garbage", &b"not a key at all\n"[..]),
            ("empty", &b""[..]),
            ("truncated", &b"0011223344556677"[..]),
        ] {
            let dir = fresh_dir(tag);
            let path = dir.join("machine.key");
            std::fs::write(&path, bytes).unwrap();
            let e = KeyPair::load_or_create(&path).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{tag}");
            let msg = e.to_string();
            assert!(msg.contains("machine.key"), "{tag}: {msg}");
            assert!(
                msg.contains("damaged") && msg.contains("not changed"),
                "{tag}: {msg}"
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{tag}");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{tag}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
