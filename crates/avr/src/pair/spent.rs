// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The codes this computer has tried as the claimer (`docs/pairing.md`, section 7): a code is used once. Only SHA-256 of a code is
//! kept, in `<config dir>/pair-spent` (0600), and an entry is dropped after ten minutes, when the code is dead anyway.

use std::path::Path;

use super::code::Code;
use super::{Clock, Kind, PairError, CODE_LIFE};

const FILE: &str = "pair-spent";

fn digest(code: &Code) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, code.canonical().as_bytes());
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// The entries still within ten minutes.
fn live(dir: &Path, clock: &Clock) -> Vec<(String, u64)> {
    let now = clock.unix();
    std::fs::read_to_string(dir.join(FILE))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (h, t) = l.split_once(' ')?;
            Some((h.to_string(), t.parse::<u64>().ok()?))
        })
        .filter(|(_, t)| now.saturating_sub(*t) < CODE_LIFE.as_secs())
        .collect()
}

/// Refuse a code this computer already tried.
pub fn check(dir: &Path, code: &Code, clock: &Clock) -> Result<(), PairError> {
    let h = digest(code);
    if live(dir, clock).iter().any(|(e, _)| *e == h) {
        return Err(PairError::new(
            Kind::Spent,
            "that code was already used; ask for a new one",
        ));
    }
    Ok(())
}

/// Take the code, once: under the files' lock, refuse a code already in the list and otherwise add it (the list is rewritten beside and
/// renamed, so a concurrent writer loses nothing). Called right before the first message that depends on the code is sent, so two
/// runs with the same code cannot both reach that point.
pub fn reserve(dir: &Path, code: &Code, clock: &Clock) -> Result<(), PairError> {
    let local = |e: String| PairError::new(Kind::Local, e);
    let _lock = crate::peers::lock(dir).map_err(local)?;
    check(dir, code, clock)?;
    let mut entries = live(dir, clock);
    entries.push((digest(code), clock.unix()));
    let text: String = entries.iter().map(|(h, t)| format!("{h} {t}\n")).collect();
    let path = dir.join(FILE);
    let tmp = path.with_extension("new");
    link_core::keys::write_private(&tmp, text.as_bytes(), false)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| local(format!("cannot save {FILE}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_code_is_refused_the_second_time_and_forgotten_after_ten_minutes() {
        let dir = std::env::temp_dir().join(format!("avr-spent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clock = Clock::new();
        let code = Code::parse("7-violet-anchor").unwrap();
        check(&dir, &code, &clock).unwrap();
        reserve(&dir, &code, &clock).unwrap();
        assert_eq!(check(&dir, &code, &clock).unwrap_err().kind, Kind::Spent);
        let other = Code::parse("7-violet-arrow").unwrap();
        check(&dir, &other, &clock).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(
            !std::fs::read_to_string(dir.join(FILE))
                .unwrap()
                .contains("violet"),
            "only a digest"
        );
        clock.advance(Duration::from_secs(601));
        check(&dir, &code, &clock).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn many_runs_with_one_code_get_it_once_and_different_codes_all_stay() {
        let dir = std::env::temp_dir().join(format!("avr-spent-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clock = Clock::new();
        let same = Code::parse("7-violet-anchor").unwrap();
        let won: usize = (0..12)
            .map(|_| {
                let (d, c) = (dir.clone(), clock.clone());
                std::thread::spawn(move || reserve(&d, &same, &c).is_ok())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| usize::from(t.join().unwrap()))
            .sum();
        assert_eq!(won, 1, "exactly one run takes a code");
        let codes: Vec<Code> = (1..=12)
            .map(|i| Code::parse(&format!("{i}-acorn-amber")).unwrap())
            .collect();
        let threads: Vec<_> = codes
            .iter()
            .map(|&c| {
                let (d, k) = (dir.clone(), clock.clone());
                std::thread::spawn(move || reserve(&d, &c, &k).unwrap())
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        for c in codes.iter().chain([&same]) {
            assert_eq!(
                check(&dir, c, &clock).unwrap_err().kind,
                Kind::Spent,
                "{}: kept",
                "a code"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
