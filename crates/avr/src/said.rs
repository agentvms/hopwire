// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The words a person reads while setting up and about the two folders, in one place.
//!
//! The reading rule (the owner's, 2026-11-21): sentences of 12 words or fewer, everyday words, a fifth-grade score checked by
//! script. The rented computer is only ever the "cloud machine". The test at the bottom (`reading`) walks `all()` and fails
//! when a string breaks the rule, so a new line goes in here and in `all()`, never straight into the code.
//!
//! Command text (`avr share <folder>`), paths and flags are not read as words: the test takes them out first.
//! Older commands (shell, cp, desktop, forward, --detail) and the protocol-mismatch warning keep their own help text.

/// The program's name, as the sentences say it.
fn bin() -> &'static str {
    crate::provider::words().bin
}

/// The other side's name, as the sentences say it.
fn provider() -> &'static str {
    crate::provider::words().provider
}

// ---- the two questions: the words of the Connect your computer card on the other side's page, exactly ----

pub const BOX1: &str = "Use a folder from my computer here";
pub const BOX1_HINT: &str = "The files stay on your computer. It works while your computer is on.";
pub const BOX2: &str = "Keep a folder here that my computer can open";
pub const BOX2_HINT: &str =
    "The files stay on this cloud machine. It works even when your computer is off.";
pub const YES: &str = "Yes";
pub const NO: &str = "No";

// ---- the folder question ----

pub const FOLDER_Q: &str = "Which folder should your cloud machine see?";
pub const KEEP: &str = "Keep sharing";
pub const HERE: &str = "Share this folder";
pub const OTHER: &str = "Share a different folder";
pub const STOP: &str = "Stop sharing";
pub const NOT_NOW: &str = "Don't share a folder now";
pub const WHICH: &str = "Which folder?";
pub const WHICH_HELP_FANCY: &str =
    "Type a path. Tab completes it. Or drag a folder into this window. Esc goes back.";
pub const WHICH_HELP_PLAIN: &str =
    "Which folder? Type the path. Or drag a folder into this window. An empty line goes back.";
pub const NO_FOLDER_GIVEN: &str = "No folder was given.";
pub const TYPE_A_PATH: &str = "Type a path, or drag a folder into this window.";
pub const CHECK_SPELLING_FANCY: &str = "Check the spelling, or drag the folder into this window.";
pub const CHECK_SPELLING_PLAIN: &str = "Check the spelling and type the path again.";
pub const HOME_WARNING: &str = "This is your whole home folder. Your private sign-in files stay hidden from your cloud machine. Everything else in it is shared. A project folder is a better choice.";
pub const HOME_Q: &str = "Share your whole home folder?";
pub const HOME_ANYWAY: &str = "Share it anyway";
pub const HOME_ANOTHER: &str = "Pick another folder";

pub fn no_such_folder(p: &str) -> String {
    format!("{p}: no such folder. Pick a folder that exists.")
}
pub fn not_a_folder(p: &str) -> String {
    format!("{p}: not a folder. Pick a folder.")
}
pub const LINE_BREAK_IN_NAME: &str =
    "A folder name with a line break cannot be shared. Pick another folder.";
pub fn not_one_of_the_choices(t: &str) -> String {
    format!("{t}: not one of the choices.")
}

// ---- signing in ----

pub const SIGNED_IN: &str = "Signed in";
pub const CHECKED: &str = "Cloud machine checked";
pub fn can_reach(name: &str) -> String {
    format!("Your computer can now reach your cloud machine \"{name}\".")
}
pub fn already_with(name: &str) -> String {
    format!("Your computer is already set up with your cloud machine \"{name}\".")
}
pub fn added_next_to(n: usize) -> String {
    format!(
        "Added next to the {n} cloud {} already set up here. Nothing already set up is changed.",
        if n == 1 { "machine" } else { "machines" }
    )
}
pub const KEPT_SIGN_IN: &str = "Its sign-in stays as it is.";
pub fn its_code(fp: &str) -> String {
    format!("Its code is {fp}.")
}
pub const CODE_PROVES: &str =
    "This proves it is your cloud machine. The code matches the one on its page.";
pub const CODE_PROVES_PINNED: &str =
    "This proves it is your cloud machine. The code matches the one you gave.";
