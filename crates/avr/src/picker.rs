// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! "Which machine?" for a person with several machines: one line per machine with the facts status has, arrows or numbers
//! to choose, `x` to forget a machine that is gone. What this computer already knows shows at once; the platform's answer fills
//! in later and never blanks a known fact (see `view`). Reads from an `Input` and draws to any writer, so tests type the keys.

use std::io::Write;

use crate::keys::{Input, Key, Stop};
use crate::store::Entry;
use crate::ui::{Mark, Mode, Ui};
use crate::view::{self, Facts, Platform};

pub struct Row {
    pub entry: Entry,
    pub facts: Facts,
    /// The platform's answer has not come yet.
    pub waiting: bool,
}

pub struct Picker {
    pub rows: Vec<Row>,
    pub sel: usize,
    /// Asking "remove this one?" (a machine that is not gone is not forgotten on one key).
    confirm: Option<usize>,
    pub note: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Nothing,
    Redraw,
    Pick(usize),
    Remove(usize),
    Stop(Stop),
}

impl Picker {
    pub fn new(rows: Vec<Row>) -> Picker {
        Picker {
            rows,
            sel: 0,
            confirm: None,
            note: None,
        }
    }

    /// The platform's answer for the machine with this id. A machine removed meanwhile has no row and nobody to tell.
    pub fn update(&mut self, id: &str, p: Platform) {
        if let Some(r) = self.rows.iter_mut().find(|r| r.entry.id == id) {
            r.facts = r.facts.clone().with_platform(p);
            r.waiting = false;
        }
    }

    /// Forget row \`i\` (its entry has been removed from disk).
    pub fn drop_row(&mut self, i: usize) {
        self.rows.remove(i);
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
        self.confirm = None;
    }

    fn text(&self, ui: &Ui, i: usize, room: usize) -> (Mark, String) {
        let r = &self.rows[i];
        if r.waiting && r.facts.link.is_none() {
            return (
                Mark::Idle,
                format!("checking with {}…", crate::provider::words().provider),
            );
        }
        view::picker_text(ui, &r.facts, room)
    }

    pub fn key(&mut self, k: Key) -> Action {
        let n = self.rows.len();
        if n == 0 {
            return Action::Stop(Stop::Ended);
        }
        if let Some(i) = self.confirm.take() {
            self.note = None;
            return match k {
                Key::Char('y') | Key::Char('Y') => Action::Remove(i),
                Key::CtrlC => Action::Stop(Stop::Interrupted),
                _ => Action::Redraw,
            };
        }
        match k {
            Key::Up | Key::Char('k') => self.sel = (self.sel + n - 1) % n,
            Key::Down | Key::Char('j') => self.sel = (self.sel + 1) % n,
            Key::Char(c) if c.to_digit(10).is_some_and(|d| (1..=n as u32).contains(&d)) => {
                self.sel = c.to_digit(10).unwrap() as usize - 1;
            }
            Key::Enter => return Action::Pick(self.sel),
            Key::Char('x') | Key::Char('X') => {
                if self.rows[self.sel].facts.gone() {
                    return Action::Remove(self.sel);
                }
                self.confirm = Some(self.sel);
            }
            Key::CtrlC => return Action::Stop(Stop::Interrupted),
            Key::CtrlD => return Action::Stop(Stop::Ended),
            _ => return Action::Nothing,
        }
        Action::Redraw
    }

