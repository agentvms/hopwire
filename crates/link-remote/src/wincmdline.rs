// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Command lines for Windows, from an argument vector.
//!
//! Windows has no argument vector: a program gets one string and splits it itself (the C runtime's rules, which
//! `CommandLineToArgvW` shares for everything but a few corner cases). Running "this program with these exact
//! arguments" therefore means writing the string so that those rules give the arguments back unchanged: spaces and
//! tabs need quotes, a quote needs a backslash, a run of backslashes in front of a quote is doubled (and so is a run at
//! the end of a quoted argument), and an empty argument is `""`.
//!
//! This module is that writer (`command_line`, `args_line`) and, for the tests and nothing else, a reader of the same
//! rules (`parse`) so every line it writes is checked by splitting it again. It builds text only; nothing here starts a
//! program. The program is never handed to `cmd.exe`: what the caller starts is the program named in `argv[0]`
//! itself, through `CreateProcessW`. What cannot be passed exactly is refused (`Refused`), never approximated.
//!
//! Refused: an empty program name; a NUL anywhere (a command line is a NUL-terminated string); a quote in the program name
//! (it cannot be quoted: `CreateProcess` reads the name up to the first quote); a program that is a batch file
//! (`.bat`, `.cmd`: `CreateProcess` starts those through `cmd.exe`, which reads its own rules and runs `& | ^ %` in an
//! argument; no quoting is safe for it, so a batch file is not started at all); a line longer than `MAX_UNITS`.
//! Not touched: `& | < > ^ %` and wildcards. `CreateProcess` gives them no meaning; the program may.

use std::fmt;

/// The longest command line `CreateProcessW` takes is 32,767 UTF-16 units including the end mark; this leaves room.
pub const MAX_UNITS: usize = 32_000;

/// Why an argument vector cannot be passed exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// No program given, or an empty name.
    NoProgram,
    /// A NUL in the program or an argument.
    Nul,
    /// A quote in the program name.
    QuoteInProgram,
    /// The program is a `.bat` or `.cmd` file.
    BatchFile,
    /// The line would be longer than `MAX_UNITS`.
    TooLong,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refused::NoProgram => "no command given",
            Refused::Nul => "a command or argument holds a NUL, which Windows cannot pass",
            Refused::QuoteInProgram => "a quote in the program name cannot be passed to Windows",
            Refused::BatchFile => {
                "batch files (.bat, .cmd) are not run: Windows would read their arguments with cmd.exe; run the program, or cmd.exe itself, by name"
            }
            Refused::TooLong => "the command is longer than Windows allows",
        })
    }
}

/// Is this program name a batch file? Windows ignores trailing dots and spaces in a name, and any letter case.
pub fn is_batch(program: &str) -> bool {
    let name = program.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    name.ends_with(".bat") || name.ends_with(".cmd")
}

/// Check the program name (`argv[0]`). It is the one the caller will start, so it is the one place a refusal is about what runs.
pub fn check_program(program: &str) -> Result<(), Refused> {
    if program.is_empty() {
        return Err(Refused::NoProgram);
    }
    if program.contains('\0') {
        return Err(Refused::Nul);
    }
    if program.contains('"') {
        return Err(Refused::QuoteInProgram);
    }
    if is_batch(program) {
        return Err(Refused::BatchFile);
    }
    Ok(())
}

/// Write one argument the way the C runtime reads it back.
fn push_arg(out: &mut String, arg: &str) {
    let plain = !arg.is_empty()
        && !arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '"'));
    if plain {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut slashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => {
                slashes += 1;
                out.push('\\');
            }
            '"' => {
                // the run in front of a quote is doubled, and one more backslash makes the quote a letter
                out.extend(std::iter::repeat_n('\\', slashes + 1));
                out.push('"');
                slashes = 0;
            }
            c => {
                slashes = 0;
                out.push(c);
            }
        }
    }
    // a run at the end meets the closing quote: doubled, so the quote still closes
    out.extend(std::iter::repeat_n('\\', slashes));
    out.push('"');
}

/// The arguments after the program, written as one string (a space before each is not included: the caller joins).
/// This is what `CommandExt::raw_arg` is given: the standard library writes `"program"` and a space in front of it.
pub fn args_line(args: &[String]) -> Result<String, Refused> {
    let mut out = String::new();
    for (i, a) in args.iter().enumerate() {
        if a.contains('\0') {
            return Err(Refused::Nul);
        }
        if i > 0 {
            out.push(' ');
        }
        push_arg(&mut out, a);
    }
    if out.encode_utf16().count() > MAX_UNITS {
        return Err(Refused::TooLong);
    }
    Ok(out)
}

