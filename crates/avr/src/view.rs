// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! What is known about one machine, and how it is told. Status and the machine picker both build a `Facts` from the same
//! things (the service's own files on this computer, then what the platform's list adds) and both say it through
//! `headline`, so they cannot disagree. The platform's answer fills in and never blanks a fact this computer already
//! knows; "unknown" is only for when nothing is known, and then it says why.

use std::path::PathBuf;

use crate::provider::{provider, words, Ask, Listed, Verdict};

use crate::route::{self, LinkKind, RouteFacts};
use crate::said;
use crate::service::{self, ServiceManager};
use crate::store::{self, Entry};
use crate::ui::{ellipsize, Mark, Mode, Ui};

/// What the platform's list said about this machine, when it was asked.
#[derive(Debug, Clone, PartialEq)]
pub enum Platform {
    NotAsked,
    Asked(Ask),
}

/// The Cloud folder (the cloud machine's folder, open in place on this computer), as far as this computer knows.
#[derive(Debug, Clone, PartialEq)]
pub enum CloudFact {
    Open(PathBuf),
    Closed,
    NeedsFuse,
}

impl CloudFact {
    /// The facts of this computer now: what can be done here, and whether the folder of `id` is open.
    pub fn local(entry: &store::Entry) -> CloudFact {
        match crate::cloud::avail() {
            crate::cloud::Avail::NeedsFuse => CloudFact::NeedsFuse,
            crate::cloud::Avail::Yes => {
                crate::cloud::open_at(entry).map_or(CloudFact::Closed, CloudFact::Open)
            }
        }
    }

