// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The questions of the setup, asked in the look `Ui` says: a menu (arrows or numbers) and a path (Tab completes it,
//! a dragged folder is understood). They read from an `Input`, so tests type the keys; Ctrl-C and the end of the input
//! are `Stop`s the caller turns into words about what was and was not saved.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::keys::{Input, Key, Stop};
use crate::said;
use crate::ui::{Choice, Mark, Mode, Ui};

/// How many wrong answers a plain question takes before it gives up.
const TRIES: usize = 5;

fn w(out: &mut dyn Write, s: &str) {
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

/// Hides the cursor while a menu is drawn and always shows it again.
struct Cursor<'a> {
    out: &'a mut dyn Write,
    on: bool,
}

impl<'a> Cursor<'a> {
    fn hide(out: &'a mut dyn Write, fancy: bool) -> Cursor<'a> {
        if fancy {
            w(out, "\x1b[?25l");
        }
        Cursor { out, on: fancy }
    }
}

impl Drop for Cursor<'_> {
    fn drop(&mut self) {
        if self.on {
            w(self.out, "\x1b[?25h");
        }
    }
}

/// Ask one of `choices`; the answer is its index. Fancy: arrows and numbers move the mark, Enter confirms, and the menu
/// collapses to nothing (the caller prints the ticked line). Plain: numbers and Enter; Enter alone takes `default`.
pub fn menu(
    ui: &Ui,
    input: &mut dyn Input,
    out: &mut dyn Write,
    question: &str,
    choices: &[Choice],
    default: usize,
    hint: &str,
) -> Result<usize, Stop> {
    let n = choices.len();
    if ui.mode != Mode::Fancy {
        for _ in 0..TRIES {
            w(out, &ui.menu_plain(question, choices, default));
            let line = input.line()?;
            let t = line.trim();
            if t.is_empty() {
                return Ok(default);
            }
            match t.parse::<usize>() {
                Ok(k) if (1..=n).contains(&k) => return Ok(k - 1),
                _ => w(
                    out,
                    &ui.problem(
                        "",
                        &said::not_one_of_the_choices(t),
                        &format!("{}.", crate::ui::type_words(n)),
                    ),
                ),
            }
        }
        return Err(Stop::Ended);
    }
    let cur = Cursor::hide(out, true);
    let mut sel = default.min(n - 1);
    let mut drawn = 0usize;
    let draw = |out: &mut dyn Write, sel: usize, drawn: &mut usize| {
        let lines = ui.menu_lines(question, choices, sel, hint);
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
    draw(cur.out, sel, &mut drawn);
    loop {
        match input.key() {
            Ok(Key::Up) | Ok(Key::Char('k')) => sel = (sel + n - 1) % n,
            Ok(Key::Down) | Ok(Key::Char('j')) => sel = (sel + 1) % n,
            Ok(Key::Char(c)) if c.to_digit(10).is_some_and(|d| (1..=n as u32).contains(&d)) => {
                sel = c.to_digit(10).unwrap() as usize - 1;
            }
            Ok(Key::Enter) => {
                w(cur.out, &format!("\x1b[{drawn}A\r\x1b[J"));
                return Ok(sel);
            }
            Ok(Key::CtrlC) | Err(Stop::Interrupted) => {
                w(cur.out, "\n");
                return Err(Stop::Interrupted);
            }
            Ok(Key::CtrlD) | Err(Stop::Ended) => return Err(Stop::Ended),
            Ok(_) => continue,
        }
        draw(cur.out, sel, &mut drawn);
    }
}

/// `'/a b'`, `"/a b"` and `/a\ b` (what dragging a folder into a terminal pastes, often with a trailing space) mean the
/// path they hold. Anything else is taken as typed, apart from the spaces around it.
pub fn parse_dropped(s: &str) -> String {
    let t = s.trim();
    let b = t.as_bytes();
    if b.len() >= 2 && b[0] == b'\'' && b[b.len() - 1] == b'\'' {
        return t[1..t.len() - 1].replace("'\\''", "'");
    }
    if b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"' {
        let inner = &t[1..t.len() - 1];
        let mut out = String::new();
        let mut it = inner.chars();
        while let Some(c) = it.next() {
            if c == '\\' {
                match it.next() {
                    Some(n @ ('"' | '\\' | '$' | '`')) => out.push(n),
                    Some(n) => {
                        out.push('\\');
                        out.push(n);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    let mut out = String::new();
    let mut it = t.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            if let Some(n) = it.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// `~` and `~/x` mean the home folder; a relative path is from `cwd`.
pub fn resolve(s: &str, cwd: &Path, home: Option<&Path>) -> PathBuf {
    let p = match (s, home) {
        ("~", Some(h)) => h.to_path_buf(),
        (s, Some(h)) if s.starts_with("~/") => h.join(&s[2..]),
        _ => PathBuf::from(s),
    };
    if p.is_relative() {
        cwd.join(p)
    } else {
        p
    }
}

/// What Tab does to `buf`.
#[derive(Debug, PartialEq)]
pub struct Completion {
    pub text: String,
    /// Folders to show when there is more than one and nothing more to add.
    pub options: Vec<String>,
}

pub fn complete(buf: &str, cwd: &Path, home: Option<&Path>) -> Completion {
    let same = |options| Completion {
        text: buf.to_string(),
        options,
    };
    if buf.starts_with(['\'', '"']) || buf.contains('\\') {
        return same(vec![]);
    }
    if buf == "~" {
        return Completion {
            text: "~/".into(),
            options: vec![],
        };
    }
    let (dir_typed, frag) = match buf.rfind('/') {
        Some(i) => (&buf[..=i], &buf[i + 1..]),
        None => ("", buf),
    };
    let dir = if dir_typed.is_empty() {
        cwd.to_path_buf()
    } else {
        resolve(dir_typed, cwd, home)
    };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return same(vec![]);
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with(frag) && (frag.starts_with('.') || !n.starts_with('.')))
        .collect();
    names.sort();
    match names.as_slice() {
        [] => same(vec![]),
        [one] => Completion {
            text: format!("{dir_typed}{one}/"),
            options: vec![],
        },
        many => {
            let mut common = many[0].clone();
            for n in &many[1..] {
                let k = common
                    .chars()
                    .zip(n.chars())
                    .take_while(|(a, b)| a == b)
                    .count();
                common = common.chars().take(k).collect();
            }
            if common.chars().count() > frag.chars().count() {
                Completion {
                    text: format!("{dir_typed}{common}"),
                    options: vec![],
                }
            } else {
                same(names)
            }
        }
    }
}

/// Where the path question looks: the folder it was started in and the home folder.
pub struct Where<'a> {
    pub cwd: &'a Path,
    pub home: Option<&'a Path>,
}

const PATH_PROMPT: &str = "    › ";

/// The text of a half-typed path that fits one line.
fn tail(s: &str, room: usize) -> String {
    let n = s.chars().count();
    if n <= room {
        s.to_string()
    } else {
        let t: String = s.chars().skip(n - room.saturating_sub(1)).collect();
        format!("…{t}")
    }
}

/// Type one line in the fancy look: characters, Backspace, Ctrl-U/W, Tab. `Ok(None)`: Esc (go back).
fn edit_line(
    ui: &Ui,
    input: &mut dyn Input,
    out: &mut dyn Write,
    at: &Where,
) -> Result<Option<String>, Stop> {
    let room = ui.cols.saturating_sub(PATH_PROMPT.chars().count() + 1);
    let mut buf = String::new();
    let show = |out: &mut dyn Write, buf: &str| {
        w(
            out,
            &format!("\r\x1b[K{}{}", ui.paint("36", PATH_PROMPT), tail(buf, room)),
        )
    };
    show(out, &buf);
    loop {
        match input.key() {
            Ok(Key::Char(c)) => buf.push(c),
            Ok(Key::Backspace) => {
                buf.pop();
            }
            Ok(Key::CtrlU) => buf.clear(),
            Ok(Key::CtrlW) => {
                let t = buf.trim_end_matches(['/', ' ']).len();
                buf.truncate(buf[..t].rfind(['/', ' ']).map_or(0, |i| i + 1));
            }
            Ok(Key::Tab) => {
                let c = complete(&buf, at.cwd, at.home);
                buf = c.text;
                if !c.options.is_empty() {
                    let shown: Vec<String> = c.options.iter().take(12).cloned().collect();
                    let more = if c.options.len() > 12 { " …" } else { "" };
                    w(out, "\n");
                    for l in crate::ui::wrap(
                        &format!("{}{more}", shown.join("   ")),
                        ui.cols.saturating_sub(6),
                    ) {
                        w(out, &format!("      {}\n", ui.dim(&l)));
                    }
                }
            }
            Ok(Key::Enter) => {
                w(out, "\n");
                return Ok(Some(buf));
            }
            Ok(Key::Esc) => {
                w(out, "\n");
                return Ok(None);
            }
            Ok(Key::CtrlC) | Err(Stop::Interrupted) => {
                w(out, "\n");
                return Err(Stop::Interrupted);
            }
            Ok(Key::CtrlD) | Err(Stop::Ended) => {
                if buf.is_empty() {
                    return Err(Stop::Ended);
                }
                continue;
            }
            Ok(_) => continue,
        }
        show(out, &buf);
    }
}

/// Ask for a folder until a real one is given. `Ok(None)`: the person wants the choices back (Esc, or an empty answer
/// in the plain look).
pub fn path(
    ui: &Ui,
    input: &mut dyn Input,
    out: &mut dyn Write,
    at: &Where,
    check: &dyn Fn(&Path) -> Result<PathBuf, String>,
) -> Result<Option<PathBuf>, Stop> {
    let fancy = ui.mode == Mode::Fancy;
    if fancy {
        w(
            out,
            &format!(
                "{}{} {}\n",
                ui.margin(),
                ui.mark(Mark::Ask),
                ui.bold(said::WHICH)
            ),
        );
        w(
            out,
            &format!("{}  {}\n\n", ui.margin(), ui.dim(said::WHICH_HELP_FANCY)),
        );
    } else {
        w(out, &format!("{}\n", said::WHICH_HELP_PLAIN));
    }
    for _ in 0..if fancy { usize::MAX } else { TRIES } {
        let typed = if fancy {
            edit_line(ui, input, out, at)?
        } else {
            w(out, "> ");
            let l = input.line()?;
            (!l.trim().is_empty()).then_some(l)
        };
        let Some(typed) = typed else { return Ok(None) };
        let given = parse_dropped(&typed);
        if given.is_empty() {
            w(
                out,
                &ui.problem("", said::NO_FOLDER_GIVEN, said::TYPE_A_PATH),
            );
            continue;
        }
        let shown = resolve(&given, at.cwd, at.home);
        match check(&shown) {
            Ok(p) => return Ok(Some(p)),
            Err(e) => {
                // the message names the path as the person typed it
                let e = e.replace(&shown.display().to_string(), &given);
                w(
                    out,
                    &format!(
                        "\n{}",
                        ui.problem(
                            "",
                            &e,
                            if fancy {
                                said::CHECK_SPELLING_FANCY
                            } else {
                                said::CHECK_SPELLING_PLAIN
                            }
                        )
                    ),
                );
                if fancy {
                    w(out, "\n");
                }
            }
        }
    }
    Err(Stop::Ended)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Typed;
    use crate::ui::{Mode, Ui};

    fn fancy() -> Ui {
        Ui::new(Mode::Fancy, Some(80), Some(Path::new("/home/ann")))
    }
    fn plain() -> Ui {
        Ui::new(Mode::Plain, Some(80), None)
    }
    fn three() -> Vec<Choice> {
        vec![
            Choice::with("Share this folder", "/x".into()),
            Choice::new("Share a different folder"),
            Choice::new("Don't share a folder now"),
        ]
    }
    fn pick(ui: &Ui, typed: &[u8]) -> (Result<usize, Stop>, String) {
        let mut k = Typed::new(typed);
        let mut out = Vec::new();
        let r = menu(
            ui,
            &mut k,
            &mut out,
            "Share a folder with this machine?",
            &three(),
            0,
            "",
        );
        (r, String::from_utf8(out).unwrap())
    }

    #[test]
    fn the_menu_is_driven_with_arrow_keys_and_with_numbers() {
        let f = fancy();
        assert_eq!(pick(&f, b"\r").0, Ok(0), "Enter takes the first");
        assert_eq!(pick(&f, b"\x1b[B\x1b[B\r").0, Ok(2), "down twice");
        assert_eq!(pick(&f, b"\x1b[B\x1b[A\r").0, Ok(0));
        assert_eq!(
            pick(&f, b"\x1b[A\r").0,
            Ok(2),
            "up from the first wraps to the last"
        );
        assert_eq!(pick(&f, b"3\r").0, Ok(2), "the number 3");
        assert_eq!(pick(&f, b"2\r").0, Ok(1));
        assert_eq!(
            pick(&f, b"9x\r").0,
            Ok(0),
            "keys that are not choices do nothing"
        );
        let (r, out) = pick(&f, b"3\r");
        assert_eq!(r, Ok(2));
        assert!(
            out.contains("\x1b[?25l") && out.ends_with("\x1b[?25h"),
            "the cursor is hidden and comes back: {out:?}"
        );
        assert!(
            crate::ui::strip_escapes(&out).contains("❯ 3"),
            "the arrow moved to 3 before Enter"
        );
    }

    #[test]
    fn the_plain_menu_takes_numbers_and_enter_and_asks_again_on_nonsense() {
        let p = plain();
        assert_eq!(pick(&p, b"3\n").0, Ok(2));
        assert_eq!(pick(&p, b"\n").0, Ok(0), "Enter takes the default");
        let (r, out) = pick(&p, b"x\n7\n2\n");
        assert_eq!(r, Ok(1));
        assert!(
            out.matches("Type 1, 2 or 3, then Enter [1]: ").count() == 3
                && out.contains("[error] x: not one of the choices"),
            "{out}"
        );
        assert!(!out.contains('\x1b'));
        assert_eq!(
            pick(&p, b"x\nx\nx\nx\nx\n").0,
            Err(Stop::Ended),
            "five wrong answers end it"
        );
    }

    #[test]
    fn ctrl_c_and_the_end_of_input_are_stops_and_the_cursor_comes_back() {
        let (r, out) = pick(&fancy(), &[3]);
        assert_eq!(r, Err(Stop::Interrupted));
        assert!(out.contains("\n\x1b[?25h"), "{out:?}");
        assert_eq!(pick(&fancy(), b"").0, Err(Stop::Ended));
        assert_eq!(pick(&plain(), b"").0, Err(Stop::Ended));
    }

    #[test]
    fn dragged_folders_are_understood_in_every_form() {
        assert_eq!(
            parse_dropped("'/Users/ann/My Folder' "),
            "/Users/ann/My Folder"
        );
        assert_eq!(
            parse_dropped("\"/Users/ann/My Folder\""),
            "/Users/ann/My Folder"
        );
        assert_eq!(
            parse_dropped("/Users/ann/My\\ Folder\\ 2 "),
            "/Users/ann/My Folder 2"
        );
        assert_eq!(parse_dropped("'/it'\\''s here'"), "/it's here");
        assert_eq!(parse_dropped("  ~/Projects/site  "), "~/Projects/site");
        assert_eq!(parse_dropped("\"/a \\\"q\\\" b\""), "/a \"q\" b");
        assert_eq!(parse_dropped("/plain/path"), "/plain/path");
    }

    fn tree(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("avr-ask-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for sub in [
            "Projects/site",
            "Projects/shop",
            "Projects/notes.txt.d",
            "Documents",
            "My Folder",
        ] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        std::fs::write(d.join("Projects/file.txt"), "x").unwrap();
        std::fs::canonicalize(d).unwrap()
    }

    #[test]
    fn tab_completes_one_folder_the_common_start_or_lists_the_choices() {
        let h = tree("tab");
        let c = |s: &str| complete(s, &h, Some(&h));
        assert_eq!(c("~/Doc").text, "~/Documents/", "one match gets a slash");
        assert_eq!(c("~/Projects/si").text, "~/Projects/site/");
        assert_eq!(
            c("Projects/s").options,
            vec!["shop".to_string(), "site".to_string()],
            "no more to add: the choices"
        );
        assert_eq!(c("Projects/s").text, "Projects/s");
        assert_eq!(
            c("Projects/n").text,
            "Projects/notes.txt.d/",
            "a file is never offered, a folder with a dot is"
        );
        assert_eq!(c("~/P").text, "~/Projects/");
        assert_eq!(c("~").text, "~/");
        assert_eq!(c("~/nothing").text, "~/nothing");
        assert_eq!(c("'quoted").text, "'quoted", "quoted text is left alone");
        assert_eq!(
            c("~/Projects/f").options.len(),
            0,
            "file.txt is not a folder"
        );
    }

    fn check(p: &Path) -> Result<PathBuf, String> {
        crate::wizard::check_folder(p)
    }

    fn ask_with(ui: &Ui, typed: &[u8], h: &Path) -> (Result<Option<PathBuf>, Stop>, String) {
        let mut k = Typed::new(typed);
        let mut out = Vec::new();
        let at = Where {
            cwd: h,
            home: Some(h),
        };
        let r = path(ui, &mut k, &mut out, &at, &check);
        (r, String::from_utf8(out).unwrap())
    }

    #[test]
    fn a_wrong_path_says_so_in_the_same_style_and_asks_again() {
        let h = tree("wrong");
        let (r, out) = ask_with(&fancy(), b"~/Projects/sit\r~/Projects/site\r", &h);
        assert_eq!(r, Ok(Some(h.join("Projects/site"))));
        assert!(
            out.contains("✖") && out.contains("~/Projects/sit: no such folder"),
            "{out}"
        );
        assert!(
            out.contains("Check the spelling, or drag the folder into this window."),
            "{out}"
        );
        let (r, out) = ask_with(&plain(), b"~/Projects/sit\n~/Projects/site\n", &h);
        assert_eq!(r, Ok(Some(h.join("Projects/site"))));
        assert!(
            out.contains("[error] ~/Projects/sit: no such folder") && !out.contains('\x1b'),
            "{out}"
        );
    }

    #[test]
    fn typed_tab_completed_and_dragged_paths_all_reach_the_folder() {
        let h = tree("forms");
        let want = Some(h.join("My Folder"));
        let quoted = format!("'{}/My Folder' \r", h.display());
        let escaped = format!("{}/My\\ Folder \r", h.display());
        for typed in [quoted.as_str(), escaped.as_str(), "~/My F\t\r", "My F\t\r"] {
            let (r, out) = ask_with(&fancy(), typed.as_bytes(), &h);
            assert_eq!(r, Ok(want.clone()), "{typed:?}: {out}");
        }
        // a file is not a folder; Backspace and Ctrl-U edit the line; Esc goes back; Ctrl-C stops
        let (r, out) = ask_with(&fancy(), b"~/Projects/file.txt\r\x15~/Documents\r", &h);
        assert_eq!(r, Ok(Some(h.join("Documents"))));
        assert!(out.contains("not a folder"), "{out}");
        let (r, _) = ask_with(&fancy(), b"~/Docx\x7fuments\r", &h);
        assert_eq!(r, Ok(Some(h.join("Documents"))), "Backspace edits");
        assert_eq!(ask_with(&fancy(), b"abc\x1b", &h).0, Ok(None));
        assert_eq!(ask_with(&fancy(), &[b'a', 3], &h).0, Err(Stop::Interrupted));
        assert_eq!(
            ask_with(&plain(), b"\n", &h).0,
            Ok(None),
            "an empty line goes back"
        );
    }
}