pub const ALREADY_SET_UP: &str = "Your computer is already set up. Its sign-in stays as it is.";

// ---- the folders ----

pub const FOLDER: &str = "Folder";
pub fn sharing_value(p: &str) -> String {
    format!("sharing {p}")
}
pub const NONE_SHARED: &str = "none shared";
pub const CLOUD_FOLDER: &str = "Cloud folder";
pub fn cloud_open_value(p: &str) -> String {
    format!("open at {p}")
}
pub fn files_on_machine(at: &str) -> String {
    format!("Your files from this computer are on the cloud machine in {at}.")
}
pub fn sharing_line(folder: &str) -> String {
    format!("Sharing {folder}.")
}
pub const NOT_OPEN_YET: &str = "not open yet";
pub fn cloud_folder_here(p: &str) -> String {
    format!("The cloud machine's folder is here: {p}")
}
pub fn cloud_not_opened(why: &str) -> String {
    format!("The cloud folder is not open yet. {why}")
}
pub fn cloud_try_later(name: &str) -> String {
    format!("Open it later with: {bin} mount {name}", bin = bin())
}
pub const KEEPS_GOING: &str = "Keeps going after you close this window or restart.";

// ---- the end of the setup ----

pub const ALL_SET: &str = "All set";
pub const ALL_SET_NONE_SHARED: &str = "All set. Nothing is shared.";
pub const CONNECTED_TO: &str = "Connected to";
pub const SHARING: &str = "Sharing";
pub const NOTHING: &str = "nothing";
pub const CMD_SHELL: &str = "Open a shell on the cloud machine";
pub const CMD_SHARE_OTHER: &str = "Share a different folder";
pub const CMD_SHARE_LATER: &str = "Share a folder later";
pub const CMD_STOP: &str = "Stop sharing";
pub fn cloud_stays_open() -> String {
    format!(
        "The cloud folder stays open. Close it with: {bin} unmount",
        bin = bin()
    )
}
pub const CMD_CLOSE_CLOUD: &str = "Close the cloud folder";
pub const CMD_STATUS: &str = "See what is running";
pub const CMD_HELP: &str = "Help";
pub const SHARING_NOW_BACKGROUND: &str =
    "Sharing now. It keeps going after you close this window or restart.";
pub fn check_any_time(how_to_stop: &str) -> String {
    format!(
        "Check it any time with: {bin} status. Stop sharing: {how_to_stop}",
        bin = bin()
    )
}
pub fn nothing_shared_line() -> String {
    format!(
        "Sharing: nothing. To share a folder later, run: {bin} share <folder>",
        bin = bin()
    )
}
pub fn now_sharing_instead(new: &str, old: &str) -> String {
    format!("Now sharing {new} instead of {old}.")
}
pub fn no_service() -> String {
    format!(
        "The background service is not installed (you asked for that). Share with: {bin} run",
        bin = bin()
    )
}
pub fn service_failed(e: &str) -> String {
    format!(
        "The background service did not start: {e}. Run this window to share anyway: {bin} run",
        bin = bin()
    )
}
pub fn old_service_failed(e: &str) -> String {
    format!("The old avlink service did not stop: {e}. Stop it, then run the setup again.")
}
pub fn no_terminal_sharing(folder: &str, made: bool) -> String {
    format!(
        "No one is here to ask, so your computer shares {folder}{}. To share another folder, run: {} share <folder>",
        if made { " (made new)" } else { "" },
        bin()
    )
}
pub fn no_terminal_make_failed(d: &str) -> String {
    format!("You are signed in, but {d} could not be made. Make it, or share another folder with: {bin} share <folder>", bin = bin())
}
pub fn no_terminal_check_failed(e: &str) -> String {
    format!("You are signed in, but no folder is shared yet. {e} Share a folder with: {bin} share <folder>", bin = bin())
}

// ---- stopping with Ctrl-C ----

pub const STOPPED_NOTHING_ELSE: &str = "Stopped. Nothing else was changed.";
pub fn saved_signed_in(name: &str) -> String {
    format!("Saved: your computer is signed in to the cloud machine \"{name}\".")
}
pub fn not_saved_still_shared(f: &str) -> String {
    format!("Not saved: the new folder choice. Still shared: {f}.")
}
pub const NOT_SAVED_NOTHING_SHARED: &str =
    "Not saved: the folder choice, so nothing is shared yet.";