    /// The picker as the fancy look draws it (no line break inside a line).
    pub fn lines(&self, ui: &Ui) -> Vec<String> {
        let n = self.rows.len();
        let namew = self
            .rows
            .iter()
            .map(|r| r.facts.name.chars().count())
            .max()
            .unwrap_or(0);
        let numw = n.to_string().len();
        let used = ui.margin().len() + 2 + 1 + 1 + numw + 2 + namew + 2 + 2;
        let room = ui.cols.saturating_sub(used);
        let mut v = vec![
            format!(
                "{}{} {}",
                ui.margin(),
                ui.mark(Mark::Ask),
                ui.bold("Which machine?")
            ),
            String::new(),
        ];
        for i in 0..n {
            let on = i == self.sel;
            let (mark, text) = self.text(ui, i, room);
            let ptr = if on {
                ui.paint("36", "❯")
            } else {
                " ".to_string()
            };
            let name = ui.pad_to(&self.rows[i].facts.name, namew);
            let name = if on { ui.bold(&name) } else { name };
            let text = crate::ui::ellipsize(&text, room);
            v.push(format!(
                "{}  {ptr} {:>numw$}  {name}  {} {text}",
                ui.margin(),
                i + 1,
                ui.mark(mark)
            ));
        }
        v.push(String::new());
        let hint = match self.confirm {
            Some(i) => format!("Remove {} from this computer? Its folder files stay. y to remove, any other key to keep it", self.rows[i].facts.name),
            None => format!(
                "{}Enter to open a shell{}",
                if n > 1 { format!("↑ ↓ or 1-{n} to choose · ") } else { String::new() },
                if self.rows[self.sel].facts.gone() { " · x to remove" } else { "" }
            ),
        };
        for l in crate::ui::wrap(&hint, ui.cols.saturating_sub(ui.margin().len() + 2)) {
            v.push(format!("{}  {}", ui.margin(), ui.dim(&l)));
        }
        if let Some(note) = &self.note {
            for l in crate::ui::wrap(note, ui.cols.saturating_sub(ui.margin().len() + 2)) {
                v.push(format!("{}  {l}", ui.margin()));
            }
        }
        v
    }

    /// The same list for a terminal that cannot draw it: numbers and Enter.
    pub fn plain(&self, ui: &Ui) -> String {
        let n = self.rows.len();
        let mut s = String::from("Which machine?\n");
        for i in 0..n {
            let r = &self.rows[i];
            let namew = self
                .rows
                .iter()
                .map(|r| r.facts.name.chars().count())
                .max()
                .unwrap_or(0);
            let (_, text) = self.text(ui, i, 1000);
            let text = text
                .replace(" · press x to remove it", "")
                .replace(" · ", ", ");
            let extra = if r.facts.gone() {
                format!(
                    " (remove it with: {bin} remove {})",
                    r.facts.name,
                    bin = crate::provider::bin()
                )
            } else {
                String::new()
            };
            let prefix = format!("  {}) {}  ", i + 1, ui.pad_to(&r.facts.name, namew));
            let room = ui.cols.saturating_sub(prefix.chars().count()).max(10);
            for (k, l) in crate::ui::wrap(&format!("{text}{extra}"), room)
                .iter()
                .enumerate()
            {
                if k == 0 {
                    s.push_str(&format!("{prefix}{l}\n"));
                } else {
                    s.push_str(&format!("{}{l}\n", " ".repeat(prefix.chars().count())));
                }
            }
        }
        s.push_str(&format!("{}: ", crate::ui::type_words(n)));
        s
    }
}

