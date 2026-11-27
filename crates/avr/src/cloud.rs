// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The Cloud folder on this computer: the cloud machine's folder, open in place (`mount`), set up by the
//! setup command and kept in step with the card's second box by the background service.
//!
//! The service reads the other side's list of machines on its own tick (`AVR_CLOUD_EVERY`, 60 s at most; the program that
//! brings the other side does the reading). What the other side says about this computer's second box decides:
//!
//! - ticked and not open: open it (also after a restart or a reboot, when nothing is open yet);
//! - not ticked, open, and Link opened it: close it. Unsent changes are sent first; nothing is ever thrown away here;
//! - no `choices` in the answer (an older platform): nothing changes.
//!
//! A stopped cloud machine is never woken for this, and no wake request is ever sent from here: the folder is opened
//! when the machine is running (the open itself asks the platform nothing). What the person answered at setup (a flag,
//! or the wizard) holds until the card's box changes (`Answer`). Every request has a
//! deadline. Nothing listens; nothing here builds a command from the platform's text (the mount runs as our own argv).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::mount;
use crate::store;

/// What this computer can do about the Cloud folder.
#[derive(Debug, Clone, PartialEq)]
pub enum Avail {
    Yes,
    /// Linux without FUSE (the helper that opens a folder in place).
    NeedsFuse,
}

/// How setup opens the Cloud folder and asks what it can do. The real one runs `avr mount`; tests give a fake.
pub trait CloudFolder {
    fn avail(&self) -> Avail;
    /// Open the cloud machine's folder for this machine now; the answer is where it opened.
    fn open(&self, id: &str) -> Result<PathBuf, String>;
}

pub struct Real<'a> {
    pub root: &'a Path,
    pub exe: &'a Path,
}

/// How long setup waits for `avr mount` (it wakes the cloud machine first, then opens the folder).
const OPEN_WAIT: Duration = Duration::from_secs(420);

pub fn avail() -> Avail {
    // only Linux needs something installed (FUSE); a Mac opens it with what macOS has, and says so itself if that is missing
    match mount::missing_pieces() {
        Some(_) if cfg!(target_os = "linux") => Avail::NeedsFuse,
        _ => Avail::Yes,
    }
}

/// Where this machine's Cloud folder is open now, if it is.
pub fn open_at(entry: &store::Entry) -> Option<PathBuf> {
    mount::current_mounts(std::slice::from_ref(entry))
        .into_iter()
        .find(|m| m.id == entry.id)
        .map(|m| m.point)
}

impl CloudFolder for Real<'_> {
    fn avail(&self) -> Avail {
        avail()
    }

    fn open(&self, id: &str) -> Result<PathBuf, String> {
        let entry = store::load_all(self.root).into_iter().find(|e| e.id == id);
        if let Some(p) = entry.as_ref().and_then(open_at) {
            return Ok(p);
        }
        // our own program with our own arguments, never a shell
        let mut child = std::process::Command::new(self.exe)
            .arg("--config-dir")
            .arg(self.root)
            .arg("mount")
            .arg(id)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let end = std::time::Instant::now() + OPEN_WAIT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if std::time::Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(100))
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("it took too long".into());
                }
                Err(e) => return Err(e.to_string()),
            }
        };
        if !status.success() {
            return Err("it did not open".into());
        }
        let entry = store::load_all(self.root).into_iter().find(|e| e.id == id);
        entry
            .as_ref()
            .and_then(open_at)
            .ok_or_else(|| "it did not open".into())
    }
}

// ---- the marker: this computer's Link opened the folder, so Link may close it ----

fn marker(dir: &Path) -> PathBuf {
    dir.join("cloud-folder")
}

/// Did Link open this machine's folder (and has not closed it since)?
pub fn marked(dir: &Path) -> bool {
    marker(dir).exists()
}

pub fn mark(dir: &Path, on: bool) {
    if on {
        let _ = std::fs::write(marker(dir), "on\n");
    } else {
        let _ = std::fs::remove_file(marker(dir));
    }
}