pub fn run_setup_again() -> String {
    format!(
        "Run the setup again to choose, or share a folder with: {bin} share <folder>",
        bin = bin()
    )
}

// ---- errors: what happened, then the one thing to do ----

pub const T_SIGN_IN: &str = "Sign-in failed";
pub const T_CHECK: &str = "Cloud machine check failed";
pub const T_STOPPED: &str = "Setup stopped";
pub const T_NOT_CONNECTED: &str = "Not connected yet";
pub const EXPIRED_WHAT: &str = "This command ran out or was used already.";
pub const EXPIRED_TODO: &str = "Make a new one on the cloud machine's page.";
pub const TOO_MANY: &str = "Too many tries. Wait a minute, then run the command again.";
pub fn platform_answered(code: u16) -> String {
    format!(
        "{} answered {code} to the setup command. Try again in a minute.",
        provider()
    )
}
/// What a setup answer may lack, in plain words (the fields' own names never reach a person).
pub const MISSING_SIGN_IN: &str = "sign-in for this computer";
pub const MISSING_ADDRESS: &str = "cloud machine address";
pub const MISSING_MACHINE_CODE: &str = "cloud machine code";
pub fn answer_had_no(what: &str) -> String {
    format!(
        "{} sent an answer with no {what}. Try again in a minute.",
        provider()
    )
}
pub const PINNED_DIFFERS_WHAT: &str =
    "The cloud machine's code does not match the one you gave. Nothing was saved.";
pub const PINNED_DIFFERS_TODO: &str = "Check the code on its page. Do not go on if it differs.";
pub fn shown_differs_what() -> String {
    format!(
        "{} sent a code that does not belong to this cloud machine. Nothing was saved.",
        provider()
    )
}
pub fn shown_differs_todo() -> String {
    format!(
        "Do not go on. Tell the person who runs your {}.",
        provider()
    )
}
pub fn bad_machine_code() -> String {
    format!(
        "{} sent a cloud machine code that is not valid. Try again in a minute.",
        provider()
    )
}
pub const PIN_FORMAT: &str = "The code you gave must be 64 letters and digits. Check it.";
/// A command that needs the sign-in saved by setup, on a computer that has none.
pub fn not_signed_in() -> String {
    let w = crate::provider::words();
    format!(
        "This computer is not signed in to {} yet: run `{} setup <code>` (code from the machine's page) or `{} connect`.",
        w.provider, w.bin, w.bin
    )
}
pub const NEED_CODE: &str = "Give the setup command from the cloud machine's page.";
pub const NOT_FOR_THAT: &str =
    "This computer is not set up for that cloud machine. Give the command from its page.";
/// Setup with no code on a computer that has no cloud machine yet (a first install): what is true, then the one thing to do.
pub fn not_connected_what() -> String {
    format!(
        "{bin} is installed. This computer is not set up with a cloud machine yet.",
        bin = bin()
    )
}
/// An update with no code on a computer set up with several cloud machines: nothing to pick, nothing changed.
pub fn several_kept(names: &[String]) -> String {
    format!(
        "Your computer is set up with {} cloud machines: {}. Their sign-ins stay as they are.",
        names.len(),
        names.join(", ")
    )
}
pub const NO_ANSWER_NO_FOLDER_WHAT: &str = "You are signed in, but no folder is shared yet.";
pub const NO_ANSWER_NO_FOLDER_TODO: &str =
    "Give the folder with --folder <path>, or say --no-share.";

// ---- the cloud folder: setup, the service and status ----

pub const CLOUD_OPENING: &str = "Opening the cloud folder. This can take a minute.";
pub fn fuse_needed() -> String {
    format!(
        "The cloud folder needs a helper called fuse3. Install it, then run: {bin} mount",
        bin = bin()
    )
}

