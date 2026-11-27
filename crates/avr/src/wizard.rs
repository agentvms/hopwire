// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The folder question. Reads from any `BufRead` so tests can drive it; the caller says whether a person is there.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::ask;
use crate::keys::{Input, Stop};
use crate::said;
use crate::ui::{Choice, Ui};

/// A folder must exist and be a directory; the answer is its canonical path.
pub fn check_folder(p: &Path) -> Result<PathBuf, String> {
    let c = std::fs::canonicalize(p).map_err(|_| said::no_such_folder(&p.display().to_string()))?;
    if !c.is_dir() {
        return Err(said::not_a_folder(&p.display().to_string()));
    }
    if c.to_string_lossy().contains(['\n', '\r']) {
        return Err(said::LINE_BREAK_IN_NAME.into());
    }
    Ok(c)
}

/// One line for the person when the folder they chose is their whole home folder.
pub fn home_warning(folder: &Path, home: &Path) -> Option<String> {
    let h = std::fs::canonicalize(home).ok()?;
    (folder == h).then(|| said::HOME_WARNING.to_string())
}

/// One of the card's two questions, in the card's words: the question, a line under it, then Yes or No.
pub fn yes_no(
    ui: &Ui,
    input: &mut dyn Input,
    out: &mut dyn Write,
    question: &str,
    hint: &str,
    default_yes: bool,
) -> Result<bool, Stop> {
    let choices = [Choice::new(said::YES), Choice::new(said::NO)];
    let q = format!("{question}\n{hint}");
    let r = ask::menu(
        ui,
        input,
        out,
        &q,
        &choices,
        if default_yes { 0 } else { 1 },
        "",
    );
    input.release();
    Ok(r? == 0)
}

/// The folder question's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    /// The folder already shared stays.
    Keep(PathBuf),
    /// Share this folder.
    Folder(PathBuf),
    /// Share nothing (now).
    Nothing,
}

pub struct Ctx<'a> {
    pub cwd: &'a Path,
    pub home: Option<&'a Path>,
    /// The folder already shared, if any: the first choice keeps it.
    pub current: Option<&'a Path>,
}

#[derive(Clone, Copy, PartialEq)]
enum What {
    Keep,
    Here,
    Other,
    Nothing,
}

/// "Share a folder with this machine?": this folder, a different one, or none; with a folder already shared, keeping it
/// comes first and "none" is "Stop sharing". A whole home folder gets the warning and a second question.
pub fn choose(
    ui: &Ui,
    input: &mut dyn Input,
    out: &mut dyn Write,
    ctx: &Ctx<'_>,
) -> Result<Pick, Stop> {
    let r = choose_inner(ui, input, out, ctx);
    input.release();
    r
}

