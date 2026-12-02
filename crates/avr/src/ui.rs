// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The look of avr's words to a person: a header, ticked steps, questions, errors, a summary. One place decides marks,
//! colours and width, so setup, status and the machine picker read as one product.
//!
//! Three modes: `Fancy` (a terminal that takes colour and the marks), `Plain` (NO_COLOR, TERM=dumb, no UTF-8: ASCII
//! marks, no colour, no cursor movement; still a person at the keyboard) and `None` (no terminal, or a flag gave the
//! answer: plain lines, no questions). Everything here returns text, so tests read it and count its columns.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Fancy,
    Plain,
    None,
}

/// What the terminal and the environment say. Built from the real ones, or by a test.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// Is the stream the words go to a terminal?
    pub out_tty: bool,
    /// NO_COLOR set to anything but empty.
    pub no_color: bool,
    pub term: Option<String>,
    /// LC_ALL, else LC_CTYPE, else LANG (the first one that is not empty).
    pub locale: Option<String>,
    pub cols: Option<usize>,
}

impl Facts {
    pub fn from_vars(
        out_tty: bool,
        var: impl Fn(&str) -> Option<String>,
        cols: Option<usize>,
    ) -> Facts {
        let set = |k: &str| var(k).filter(|v| !v.is_empty());
        Facts {
            out_tty,
            no_color: set("NO_COLOR").is_some(),
            term: set("TERM"),
            locale: set("LC_ALL")
                .or_else(|| set("LC_CTYPE"))
                .or_else(|| set("LANG")),
            cols,
        }
    }

    /// The real stream `fd` and the real environment.
    pub fn detect(fd: link_remote::term::Fd) -> Facts {
        let tty = link_remote::term::is_tty(fd);
        let cols = tty
            .then(|| link_remote::term::window_size(fd).map(|(_, c)| usize::from(c)))
            .flatten()
            .or_else(|| std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok()));
        Facts::from_vars(tty, |k| std::env::var(k).ok(), cols)
    }

    fn utf8(&self) -> bool {
        self.locale.as_deref().is_some_and(|l| {
            let l = l.to_ascii_lowercase();
            l.contains("utf-8") || l.contains("utf8")
        })
    }
}

/// How words look on this stream: colour and marks only where a terminal can show them.
pub fn looks(f: &Facts) -> Mode {
    let term = f.term.as_deref().unwrap_or("");
    let cannot = f.no_color || term.is_empty() || term == "dumb" || term == "linux" || !f.utf8();
    match (f.out_tty, cannot) {
        (false, _) => Mode::None,
        (true, true) => Mode::Plain,
        (true, false) => Mode::Fancy,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// A finished step.
    Done,
    /// A live state that is good.
    Good,
    Bad,
    Warn,
    Ask,
    /// Nothing to report (not running, nothing shared).
    Idle,
}

const BOLD_CYAN: &str = "1;36";
const GREEN: &str = "32";
const CYAN: &str = "36";
const BOLD: &str = "1";
const YELLOW: &str = "33";
const RED: &str = "31";
const DIM: &str = "2";

/// Width of a step's label column (the plain look is one narrower, as in the mock).
pub const LABEL: usize = 18;

#[derive(Debug, Clone)]
pub struct Ui {
    pub mode: Mode,
    pub cols: usize,
    pub home: Option<PathBuf>,
}

/// One choice in a menu: its words, and a detail (a path) shown beside it.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub label: String,
    pub detail: Option<String>,
}

impl Choice {
    pub fn new(label: &str) -> Choice {
        Choice {
            label: label.into(),
            detail: None,
        }
    }

    pub fn with(label: &str, detail: String) -> Choice {
        Choice {
            label: label.into(),
            detail: Some(detail),
        }
    }
}

/// Words cut to `width` columns: a word longer than that keeps its start and end around an ellipsis.
pub fn ellipsize(word: &str, width: usize) -> String {
    let n = word.chars().count();
    if n <= width {
        return word.to_string();
    }
    let width = width.max(3);
    let head = (width - 1) / 3;
    let tail = width - 1 - head;
    let h: String = word.chars().take(head).collect();
    let t: String = word.chars().skip(n - tail).collect();
    format!("{h}…{t}")
}