pub fn service_opening(name: &str) -> String {
    format!("The cloud folder of \"{name}\" is ticked. Opening it now.")
}
pub fn service_opened(name: &str, at: &str) -> String {
    format!("The cloud folder of \"{name}\" is open at {at}.")
}
pub fn service_closing(name: &str) -> String {
    format!("The cloud folder of \"{name}\" is not ticked. Closing it now.")
}
pub fn service_closed(name: &str) -> String {
    format!("The cloud folder of \"{name}\" is closed. Your files stay on the cloud machine.")
}
pub fn service_not_closed(name: &str, why: &str) -> String {
    format!(
        "The cloud folder of \"{name}\" is still open. {why} Close it with: {bin} unmount",
        bin = bin()
    )
}
pub fn service_open_failed(name: &str, why: &str) -> String {
    format!("The cloud folder of \"{name}\" did not open. {why} It tries again soon.")
}
pub const CHECK_MACHINE_ON: &str = "Check that the cloud machine is on.";
pub const SOME_NOT_SENT: &str = "Some changes are not sent yet.";
pub const SERVICE_CLOUD_ONLY: &str =
    "Nothing is shared. This service keeps the cloud folder as the card says.";
pub fn service_no_answer() -> String {
    format!(
        "{} did not answer. The cloud folder stays as it is. Trying again soon.",
        provider()
    )
}
pub fn service_signed_out() -> String {
    format!(
        "{} no longer accepts this computer. Run the setup command again.",
        provider()
    )
}
pub const SERVICE_WAITING_STOPPED: &str =
    "The cloud machine is stopped. The cloud folder opens when you start it.";

pub const STATUS_COMPUTER_FOLDER: &str = "Your folder";
pub const STATUS_CLOUD_FOLDER: &str = "Cloud folder";
pub fn status_computer_used(f: &str) -> String {
    format!("{f} is on the cloud machine.")
}
pub fn status_computer_not_used() -> String {
    format!(
        "Nothing is shared. Share a folder with: {bin} share <folder>",
        bin = bin()
    )
}
pub fn status_cloud_open(at: &str) -> String {
    format!("Open at {at}.")
}
pub fn status_cloud_closed() -> String {
    format!("Not open. Open it with: {bin} mount", bin = bin())
}
pub fn status_cloud_needs_fuse() -> String {
    format!(
        "Not open. Install fuse3, then run: {bin} mount",
        bin = bin()
    )
}

// ---- install.sh keeps its own list (the words between the marks in the script); see `install_words` below ----