    /// In plain words: where it is open, or the one thing to do.
    pub fn says(&self, ui: &Ui) -> String {
        match self {
            CloudFact::Open(p) => said::status_cloud_open(&ui.path(p)),
            CloudFact::Closed => said::status_cloud_closed(),
            CloudFact::NeedsFuse => said::status_cloud_needs_fuse(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Facts {
    pub name: String,
    /// The machine's address, for scripts.
    pub address: Option<String>,
    pub service: service::State,
    pub link: Option<route::LinkFact>,
    pub route: Option<RouteFacts>,
    pub folder: Option<PathBuf>,
    pub fingerprint: Option<String>,
    pub machine_version: Option<String>,
    pub machine_protocol: Option<u32>,
    pub platform: Platform,
    pub cloud: CloudFact,
}

/// The state in a word and a sentence.
#[derive(Debug, Clone, PartialEq)]
pub struct Headline {
    pub mark: Mark,
    /// Short, for the picker line: "connected", "no longer exists", ...
    pub word: String,
    /// The sentence for status: what it is, and the one thing to do when there is one.
    pub says: String,
}

impl Facts {
    /// Everything this computer knows without asking anybody.
    pub fn local(mgr: &dyn ServiceManager, e: &Entry, legacy: bool) -> Facts {
        let state = match mgr.state(Some(&e.id)) {
            service::State::NotInstalled if legacy => mgr.state(None),
            st => st,
        };
        let running = state == service::State::Running;
        Facts {
            name: store::display_name(&e.name),
            address: e.cfg.machine.clone(),
            service: state,
            // what the service wrote counts only while it runs; a file it left behind is old news
            link: running.then(|| route::read_link(&e.dir)).flatten(),
            route: running.then(|| route::read_facts(&e.dir)).flatten(),
            folder: e.cfg.folder.clone(),
            fingerprint: e.cfg.fingerprint.clone(),
            machine_version: e.cfg.machine_version.clone(),
            machine_protocol: e.cfg.machine_protocol,
            platform: Platform::NotAsked,
            cloud: CloudFact::local(e),
        }
    }

    pub fn with_platform(mut self, p: Platform) -> Facts {
        self.platform = p;
        self
    }

    fn listed(&self) -> Option<&Listed> {
        match &self.platform {
            Platform::Asked(Ask::Answered(Some(m))) => Some(m),
            _ => None,
        }
    }

    /// No longer exists: the service said so after asking the list, or the list (asked now) lacks the machine.
    pub fn gone(&self) -> bool {
        self.link.as_ref().is_some_and(|l| l.kind == LinkKind::Gone)
            || matches!(self.platform, Platform::Asked(Ask::Answered(None)))
    }

    pub fn headline(&self) -> Headline {
        let say = |v: Verdict| {
            let (says, todo) = provider().verdict_row(v);
            if todo.is_empty() {
                says.to_string()
            } else {
                format!("{says} {todo}")
            }
        };
        let h = |mark, word: &str, says: String| Headline {
            mark,
            word: word.to_string(),
            says,
        };
        if self.gone() {
            return h(Mark::Bad, "no longer exists", say(Verdict::Gone));
        }
        let stopped_by_list = self.listed().is_some_and(|m| m.status != "running");
        match self.link.as_ref().map(|l| l.kind) {
            Some(LinkKind::Connected) => {
                return h(
                    Mark::Good,
                    "connected",
                    "The machine can see the folder.".into(),
                )
            }
            Some(LinkKind::Stopped) => {
                return h(Mark::Warn, "switched off", say(Verdict::SwitchedOff))
            }
            Some(LinkKind::Refused) => {
                return h(
                    Mark::Bad,
                    "sign-in not accepted",
                    say(Verdict::SignInRefused),
                )
            }
            _ if stopped_by_list => {
                return h(Mark::Warn, "switched off", say(Verdict::SwitchedOff))
            }
            Some(LinkKind::NoAnswer) => {
                return h(Mark::Warn, "no answer", say(Verdict::PlatformNoAnswer))
            }
            Some(LinkKind::Offline) => {
                return h(
                    Mark::Warn,
                    "not connected",
                    format!(
                        "It keeps trying. Run {bin} status --detail for the reason.",
                        bin = crate::provider::bin()
                    ),
                )
            }
            Some(LinkKind::Connecting) => {
                return h(
                    Mark::Idle,
                    "connecting",
                    "Connecting to the machine.".into(),
                )
            }
            Some(LinkKind::Gone) | None => {}
        }
        // no word from the service: what the list says, else why nothing is known
        if self.service == service::State::Running && self.folder.is_some() {
            return h(
                Mark::Idle,
                "connecting",
                "Connecting to the machine.".into(),
            );
        }
        match (&self.platform, self.listed()) {
            (_, Some(m)) if self.folder.is_none() => {
                let link = if m.link_enabled {
                    ""
                } else {
                    " Link is switched off for it."
                };
                h(
                    Mark::Idle,
                    "running",
                    format!("Nothing is shared, so Link is not connected in the background.{link}"),
                )
            }
            (_, Some(m)) => {
                let link = if m.link_enabled {
                    ""
                } else {
                    " Link is switched off for it."
                };
                h(
                    Mark::Warn,
                    "not connected",
                    format!(
                        "Sharing is not running.{link} Start it with: {bin} share <folder>",
                        bin = crate::provider::bin()
                    ),
                )
            }
            (Platform::Asked(a), None) if !matches!(a, Ask::Answered(_)) => {
                let v = provider().verdict(a);
                let word = if v == Verdict::SignInRefused {
                    "signed out"
                } else {
                    "unknown"
                };
                h(Mark::Warn, word, say(v))
            }
            _ if self.service == service::State::Running => h(
                Mark::Idle,
                "connecting",
                "Connecting to the machine.".into(),
            ),
            _ if self.folder.is_some() => h(
                Mark::Warn,
                "sharing is not running",
                format!(
                    "Start it with: {bin} share <folder>",
                    bin = crate::provider::bin()
                ),
            ),
            _ => h(
                Mark::Idle,
                "not connected",
                "Nothing is shared, so Link is not connected in the background.".into(),
            ),
        }
    }

    /// "through <the other side>" or "direct", when the service says.
    pub fn way(&self) -> Option<&'static str> {
        self.route.as_ref().map(|r| r.way)
    }
}

/// One machine's block of status, for a person (the fancy and plain looks; scripts get `status_lines_plain`).
pub fn status_block(ui: &Ui, f: &Facts, detail: bool) -> String {
    let h = f.headline();
    let fancy = ui.mode == Mode::Fancy;
    // value column: 2 (indent) + 2 (mark and space) + 17 (state word) = 21 in the fancy look
    let col = 21usize;
    let room = ui.cols.saturating_sub(col).max(20);
    let cont = " ".repeat(col);
    let mut s = String::new();
    let sentence = crate::ui::wrap(&h.says, room);
    let word = capitalise(&h.word);
    let first = sentence.first().cloned().unwrap_or_default();
    let mut rest: Vec<&String> = sentence.iter().skip(1).collect();
    if fancy && word.chars().count() < 17 {
        s.push_str(&format!(
            "  {} {}{first}\n",
            ui.mark(h.mark),
            ui.pad_to(&word, 17)
        ));
    } else if fancy {
        // a state word wider than its column: the sentence starts on the next line
        s.push_str(&format!("  {} {word}\n{cont}{first}\n", ui.mark(h.mark)));
    } else {
        s.push_str(&format!("  {} {word}\n        {first}\n", ui.mark(h.mark)));
    }
    for l in rest.drain(..) {
        s.push_str(&format!("{}{l}\n", if fancy { &cont } else { "        " }));
    }
    let mut row = |label: &str, value: &str, extra: &[String]| {
        let lines = crate::ui::wrap(value, room);
        let first = lines.first().cloned().unwrap_or_default();
        if fancy {
            s.push_str(&format!("  {}{first}\n", ui.pad_to(label, 19)));
        } else {
            let l = if label.is_empty() {
                String::new()
            } else {
                format!("{label}:")
            };
            s.push_str(&format!("  {}{first}\n", ui.pad_to(&l, 14)));
        }
        let pad = if fancy { cont.clone() } else { " ".repeat(16) };
        for x in lines.iter().skip(1) {
            s.push_str(&format!("{pad}{x}\n"));
        }
        for x in extra {
            s.push_str(&format!("{pad}{}\n", ui.dim(x)));
        }
    };
    if let Some(r) = &f.route {
        let extra: Vec<String> = r
            .plain
            .iter()
            .flat_map(|p| crate::ui::wrap(p, room))
            .collect();
        let way = match &r.addrs {
            Some(a) => format!("{} {a}", r.way),
            None => r.way.to_string(),
        };
        row("Route", &way, &extra);
        if detail {
            if let Some(d) = &r.detail {
                row("Route detail", d, &[]);
            }
        }
    }
    match &f.folder {
        Some(p) => row(
            said::STATUS_COMPUTER_FOLDER,
            &said::status_computer_used(&ui.path(p)),
            &[],
        ),
        None => row(
            said::STATUS_COMPUTER_FOLDER,
            &said::status_computer_not_used(),
            &[],
        ),
    }
    row(said::STATUS_CLOUD_FOLDER, &f.cloud.says(ui), &[]);
    if detail {
        if let Some(l) = &f.link {
            row("Link detail", &l.words, &[]);
        }
        row("Background", &f.service.words(), &[]);
    }
    if let Some(fp) = &f.fingerprint {
        row("Machine", &format!("fingerprint {fp}"), &[]);
    }
    match (&f.machine_version, f.machine_protocol) {
        (Some(v), Some(p)) => row(
            "",
            &format!(
                "{} {v} (protocol {p})",
                crate::provider::words().machine_program
            ),
            &[],
        ),
        (None, Some(p)) => row("", &format!("protocol {p}"), &[]),
        _ => {}
    }
    s
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| {
        f.to_uppercase().collect::<String>() + c.as_str()
    })
}

/// The same facts as lines for scripts: `key:  value`, no colour, no marks.
pub fn status_lines_plain(f: &Facts, detail: bool) -> String {
    let none = Ui::new(Mode::None, None, None);
    let h = f.headline();
    let mut s = String::new();
    s.push_str(&format!("service:  {}\n", f.service.words()));
    if f.service == service::State::Running && f.route.is_none() {
        s.push_str("route:    connecting\n");
    }
    if let Some(r) = &f.route {
        match &r.addrs {
            Some(a) => s.push_str(&format!("route:    {} {a}\n", r.way)),
            None => s.push_str(&format!("route:    {}\n", r.way)),
        }
        if let Some(p) = &r.plain {
            s.push_str(&format!("          {p}\n"));
        }
        if detail {
            if let Some(d) = &r.detail {
                s.push_str(&format!("detail:   {d}\n"));
            }
        }
    }
    if let Some(l) = &f.link {
        s.push_str(&format!("link:     {}\n", l.words));
    }
    if f.gone() || !matches!(f.platform, Platform::NotAsked) {
        s.push_str(&format!("state:    {}. {}\n", h.word, h.says));
    }
    match &f.folder {
        Some(p) => s.push_str(&format!("sharing:  {}\n", p.display())),
        None => s.push_str(&format!(
            "sharing:  nothing (start with: {bin} share <folder>)\n",
            bin = crate::provider::bin()
        )),
    }
    s.push_str(&format!("cloud:    {}\n", f.cloud.says(&none)));
    s.push_str(&format!(
        "machine:  {}\n",
        f.address.as_deref().unwrap_or("?")
    ));
    if let Some(fp) = &f.fingerprint {
        s.push_str(&format!("          fingerprint {fp}\n"));
    }
    match (&f.machine_version, f.machine_protocol) {
        (Some(v), Some(p)) => s.push_str(&format!(
            "          {} {v} (protocol {p})\n",
            crate::provider::words().machine_program
        )),
        (None, Some(p)) => s.push_str(&format!("          protocol {p}\n")),
        _ => {}
    }
    s
}

/// What a row of the picker says after the name: the state, how it is connected, what is shared.
pub fn picker_text(ui: &Ui, f: &Facts, room: usize) -> (Mark, String) {
    let h = f.headline();
    if f.gone() {
        return (h.mark, format!("{} · press x to remove it", h.word));
    }
    let mut parts = vec![h.word.clone()];
    if let Some(w) = f.way() {
        if h.mark == Mark::Good {
            parts.push(w.to_string());
        }
    }
    // "unknown" and "signed out" say why, briefly (`avr status` has the whole sentence and what to do)
    match h.word.as_str() {
        "unknown" => parts.push(format!("No answer from {}.", words().provider)),
        "signed out" => parts.push(format!("{} does not accept its sign-in.", words().provider)),
        _ => {}
    }
    let fixed = parts.join(" · ");
    // what is left of the line goes to the shared folder; a long path is cut in the middle, the word "sharing" stays
    let left = room.saturating_sub(fixed.chars().count() + 3);
    let share = match &f.folder {
        Some(p) if left >= 8 + 6 => {
            Some(format!("sharing {}", ellipsize_path(&ui.path(p), left - 8)))
        }
        Some(_) => None,
        None if left >= 14 => Some("nothing shared".to_string()),
        None => None,
    };
    let shown = match share {
        Some(s) => format!("{fixed} · {s}"),
        None => fixed,
    };
    (h.mark, shown)
}

/// A path cut to `width` columns that keeps its start and its last folder whole: `~/…/link-test`.
pub fn ellipsize_path(p: &str, width: usize) -> String {
    if p.chars().count() <= width {
        return p.to_string();
    }
    let last = p.rsplit('/').next().unwrap_or(p);
    let l = last.chars().count();
    if l + 3 < width {
        let head: String = p.chars().take(width - l - 2).collect();
        format!("{head}…/{last}")
    } else {
        ellipsize(p, width)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Listed;
    use crate::route::LinkFact;

    fn facts(link: Option<LinkKind>, folder: Option<&str>, platform: Platform) -> Facts {
        Facts {
            name: "chilly-mule-15".into(),
            address: None,
            service: if link.is_some() {
                service::State::Running
            } else {
                service::State::NotInstalled
            },
            link: link.map(|kind| LinkFact {
                kind,
                words: "w".into(),
            }),
            route: link
                .filter(|k| *k == LinkKind::Connected)
                .map(|_| RouteFacts {
                    way: words().route_name,
                    plain: Some("A direct connection was tried and did not get through.".into()),
                    addrs: None,
                    detail: None,
                }),
            folder: folder.map(PathBuf::from),
            fingerprint: Some("1a2b-3c4d-5e6f-7a8b".into()),
            machine_version: None,
            machine_protocol: None,
            platform,
            cloud: CloudFact::Closed,
        }
    }

    fn running() -> Platform {
        Platform::Asked(Ask::Answered(Some(Listed {
            status: "running".into(),
            link_enabled: true,
        })))
    }

    #[test]
    fn picker_and_status_say_the_same_facts_from_the_same_state() {
        let states = [
            facts(Some(LinkKind::Connected), Some("/home/ann/x"), running()),
            facts(
                Some(LinkKind::Gone),
                Some("/home/ann/x"),
                Platform::NotAsked,
            ),
            facts(
                None,
                Some("/home/ann/x"),
                Platform::Asked(Ask::Answered(None)),
            ),
            facts(
                Some(LinkKind::Offline),
                None,
                Platform::Asked(Ask::Answered(Some(Listed {
                    status: "stopped".into(),
                    link_enabled: true,
                }))),
            ),
            facts(
                Some(LinkKind::Refused),
                Some("/home/ann/x"),
                Platform::NotAsked,
            ),
            facts(None, None, running()),
            facts(None, None, Platform::Asked(Ask::NoAnswer)),
        ];
        for f in states {
            let h = f.headline();
            for ui in [
                Ui::new(
                    Mode::Fancy,
                    Some(80),
                    Some(std::path::Path::new("/home/ann")),
                ),
                Ui::new(Mode::Plain, Some(80), None),
            ] {
                let block = crate::ui::strip_escapes(&status_block(&ui, &f, false));
                let (_, line) = picker_text(&ui, &f, 70);
                assert!(
                    block.to_lowercase().contains(&h.word),
                    "status lacks {:?}: {block}",
                    h.word
                );
                assert!(line.contains(&h.word), "picker lacks {:?}: {line}", h.word);
                if let (Some(folder), false) = (&f.folder, f.gone()) {
                    let want = ui.path(folder);
                    assert!(
                        block.contains(&want) && line.contains(&want),
                        "folder {want}: {block} / {line}"
                    );
                }
                if f.gone() {
                    assert!(
                        block.contains("no longer exists") && !block.contains("HTTP"),
                        "{block}"
                    );
                }
                for l in block.lines() {
                    assert!(l.chars().count() <= 80, "{l:?}");
                }
            }
        }
        // a connected machine: the route in two short lines, the long reason only behind --detail
        let f = facts(Some(LinkKind::Connected), Some("/home/ann/x"), running());
        let ui = Ui::new(
            Mode::Fancy,
            Some(80),
            Some(std::path::Path::new("/home/ann")),
        );
        let b = crate::ui::strip_escapes(&status_block(&ui, &f, false));
        assert!(
            b.contains(&format!("Route              {}\n                     A direct connection was tried and did not get through.", crate::provider::words().route_name)),
            "{b}"
        );
        assert!(
            b.contains("● Connected        The machine can see the folder."),
            "{b}"
        );
        assert!(
            b.contains("Machine            fingerprint 1a2b-3c4d-5e6f-7a8b"),
            "{b}"
        );
    }

    fn direct_facts() -> Facts {
        let mut f = facts(Some(LinkKind::Connected), Some("/home/ann/x"), running());
        f.route = Some(RouteFacts {
            way: "direct",
            plain: None,
            addrs: Some("10.0.0.151:51820 -> 203.0.113.5:4000".into()),
            detail: None,
        });
        f
    }

    #[test]
    fn a_direct_route_shows_its_addresses_on_the_route_line() {
        let f = direct_facts();
        let ui = Ui::new(Mode::Plain, Some(80), None);
        let b = status_block(&ui, &f, false);
        assert!(
            b.contains("Route:") && b.contains("direct 10.0.0.151:51820 -> 203.0.113.5:4000"),
            "{b}"
        );
        for l in b.lines() {
            assert!(l.chars().count() <= 80, "{l:?}");
        }
        let fancy = Ui::new(
            Mode::Fancy,
            Some(80),
            Some(std::path::Path::new("/home/ann")),
        );
        let b = crate::ui::strip_escapes(&status_block(&fancy, &f, false));
        assert!(
            b.contains("Route              direct 10.0.0.151:51820 -> 203.0.113.5:4000\n"),
            "{b}"
        );
        let l = status_lines_plain(&f, false);
        assert!(
            l.contains("route:    direct 10.0.0.151:51820 -> 203.0.113.5:4000\n"),
            "{l}"
        );
    }

    #[test]
    fn a_direct_route_without_addresses_and_a_platform_route_read_as_before() {
        let mut f = direct_facts();
        f.route.as_mut().unwrap().addrs = None;
        assert!(status_lines_plain(&f, false).contains("route:    direct\n"));
        let f = facts(Some(LinkKind::Connected), Some("/home/ann/x"), running());
        assert!(status_lines_plain(&f, false).contains(&format!(
            "route:    {}\n",
            crate::provider::words().route_name
        )));
    }

    #[test]
    fn status_says_both_folders_in_plain_words() {
        let ui = Ui::new(Mode::Plain, Some(80), None);
        let none = Ui::new(Mode::None, None, None);
        let mut f = facts(Some(LinkKind::Connected), Some("/home/ann/x"), running());
        let cases = [
            (
                CloudFact::Open(PathBuf::from("/home/ann/cloud-bear")),
                "Open at /home/ann/cloud-bear.",
            ),
            (
                CloudFact::Closed,
                &format!(
                    "Not open. Open it with: {bin} mount",
                    bin = crate::provider::bin()
                ),
            ),
            (
                CloudFact::NeedsFuse,
                &format!(
                    "Not open. Install fuse3, then run: {bin} mount",
                    bin = crate::provider::bin()
                ),
            ),
        ];
        for (c, want) in cases {
            f.cloud = c;
            let block = status_block(&ui, &f, false);
            assert!(
                block.contains("Cloud folder:") && block.contains(want),
                "{block}"
            );
            assert!(
                block.contains("Your folder:")
                    && block.contains("/home/ann/x is on the cloud machine."),
                "{block}"
            );
            let lines = status_lines_plain(&f, false);
            assert!(lines.contains(&format!("cloud:    {want}")), "{lines}");
            let _ = &none;
        }
        // nothing shared: the one thing to do
        f.folder = None;
        let block = status_block(&ui, &f, false);
        // a longer program name wraps the line: read it as one
        let one_line = block.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            one_line.contains(&format!(
                "Nothing is shared. Share a folder with: {bin} share <folder>",
                bin = crate::provider::bin()
            )),
            "{block}"
        );
    }
}