// ---- the setup's own answer, kept for the service ----

/// What the person said at setup about the Cloud folder when it differs from the card's second box (a flag, or the
/// wizard's question), and the card's box as setup saw it. The service starts in another process, so this is a file:
/// the answer holds while the card's box stays as it was, and the next change of the box takes over (so the box
/// still wins later). Without it the service would undo the answer at its first look.
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub struct Answer {
    /// The card's box when last seen.
    pub card: Option<bool>,
    /// The person's own answer, until the card's box changes.
    pub local: Option<bool>,
}

fn answer_file(dir: &Path) -> PathBuf {
    dir.join("cloud-answer")
}

fn word(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    }
}

fn unword(s: &str) -> Option<bool> {
    match s.trim() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

impl Answer {
    pub fn load(dir: &Path) -> Answer {
        let text = std::fs::read_to_string(answer_file(dir)).unwrap_or_default();
        let mut a = Answer::default();
        for line in text.lines() {
            match line.split_once('=') {
                Some(("card", v)) => a.card = unword(v),
                Some(("local", v)) => a.local = unword(v),
                _ => {}
            }
        }
        a
    }

    pub fn save(&self, dir: &Path) {
        if self.local.is_none() {
            let _ = std::fs::remove_file(answer_file(dir));
        } else {
            let _ = std::fs::write(
                answer_file(dir),
                format!("card={}\nlocal={}\n", word(self.card), word(self.local)),
            );
        }
    }

    /// What setup leaves for the service: the person's answer, only when it differs from the card.
    pub fn from_setup(card: Option<bool>, wanted: Option<bool>) -> Answer {
        Answer {
            card,
            local: wanted.filter(|w| Some(*w) != card),
        }
    }

    /// The box the service acts on, given what the platform says now (`None`: it did not say).
    pub fn want(&mut self, now: Option<bool>) -> Option<bool> {
        let (Some(local), Some(n)) = (self.local, now) else {
            return self.local.or(now);
        };
        match self.card {
            // the card's box moved since: it wins again
            Some(c) if c != n => {
                self.card = Some(n);
                self.local = None;
                Some(n)
            }
            _ => {
                self.card = Some(n);
                Some(local)
            }
        }
    }
}

// ---- what the service does with the card's second box ----

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Act {
    Open,
    Close,
    Leave,
}

/// The whole rule, as one function.
/// - `now`: the card's second box for this computer, when the platform said (`None`: it did not).
/// - `prev`: what the box was at the last look in this run (`None` at the first look).
/// - `retry`: the last try to open failed.
/// - `marked`: Link opened the folder before (and has not closed it).
pub fn decide(now: Option<bool>, prev: Option<bool>, retry: bool, marked: bool, open: bool) -> Act {
    let first = prev.is_none();
    match now {
        // no word from the platform: only a folder Link opened before comes back after a restart
        None if first && marked && !open => Act::Open,
        None => Act::Leave,
        Some(true) if !open && (first || prev != Some(true) || retry) => Act::Open,
        Some(true) => Act::Leave,
        // not ticked: close what Link opened, never a folder the person opened by hand
        Some(false) if open && (prev == Some(true) || marked) => Act::Close,
        Some(false) => Act::Leave,
    }
}

/// A cloud folder for tests: says what it can do and records what it was asked to open.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::Mutex;

    pub struct Fake {
        pub avail: Avail,
        pub answer: Result<PathBuf, String>,
        pub opened: Mutex<Vec<String>>,
    }

    impl Default for Fake {
        /// A computer that cannot open it (no FUSE).
        fn default() -> Fake {
            Fake {
                avail: Avail::NeedsFuse,
                answer: Ok(PathBuf::from("/home/me/cloud-bear")),
                opened: Mutex::new(Vec::new()),
            }
        }
    }

    impl CloudFolder for Fake {
        fn avail(&self) -> Avail {
            self.avail.clone()
        }
        fn open(&self, id: &str) -> Result<PathBuf, String> {
            self.opened.lock().unwrap().push(id.to_string());
            self.answer.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticked_later_opens_it_unticked_closes_what_link_opened() {
        // false -> true while running: open
        assert_eq!(
            decide(Some(true), Some(false), false, false, false),
            Act::Open
        );
        // true -> false with the folder open: close
        assert_eq!(
            decide(Some(false), Some(true), false, true, true),
            Act::Close
        );
        // still ticked and open: nothing
        assert_eq!(
            decide(Some(true), Some(true), false, true, true),
            Act::Leave
        );
        // still not ticked: nothing
        assert_eq!(
            decide(Some(false), Some(false), false, false, false),
            Act::Leave
        );
    }

    #[test]
    fn a_missing_field_changes_nothing() {
        assert_eq!(decide(None, None, false, false, false), Act::Leave);
        assert_eq!(decide(None, Some(true), false, true, true), Act::Leave);
        assert_eq!(decide(None, Some(false), false, false, false), Act::Leave);
        // the one exception: Link opened it before and a restart lost it
        assert_eq!(decide(None, None, false, true, false), Act::Open);
    }

    #[test]
    fn a_folder_the_person_opened_by_hand_is_not_closed_and_one_they_closed_stays_closed() {
        // box off, folder open, Link did not open it and never saw it ticked: left alone
        assert_eq!(decide(Some(false), None, false, false, true), Act::Leave);
        assert_eq!(
            decide(Some(false), Some(false), false, false, true),
            Act::Leave
        );
        // box on, the person ran avr unmount: not opened again until the box changes or the service restarts
        assert_eq!(
            decide(Some(true), Some(true), false, true, false),
            Act::Leave
        );
        // ... but after a restart (first look) or a failed try, it opens
        assert_eq!(decide(Some(true), None, false, true, false), Act::Open);
        assert_eq!(
            decide(Some(true), Some(true), true, false, false),
            Act::Open
        );
    }

    #[test]
    fn the_setup_answer_holds_until_the_cards_box_moves() {
        // card yes, person no: the answer holds while the card stays yes
        let mut a = Answer::from_setup(Some(true), Some(false));
        assert_eq!(a.want(Some(true)), Some(false));
        assert_eq!(a.want(None), Some(false));
        // the card moves: it wins, and the answer is gone for good
        assert_eq!(a.want(Some(false)), Some(false));
        assert_eq!(a.local, None);
        assert_eq!(a.want(Some(true)), Some(true));
        // card no, person yes
        let mut a = Answer::from_setup(Some(false), Some(true));
        assert_eq!(a.want(Some(false)), Some(true));
        assert_eq!(a.want(Some(true)), Some(true));
        assert_eq!(a.local, None);
        assert_eq!(a.want(Some(false)), Some(false));
        // same as the card, or no answer at all: nothing is kept
        assert_eq!(Answer::from_setup(Some(true), Some(true)).local, None);
        assert_eq!(Answer::from_setup(Some(true), None).local, None);
        // the card was not known at setup: the first thing it says is the baseline
        let mut a = Answer::from_setup(None, Some(false));
        assert_eq!(a.want(Some(true)), Some(false));
        assert_eq!(a.card, Some(true));
        assert_eq!(a.want(Some(false)), Some(false));
        assert_eq!(a.local, None);
    }

    #[test]
    fn the_setup_answer_is_a_file_the_service_reads() {
        let d = std::env::temp_dir().join(format!("avr-cloud-answer-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(Answer::load(&d), Answer::default());
        let a = Answer::from_setup(Some(true), Some(false));
        a.save(&d);
        assert_eq!(Answer::load(&d), a);
        Answer::from_setup(Some(true), Some(true)).save(&d);
        assert_eq!(Answer::load(&d), Answer::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_marker_says_link_opened_it() {
        let d = std::env::temp_dir().join(format!("avr-cloud-marker-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(!marked(&d));
        mark(&d, true);
        assert!(marked(&d));
        mark(&d, false);
        assert!(!marked(&d));
        let _ = std::fs::remove_dir_all(&d);
    }
}