/// Everything above that a person reads, with sample values filled in, for the reading test.
pub fn all() -> Vec<String> {
    let s = |x: &str| x.to_string();
    let p = "/home/me/folder";
    let mut v: Vec<String> = vec![
        BOX1,
        BOX1_HINT,
        BOX2,
        BOX2_HINT,
        YES,
        NO,
        FOLDER_Q,
        KEEP,
        HERE,
        OTHER,
        STOP,
        NOT_NOW,
        WHICH,
        WHICH_HELP_FANCY,
        WHICH_HELP_PLAIN,
        NO_FOLDER_GIVEN,
        TYPE_A_PATH,
        CHECK_SPELLING_FANCY,
        CHECK_SPELLING_PLAIN,
        HOME_WARNING,
        HOME_Q,
        HOME_ANYWAY,
        HOME_ANOTHER,
        LINE_BREAK_IN_NAME,
        SIGNED_IN,
        CHECKED,
        KEPT_SIGN_IN,
        CODE_PROVES,
        CODE_PROVES_PINNED,
        ALREADY_SET_UP,
        FOLDER,
        NONE_SHARED,
        CLOUD_FOLDER,
        NOT_OPEN_YET,
        CHECK_MACHINE_ON,
        SOME_NOT_SENT,
        KEEPS_GOING,
        ALL_SET,
        ALL_SET_NONE_SHARED,
        CONNECTED_TO,
        SHARING,
        NOTHING,
        CMD_SHELL,
        CMD_SHARE_OTHER,
        CMD_SHARE_LATER,
        CMD_STOP,
        CMD_CLOSE_CLOUD,
        CMD_STATUS,
        CMD_HELP,
        SHARING_NOW_BACKGROUND,
        STOPPED_NOTHING_ELSE,
        NOT_SAVED_NOTHING_SHARED,
        T_SIGN_IN,
        T_CHECK,
        T_STOPPED,
        T_NOT_CONNECTED,
        EXPIRED_WHAT,
        EXPIRED_TODO,
        TOO_MANY,
        PINNED_DIFFERS_WHAT,
        PINNED_DIFFERS_TODO,
        PIN_FORMAT,
        NEED_CODE,
        NOT_FOR_THAT,
        NO_ANSWER_NO_FOLDER_WHAT,
        NO_ANSWER_NO_FOLDER_TODO,
        CLOUD_OPENING,
        SERVICE_CLOUD_ONLY,
        SERVICE_WAITING_STOPPED,
        STATUS_COMPUTER_FOLDER,
        STATUS_CLOUD_FOLDER,
    ]
    .into_iter()
    .map(s)
    .collect();
    v.extend([
        cloud_stays_open(),
        nothing_shared_line(),
        no_service(),
        run_setup_again(),
        not_connected_what(),
        fuse_needed(),
        status_computer_not_used(),
        status_cloud_closed(),
        status_cloud_needs_fuse(),
        no_such_folder(p),
        not_a_folder(p),
        not_one_of_the_choices("x"),
        can_reach("bear"),
        already_with("bear"),
        several_kept(&["bear".to_string(), "wolf".to_string()]),
        added_next_to(1),
        added_next_to(3),
        its_code("0000-0000-0000-0000"),
        sharing_value(p),
        cloud_open_value("/home/me/cloud-bear"),
        files_on_machine("~/shared"),
        sharing_line(p),
        cloud_folder_here("/home/me/cloud-bear"),
        cloud_not_opened(&fuse_needed()),
        cloud_try_later("bear"),
        check_any_time(&format!("{} stop", bin())),
        now_sharing_instead(p, "/home/me/other"),
        service_failed("it is not there"),
        old_service_failed("it is not there"),
        no_terminal_sharing(p, true),
        no_terminal_sharing(p, false),
        no_terminal_make_failed(p),
        no_terminal_check_failed("/home/me/x: no such folder. Pick a folder that exists."),
        saved_signed_in("bear"),
        not_saved_still_shared(p),
        platform_answered(500),
        shown_differs_what(),
        shown_differs_todo(),
        bad_machine_code(),
        service_no_answer(),
        service_signed_out(),
        answer_had_no(MISSING_SIGN_IN),
        answer_had_no(MISSING_ADDRESS),
        answer_had_no(MISSING_MACHINE_CODE),
        service_opening("bear"),
        service_opened("bear", "/home/me/cloud-bear"),
        service_closing("bear"),
        service_closed("bear"),
        service_not_closed("bear", "Some changes are not sent yet."),
        service_open_failed("bear", "It is not ready."),
        status_computer_used(p),
        status_cloud_open("/home/me/cloud-bear"),
        crate::ui::type_words(2),
        crate::ui::type_words(3),
    ]);
    v
}

/// The reading rule, as functions: the lib's own tests and the program that brings its own words run the same ones.
pub mod reading {
    /// The command words `avr` may be followed by.
    const SUBCOMMANDS: &[&str] = &[
        "share", "setup", "stop", "status", "unmount", "mount", "remove", "run", "shell", "cp",
        "wait", "machines", "forward", "expose", "desktop", "connect", "pair", "rename",
    ];

    /// Take out what is command text, a path, a flag, a placeholder or a number-led code: not read as words.
    pub fn strip_commands(s: &str) -> String {
        let toks: Vec<&str> = s.split_whitespace().collect();
        let mut out: Vec<&str> = Vec::new();
        let mut i = 0;
        while i < toks.len() {
            let t = toks[i];
            let bare = t.trim_matches(|c: char| ",.;:()\"".contains(c));
            if bare == crate::provider::bin() {
                // "avr", its command, and the placeholders and flags after it
                i += 1;
                while i < toks.len() {
                    let n = toks[i].trim_matches(|c: char| ",.;:()\"".contains(c));
                    let cmd = SUBCOMMANDS.contains(&n) || n.starts_with('<') || n.starts_with("--");
                    if !cmd {
                        break;
                    }
                    let ends = toks[i].ends_with('.');
                    i += 1;
                    if ends {
                        break;
                    }
                }
                continue;
            }
            let skip = bare.contains('/')
                || bare.starts_with("--")
                || bare.starts_with('<')
                || bare.starts_with('~')
                || bare.chars().next().is_some_and(|c| c.is_ascii_digit());
            if !skip {
                out.push(t);
            } else if t.ends_with('.') {
                // keep the sentence end the path or flag carried
                out.push(".");
            }
            i += 1;
        }
        out.join(" ")
    }