fn w(out: &mut dyn Write, s: &str) {
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

/// Run the picker. `news` returns the platform's answers that came in since the last call; `forget` removes a
/// machine from this computer and says what it did. `Ok(None)`: every machine was forgotten.
pub fn run(
    ui: &Ui,
    input: &mut dyn Input,
    out: &mut dyn Write,
    mut p: Picker,
    news: &mut dyn FnMut() -> Vec<(String, Platform)>,
    pending: &mut dyn FnMut() -> bool,
    forget: &mut dyn FnMut(&Entry) -> Result<String, String>,
) -> Result<Option<Entry>, Stop> {
    let r = if ui.mode == Mode::Fancy {
        run_fancy(ui, input, out, &mut p, news, forget)
    } else {
        run_plain(ui, input, out, &mut p, news, pending, forget)
    };
    input.release();
    r
}

fn run_fancy(
    ui: &Ui,
    input: &mut dyn Input,
    out: &mut dyn Write,
    p: &mut Picker,
    news: &mut dyn FnMut() -> Vec<(String, Platform)>,
    forget: &mut dyn FnMut(&Entry) -> Result<String, String>,
) -> Result<Option<Entry>, Stop> {
    let mut drawn = 0usize;
    let draw = |out: &mut dyn Write, p: &Picker, drawn: &mut usize| {
        let lines = p.lines(ui);
        let mut s = String::new();
        if *drawn > 0 {
            s.push_str(&format!("\x1b[{}A\r\x1b[J", *drawn));
        }
        for l in &lines {
            s.push_str(l);
            s.push('\n');
        }
        *drawn = lines.len();
        w(out, &s);
    };
    w(out, "\x1b[?25l");
    draw(out, p, &mut drawn);
    let result = loop {
        let mut changed = false;
        for (id, pl) in news() {
            p.update(&id, pl);
            changed = true;
        }
        if changed {
            draw(out, p, &mut drawn);
        }
        if !input.wait(100) {
            continue;
        }
        match p.key(match input.key() {
            Ok(k) => k,
            Err(Stop::Interrupted) => Key::CtrlC,
            Err(e) => break Err(e),
        }) {
            Action::Nothing => {}
            Action::Redraw => draw(out, p, &mut drawn),
            Action::Pick(i) => {
                w(out, &format!("\x1b[{drawn}A\r\x1b[J"));
                break Ok(Some(p.rows[i].entry.clone()));
            }
            Action::Remove(i) => {
                let name = p.rows[i].facts.name.clone();
                let note = match forget(&p.rows[i].entry) {
                    Ok(said) => {
                        p.drop_row(i);
                        said
                    }
                    Err(e) => format!("Could not remove {name}: {e}"),
                };
                if p.rows.is_empty() {
                    w(out, &format!("\x1b[{drawn}A\r\x1b[J"));
                    w(out, &format!("{}{}\n", ui.margin(), note));
                    break Ok(None);
                }
                p.note = Some(note);
                draw(out, p, &mut drawn);
            }
            Action::Stop(s) => {
                w(out, "\n");
                break Err(s);
            }
        }
    };
    w(out, "\x1b[?25h");
    result
}

fn run_plain(
    ui: &Ui,
    input: &mut dyn Input,
    out: &mut dyn Write,
    p: &mut Picker,
    news: &mut dyn FnMut() -> Vec<(String, Platform)>,
    pending: &mut dyn FnMut() -> bool,
    forget: &mut dyn FnMut(&Entry) -> Result<String, String>,
) -> Result<Option<Entry>, Stop> {
    // no drawing over itself: give the platform a moment, then print the list once
    let end = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while pending() && std::time::Instant::now() < end {
        for (id, pl) in news() {
            p.update(&id, pl);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    for (id, pl) in news() {
        p.update(&id, pl);
    }
    for _ in 0..5 {
        if p.rows.is_empty() {
            return Ok(None);
        }
        w(out, &p.plain(ui));
        let line = input.line()?;
        let t = line.trim();
        let n = p.rows.len();
        if let Some(num) = t.strip_prefix(['x', 'X']).map(str::trim) {
            match num.parse::<usize>() {
                Ok(k) if (1..=n).contains(&k) => {
                    let i = k - 1;
                    let ok = if p.rows[i].facts.gone() {
                        true
                    } else {
                        w(
                            out,
                            &format!(
                                "Remove {} from this computer? Its folder files stay. [y/N]: ",
                                p.rows[i].facts.name
                            ),
                        );
                        matches!(input.line()?.trim(), "y" | "Y" | "yes")
                    };
                    if ok {
                        match forget(&p.rows[i].entry) {
                            Ok(said) => {
                                p.drop_row(i);
                                w(out, &format!("{said}\n"));
                            }
                            Err(e) => w(
                                out,
                                &ui.problem("", &format!("Could not remove it: {e}"), ""),
                            ),
                        }
                    }
                    continue;
                }
                _ => {}
            }
        }
        match t.parse::<usize>() {
            Ok(k) if (1..=n).contains(&k) => return Ok(Some(p.rows[k - 1].entry.clone())),
            _ => w(
                out,
                &ui.problem(
                    "",
                    &format!("{t}: not one of the choices"),
                    &format!("{}.", crate::ui::type_words(n)),
                ),
            ),
        }
    }
    Err(Stop::Ended)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Typed;
    use crate::provider::{Ask, Listed};
    use crate::route::{LinkFact, LinkKind};
    use crate::service::State;
    use std::path::PathBuf;

    fn entry(name: &str) -> Entry {
        Entry {
            id: format!("id-{name}"),
            name: name.into(),
            dir: PathBuf::from(format!("/x/{name}")),
            cfg: Default::default(),
        }
    }

    fn facts(name: &str, link: Option<LinkKind>, folder: Option<&str>) -> Facts {
        Facts {
            cloud: crate::view::CloudFact::Closed,
            name: name.into(),
            address: None,
            service: if link.is_some() {
                State::Running
            } else {
                State::NotInstalled
            },
            link: link.map(|kind| LinkFact {
                kind,
                words: "w".into(),
            }),
            route: link
                .filter(|k| *k == LinkKind::Connected)
                .map(|_| crate::route::RouteFacts {
                    way: crate::provider::words().route_name,
                    plain: None,
                    addrs: None,
                    detail: None,
                }),
            folder: folder.map(PathBuf::from),
            fingerprint: None,
            machine_version: None,
            machine_protocol: None,
            platform: Platform::NotAsked,
        }
    }

    fn two() -> Picker {
        Picker::new(vec![
            Row {
                entry: entry("chilly-mule-15"),
                facts: facts(
                    "chilly-mule-15",
                    Some(LinkKind::Connected),
                    Some("/home/ann/link-test"),
                ),
                waiting: false,
            },
            Row {
                entry: entry("heavy-wombat-40"),
                facts: facts(
                    "heavy-wombat-40",
                    Some(LinkKind::Gone),
                    Some("/home/ann/old"),
                ),
                waiting: false,
            },
        ])
    }

    fn fancy() -> Ui {
        Ui::new(
            Mode::Fancy,
            Some(80),
            Some(std::path::Path::new("/home/ann")),
        )
    }

    #[test]
    fn each_machine_is_one_line_with_a_coloured_mark_and_the_facts_status_has() {
        let lines: Vec<String> = two()
            .lines(&fancy())
            .iter()
            .map(|l| crate::ui::strip_escapes(l))
            .collect();
        assert_eq!(lines[0], "  ? Which machine?");
        assert_eq!(
            lines[2],
            format!(
                "    ❯ 1  chilly-mule-15   ● connected · {} · sharing ~/link-test",
                crate::provider::words().route_name
            )
        );
        assert_eq!(
            lines[3],
            "      2  heavy-wombat-40  ✖ no longer exists · press x to remove it"
        );
        assert!(
            lines.last().unwrap().contains("Enter to open a shell"),
            "{lines:?}"
        );
        let raw = two().lines(&fancy());
        assert!(
            raw[2].contains("\x1b[32m●") && raw[3].contains("\x1b[31m✖"),
            "green and red marks"
        );
        for l in &lines {
            assert!(l.chars().count() <= 80, "{l:?}");
        }
    }

    #[test]
    fn a_narrow_window_still_keeps_every_line_within_the_width() {
        for cols in [80, 60, 50] {
            let ui = Ui::new(
                Mode::Fancy,
                Some(cols),
                Some(std::path::Path::new("/home/ann")),
            );
            let mut p = two();
            p.rows[0].facts.folder = Some(PathBuf::from(format!(
                "/home/ann/{}",
                "a-very-long-folder-name/".repeat(5)
            )));
            for l in p.lines(&ui) {
                let l = crate::ui::strip_escapes(&l);
                assert!(l.chars().count() <= ui.cols, "{cols}: {l:?}");
            }
            for l in p.plain(&Ui::new(Mode::Plain, Some(cols), None)).lines() {
                assert!(l.chars().count() <= ui.cols, "{cols}: {l:?}");
            }
        }
    }

    #[test]
    fn the_owners_example_line_is_cut_to_fit_80_columns_and_keeps_its_words() {
        let mut p = two();
        p.rows[0].facts.folder = Some(PathBuf::from("/home/ann/Downloads/link-test"));
        let l = crate::ui::strip_escapes(&p.lines(&fancy())[2]);
        assert!(l.chars().count() <= 80, "{l:?}");
        assert!(
            l.contains(&format!(
                "● connected · {} · sharing ~/",
                crate::provider::words().route_name
            )) && l.contains("…/link-test")
                && l.ends_with("link-test"),
            "{l:?}"
        );
    }

    #[test]
    fn the_plain_look_is_ascii_numbers_and_enter() {
        let ui = Ui::new(Mode::Plain, Some(80), None);
        let s = two().plain(&ui);
        assert!(s.starts_with("Which machine?\n  1) chilly-mule-15 "), "{s}");
        assert!(s.contains("sharing /home/ann/link-test"), "{s}");
        assert!(
            s.contains("no longer exists")
                && s.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .contains(&format!(
                        "{bin} remove heavy-wombat-40",
                        bin = crate::provider::bin()
                    )),
            "{s}"
        );
        assert!(
            s.ends_with("Type 1 or 2, then Enter: ") && !s.contains('\x1b'),
            "{s}"
        );
    }

    fn drive(
        typed: &[u8],
        p: Picker,
        ui: &Ui,
    ) -> (Result<Option<Entry>, Stop>, String, Vec<String>) {
        let mut k = Typed::new(typed);
        let mut out = Vec::new();
        let mut removed = Vec::new();
        let r = run(
            ui,
            &mut k,
            &mut out,
            p,
            &mut Vec::new,
            &mut || false,
            &mut |e: &Entry| {
                removed.push(e.name.clone());
                Ok(format!("Removed {} from this computer.", e.name))
            },
        );
        (r, String::from_utf8(out).unwrap(), removed)
    }

    #[test]
    fn arrows_and_numbers_pick_and_x_forgets_a_gone_machine_on_one_key() {
        let ui = fancy();
        assert_eq!(
            drive(b"\r", two(), &ui).0.unwrap().unwrap().name,
            "chilly-mule-15"
        );
        assert_eq!(
            drive(b"\x1b[B\r", two(), &ui).0.unwrap().unwrap().name,
            "heavy-wombat-40"
        );
        assert_eq!(
            drive(b"2\r", two(), &ui).0.unwrap().unwrap().name,
            "heavy-wombat-40"
        );
        // x on the gone machine removes it at once; the one left is then picked
        let (r, out, removed) = drive(b"2x\r", two(), &ui);
        assert_eq!(removed, vec!["heavy-wombat-40"]);
        assert_eq!(r.unwrap().unwrap().name, "chilly-mule-15");
        assert!(
            out.contains("Removed heavy-wombat-40 from this computer."),
            "{out}"
        );
        // x on a machine that is not gone asks first: any other key keeps it
        let (_, out, removed) = drive(b"xn\r", two(), &ui);
        assert!(
            removed.is_empty() && out.contains("Remove chilly-mule-15 from this computer?"),
            "{out}"
        );
        let (_, _, removed) = drive(b"xy\r", two(), &ui);
        assert_eq!(removed, vec!["chilly-mule-15"]);
        // Ctrl-C leaves the terminal usable
        let (r, out, _) = drive(&[3], two(), &ui);
        assert_eq!(r.unwrap_err(), Stop::Interrupted);
        assert!(out.ends_with("\x1b[?25h"), "{out:?}");
    }

    #[test]
    fn the_plain_picker_takes_a_number_and_x_number_removes() {
        let ui = Ui::new(Mode::Plain, Some(80), None);
        assert_eq!(
            drive(b"1\n", two(), &ui).0.unwrap().unwrap().name,
            "chilly-mule-15"
        );
        let (r, out, removed) = drive(b"x2\n1\n", two(), &ui);
        assert_eq!(removed, vec!["heavy-wombat-40"]);
        assert_eq!(r.unwrap().unwrap().name, "chilly-mule-15");
        assert!(out.contains("Removed heavy-wombat-40"), "{out}");
        assert_eq!(
            drive(b"nope\n9\n0\nx\n\n", two(), &ui).0.unwrap_err(),
            Stop::Ended
        );
    }

    fn listed(status: &str) -> Platform {
        Platform::Asked(Ask::Answered(Some(Listed {
            status: status.into(),
            link_enabled: true,
        })))
    }

    #[test]
    fn answers_find_their_machine_by_id_after_another_row_was_removed() {
        let ui = fancy();
        let mut p = Picker::new(
            ["a-one-1", "b-two-2", "c-three-3"]
                .map(|n| Row {
                    entry: entry(n),
                    facts: facts(n, None, None),
                    waiting: true,
                })
                .into(),
        );
        // the first machine answers "gone" and is removed while the other two are still being asked
        p.update("id-a-one-1", Platform::Asked(Ask::Answered(None)));
        assert!(p.rows[0].facts.gone());
        p.drop_row(0);
        // their answers arrive out of order, each with its own machine's id
        p.update("id-c-three-3", listed("stopped"));
        p.update("id-b-two-2", listed("running"));
        // an answer for the machine that was removed has nobody to go to
        p.update("id-a-one-1", listed("running"));
        assert_eq!(p.rows.len(), 2);
        let lines: Vec<String> = p
            .lines(&ui)
            .iter()
            .map(|l| crate::ui::strip_escapes(l))
            .collect();
        assert!(
            lines[2].contains("b-two-2") && lines[2].contains("running"),
            "{lines:?}"
        );
        assert!(
            lines[3].contains("c-three-3") && lines[3].contains("switched off"),
            "{lines:?}"
        );
        assert!(p.rows.iter().all(|r| !r.waiting && !r.facts.gone()));
    }

    #[test]
    fn the_platform_fills_in_a_machine_and_never_blanks_what_is_known() {
        let ui = fancy();
        let mut p = two();
        // a machine this computer knows nothing about yet: waiting, then what the platform says
        p.rows[0].facts = facts("chilly-mule-15", None, None);
        p.rows[0].waiting = true;
        let t = crate::ui::strip_escapes(&p.lines(&ui)[2]);
        assert!(
            t.contains(&format!(
                "checking with {}…",
                crate::provider::words().provider
            )),
            "{t}"
        );
        p.update(
            "id-chilly-mule-15",
            Platform::Asked(Ask::Answered(Some(Listed {
                status: "running".into(),
                link_enabled: true,
            }))),
        );
        let t = crate::ui::strip_escapes(&p.lines(&ui)[2]);
        assert!(t.contains("running") && !t.contains("unknown"), "{t}");
        // no answer from the platform: "unknown" with the reason, only because nothing else is known
        p.update("id-chilly-mule-15", Platform::Asked(Ask::NoAnswer));
        let says = p.rows[0].facts.headline();
        assert_eq!(says.word, "unknown");
        assert!(
            says.says.contains(&format!(
                "No answer from {}.",
                crate::provider::words().provider
            )),
            "{says:?}"
        );
        // and the rows say why, in both looks
        let t = crate::ui::strip_escapes(&p.lines(&ui)[2]);
        assert!(
            t.contains(&format!(
                "unknown · No answer from {}.",
                crate::provider::words().provider
            )),
            "{t}"
        );
        let plain = p.plain(&Ui::new(Mode::Plain, Some(100), None));
        assert!(
            plain.contains(&format!(
                "unknown, No answer from {}.",
                crate::provider::words().provider
            )),
            "{plain}"
        );
        p.update("id-chilly-mule-15", Platform::Asked(Ask::SignedOut));
        let t = crate::ui::strip_escapes(&p.lines(&ui)[2]);
        assert!(
            t.contains(&format!(
                "signed out · {} does not accept its sign-in.",
                crate::provider::words().provider
            )),
            "{t}"
        );
        let plain = p.plain(&Ui::new(Mode::Plain, Some(100), None));
        assert!(
            plain.contains(&format!(
                "signed out, {} does not accept its sign-in.",
                crate::provider::words().provider
            )),
            "{plain}"
        );
        p.update("id-chilly-mule-15", Platform::Asked(Ask::NoAnswer));
        // a known fact is not blanked by a missing answer
        p.rows[1].facts = facts("heavy-wombat-40", Some(LinkKind::Connected), None);
        p.update("id-heavy-wombat-40", Platform::Asked(Ask::NoAnswer));
        assert_eq!(p.rows[1].facts.headline().word, "connected");
        p.update("id-heavy-wombat-40", Platform::Asked(Ask::SignedOut));
        assert_eq!(p.rows[1].facts.headline().word, "connected");
    }
}