/// The whole command line: the program always in quotes (it holds none, so there is no escaping to get wrong), then the arguments.
pub fn command_line(argv: &[String]) -> Result<String, Refused> {
    let (program, rest) = argv.split_first().ok_or(Refused::NoProgram)?;
    check_program(program)?;
    let tail = args_line(rest)?;
    let mut line = format!("\"{program}\"");
    if !rest.is_empty() {
        line.push(' ');
        line.push_str(&tail);
    }
    if line.encode_utf16().count() > MAX_UNITS {
        return Err(Refused::TooLong);
    }
    Ok(line)
}

/// A reader of the C runtime's rules, for tests. The program name is read up to the closing quote when it starts with one, else up to the
/// first space or tab; the arguments by the backslash and quote rules. `two_quotes`: inside quotes, `""` is one literal quote
/// (the runtime since 2008; `CommandLineToArgvW` does not do this). The lines this module writes read the same either way.
pub fn parse(line: &str, two_quotes: bool) -> Vec<String> {
    let c: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut program = String::new();
    if c.first() == Some(&'"') {
        i = 1;
        while i < c.len() && c[i] != '"' {
            program.push(c[i]);
            i += 1;
        }
        i = (i + 1).min(c.len());
    } else {
        while i < c.len() && c[i] != ' ' && c[i] != '\t' {
            program.push(c[i]);
            i += 1;
        }
    }
    let mut out = vec![program];
    loop {
        while i < c.len() && (c[i] == ' ' || c[i] == '\t') {
            i += 1;
        }
        if i >= c.len() {
            break;
        }
        let mut arg = String::new();
        let mut quoted = false;
        loop {
            let mut slashes = 0;
            while i < c.len() && c[i] == '\\' {
                slashes += 1;
                i += 1;
            }
            if i < c.len() && c[i] == '"' {
                arg.extend(std::iter::repeat_n('\\', slashes / 2));
                if slashes % 2 == 1 {
                    arg.push('"');
                    i += 1;
                } else if quoted && two_quotes && c.get(i + 1) == Some(&'"') {
                    arg.push('"');
                    i += 2;
                } else {
                    quoted = !quoted;
                    i += 1;
                }
            } else {
                arg.extend(std::iter::repeat_n('\\', slashes));
                if i >= c.len() || (!quoted && (c[i] == ' ' || c[i] == '\t')) {
                    break;
                }
                arg.push(c[i]);
                i += 1;
            }
        }
        out.push(arg);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    /// (arguments after the program, the exact text written for them)
    fn table() -> Vec<(Vec<&'static str>, &'static str)> {
        vec![
            (vec!["a"], r#"a"#),
            (vec!["a b"], r#""a b""#),
            (vec!["\""], r#""\"""#),
            (vec!["a\\"], r#"a\"#),
            (vec!["a b\\"], r#""a b\\""#),
            (vec!["a\\\"b"], r#""a\\\"b""#),
            (vec![""], r#""""#),
            (vec!["", "x"], r##""" x"##),
            (vec!["a\tb"], "\"a\tb\""),
            (vec!["héllo wörld"], r#""héllo wörld""#),
            (vec!["日本語"], r#"日本語"#),
            (vec![r"C:\Program Files\x\"], r#""C:\Program Files\x\\""#),
            (vec![r"C:\a\b"], r#"C:\a\b"#),
            (vec![r"\\server\share"], r#"\\server\share"#),
            (vec!["a\"b\"c"], r#""a\"b\"c""#),
            (vec!["--flag=a b"], r#""--flag=a b""#),
            (vec!["x", "y z", ""], r#"x "y z" """#),
            (vec!["\\\\\""], r#""\\\\\"""#),
            (vec![" "], r#"" ""#),
            (vec!["a&b|c<d>e^f"], r#"a&b|c<d>e^f"#),
            (vec!["%PATH%"], r#"%PATH%"#),
            (vec!["\n"], "\"\n\""),
            (vec!["trailing space "], r#""trailing space ""#),
            (vec!["\\"], r#"\"#),
            (vec!["\\\\"], r#"\\"#),
            (vec!["a\\ b"], r#""a\ b""#),
            (vec!["\\ "], r#""\ ""#),
            (vec!["\\\" "], r#""\\\" ""#),
            (vec!["say \"hi\" \\"], r#""say \"hi\" \\""#),
            (vec!["*.txt", "?"], r#"*.txt ?"#),
        ]
    }

    #[test]
    fn the_table_is_written_exactly_and_splits_back() {
        let mut n = 0;
        for (args, want) in table() {
            let args = v(&args);
            let tail = args_line(&args).unwrap();
            assert_eq!(tail, want, "{args:?}");
            let mut argv = vec!["prog.exe".to_string()];
            argv.extend(args.clone());
            let line = command_line(&argv).unwrap();
            assert_eq!(line, format!("\"prog.exe\" {want}"), "{args:?}");
            for two_quotes in [true, false] {
                assert_eq!(
                    parse(&line, two_quotes),
                    argv,
                    "{line:?} two_quotes={two_quotes}"
                );
            }
            n += 1;
        }
        assert!(n >= 20, "{n} cases");
    }

    #[test]
    fn a_program_with_spaces_is_one_word_and_no_arguments_add_nothing() {
        let line = command_line(&v(&[r"C:\Program Files\Tool\t.exe"])).unwrap();
        assert_eq!(line, r#""C:\Program Files\Tool\t.exe""#);
        assert_eq!(parse(&line, true), v(&[r"C:\Program Files\Tool\t.exe"]));
        let line = command_line(&v(&[r"C:\Program Files\Tool\t.exe", "a b"])).unwrap();
        assert_eq!(
            parse(&line, true),
            v(&[r"C:\Program Files\Tool\t.exe", "a b"])
        );
    }

    /// Every combination of the troublesome letters, up to length 6, in up to 3 arguments: the reader gives the arguments back.
    #[test]
    fn every_short_awkward_argument_survives() {
        let alphabet = ['a', ' ', '\t', '\\', '"', 'é'];
        let mut words: Vec<String> = vec![String::new()];
        let mut frontier = words.clone();
        for _ in 0..5 {
            let mut next = Vec::new();
            for w in &frontier {
                for c in alphabet {
                    let mut x = w.clone();
                    x.push(c);
                    next.push(x);
                }
            }
            words.extend(next.iter().cloned());
            frontier = next;
        }
        // 7,000 words; pairs of each with a fixed second word and third
        for w in &words {
            for tail in [
                vec![],
                vec!["z".to_string()],
                vec![String::new(), "a b\\".to_string()],
            ] {
                let mut argv = vec!["p".to_string(), w.clone()];
                argv.extend(tail);
                let line = command_line(&argv).unwrap();
                assert_eq!(parse(&line, true), argv, "{line:?}");
                assert_eq!(parse(&line, false), argv, "{line:?}");
            }
        }
    }

    #[test]
    fn what_cannot_be_passed_exactly_is_refused() {
        assert_eq!(command_line(&[]), Err(Refused::NoProgram));
        assert_eq!(command_line(&v(&[""])), Err(Refused::NoProgram));
        assert_eq!(command_line(&v(&["p", "a\0b"])), Err(Refused::Nul));
        assert_eq!(command_line(&v(&["p\0"])), Err(Refused::Nul));
        assert_eq!(args_line(&v(&["a\0"])), Err(Refused::Nul));
        assert_eq!(
            command_line(&v(&["a\"b.exe"])),
            Err(Refused::QuoteInProgram)
        );
        for batch in [
            "x.bat",
            "X.BAT",
            "x.cmd",
            "x.Cmd",
            "x.bat.",
            "x.cmd ",
            "x.cmd. .",
            r"C:\Program Files\t\run.bat",
            "dir/x.cmd",
        ] {
            assert_eq!(
                command_line(&v(&[batch, "a"])),
                Err(Refused::BatchFile),
                "{batch}"
            );
            assert!(is_batch(batch));
        }
        for fine in [
            "x.exe",
            "bat",
            "x.bat.exe",
            "cmd",
            "cmd.exe",
            "x.batx",
            "cmd.com",
            "a.bat\\b",
        ] {
            assert!(command_line(&v(&[fine])).is_ok(), "{fine}");
        }
        let long = "a".repeat(MAX_UNITS);
        assert_eq!(command_line(&v(&["p", &long])), Err(Refused::TooLong));
        assert_eq!(args_line(&v(&[&long, "b"])), Err(Refused::TooLong));
        assert!(command_line(&v(&["p", &"a".repeat(MAX_UNITS - 10)])).is_ok());
        assert!(!Refused::BatchFile.to_string().is_empty());
    }

    #[test]
    fn shell_meaning_is_left_alone() {
        // `&`, `|`, `%` and `^` are passed as they are: CreateProcess gives them no meaning, and nothing here hands the line to cmd.exe
        let line = command_line(&v(&["p", "a&calc", "%COMSPEC%", "^x", "b|c"])).unwrap();
        assert_eq!(line, r#""p" a&calc %COMSPEC% ^x b|c"#);
    }
}