    pub fn words(s: &str) -> Vec<String> {
        let mut v = Vec::new();
        let mut cur = String::new();
        for c in s.chars() {
            if c.is_ascii_alphabetic()
                || ((c == '\'' || c == '\u{2019}' || c == '-') && !cur.is_empty())
            {
                cur.push(c);
            } else if !cur.is_empty() {
                v.push(std::mem::take(&mut cur));
            }
        }
        if !cur.is_empty() {
            v.push(cur);
        }
        v
    }

    /// Sentences: split on . ! ? and on a line break; a string with no end mark is one sentence.
    pub fn sentences(s: &str) -> Vec<String> {
        s.split(['.', '!', '?', '\n', ':'])
            .map(|x| x.trim().to_string())
            .filter(|x| !words(x).is_empty())
            .collect()
    }

    fn syllables(word: &str) -> usize {
        let w: String = word
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_lowercase())
            .collect();
        if w.is_empty() {
            return 0;
        }
        let mut n = 0;
        let mut prev = false;
        for c in w.chars() {
            let v = "aeiouy".contains(c);
            if v && !prev {
                n += 1;
            }
            prev = v;
        }
        if w.ends_with('e') && !w.ends_with("le") && n > 1 {
            n -= 1;
        }
        n.max(1)
    }

    /// Flesch-Kincaid grade: 0.39 * words/sentences + 11.8 * syllables/words - 15.59.
    pub fn grade(texts: &[String]) -> f64 {
        let (mut w, mut s, mut y) = (0usize, 0usize, 0usize);
        for t in texts {
            let ss = sentences(&strip_commands(t));
            s += ss.len();
            for sen in &ss {
                for word in words(sen) {
                    w += 1;
                    y += syllables(&word);
                }
            }
        }
        0.39 * (w as f64 / s as f64) + 11.8 * (y as f64 / w as f64) - 15.59
    }

    const BANNED: &[&str] = &[
        "sync",
        "mount",
        "credential",
        "device",
        "port",
        "fingerprint",
        "environment",
        "vm",
        "route",
        "udp",
        "nsg",
        "token",
        "key",
    ];

    /// Every banned word in `text` (whole words, any case, plural too), command text taken out first.
    pub fn banned_in(text: &str) -> Vec<String> {
        words(&strip_commands(text))
            .into_iter()
            .filter(|w| {
                let l = w.to_lowercase();
                BANNED.iter().any(|b| l == *b || l == format!("{b}s"))
            })
            .collect()
    }

    /// Every "machine" in `text` that is not "cloud machine".
    pub fn bare_machines(text: &str) -> Vec<String> {
        let w = words(&strip_commands(text));
        let mut bad = Vec::new();
        for (i, x) in w.iter().enumerate() {
            let l = x.to_lowercase();
            if (l == "machine" || l == "machines" || l.starts_with("machine's"))
                && !(i > 0 && w[i - 1].eq_ignore_ascii_case("cloud"))
            {
                bad.push(text.to_string());
            }
        }
        bad
    }

    /// The whole text must grade 5 or lower.
    pub fn check_grade(t: &[String]) {
        let g = grade(t);
        println!("reading grade {g:.2} over {} strings", t.len());
        assert!(g <= 5.0, "the grade is {g:.2}");
    }

    /// No sentence over twelve words.
    pub fn check_sentence_length(t: &[String]) {
        for t in t {
            for sen in sentences(&strip_commands(t)) {
                let n = words(&sen).len();
                assert!(n <= 12, "{n} words in \"{sen}\" (from \"{t}\")");
            }
        }
    }

    /// No banned word outside command text.
    pub fn check_no_banned_word(t: &[String]) {
        for t in t {
            let b = banned_in(t);
            assert!(b.is_empty(), "{b:?} in \"{t}\"");
        }
    }

    /// "machine" is only ever the cloud machine, and nothing is called a server, instance or host.
    pub fn check_machine_is_the_cloud_machine(t: &[String]) {
        for t in t {
            let b = bare_machines(t);
            assert!(b.is_empty(), "a bare machine in \"{t}\"");
            for w in words(t) {
                let l = w.to_lowercase();
                assert!(
                    !["server", "instance", "host"].contains(&l.as_str()),
                    "{l} in \"{t}\""
                );
            }
        }
    }
}

