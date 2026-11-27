// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The machines this computer is set up for. Each one has its own folder, `<config dir>/machines/<id>/`,
//! holding its own `config` (0600) and `route`; `<id>` is the first 12 hex characters of the machine's key, so it
//! never changes when the person renames the machine. The device key stays in `<config dir>`, shared by all.
//!
//! An older computer has one `<config dir>/config`. `migrate` moves it into the new layout the first time any
//! command runs: the new file is written (atomically, 0600) before the old one is removed, and running it again
//! changes nothing.

use std::path::{Path, PathBuf};

use crate::config::Config;

pub const SUBDIR: &str = "machines";

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub dir: PathBuf,
    pub cfg: Config,
}

pub fn machines_dir(root: &Path) -> PathBuf {
    root.join(SUBDIR)
}

/// The stable folder name for a machine key.
pub fn id_of(key_hex: &str) -> String {
    key_hex
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(12)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// A short name from free text: lower case, letters, digits, `-`, `_` and `.`; at most 32 characters.
pub fn tidy_name(s: &str) -> String {
    let t: String = s
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '.' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let t = t.trim_matches(|c| c == '-' || c == '.').to_string();
    let t: String = t.chars().take(32).collect();
    if t.is_empty() {
        "machine".into()
    } else {
        t
    }
}

/// The first label of an address (`wss://bear.example.com/x` -> `bear`), as written, port and all.
pub fn label_of_address(addr: &str) -> String {
    let rest = addr.split_once("://").map_or(addr, |(_, r)| r);
    let host = rest.split(['/', ':', '?']).next().unwrap_or("");
    tidy_name(host.split('.').next().unwrap_or(""))
}

/// The name a new machine gets from its address when the platform sent none: the first label without the port the
/// platform appends (`chilly-mule-15-8765.pxy.example` -> `chilly-mule-15`).
pub fn name_from_address(addr: &str) -> String {
    display_name(&label_of_address(addr))
}

/// Why `name` cannot be a machine's name (empty = fine). `taken` are the other machines' names; `reserved`
/// the program's own commands, which always win.
pub fn name_problem(name: &str, taken: &[&str], reserved: &[String]) -> Option<String> {
    if name.is_empty() {
        return Some("the name is empty".into());
    }
    if name
        .chars()
        .any(|c| c == ':' || c == '/' || c == '\\' || c.is_whitespace() || c.is_control())
    {
        return Some("a name cannot hold spaces, `:` or `/`".into());
    }
    if name.starts_with('-') {
        return Some("a name cannot start with `-`".into());
    }
    if name.chars().count() > 32 {
        return Some("a name is at most 32 characters".into());
    }
    if reserved.iter().any(|r| r.eq_ignore_ascii_case(name)) {
        return Some(format!(
            "`{name}` is an {bin} command; pick another name",
            bin = crate::provider::bin()
        ));
    }
    if taken.iter().any(|t| t.eq_ignore_ascii_case(name)) {
        return Some(format!("another machine is already called `{name}`"));
    }
    None
}

/// The name as shown: an older name made from the machine's address ends in its port (`chilly-mule-15-8765`);
/// the port is not part of what the person calls the machine. The saved name is not changed.
pub fn display_name(name: &str) -> String {
    match name.rsplit_once('-') {
        Some((head, port))
            if head.contains('-')
                && (4..=5).contains(&port.len())
                && port.chars().all(|c| c.is_ascii_digit()) =>
        {
            head.to_string()
        }
        _ => name.to_string(),
    }
}

/// A free name close to `want`: `want`, then `want-2`, `want-3`, ...
pub fn unique_name(want: &str, taken: &[&str], reserved: &[String]) -> String {
    let base = tidy_name(want);
    if name_problem(&base, taken, reserved).is_none() {
        return base;
    }
    // the suffix takes room from the base, so a 32-character name still fits (and the loop always ends:
    // only so many names can be taken)
    (2u64..)
        .map(|n| {
            let suffix = format!("-{n}");
            let keep: String = base.chars().take(32 - suffix.len()).collect();
            format!("{}{suffix}", keep.trim_end_matches(['-', '.']))
        })
        .find(|cand| name_problem(cand, taken, reserved).is_none())
        .expect("an endless range")
}

fn read_entry(dir: PathBuf, id: String) -> Option<Entry> {
    let cfg = Config::load(&dir);
    if !cfg.is_signed_in() {
        return None;
    }
    let name = cfg
        .name
        .clone()
        .unwrap_or_else(|| name_from_address(cfg.machine.as_deref().unwrap_or("")));
    Some(Entry { id, name, dir, cfg })
}

/// Every machine set up here, by name.
pub fn load_all(root: &Path) -> Vec<Entry> {
    let mut v: Vec<Entry> = std::fs::read_dir(machines_dir(root))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let id = e.file_name().to_str()?.to_string();
            read_entry(e.path(), id)
        })
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    v
}