fn choose_inner(
    ui: &Ui,
    input: &mut dyn Input,
    out: &mut dyn Write,
    ctx: &Ctx<'_>,
) -> Result<Pick, Stop> {
    let mut items: Vec<(What, Choice)> = Vec::new();
    if let Some(c) = ctx.current {
        items.push((What::Keep, Choice::with(said::KEEP, ui.path(c))));
    }
    if ctx.current != Some(ctx.cwd) {
        items.push((What::Here, Choice::with(said::HERE, ui.path(ctx.cwd))));
    }
    items.push((What::Other, Choice::new(said::OTHER)));
    items.push((
        What::Nothing,
        Choice::new(if ctx.current.is_some() {
            said::STOP
        } else {
            said::NOT_NOW
        }),
    ));
    let choices: Vec<Choice> = items.iter().map(|(_, c)| c.clone()).collect();
    loop {
        let k = ask::menu(ui, input, out, said::FOLDER_Q, &choices, 0, "")?;
        let folder = match items[k].0 {
            What::Nothing => return Ok(Pick::Nothing),
            What::Keep => {
                return Ok(Pick::Keep(
                    ctx.current.expect("keep has a folder").to_path_buf(),
                ))
            }
            What::Here => match check_folder(ctx.cwd) {
                Ok(p) => p,
                Err(e) => {
                    let _ = write!(out, "{}", ui.problem("", &e, ""));
                    continue;
                }
            },
            What::Other => {
                let at = ask::Where {
                    cwd: ctx.cwd,
                    home: ctx.home,
                };
                match ask::path(ui, input, out, &at, &check_folder)? {
                    Some(p) => p,
                    None => continue,
                }
            }
        };
        if let Some(h) = ctx.home {
            if let Some(w) = home_warning(&folder, h) {
                let _ = write!(out, "{}", ui.warning(&w));
                let again = [
                    Choice::new(said::HOME_ANYWAY),
                    Choice::new(said::HOME_ANOTHER),
                ];
                let q = ask::menu(ui, input, out, said::HOME_Q, &again, 1, "")?;
                if q == 1 {
                    continue;
                }
            }
        }
        return Ok(Pick::Folder(folder));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Typed;
    use crate::ui::Mode;

    fn fancy(home: Option<&Path>) -> Ui {
        Ui::new(Mode::Fancy, Some(80), home)
    }

    fn dirs(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("avr-wiz-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["home/Projects/site", "work", "elsewhere"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let root = std::fs::canonicalize(root).unwrap();
        (root.join("home"), root.join("work"), root.join("elsewhere"))
    }

    fn run(
        ui: &Ui,
        typed: &[u8],
        cwd: &Path,
        home: &Path,
        current: Option<&Path>,
    ) -> (Result<Pick, Stop>, String) {
        let mut k = Typed::new(typed);
        let mut out = Vec::new();
        let r = choose(
            ui,
            &mut k,
            &mut out,
            &Ctx {
                cwd,
                home: Some(home),
                current,
            },
        );
        (r, String::from_utf8(out).unwrap())
    }

    #[test]
    fn three_choices_this_folder_a_different_one_or_none_by_arrows_and_by_numbers() {
        let (home, work, _) = dirs("three");
        let ui = fancy(Some(&home));
        assert_eq!(
            run(&ui, b"\r", &work, &home, None).0,
            Ok(Pick::Folder(work.clone())),
            "Enter shares this folder"
        );
        assert_eq!(
            run(&ui, b"1\r", &work, &home, None).0,
            Ok(Pick::Folder(work.clone()))
        );
        assert_eq!(run(&ui, b"3\r", &work, &home, None).0, Ok(Pick::Nothing));
        assert_eq!(
            run(&ui, b"\x1b[B\x1b[B\r", &work, &home, None).0,
            Ok(Pick::Nothing),
            "down, down, Enter"
        );
        assert_eq!(
            run(&ui, b"\x1b[A\r", &work, &home, None).0,
            Ok(Pick::Nothing),
            "up wraps to the last"
        );
        let typed = format!("2\r{}\r", home.join("Projects/site").display());
        assert_eq!(
            run(&ui, typed.as_bytes(), &work, &home, None).0,
            Ok(Pick::Folder(home.join("Projects/site")))
        );
        // the plain look: numbers and Enter
        let p = Ui::new(Mode::Plain, Some(80), None);
        assert_eq!(run(&p, b"3\n", &work, &home, None).0, Ok(Pick::Nothing));
        assert_eq!(
            run(&p, b"\n", &work, &home, None).0,
            Ok(Pick::Folder(work.clone()))
        );
        let (r, out) = run(&p, b"3\n", &work, &home, None);
        assert_eq!(r, Ok(Pick::Nothing));
        assert!(
            out.contains("1) Share this folder: ")
                && out.contains("3) Don't share a folder now")
                && !out.contains('\x1b'),
            "{out}"
        );
    }

    #[test]
    fn a_wrong_path_asks_again_and_esc_goes_back_to_the_choices() {
        let (home, work, _) = dirs("back");
        let ui = fancy(Some(&home));
        let typed = format!("2\r{}/nope\r{}/Projects\r", home.display(), home.display());
        let (r, out) = run(&ui, typed.as_bytes(), &work, &home, None);
        assert_eq!(r, Ok(Pick::Folder(home.join("Projects"))));
        // the error line wraps at 80 columns, so how long the temp path is moves the break
        let flat = crate::ui::strip_escapes(&out)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(flat.contains("no such folder"), "{out}");
        // Esc at the path question shows the choices again; then "none"
        assert_eq!(
            run(&ui, b"2\x1b3\r", &work, &home, None).0,
            Ok(Pick::Nothing)
        );
    }

    #[test]
    fn running_setup_again_offers_to_keep_the_folder_already_shared() {
        let (home, work, other) = dirs("keep");
        let ui = fancy(Some(&home));
        let (r, out) = run(&ui, b"\r", &work, &home, Some(&other));
        assert_eq!(
            r,
            Ok(Pick::Keep(other.clone())),
            "Enter keeps what is shared"
        );
        let bare = crate::ui::strip_escapes(&out);
        assert!(
            bare.contains("1  Keep sharing")
                && bare.contains("2  Share this folder")
                && bare.contains("4  Stop sharing"),
            "{bare}"
        );
        assert_eq!(
            run(&ui, b"2\r", &work, &home, Some(&other)).0,
            Ok(Pick::Folder(work.clone()))
        );
        assert_eq!(
            run(&ui, b"4\r", &work, &home, Some(&other)).0,
            Ok(Pick::Nothing)
        );
        // the folder already shared is also the current folder: no second line for it
        let (_, out) = run(&ui, b"\r", &other, &home, Some(&other));
        assert!(
            !crate::ui::strip_escapes(&out).contains("Share this folder"),
            "{out}"
        );
    }

    #[test]
    fn the_whole_home_folder_gets_the_warning_and_a_second_question() {
        let (home, _, _) = dirs("home");
        let ui = fancy(Some(&home));
        // this folder is the home folder: warned; the second question defaults to "Pick another folder"
        let (r, out) = run(&ui, b"1\r1\r", &home, &home, None);
        assert_eq!(r, Ok(Pick::Folder(home.clone())), "Share it anyway");
        let bare = crate::ui::strip_escapes(&out);
        assert!(
            bare.contains("▲ This is your whole home folder.")
                && bare.contains("Share it anyway")
                && bare.contains("Pick another folder"),
            "{bare}"
        );
        for l in bare.lines() {
            assert!(l.chars().count() <= 80, "{l:?}");
        }
        // Enter on the second question picks another folder: back to the first question, then none
        assert_eq!(
            run(&ui, b"1\r\r3\r", &home, &home, None).0,
            Ok(Pick::Nothing)
        );
        // a typed home folder is warned the same way
        let typed = format!("2\r{}\r2\r3\r", home.display());
        assert_eq!(
            run(&ui, typed.as_bytes(), &home.join("Projects"), &home, None).0,
            Ok(Pick::Nothing)
        );
        // a folder inside it is not warned
        let (_, out) = run(&ui, b"\r", &home.join("Projects"), &home, None);
        assert!(!out.contains("whole home folder"));
    }

    #[test]
    fn ctrl_c_and_the_end_of_input_are_stops() {
        let (home, work, _) = dirs("stop");
        let ui = fancy(Some(&home));
        assert_eq!(run(&ui, &[3], &work, &home, None).0, Err(Stop::Interrupted));
        assert_eq!(run(&ui, b"", &work, &home, None).0, Err(Stop::Ended));
        assert_eq!(
            run(&ui, b"2\x03", &work, &home, None).0,
            Err(Stop::Interrupted),
            "Ctrl-C at the path question"
        );
    }

    #[test]
    fn the_home_folder_gets_a_warning_and_others_do_not() {
        let h = std::env::temp_dir().join(format!("avr-home-{}", std::process::id()));
        std::fs::create_dir_all(h.join("proj")).unwrap();
        let hc = std::fs::canonicalize(&h).unwrap();
        let w = home_warning(&hc, &h).unwrap();
        assert!(w.contains("whole home folder"), "{w}");
        assert!(home_warning(&hc.join("proj"), &h).is_none());
    }
}