#[cfg(test)]
mod reading_tests {
    use super::reading::*;
    use super::*;

    fn texts() -> Vec<String> {
        all()
    }

    #[test]
    fn the_grade_function_puts_a_plain_sentence_low_and_a_heavy_one_high() {
        assert!(grade(&["The cat sat on the mat.".to_string()]) < 2.0);
        assert!(
            grade(&["Synchronization credentials authenticate heterogeneous environments simultaneously.".to_string()]) > 14.0
        );
    }

    #[test]
    fn the_command_text_is_taken_out_before_reading() {
        let s = strip_commands(&format!(
            "Share a folder with: {bin} share <folder>. Then rest.",
            bin = crate::provider::bin()
        ));
        assert_eq!(s, "Share a folder with: Then rest.");
        assert!(banned_in(&format!(
            "Open it with: {bin} mount bear",
            bin = crate::provider::bin()
        ))
        .is_empty());
        assert_eq!(banned_in("Open the mount now."), vec!["mount".to_string()]);
        assert!(strip_commands("It is in ~/cloud-bear now.").contains("now"));
    }

    #[test]
    fn reading_the_whole_setup_path_is_grade_five_or_lower() {
        check_grade(&texts());
    }

    #[test]
    fn reading_no_sentence_is_over_twelve_words() {
        check_sentence_length(&texts());
    }

    #[test]
    fn reading_no_banned_word_outside_command_text() {
        check_no_banned_word(&texts());
    }

    #[test]
    fn reading_machine_is_only_ever_the_cloud_machine() {
        check_machine_is_the_cloud_machine(&texts());
    }

    #[test]
    fn reading_every_error_has_an_action_verb() {
        let verbs = [
            "Try", "Check", "Wait", "Run", "Make", "Pick", "Give", "Tell", "Install", "Stop",
            "Type", "Do not", "Share", "Open", "Close", "Ask", "Use", "Update",
        ];
        let errors = [
            no_such_folder("/x"),
            not_a_folder("/x"),
            LINE_BREAK_IN_NAME.to_string(),
            format!("{EXPIRED_WHAT} {EXPIRED_TODO}"),
            TOO_MANY.to_string(),
            platform_answered(500),
            answer_had_no("address"),
            format!("{PINNED_DIFFERS_WHAT} {PINNED_DIFFERS_TODO}"),
            format!("{} {}", shown_differs_what(), shown_differs_todo()),
            bad_machine_code(),
            PIN_FORMAT.to_string(),
            NEED_CODE.to_string(),
            NOT_FOR_THAT.to_string(),
            format!("{} {NEED_CODE}", not_connected_what()),
            format!("{NO_ANSWER_NO_FOLDER_WHAT} {NO_ANSWER_NO_FOLDER_TODO}"),
            no_terminal_make_failed("/x"),
            no_terminal_check_failed("x."),
            old_service_failed("x"),
            service_failed("x"),
            fuse_needed(),
            service_signed_out(),
            service_open_failed("a", CHECK_MACHINE_ON),
            service_not_closed("a", SOME_NOT_SENT),
        ];
        for e in errors {
            assert!(
                verbs.iter().any(|v| e.contains(v)),
                "no action verb in \"{e}\""
            );
        }
    }

    #[test]
    fn reading_the_cards_words_are_the_exact_ones() {
        assert_eq!(BOX1, "Use a folder from my computer here");
        assert_eq!(BOX2, "Keep a folder here that my computer can open");
    }

    #[test]
    fn reading_the_check_bites_on_a_broken_line() {
        // the rule is real: each of these would fail it
        assert!(!banned_in("Your credential is saved.").is_empty());
        assert!(!bare_machines("Share a folder with this machine.").is_empty());
        let long =
            "One two three four five six seven eight nine ten eleven twelve thirteen.".to_string();
        assert!(words(&long).len() > 12);
        let heavy = vec!["Synchronization credentials authenticate heterogeneous environments simultaneously.".to_string(); 20];
        let mut t = texts();
        t.extend(heavy);
        assert!(grade(&t) > 5.0);
    }
}
