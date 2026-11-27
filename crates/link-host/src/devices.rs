// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The list of devices allowed in: `<hex key> <name>` per line, in the host's state directory. Each device has its own
//! key; removing one does not touch the others.

use std::path::Path;

use link_core::PublicKey;

/// The file's name in the state directory.
pub const FILE: &str = "devices";

/// `<hex key> <name>` per line.
pub fn read(path: &Path) -> Vec<(PublicKey, String)> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (k, n) = l.split_once(' ').unwrap_or((l, ""));
            Some((PublicKey::from_hex(k)?, n.trim().to_string()))
        })
        .collect()
}

pub fn write(path: &Path, list: &[(PublicKey, String)]) -> std::io::Result<()> {
    let text: String = list.iter().map(|(k, n)| format!("{k} {n}\n")).collect();
    // write beside, then rename: a reader never sees half a file
    let tmp = path.with_extension("new");
    link_core::keys::write_private(&tmp, text.as_bytes(), false)?;
    std::fs::rename(tmp, path)
}

/// Add `key` as `name`; a key already listed keeps its place and takes the new name (one line per key). Every other line stays
/// as it is. The caller holds whatever lock keeps two writers apart.
pub fn upsert(path: &Path, key: &PublicKey, name: &str) -> std::io::Result<()> {
    let mut list = read(path);
    match list.iter_mut().find(|(k, _)| k == key) {
        Some(entry) => entry.1 = name.to_string(),
        None => list.push((*key, name.to_string())),
    }
    write(path, &list)
}

/// Take `key` out of the list; false when it was not there (nothing is written then).
pub fn remove(path: &Path, key: &PublicKey) -> std::io::Result<bool> {
    let mut list = read(path);
    let before = list.len();
    list.retain(|(k, _)| k != key);
    if list.len() == before {
        return Ok(false);
    }
    write(path, &list)?;
    Ok(true)
}

/// Is this key in the list? Read at every connection, so a removed device is out at once.
pub fn allowed(path: &Path, key: &PublicKey) -> bool {
    read(path).iter().any(|(d, _)| d == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_round_trips_and_a_removed_key_is_out_at_once() {
        let dir = std::env::temp_dir().join(format!("link-host-devices-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        let (a, b) = (
            link_core::KeyPair::generate().public(),
            link_core::KeyPair::generate().public(),
        );
        assert!(!allowed(&file, &a), "no file, nobody is in");
        write(&file, &[(a, "one".into()), (b, "two words".into())]).unwrap();
        assert_eq!(
            read(&file),
            vec![(a, "one".into()), (b, "two words".into())]
        );
        assert!(allowed(&file, &a) && allowed(&file, &b));
        write(&file, &[(b, "two words".into())]).unwrap();
        assert!(!allowed(&file, &a) && allowed(&file, &b));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn upsert_and_remove_touch_one_line_and_keep_the_rest() {
        let dir =
            std::env::temp_dir().join(format!("link-host-devices-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        let (a, b, c) = (
            link_core::KeyPair::generate().public(),
            link_core::KeyPair::generate().public(),
            link_core::KeyPair::generate().public(),
        );
        upsert(&file, &a, "one").unwrap();
        upsert(&file, &b, "two").unwrap();
        upsert(&file, &a, "uno").unwrap(); // the same key twice is one line, renamed, in place
        assert_eq!(read(&file), vec![(a, "uno".into()), (b, "two".into())]);
        assert!(
            !remove(&file, &c).unwrap(),
            "an unlisted key changes nothing"
        );
        assert!(remove(&file, &a).unwrap());
        assert_eq!(read(&file), vec![(b, "two".into())]);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