/// Add the machine in `cfg`, or update it when this computer already has one with that key (the folder, name
/// and settings already saved stay unless `cfg` has its own). Returns where it lives.
pub fn upsert(root: &Path, mut cfg: Config, reserved: &[String]) -> Result<Entry, String> {
    let key = cfg.machine_key.clone().ok_or("no machine key")?;
    let id = id_of(&key);
    if id.is_empty() {
        return Err("the machine key is not valid".into());
    }
    let all = load_all(root);
    let dir = machines_dir(root).join(&id);
    if let Some(old) = all.iter().find(|e| e.id == id) {
        if cfg.name.is_none() {
            cfg.name = Some(old.name.clone());
        }
        if cfg.folder.is_none() {
            cfg.folder = old.cfg.folder.clone();
        }
        if cfg.stun.is_none() {
            cfg.stun = old.cfg.stun.clone();
        }
        if cfg.direct.is_none() {
            cfg.direct = old.cfg.direct.clone();
        }
    } else if cfg.name.is_none() {
        let taken: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
        let want = name_from_address(cfg.machine.as_deref().unwrap_or(""));
        cfg.name = Some(unique_name(&want, &taken, reserved));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    cfg.save(&dir)?;
    let name = cfg.name.clone().unwrap_or_default();
    Ok(Entry { id, name, dir, cfg })
}

/// Move an old single-machine `<root>/config` into the machines folder. Silent; safe to repeat.
pub fn migrate(root: &Path, reserved: &[String]) -> Result<(), String> {
    let old = Config::path(root);
    if !old.exists() {
        return Ok(());
    }
    let cfg = Config::load(root);
    if cfg.is_signed_in() {
        let id = id_of(cfg.machine_key.as_deref().unwrap_or(""));
        let already = load_all(root).iter().any(|e| e.id == id);
        if !already {
            upsert(root, cfg, reserved)?;
        }
    }
    // the new file is on disk; only now does the old one go
    std::fs::remove_file(&old).map_err(|e| format!("{}: {e}", old.display()))?;
    // a route file the old service wrote belongs to the old place
    crate::route::clear(root);
    Ok(())
}

pub fn names(all: &[Entry]) -> String {
    all.iter()
        .map(|e| e.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Rename a machine: refuses clashes. The folder (and any service) is keyed by the id, so nothing else moves.
pub fn rename(root: &Path, from: &str, to: &str, reserved: &[String]) -> Result<(), String> {
    let all = load_all(root);
    let e = find(&all, from)?.clone();
    // a name may not be another machine's id: services are started by id, and a name must never shadow one
    let others: Vec<&str> = all
        .iter()
        .filter(|o| o.id != e.id)
        .flat_map(|o| [o.name.as_str(), o.id.as_str()])
        .collect();
    if let Some(p) = name_problem(to, &others, reserved) {
        return Err(p);
    }
    let mut cfg = e.cfg;
    cfg.name = Some(to.to_string());
    cfg.save(&e.dir)
}

/// A machine by name (any case) or id.
pub fn find<'a>(all: &'a [Entry], what: &str) -> Result<&'a Entry, String> {
    all.iter()
        .find(|e| e.id == what)
        .or_else(|| all.iter().find(|e| e.name.eq_ignore_ascii_case(what)))
        // a machine saved with its port (`chilly-mule-15-8765`) is also called what it is shown as
        .or_else(|| {
            let mut m = all
                .iter()
                .filter(|e| display_name(&e.name).eq_ignore_ascii_case(what));
            match (m.next(), m.next()) {
                (Some(e), None) => Some(e),
                _ => None,
            }
        })
        .ok_or_else(|| {
            format!(
                "no machine called \"{what}\" is set up here. Machines: {}",
                names(all)
            )
        })
}

/// Why a selection did not give one machine. `code` is the exit status.
#[derive(Debug, PartialEq)]
pub struct NoPick {
    pub msg: String,
    pub code: u8,
}

/// The one rule every command that needs a machine follows (the question to a person is `picker`).
/// - none set up: say so; one: it, no question; several and a name: that one (unknown: exit 2 with the names);
/// - several, no name: exit 2 with the names.
pub fn select(all: &[Entry], want: Option<&str>) -> Result<Entry, NoPick> {
    let bad = |msg: String| NoPick { msg, code: 2 };
    match (all.len(), want) {
        (0, _) => Err(NoPick {
            msg: format!(
                "This computer is not set up yet: {}.",
                crate::cmds::INSTALL_AGAIN
            ),
            code: 1,
        }),
        (_, Some(w)) => find(all, w).cloned().map_err(bad),
        (1, None) => Ok(all[0].clone()),
        (_, None) => Err(bad(format!(
            "this computer has several machines: say which one ({bin} <name>). Machines: {}",
            names(all),
            bin = crate::provider::bin()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("avr-store-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn long_names_that_collide_still_get_a_free_name_within_the_limit() {
        for len in [31, 32] {
            let base = "a".repeat(len);
            let first = unique_name(&base, &[], &[]);
            assert_eq!(first, base);
            let second = unique_name(&base, &[&first], &[]);
            assert_eq!(second, format!("{}-2", "a".repeat(30)));
            assert!(name_problem(&second, &[&first], &[]).is_none());
        }
        // the suffix grows from one digit to two
        let base = "b".repeat(32);
        let taken: Vec<String> = std::iter::once(base.clone())
            .chain((2..=9).map(|n| {
                unique_name(&base, &[], &[])
                    .chars()
                    .take(32 - 2)
                    .collect::<String>()
                    + &format!("-{n}")
            }))
            .collect();
        let refs: Vec<&str> = taken.iter().map(String::as_str).collect();
        let ten = unique_name(&base, &refs, &[]);
        assert_eq!(ten, format!("{}-10", "b".repeat(29)));
    }

    fn cfg(addr: &str, key: &str) -> Config {
        Config {
            machine: Some(addr.into()),
            machine_key: Some(key.into()),
            credential: Some(format!("secret-for-{key}")),
            ..Config::default()
        }
    }

    fn reserved() -> Vec<String> {
        vec!["status".into(), "stop".into(), "shell".into()]
    }

    #[test]
    fn a_second_machine_is_added_and_the_first_is_untouched() {
        let d = tempdir("add");
        let a = upsert(
            &d,
            cfg("wss://bear.example.com/s", &"ab".repeat(32)),
            &reserved(),
        )
        .unwrap();
        let before = std::fs::read(Config::path(&a.dir)).unwrap();
        let b = upsert(
            &d,
            cfg("wss://wolf.example.com/s", &"cd".repeat(32)),
            &reserved(),
        )
        .unwrap();
        assert_ne!(a.dir, b.dir);
        assert_eq!(std::fs::read(Config::path(&a.dir)).unwrap(), before);
        let all = load_all(&d);
        assert_eq!(names(&all), "bear, wolf");
        assert_eq!(all[0].cfg.credential, a.cfg.credential);
    }

    #[test]
    fn the_same_machine_again_updates_and_keeps_name_and_folder() {
        let d = tempdir("same");
        let mut c = cfg("wss://bear.example.com/s", &"ab".repeat(32));
        c.folder = Some(PathBuf::from("/x"));
        upsert(&d, c, &reserved()).unwrap();
        rename(&d, "bear", "den", &reserved()).unwrap();
        let mut again = cfg("wss://bear.example.com/s", &"ab".repeat(32));
        again.credential = Some("new-credential".into());
        upsert(&d, again, &reserved()).unwrap();
        let all = load_all(&d);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "den");
        assert_eq!(all[0].cfg.folder, Some(PathBuf::from("/x")));
        assert_eq!(all[0].cfg.credential.as_deref(), Some("new-credential"));
    }

    #[test]
    fn a_taken_or_reserved_name_gets_a_suffix() {
        let d = tempdir("suffix");
        upsert(
            &d,
            cfg("wss://bear.example.com/s", &"ab".repeat(32)),
            &reserved(),
        )
        .unwrap();
        upsert(
            &d,
            cfg("wss://bear.other.net/s", &"cd".repeat(32)),
            &reserved(),
        )
        .unwrap();
        upsert(
            &d,
            cfg("wss://status.other.net/s", &"ef".repeat(32)),
            &reserved(),
        )
        .unwrap();
        assert_eq!(names(&load_all(&d)), "bear, bear-2, status-2");
    }

    #[test]
    fn an_old_config_migrates_silently_once_and_stays_0600() {
        let d = tempdir("mig");
        let old = "machine=wss://bear.example.com/s\nmachine_key=abababababababababababababababababababababababababababababababab\ncredential=TOPSECRET\nfolder=/f\n";
        std::fs::write(Config::path(&d), old).unwrap();
        migrate(&d, &reserved()).unwrap();
        assert!(!Config::path(&d).exists());
        let all = load_all(&d);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].name, "bear");
        assert_eq!(all[0].cfg.folder, Some(PathBuf::from("/f")));
        assert_eq!(all[0].cfg.credential.as_deref(), Some("TOPSECRET"));
        assert!(!format!("{:?}", all[0].cfg).contains("TOPSECRET"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(Config::path(&all[0].dir)).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o600);
        }
        let before = std::fs::read(Config::path(&all[0].dir)).unwrap();
        migrate(&d, &reserved()).unwrap();
        assert_eq!(std::fs::read(Config::path(&all[0].dir)).unwrap(), before);
    }

    #[test]
    fn migration_after_a_crash_between_write_and_remove_finishes_cleanly() {
        let d = tempdir("crash");
        let old = "machine=wss://bear.example.com/s\nmachine_key=abababababababababababababababababababababababababababababababab\ncredential=c\n";
        std::fs::write(Config::path(&d), old).unwrap();
        migrate(&d, &reserved()).unwrap();
        rename(&d, "bear", "den", &reserved()).unwrap();
        std::fs::write(Config::path(&d), old).unwrap(); // the old file came back (crash before remove)
        migrate(&d, &reserved()).unwrap();
        let all = load_all(&d);
        assert_eq!((all.len(), all[0].name.as_str()), (1, "den"));
        assert!(!Config::path(&d).exists());
    }

    #[test]
    fn a_name_cannot_be_another_machines_id_and_an_id_always_finds_its_own_machine() {
        let d = tempdir("rn-id");
        let bear = upsert(
            &d,
            cfg("wss://bear.example.com/s", &"ab".repeat(32)),
            &reserved(),
        )
        .unwrap();
        upsert(
            &d,
            cfg("wss://wolf.example.com/s", &"cd".repeat(32)),
            &reserved(),
        )
        .unwrap();
        assert!(rename(&d, "wolf", &bear.id, &reserved()).is_err());
        let all = load_all(&d);
        assert_eq!(find(&all, &bear.id).unwrap().name, "bear");
    }

    #[test]
    fn rename_refuses_clashes_and_bad_names() {
        let d = tempdir("rn");
        upsert(
            &d,
            cfg("wss://bear.example.com/s", &"ab".repeat(32)),
            &reserved(),
        )
        .unwrap();
        upsert(
            &d,
            cfg("wss://wolf.example.com/s", &"cd".repeat(32)),
            &reserved(),
        )
        .unwrap();
        for bad in ["wolf", "WOLF", "status", "a:b", "a/b", "a b", "", "-x"] {
            assert!(rename(&d, "bear", bad, &reserved()).is_err(), "{bad}");
        }
        assert!(rename(&d, "nobody", "x", &reserved()).is_err());
        rename(&d, "bear", "den", &reserved()).unwrap();
        rename(&d, "den", "Den", &reserved()).unwrap(); // only the case changes: not a clash with itself
        assert_eq!(names(&load_all(&d)), "Den, wolf");
    }

    fn entries(n: &[&str]) -> Vec<Entry> {
        n.iter()
            .enumerate()
            .map(|(i, name)| Entry {
                id: format!("id{i}"),
                name: (*name).into(),
                dir: PathBuf::from(format!("/x/{i}")),
                cfg: Config::default(),
            })
            .collect()
    }

    #[test]
    fn selection_rule() {
        let two = entries(&["bear", "wolf"]);
        // one machine: no question
        let one = entries(&["bear"]);
        assert_eq!(select(&one, None).unwrap().name, "bear");
        // a name
        assert_eq!(select(&two, Some("WOLF")).unwrap().name, "wolf");
        let e = select(&two, Some("fox")).unwrap_err();
        assert_eq!(e.code, 2);
        assert!(e.msg.contains("bear, wolf"), "{}", e.msg);
        // several and no name: exit 2 with the names
        let e = select(&two, None).unwrap_err();
        assert_eq!(e.code, 2);
        assert!(e.msg.contains("bear, wolf"));
        // nothing set up
        assert_eq!(select(&[], None).unwrap_err().code, 1);
    }

    #[test]
    fn a_name_saved_with_its_port_is_shown_without_it_and_is_found_by_either() {
        assert_eq!(display_name("chilly-mule-15-8765"), "chilly-mule-15");
        assert_eq!(display_name("chilly-mule-15"), "chilly-mule-15");
        assert_eq!(
            display_name("bear-1234"),
            "bear-1234",
            "a name with no other number part is left alone"
        );
        assert_eq!(display_name("heavy-wombat-40-65535"), "heavy-wombat-40");
        assert_eq!(
            name_from_address("https://chilly-mule-15-8765.pxy.example.com/sync"),
            "chilly-mule-15"
        );
        assert_eq!(
            label_of_address("https://chilly-mule-15-8765.pxy.example.com/sync"),
            "chilly-mule-15-8765"
        );
        let all = entries(&["chilly-mule-15-8765", "den"]);
        assert_eq!(
            find(&all, "chilly-mule-15-8765").unwrap().name,
            "chilly-mule-15-8765"
        );
        assert_eq!(
            find(&all, "Chilly-Mule-15").unwrap().name,
            "chilly-mule-15-8765"
        );
        // two machines that differ only by port are not guessed between
        let twins = entries(&["a-b-1-1111", "a-b-1-2222"]);
        assert!(find(&twins, "a-b-1").is_err());
    }
}