/// Break text into lines of at most `width` columns at spaces.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let w = ellipsize(word, width);
        if cur.is_empty() {
            cur = w;
        } else if cur.chars().count() + 1 + w.chars().count() <= width {
            cur.push(' ');
            cur.push_str(&w);
        } else {
            lines.push(std::mem::replace(&mut cur, w));
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

impl Ui {
    pub fn new(mode: Mode, cols: Option<usize>, home: Option<&Path>) -> Ui {
        Ui {
            mode,
            cols: cols.unwrap_or(80).clamp(40, 80),
            home: home.map(Path::to_path_buf),
        }
    }

    /// Questions are asked only in the two modes where a person is at the keyboard.
    pub fn asks(&self) -> bool {
        self.mode != Mode::None
    }

    pub fn paint(&self, code: &str, s: &str) -> String {
        if self.mode == Mode::Fancy && !s.is_empty() {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    pub fn dim(&self, s: &str) -> String {
        self.paint(DIM, s)
    }

    pub fn bold(&self, s: &str) -> String {
        self.paint(BOLD, s)
    }

    /// The left margin of everything in the fancy look.
    pub fn margin(&self) -> &'static str {
        if self.mode == Mode::Fancy {
            "  "
        } else {
            ""
        }
    }

    pub fn mark(&self, m: Mark) -> String {
        match (self.mode, m) {
            (Mode::Fancy, Mark::Done) => self.paint(GREEN, "✔"),
            (Mode::Fancy, Mark::Good) => self.paint(GREEN, "●"),
            (Mode::Fancy, Mark::Bad) => self.paint(RED, "✖"),
            (Mode::Fancy, Mark::Warn) => self.paint(YELLOW, "▲"),
            (Mode::Fancy, Mark::Ask) => self.paint(CYAN, "?"),
            (Mode::Fancy, Mark::Idle) => self.paint(DIM, "○"),
            (_, Mark::Done | Mark::Good) => "[ok]".into(),
            (_, Mark::Bad) => "[error]".into(),
            (_, Mark::Warn) => "[warn]".into(),
            (_, Mark::Ask) => "?".into(),
            (_, Mark::Idle) => "[--]".into(),
        }
    }

    /// The columns a mark takes (without its colour codes).
    fn mark_width(&self, m: Mark) -> usize {
        match self.mode {
            Mode::Fancy => 1,
            _ => match m {
                Mark::Done | Mark::Good => 4,
                Mark::Bad => 7,
                Mark::Warn => 6,
                Mark::Ask => 1,
                Mark::Idle => 4,
            },
        }
    }

    /// A path as the person knows it: `~` for the home folder in the fancy look, the full path otherwise.
    pub fn path(&self, p: &Path) -> String {
        if self.mode == Mode::Fancy {
            if let Some(h) = &self.home {
                if p == h {
                    return "~".into();
                }
                if let Ok(rest) = p.strip_prefix(h) {
                    return format!("~/{}", rest.display());
                }
            }
        }
        p.display().to_string()
    }

    fn rule_width(&self) -> usize {
        self.cols.saturating_sub(8).clamp(30, 72)
    }

    /// The rule between the parts of the setup.
    pub fn rule(&self) -> String {
        match self.mode {
            Mode::Fancy => format!(
                "{}{}\n",
                self.margin(),
                self.dim(&"─".repeat(self.rule_width()))
            ),
            _ => String::new(),
        }
    }

    /// The top of the setup: the product, what this is, the version on the right.
    pub fn header(&self, what: &str, version: &str) -> String {
        match self.mode {
            Mode::Fancy => {
                let left = format!("◆ {} · {what}", crate::provider::words().product);
                let right = format!("{} {version}", crate::provider::words().bin);
                let gap = self
                    .rule_width()
                    .saturating_sub(left.chars().count() + right.chars().count())
                    .max(2);
                format!(
                    "\n{}{}{}{}\n{}\n",
                    self.margin(),
                    self.paint(BOLD_CYAN, &left),
                    " ".repeat(gap),
                    self.dim(&right),
                    self.rule().trim_end_matches('\n').to_string() + ""
                )
                .replacen("\n  ─", "\n  ─", 1)
                    + "\n"
            }
            Mode::Plain => format!(
                "{} {what} ({} {version})\n\n",
                crate::provider::words().product,
                crate::provider::words().bin
            ),
            Mode::None => String::new(),
        }
    }

    /// A line of the fancy/plain look: mark, label in a fixed column, then the value wrapped under itself; `detail`
    /// lines go under the value, dim.
    pub fn step(&self, m: Mark, label: &str, value: &str, detail: &[&str]) -> String {
        let pre = self.margin().len() + self.mark_width(m) + 1;
        let room = self.cols.saturating_sub(pre + self.label_width()).max(12);
        let pad = " ".repeat(pre + self.label_width());
        let mut s = String::new();
        let mut value_lines = wrap(value, room).into_iter();
        s.push_str(&format!(
            "{}{} {}{}\n",
            self.margin(),
            self.mark(m),
            self.pad_label(label),
            value_lines.next().unwrap_or_default()
        ));
        for l in value_lines {
            s.push_str(&format!("{pad}{l}\n"));
        }
        for d in detail {
            for l in wrap(d, room) {
                s.push_str(&format!("{pad}{}\n", self.dim(&l)));
            }
        }
        s
    }

    pub fn pad_to(&self, s: &str, width: usize) -> String {
        let n = s.chars().count();
        format!("{s}{}", " ".repeat(width.saturating_sub(n)))
    }

    fn label_width(&self) -> usize {
        if self.mode == Mode::Fancy {
            LABEL
        } else {
            LABEL - 1
        }
    }

    fn pad_label(&self, label: &str) -> String {
        let n = label.chars().count();
        format!(
            "{label}{}",
            " ".repeat(self.label_width().saturating_sub(n))
        )
    }

    /// A problem: what happened, then the one thing to do next.
    pub fn problem(&self, title: &str, what: &str, todo: &str) -> String {
        match self.mode {
            Mode::None => {
                let mut t = format!("{bin}: {title}: {what}", bin = crate::provider::bin());
                if !todo.is_empty() {
                    t.push(' ');
                    t.push_str(todo);
                }
                t.push('\n');
                t
            }
            Mode::Plain => {
                let mut s = String::new();
                let width = self.cols.saturating_sub(8);
                let head = if title.is_empty() {
                    what.to_string()
                } else {
                    format!("{title}: {what}")
                };
                for (i, l) in wrap(&head, width).iter().enumerate() {
                    s.push_str(&format!(
                        "{}{l}\n",
                        if i == 0 { "[error] " } else { "        " }
                    ));
                }
                for l in wrap(todo, width) {
                    if !todo.is_empty() {
                        s.push_str(&format!("        {l}\n"));
                    }
                }
                s
            }
            Mode::Fancy => {
                let mut s = String::new();
                let m = self.mark(Mark::Bad);
                let pre = self.margin().len() + 2;
                let width = self.cols.saturating_sub(pre + 2);
                if title.is_empty() || title.chars().count() >= self.label_width() {
                    if !title.is_empty() {
                        s.push_str(&format!("{}{m} {}\n", self.margin(), title));
                    }
                    let lines = wrap(what, width);
                    for (i, l) in lines.iter().enumerate() {
                        if title.is_empty() && i == 0 {
                            s.push_str(&format!("{}{m} {l}\n", self.margin()));
                        } else {
                            s.push_str(&format!("{}  {l}\n", self.margin()));
                        }
                    }
                } else {
                    s.push_str(&self.step(Mark::Bad, title, what, &[]));
                }
                for l in wrap(todo, width) {
                    if !todo.is_empty() {
                        s.push_str(&format!("{}  {l}\n", self.margin()));
                    }
                }
                s
            }
        }
    }

    /// A caution, wrapped to the width.
    pub fn warning(&self, text: &str) -> String {
        let width = self.cols.saturating_sub(self.margin().len() + 2 + 2);
        let mut s = String::new();
        let m = self.mark(Mark::Warn);
        let first = if self.mode == Mode::Plain {
            "[warn] "
        } else {
            ""
        };
        for (i, l) in wrap(text, width.saturating_sub(first.len()))
            .iter()
            .enumerate()
        {
            if i == 0 {
                if self.mode == Mode::Fancy {
                    s.push_str(&format!("{}{m} {l}\n", self.margin()));
                } else {
                    s.push_str(&format!("{first}{l}\n"));
                }
            } else if self.mode == Mode::Fancy {
                s.push_str(&format!("{}  {l}\n", self.margin()));
            } else {
                s.push_str(&format!("{}{l}\n", " ".repeat(first.len())));
            }
        }
        s
    }

    /// Label and value rows, the labels padded to one column (the summary).
    pub fn rows(&self, rows: &[(&str, &str)], indent: usize) -> String {
        let w = rows
            .iter()
            .map(|(l, _)| l.chars().count())
            .max()
            .unwrap_or(0)
            + 2;
        let pad = " ".repeat(indent + w);
        let room = self
            .cols
            .saturating_sub(indent + w + self.margin().len())
            .max(12);
        let mut s = String::new();
        for (l, v) in rows {
            let mut vl = wrap(v, room).into_iter();
            s.push_str(&format!(
                "{}{}{l:<w$}{}\n",
                self.margin(),
                " ".repeat(indent),
                self.bold_if_command(v, vl.next().unwrap_or_default())
            ));
            for x in vl {
                s.push_str(&format!("{}{pad}{x}\n", self.margin()));
            }
        }
        s
    }

    /// Commands in the summary are bold (a value that starts with `avr`).
    fn bold_if_command(&self, original: &str, shown: String) -> String {
        if original.starts_with(crate::provider::bin()) {
            self.bold(&shown)
        } else {
            shown
        }
    }

    /// The choices as the fancy look draws them, with `sel` marked. No line has a line break.
    pub fn menu_lines(
        &self,
        question: &str,
        choices: &[Choice],
        sel: usize,
        extra_hint: &str,
    ) -> Vec<String> {
        let n = choices.len();
        let w = choices
            .iter()
            .map(|c| c.label.chars().count())
            .max()
            .unwrap_or(0);
        let room = self
            .cols
            .saturating_sub(self.margin().len() + 4 + 5 + w + 2)
            .max(10);
        // a second line in the question is a note under it (the card's hint)
        let (q, note) = question.split_once('\n').unwrap_or((question, ""));
        let mut v = vec![format!(
            "{}{} {}",
            self.margin(),
            self.mark(Mark::Ask),
            self.bold(q)
        )];
        if !note.is_empty() {
            for l in wrap(note, self.cols.saturating_sub(self.margin().len() + 2)) {
                v.push(format!("{}  {}", self.margin(), self.dim(&l)));
            }
        }
        v.push(String::new());
        for (i, c) in choices.iter().enumerate() {
            let on = i == sel;
            let ptr = if on {
                self.paint(CYAN, "❯")
            } else {
                " ".into()
            };
            let label = format!("{:<w$}", c.label);
            let detail = c
                .detail
                .as_deref()
                .map(|d| ellipsize(d, room))
                .unwrap_or_default();
            let line = if detail.is_empty() {
                format!(
                    "{}  {ptr} {}  {}",
                    self.margin(),
                    self.pick_num(i + 1, on),
                    if on {
                        self.bold(label.trim_end())
                    } else {
                        label.trim_end().to_string()
                    }
                )
            } else {
                format!(
                    "{}  {ptr} {}  {}   {}",
                    self.margin(),
                    self.pick_num(i + 1, on),
                    if on { self.bold(&label) } else { label },
                    if on { detail } else { self.dim(&detail) }
                )
            };
            v.push(line);
        }
        v.push(String::new());
        let hint = format!("↑ ↓ or 1-{n} to choose · Enter to confirm{extra_hint}");
        v.push(format!("{}  {}", self.margin(), self.dim(&hint)));
        v
    }

    fn pick_num(&self, n: usize, on: bool) -> String {
        if on {
            self.bold(&n.to_string())
        } else {
            n.to_string()
        }
    }

    /// The same choices for a terminal that cannot draw them: numbers and Enter. Ends with the prompt, no line break.
    pub fn menu_plain(&self, question: &str, choices: &[Choice], default: usize) -> String {
        let mut s = format!("{question}\n");
        for (i, c) in choices.iter().enumerate() {
            match &c.detail {
                Some(d) => s.push_str(&format!("  {}) {}: {}\n", i + 1, c.label, d)),
                None => s.push_str(&format!("  {}) {}\n", i + 1, c.label)),
            }
        }
        s.push_str(&format!(
            "{} [{}]: ",
            type_words(choices.len()),
            default + 1
        ));
        s
    }
}

#[cfg(test)]
pub fn strip_escapes(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            for d in it.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// "Type 1, 2 or 3, then Enter".
pub fn type_words(n: usize) -> String {
    let nums: Vec<String> = (1..=n).map(|i| i.to_string()).collect();
    match nums.split_last() {
        Some((last, rest)) if !rest.is_empty() => {
            format!("Type {} or {last}, then Enter", rest.join(", "))
        }
        _ => "Type 1, then Enter".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(tty: bool, vars: &[(&str, &str)], cols: usize) -> Facts {
        let v: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Facts::from_vars(
            tty,
            |k| v.iter().find(|(n, _)| n == k).map(|(_, x)| x.clone()),
            Some(cols),
        )
    }

    const UTF: &[(&str, &str)] = &[("TERM", "xterm-256color"), ("LANG", "en_US.UTF-8")];

    #[test]
    fn the_mode_follows_the_terminal_and_the_environment() {
        assert_eq!(looks(&facts(true, UTF, 80)), Mode::Fancy);
        assert_eq!(looks(&facts(false, UTF, 80)), Mode::None, "not a terminal");
        let with = |extra: (&str, &str)| {
            let mut v = UTF.to_vec();
            v.retain(|(k, _)| *k != extra.0);
            v.push(extra);
            looks(&facts(true, &v, 80))
        };
        assert_eq!(with(("NO_COLOR", "1")), Mode::Plain);
        assert_eq!(
            with(("NO_COLOR", "")),
            Mode::Fancy,
            "an empty NO_COLOR is not set"
        );
        assert_eq!(with(("TERM", "dumb")), Mode::Plain);
        assert_eq!(
            with(("TERM", "linux")),
            Mode::Plain,
            "the plain Linux console cannot draw the marks"
        );
        assert_eq!(with(("LANG", "C")), Mode::Plain, "no UTF-8");
        assert_eq!(with(("LC_ALL", "de_DE.utf8")), Mode::Fancy);
        assert_eq!(
            looks(&facts(true, &[("LANG", "en_US.UTF-8")], 80)),
            Mode::Plain,
            "no TERM at all"
        );
    }

    fn fancy() -> Ui {
        Ui::new(Mode::Fancy, Some(80), Some(Path::new("/home/ann")))
    }
    fn plain() -> Ui {
        Ui::new(Mode::Plain, Some(80), None)
    }

    fn width_ok(s: &str, max: usize) {
        for l in s.lines() {
            let bare = strip_escapes(l);
            assert!(
                bare.chars().count() <= max,
                "{} columns: {bare:?}",
                bare.chars().count()
            );
        }
    }

    #[test]
    fn the_fancy_header_and_steps_read_like_the_mock() {
        let ui = fancy();
        let mut s = ui.header("setup", "0.1.18");
        s.push_str(&ui.step(Mark::Done, "Installed", "avr 0.1.18 in ~/.local/bin", &[]));
        s.push_str(&ui.step(
            Mark::Done,
            "Machine checked",
            "fingerprint 1a2b-3c4d-5e6f-7a8b",
            &["Proves this is your machine. It matches the key from the machine's page."],
        ));
        let bare = strip_escapes(&s);
        let head: Vec<&str> = bare.lines().collect();
        assert_eq!(
            head[1].chars().count(),
            74,
            "title and version span the rule"
        );
        assert!(
            head[1].starts_with(&format!("  ◆ {} · setup", crate::provider::words().product))
                && head[1].ends_with(&format!("{} 0.1.18", crate::provider::words().bin))
        );
        assert_eq!(head[2], format!("  {}", "─".repeat(72)));
        assert_eq!(
            &bare[bare.find("  ✔ Installed").unwrap()..],
            "  ✔ Installed         avr 0.1.18 in ~/.local/bin\n  ✔ Machine checked   fingerprint 1a2b-3c4d-5e6f-7a8b\n                      Proves this is your machine. It matches the key from the\n                      machine's page.\n"
        );
        assert!(
            s.contains("\x1b[32m✔\x1b[0m") && s.contains("\x1b[1;36m"),
            "green ticks, bold cyan title"
        );
        width_ok(&s, 80);
    }

    #[test]
    fn the_plain_look_has_no_escape_and_ascii_marks() {
        let ui = plain();
        let mut s = ui.header("setup", "0.1.18");
        s.push_str(&ui.step(
            Mark::Done,
            "Installed",
            "avr 0.1.18 in /home/you/.local/bin",
            &[],
        ));
        s.push_str(&ui.problem(
            "",
            "/home/you/wrok: no such folder",
            "Check the spelling and type the path again.",
        ));
        assert!(!s.contains('\x1b'), "{s:?}");
        assert!(s.is_ascii(), "{s}");
        assert_eq!(
            s,
            format!(
                "{} setup ({} 0.1.18)\n\n[ok] Installed        avr 0.1.18 in /home/you/.local/bin\n[error] /home/you/wrok: no such folder\n        Check the spelling and type the path again.\n",
                crate::provider::words().product,
                crate::provider::words().bin
            )
        );
    }

    #[test]
    fn no_line_is_wider_than_the_window_even_with_a_very_long_folder() {
        let long = format!("/home/ann/{}", "very-long-folder-name/".repeat(8));
        for ui in [
            fancy(),
            plain(),
            Ui::new(Mode::Fancy, Some(50), None),
            Ui::new(Mode::Plain, Some(60), None),
        ] {
            let mut s = ui.header("setup", "0.1.18");
            s.push_str(&ui.step(
                Mark::Done,
                "Folder",
                &format!("sharing {}", ui.path(Path::new(&long))),
                &["Keeps going after you close this window or restart."],
            ));
            s.push_str(&ui.problem(
                "Machine check failed",
                "This machine's key is not the one from the machine's page. Nothing was saved.",
                &format!(
                    "Do not continue. Tell the person who runs your {}.",
                    crate::provider::words().provider
                ),
            ));
            s.push_str(&ui.warning("This is your whole home folder. Keys and cloud sign-ins stay hidden from your machine, but everything else in it is shared. A project folder is a better choice."));
            s.push_str(&ui.rows(
                &[
                    ("Sharing", &ui.path(Path::new(&long))),
                    ("Open a shell on the machine", "avr"),
                ],
                2,
            ));
            width_ok(&s, ui.cols);
        }
    }

    #[test]
    fn the_fancy_menu_marks_the_chosen_line_and_the_plain_one_takes_numbers() {
        let ui = fancy();
        let ch = vec![
            Choice::with("Share this folder", "~/Downloads/link-test".into()),
            Choice::new("Share a different folder"),
            Choice::new("Don't share a folder now"),
        ];
        let lines = ui.menu_lines("Share a folder with this machine?", &ch, 0, "");
        let bare: Vec<String> = lines.iter().map(|l| strip_escapes(l)).collect();
        assert_eq!(bare[0], "  ? Share a folder with this machine?");
        assert_eq!(
            bare[2],
            "    ❯ 1  Share this folder          ~/Downloads/link-test"
        );
        assert_eq!(bare[3], "      2  Share a different folder");
        assert_eq!(bare[6], "    ↑ ↓ or 1-3 to choose · Enter to confirm");
        assert!(lines[2].contains("\x1b[1m"), "the chosen line is bold");
        assert!(!lines[3].contains("\x1b[1m"));
        let p = plain().menu_plain(
            "Share a folder with this machine?",
            &[
                Choice::with("Share this folder", "/home/you/work".into()),
                Choice::new("Share a different folder"),
                Choice::new("Don't share a folder now"),
            ],
            0,
        );
        assert_eq!(
            p,
            "Share a folder with this machine?\n  1) Share this folder: /home/you/work\n  2) Share a different folder\n  3) Don't share a folder now\nType 1, 2 or 3, then Enter [1]: "
        );
        assert_eq!(type_words(2), "Type 1 or 2, then Enter");
    }
}
