// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The Windows tools behind `mount`: Windows' own WebDAV client, driven with `net use`. The folder of a paired computer is served by link-mount's
//! WebDAV server on this computer's loopback (the same one a Mac opens with `mount_webdav`) and `net use X: <address>` makes it a drive letter, as
//! the ordinary user, with no driver and no administrator. `net use X: /delete` takes it away. Every call is a program run from the Windows system
//! folder with its own arguments, never `cmd` or a shell, and every wait has a deadline. The address holds the server's secret, so it is never printed or
//! logged: whatever a tool says is cleaned of it first.
//!
//! The calls Windows answers (`net.exe`, `sc.exe`, whether a drive is there) sit behind [`Sys`], so everything here builds and is tested on every system
//! with fakes; only a Windows computer has the real tools. Debug builds (the tests) can point at stand-in scripts with `AVR_WIN_TOOLS_DIR`.

use std::ffi::OsStr;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::toolrun::{run, scratch, secret_of, Done};

/// How long `net use <letter> <address>` may take (Windows fetches the first listing from the local server).
pub const MOUNT_WAIT: Duration = Duration::from_secs(30);
/// How long `net use <letter> /delete` may take.
pub const UNMOUNT_WAIT: Duration = Duration::from_secs(30);
/// How long the list of what is open may take (a dead drive can make Windows wait; it is not waited for).
pub const LIST_WAIT: Duration = Duration::from_secs(10);
const QUERY_WAIT: Duration = Duration::from_secs(10);
/// How long to wait for a drive to say whether it is there (a letter that was a network drive can make Windows wait; one that does not answer counts as taken).
const PROBE_WAIT: Duration = Duration::from_secs(2);

/// The letters a folder may open at, in the order they are tried: from the end of the alphabet down to E (A to D are the floppy, the system and the
/// disc drive on most computers).
pub const LETTERS: [char; 22] = [
    'Z', 'Y', 'X', 'W', 'V', 'U', 'T', 'S', 'R', 'Q', 'P', 'O', 'N', 'M', 'L', 'K', 'J', 'I', 'H',
    'G', 'F', 'E',
];

/// Whether Windows' WebDAV client (the WebClient service) is there to open a folder with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebClient {
    Running,
    /// Installed and not running. Windows starts it by itself when a folder is opened, unless it is disabled.
    Stopped,
    /// Not installed (a Windows Server without the WebDAV redirector).
    Missing,
    /// The service list could not be read: try anyway.
    Unknown,
}

/// What this program asks Windows. The real one runs the system's tools; the tests give a fake.
pub trait Sys: Send + Sync + Debug {
    /// `net.exe` with these arguments, at most `wait`; `clean` is removed from what it says.
    fn net(&self, args: &[String], wait: Duration, clean: &[&str]) -> Result<Done, String>;
    fn webclient(&self) -> WebClient;
    /// Is there a drive of this computer (a disk, a card, a mapped share) on this letter now?
    fn drive_exists(&self, letter: char) -> bool;
}

/// How the rest of the program holds the tools.
pub type Handle = Arc<dyn Sys>;

/// The system's own tools, by full path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tools {
    net: PathBuf,
    sc: PathBuf,
    /// Debug builds with stand-in tools: a drive is there when `drive-<letter>` is a file in this folder.
    stand_in: Option<PathBuf>,
}

impl Tools {
    /// `net.exe` and `sc.exe` from the Windows system folder, never found by searching the path or the current folder.
    #[cfg_attr(not(windows), allow(dead_code))] // only Windows uses the real ones
    pub fn system() -> Tools {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let dir = root.join("System32");
        Tools {
            net: dir.join("net.exe"),
            sc: dir.join("sc.exe"),
            stand_in: None,
        }
    }

    /// Stand-in tools in a folder (`net`, `sc`): how the tests play Windows.
    #[cfg(debug_assertions)]
    pub fn from_dir(dir: &Path) -> Tools {
        Tools {
            net: dir.join("net"),
            sc: dir.join("sc"),
            stand_in: Some(dir.to_path_buf()),
        }
    }
}

impl Sys for Tools {
    fn net(&self, args: &[String], wait: Duration, clean: &[&str]) -> Result<Done, String> {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        run(&self.net, &args, wait, &scratch("net"), clean)
    }

    fn webclient(&self) -> WebClient {
        let args = [OsStr::new("query"), OsStr::new("WebClient")];
        parse_sc(&run(&self.sc, &args, QUERY_WAIT, &scratch("sc"), &[]))
    }

    fn drive_exists(&self, letter: char) -> bool {
        if let Some(dir) = &self.stand_in {
            return dir.join(format!("drive-{letter}")).exists();
        }
        // A letter that was a network drive can make Windows wait a long time: the answer is asked for in a thread and a silence counts as "there".
        let (tx, rx) = std::sync::mpsc::channel();
        let root = format!("{letter}:\\");
        std::thread::spawn(move || {
            let _ = tx.send(Path::new(&root).exists());
        });
        rx.recv_timeout(PROBE_WAIT).unwrap_or(true)
    }
}

/// What `sc query WebClient` said.
fn parse_sc(said: &Result<Done, String>) -> WebClient {
    let Ok(d) = said else {
        return WebClient::Unknown;
    };
    if d.code == Some(1060) {
        return WebClient::Missing; // ERROR_SERVICE_DOES_NOT_EXIST
    }
    if !d.ok {
        return WebClient::Unknown;
    }
    // `        STATE              : 4  RUNNING`: the number is what is read (1 stopped, 4 running)
    let state = d
        .said
        .lines()
        .find(|l| l.trim_start().starts_with("STATE"))
        .and_then(|l| l.split_once(':'))
        .and_then(|(_, r)| r.split_whitespace().next())
        .and_then(|n| n.parse::<u32>().ok());
    match state {
        Some(4) => WebClient::Running,
        Some(_) => WebClient::Stopped,
        None => WebClient::Unknown,
    }
}

// ---- letters ----

/// The letter a person asked for: `X`, `x:` or `X:\`, nothing else (a folder is not a place a Windows folder opens at).
pub fn parse_letter(s: &str) -> Result<char, String> {
    let t = s.trim();
    let t = t
        .strip_suffix('\\')
        .or_else(|| t.strip_suffix('/'))
        .unwrap_or(t);
    let t = t.strip_suffix(':').unwrap_or(t);
    let mut cs = t.chars();
    match (cs.next(), cs.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() && LETTERS.contains(&c.to_ascii_uppercase()) => {
            Ok(c.to_ascii_uppercase())
        }
        _ => Err(format!(
            "on Windows a folder opens as a drive letter: give one from E to Z (for example `{bin} mount <computer> X:`), not \"{s}\"",
            bin = bin()
        )),
    }
}

/// One line of `net use`: a drive letter and what it is connected to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapped {
    pub letter: char,
    /// `OK`, `Disconnected`, `Unavailable` (the words of Windows' language; not read).
    pub status: String,
    pub remote: String,
}

/// The drive letters in the text of `net use`:
/// `OK           Z:        \\127.0.0.1@50123\<secret>\    Microsoft Web Client Network`. A remote that does not fit on the line is on the next one.
pub fn parse_net_use(text: &str) -> Vec<Mapped> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let toks: Vec<&str> = l.split_whitespace().collect();
        let Some(at) = toks.iter().position(|t| {
            let b = t.as_bytes();
            b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
        }) else {
            continue;
        };
        let remote = toks
            .get(at + 1)
            .copied()
            .or_else(|| lines.get(i + 1).and_then(|n| n.split_whitespace().next()));
        let Some(remote) = remote.filter(|r| r.starts_with("\\\\")) else {
            continue;
        };
        out.push(Mapped {
            letter: toks[at].as_bytes()[0].to_ascii_uppercase() as char,
            status: toks[..at].join(" "),
            remote: remote.to_string(),
        });
    }
    out
}

/// Is this drive the folder of the server on `port`? Windows writes a WebDAV address on a port as `\\127.0.0.1@<port>\<path>`.
pub fn is_ours(m: &Mapped, port: u16) -> bool {
    m.remote
        .to_ascii_lowercase()
        .starts_with(&format!("\\\\127.0.0.1@{port}\\"))
}

/// Is the folder of the server on `port` open at `letter` in this `net use` text?
pub fn is_open(text: &str, port: u16, letter: char) -> bool {
    parse_net_use(text)
        .iter()
        .any(|m| m.letter == letter && is_ours(m, port))
}

/// The letter to open at: the one asked for, which must be free, or the first free one (no more drives are probed once it is found).
fn pick(sys: &dyn Sys, listing: Option<&str>, asked: Option<char>) -> Result<char, String> {
    let mapped = listing.map(parse_net_use).unwrap_or_default();
    let busy = |l: char| -> Option<String> {
        if let Some(m) = mapped.iter().find(|m| m.letter == l) {
            // what it is connected to is not said: it may hold a secret
            return Some(format!(
                "{l}: is already a connected {}",
                if m.remote.starts_with("\\\\127.0.0.1@") {
                    "folder of a paired computer"
                } else {
                    "network drive"
                }
            ));
        }
        sys.drive_exists(l)
            .then(|| format!("{l}: is already a drive of this computer"))
    };
    if let Some(l) = asked {
        return match busy(l) {
            Some(why) => Err(format!(
                "{why}; give another letter, or none to take the first free one"
            )),
            None => Ok(l),
        };
    }
    LETTERS
        .iter()
        .copied()
        .find(|l| busy(*l).is_none())
        .ok_or_else(|| "every drive letter from E to Z is in use; disconnect one (for example `net use X: /delete`) and try again".into())
}

// ---- words ----

fn bin() -> &'static str {
    crate::provider::bin()
}

/// Said when the WebClient service is not installed.
pub fn missing_words() -> String {
    format!(
        "this Windows has no WebClient service, which opens a folder in place. On Windows Server it comes with the WebDAV Redirector feature \
         (PowerShell as administrator: Install-WindowsFeature WebDAV-Redirector -Restart). Until then copy files with {bin} cp, or open a shell with {bin} shell.",
        bin = bin()
    )
}

/// Said when a folder did not open and the WebClient service may be why.
pub fn start_words() -> String {
    format!(
        "Windows opens a folder through its WebClient service, and it is not running. Start it from a PowerShell opened as administrator: Start-Service WebClient \
         (or in a Command Prompt opened as administrator: net start webclient). Then run `{bin} mount` again. If it says the service is disabled: \
         Set-Service WebClient -StartupType Manual.",
        bin = bin()
    )
}

/// The limits of opening a folder through Windows' WebDAV client, in plain words: said after a folder opened and in the help text.
pub fn limits_words() -> Vec<String> {
    vec![
        "Windows opens this folder through its built-in WebDAV client, which has limits:".into(),
        "  - The WebClient service must be running. If a folder does not open, start it from a PowerShell opened as administrator: Start-Service WebClient".into(),
        format!(
            "  - Windows refuses files over 50 MB by default (a copy fails with \"The file size exceeds the limit allowed and cannot be saved\"). Move big files with {bin} cp; an administrator can raise the limit (FileSizeLimitInBytes of the WebClient service).",
            bin = bin()
        ),
        "  - A big folder is slow: Windows asks for every listing and fetches a file whole when it opens it.".into(),
        "  - Microsoft has marked WebDAV in Windows as deprecated. It works today and may be taken out of a later Windows.".into(),
    ]
}

/// The number in the first line of what `net` said when it failed (`System error 67 has occurred.`: the number is the same in every language, the words are not).
fn system_error(said: &str) -> Option<u32> {
    said.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?
        .split_whitespace()
        .find_map(|w| w.trim_end_matches('.').parse::<u32>().ok())
}

/// The reason in what `net` said: its last line (the first says only that an error happened), cut short.
fn reason(said: &str) -> String {
    let last = said
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("");
    let end = last.floor_char_boundary(300);
    last[..end].to_string()
}

/// A tool's words with the addresses in `clean` (and the server's secret) taken out, and any other loopback address it echoes (the tool should
/// have done it; this is the second line of defence, and the only one for a drive whose address is not known).
fn scrubbed(text: &str, clean: &[&str]) -> String {
    let mut t = text.to_string();
    for c in clean.iter().filter(|c| !c.is_empty()) {
        t = t.replace(c, "(local address)");
    }
    t = hex_runs_out(&t);
    t.split_inclusive(char::is_whitespace)
        .map(|w| {
            let lower = w.to_ascii_lowercase();
            if lower.contains("127.0.0.1@") || lower.contains("://127.0.0.1") {
                let tail = &w[w.trim_end().len()..];
                format!("(local address){tail}")
            } else {
                w.to_string()
            }
        })
        .collect()
}

/// A run of 32 or more hex digits taken out: the shape of the server's secret, for when the address it was in is not known.
fn hex_runs_out(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        out.push_str(if run.len() >= 32 {
            "(local address)"
        } else {
            run
        });
        run.clear();
    };
    for c in text.chars() {
        if c.is_ascii_hexdigit() {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// The server's secret in a drive's remote (`\\127.0.0.1@50123\<secret>\`).
fn remote_secret(remote: &str) -> &str {
    remote
        .trim_start_matches('\\')
        .split('\\')
        .nth(1)
        .unwrap_or("")
}

// ---- the calls ----

/// What `net use` lists now, whole; `None` when it could not be asked (which is not an empty list).
pub fn list(sys: &dyn Sys) -> Option<String> {
    sys.net(&["use".into()], LIST_WAIT, &[])
        .ok()
        .filter(|d| d.ok)
        .map(|d| d.said)
}

/// Is the folder of the server on `port` open at `letter` now? `None` when Windows could not be asked.
pub fn open_now(sys: &dyn Sys, port: u16, letter: char) -> Option<bool> {
    list(sys).map(|t| is_open(&t, port, letter))
}

/// The arguments of `net` that open `url` at `letter`: one each, whatever is in them. `/persistent:no`: not made again at the next sign-in, when the server is gone.
pub fn mount_args(letter: char, url: &str) -> Vec<String> {
    vec![
        "use".into(),
        format!("{letter}:"),
        url.to_string(),
        "/persistent:no".into(),
    ]
}

/// The letter to open a folder at: the one asked for (it must be free), or the first free one.
pub fn choose(sys: &dyn Sys, asked: Option<char>) -> Result<char, String> {
    let listing = list(sys);
    pick(sys, listing.as_deref(), asked)
}

/// Open `url` (the loopback server) as the drive `letter`.
pub fn mount(sys: &dyn Sys, url: &str, letter: char) -> Result<(), String> {
    let wc = sys.webclient();
    if wc == WebClient::Missing {
        return Err(missing_words());
    }
    let clean = [url, secret_of(url)];
    match sys.net(&mount_args(letter, url), MOUNT_WAIT, &clean) {
        // a tool that did not finish: Windows is not answering (a hung WebClient, a server that does not reply)
        Err(e) => Err(format!(
            "Windows did not open the folder: {}. Is the WebClient service stuck? Try again; if it does not help, restart it from a PowerShell opened as administrator: Restart-Service WebClient",
            scrubbed(&e, &clean)
        )),
        Ok(d) if d.ok => Ok(()),
        Ok(d) => {
            let said = scrubbed(&d.said, &clean);
            Err(match system_error(&said) {
                // ERROR_BAD_NETPATH, ERROR_BAD_NET_NAME, ERROR_BAD_DEV_TYPE: the client that speaks WebDAV did not answer
                Some(53 | 66 | 67) => start_words(),
                // ERROR_ALREADY_ASSIGNED: the letter was taken between the choice and now
                Some(85) => format!("{letter}: is already in use; give another letter"),
                Some(5) => "Windows refused to open the folder (access denied)".into(),
                _ => {
                    let r = reason(&said);
                    let mut w = if r.is_empty() {
                        "Windows could not open the folder".to_string()
                    } else {
                        format!("Windows could not open the folder: {r}")
                    };
                    if wc != WebClient::Running {
                        w = format!("{w}. {}", start_words());
                    }
                    w
                }
            })
        }
    }
}

/// Disconnect `letter` (`force`: even with files open in it, and when the server behind it is gone). What it says is cleaned of the address the
/// drive is connected to, which holds the server's secret.
pub fn unmount(sys: &dyn Sys, letter: char, force: bool) -> Result<(), String> {
    let text = list(sys).unwrap_or_default();
    let remote = parse_net_use(&text)
        .into_iter()
        .find(|m| m.letter == letter)
        .map(|m| m.remote);
    disconnect(sys, letter, force, remote.as_deref())
}

/// `net use <letter> /delete`, its words cleaned of `remote` (the drive's address, when it is known) and of the secret in it.
fn disconnect(
    sys: &dyn Sys,
    letter: char,
    force: bool,
    remote: Option<&str>,
) -> Result<(), String> {
    let mut args = vec!["use".to_string(), format!("{letter}:"), "/delete".into()];
    if force {
        args.push("/y".into());
    }
    let remote = remote.unwrap_or("");
    let clean = [remote, remote_secret(remote)];
    match sys.net(&args, UNMOUNT_WAIT, &clean) {
        Err(e) => Err(format!(
            "Windows did not disconnect {letter}: ({})",
            scrubbed(&e, &clean)
        )),
        Ok(d) if d.ok => Ok(()),
        Ok(d) => match system_error(&d.said) {
            Some(2250) => Ok(()), // ERROR_NOT_CONNECTED: already gone
            Some(2401) => Err(format!(
                "{letter}: is in use; close what is open in it (a terminal or an Explorer window in that drive counts) and try again"
            )),
            _ => Err(format!(
                "could not close {letter}: {}",
                reason(&scrubbed(&d.said, &clean))
            )),
        },
    }
}

/// Disconnect `letter`, but only when it is the folder of the server on `port`: a drive that is not ours is never touched.
pub fn unmount_ours(sys: &dyn Sys, letter: char, port: u16, force: bool) -> Result<(), String> {
    let Some(text) = list(sys) else {
        return Err("Windows could not say what is connected just now, so nothing was disconnected; try again".into());
    };
    let ours = parse_net_use(&text)
        .into_iter()
        .find(|m| m.letter == letter && is_ours(m, port));
    let Some(ours) = ours else {
        return Err(format!(
            "{letter}: is not a folder this program opened; it was left alone"
        ));
    };
    disconnect(sys, letter, force, Some(&ours.remote))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    const URL: &str = "http://127.0.0.1:50123/0123456789abcdef0123456789abcdef/";
    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    /// Windows, as the tests want it: what `net use` lists, which drives exist, and the answers to the calls made.
    #[derive(Debug)]
    struct Fake {
        webclient: WebClient,
        drives: Vec<char>,
        /// The letters asked about, in order.
        probes: Mutex<Vec<char>>,
        listing: Mutex<Option<String>>,
        answers: Mutex<VecDeque<Result<Done, String>>>,
        calls: Mutex<Vec<Vec<String>>>,
    }

    fn said(ok: bool, code: i32, text: &str) -> Result<Done, String> {
        Ok(Done {
            ok,
            code: Some(code),
            said: text.to_string(),
        })
    }

    fn fake() -> Fake {
        Fake {
            webclient: WebClient::Running,
            drives: vec!['C'],
            probes: Mutex::new(Vec::new()),
            listing: Mutex::new(Some(String::new())),
            answers: Mutex::new(VecDeque::new()),
            calls: Mutex::new(Vec::new()),
        }
    }

    impl Fake {
        fn answer(self, a: Result<Done, String>) -> Fake {
            self.answers.lock().unwrap().push_back(a);
            self
        }
        fn listing(self, t: &str) -> Fake {
            *self.listing.lock().unwrap() = Some(t.to_string());
            self
        }
        /// The calls that were not a list.
        fn acts(&self) -> Vec<Vec<String>> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.as_slice() != ["use"])
                .cloned()
                .collect()
        }
    }

    impl Sys for Fake {
        fn net(&self, args: &[String], _: Duration, clean: &[&str]) -> Result<Done, String> {
            self.calls.lock().unwrap().push(args.to_vec());
            if args == ["use"] {
                return match self.listing.lock().unwrap().clone() {
                    Some(t) => said(true, 0, &t),
                    None => Err("net did not finish within 10 seconds".into()),
                };
            }
            let mut a = self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| said(true, 0, "The command completed successfully."));
            if let Ok(d) = &mut a {
                for c in clean.iter().filter(|c| !c.is_empty()) {
                    d.said = d.said.replace(c, "(local address)");
                }
            }
            a
        }
        fn webclient(&self) -> WebClient {
            self.webclient
        }
        fn drive_exists(&self, l: char) -> bool {
            self.probes.lock().unwrap().push(l);
            self.drives.contains(&l)
        }
    }

    const LISTING: &str = "\
New connections will be remembered.\r\n\
\r\n\
Status       Local     Remote                    Network\r\n\
\r\n\
-------------------------------------------------------------------------------\r\n\
OK           Z:        \\\\127.0.0.1@50123\\0123456789abcdef0123456789abcdef\\\r\n\
                                                Microsoft Web Client Network\r\n\
Disconnected Y:        \\\\nas\\share              Microsoft Windows Network\r\n\
Unavailable  X:        \\\\127.0.0.1@50999\\ffffffffffffffffffffffffffffffff\\ Microsoft Web Client Network\r\n\
OK                     \\\\nas\\ipc$                Microsoft Windows Network\r\n\
The command completed successfully.\r\n";

    // ---- the letter ----

    #[test]
    fn a_letter_is_taken_in_every_way_it_is_typed_and_nothing_else() {
        for (typed, want) in [
            ("x", 'X'),
            ("X:", 'X'),
            ("x:\\", 'X'),
            (" Z: ", 'Z'),
            ("e", 'E'),
        ] {
            assert_eq!(parse_letter(typed), Ok(want), "{typed}");
        }
        for bad in [
            "",
            "AB",
            "1",
            "C:\\Users",
            "\\\\server\\share",
            "/home/me/x",
            "a",
            "C:",
            "D",
            "ä",
        ] {
            let e = parse_letter(bad).unwrap_err();
            assert!(e.contains("from E to Z"), "{bad}: {e}");
        }
    }

    #[test]
    fn the_first_free_letter_from_z_down_is_taken_and_busy_ones_are_skipped() {
        assert_eq!(choose(&fake(), None), Ok('Z'));
        // Z is a connected folder, Y a network drive, X remembered but unavailable, W a disk of this computer
        let mut f = fake().listing(LISTING);
        f.drives.push('W');
        assert_eq!(choose(&f, None), Ok('V'));
        assert_eq!(
            *f.probes.lock().unwrap(),
            ['W', 'V'],
            "only the letters the list did not already say are in use are probed, and no more once one is free"
        );
        // the first free letter is the only one probed
        let f = fake();
        assert_eq!(choose(&f, None), Ok('Z'));
        assert_eq!(*f.probes.lock().unwrap(), ['Z']);
        // a list that could not be had is not a reason to refuse: the drives themselves are looked at
        let f = fake();
        *f.listing.lock().unwrap() = None;
        assert_eq!(choose(&f, None), Ok('Z'));
    }

    #[test]
    fn a_letter_that_was_asked_for_and_is_in_use_is_refused_with_the_reason_and_nothing_is_run() {
        let f = fake().listing(LISTING);
        let e = choose(&f, Some('Z')).unwrap_err();
        assert!(
            e.contains("Z: is already a connected folder of a paired computer"),
            "{e}"
        );
        assert!(e.contains("give another letter"), "{e}");
        let e = choose(&f, Some('Y')).unwrap_err();
        assert!(e.contains("Y: is already a connected network drive"), "{e}");
        let mut f2 = fake();
        f2.drives.push('E');
        let e = choose(&f2, Some('E')).unwrap_err();
        assert!(e.contains("E: is already a drive of this computer"), "{e}");
        assert!(
            f.acts().is_empty() && f2.acts().is_empty(),
            "no net use was started"
        );
        // a free one that was asked for is the one used
        assert_eq!(choose(&f, Some('M')), Ok('M'));
    }

    #[test]
    fn with_every_letter_in_use_it_says_so() {
        let mut f = fake();
        f.drives = LETTERS.to_vec();
        let e = choose(&f, None).unwrap_err();
        assert!(
            e.contains("every drive letter from E to Z is in use"),
            "{e}"
        );
    }

    #[test]
    fn a_letter_windows_says_is_in_use_after_all_is_said_and_not_changed() {
        let f = fake().answer(said(
            false,
            2,
            "System error 85 has occurred.\r\n\r\nThe local device name is already in use.\r\n",
        ));
        let e = mount(&f, URL, 'Q').unwrap_err();
        assert!(e.contains("Q: is already in use"), "{e}");
        assert_eq!(f.acts().len(), 1);
    }

    // ---- the command ----

    #[test]
    fn the_address_is_one_argument_whatever_is_in_it() {
        assert_eq!(
            mount_args('Z', URL),
            vec!["use", "Z:", URL, "/persistent:no"]
        );
        let odd = "http://127.0.0.1:1/a b\"c & d %PATH% ^/";
        let a = mount_args('Q', odd);
        assert_eq!(a.len(), 4);
        assert_eq!(a[2], odd);
        // no shell word, no credential, no prompt for one
        assert!(!a
            .iter()
            .any(|x| x.starts_with("/user") || x == "*" || x == "cmd"));
    }

    // ---- WebClient ----

    #[test]
    fn a_missing_webclient_service_stops_before_anything_is_run_and_says_how_to_get_it() {
        let mut f = fake();
        f.webclient = WebClient::Missing;
        let e = mount(&f, URL, 'Z').unwrap_err();
        assert!(e.contains("no WebClient service"), "{e}");
        assert!(
            e.contains("Install-WindowsFeature WebDAV-Redirector"),
            "{e}"
        );
        assert!(
            f.calls.lock().unwrap().is_empty(),
            "nothing was asked of net"
        );
    }

    #[test]
    fn a_stopped_webclient_is_tried_anyway_and_only_a_failure_says_how_to_start_it() {
        // Windows starts the service when a folder is opened: success is success
        let mut f = fake();
        f.webclient = WebClient::Stopped;
        assert_eq!(mount(&f, URL, 'Z'), Ok(()));
        assert_eq!(f.acts(), vec![mount_args('Z', URL)]);
        // error 67 is what a service that is not running gives
        let mut f = fake().answer(said(
            false,
            2,
            "System error 67 has occurred.\r\n\r\nThe network name cannot be found.\r\n",
        ));
        f.webclient = WebClient::Stopped;
        let e = mount(&f, URL, 'Z').unwrap_err();
        assert!(e.contains("Start-Service WebClient"), "{e}");
        assert!(e.contains("net start webclient"), "{e}");
        assert!(e.contains("administrator"), "{e}");
        // another error with a stopped service adds the same help
        let other = "System error 1219 has occurred.\r\n\r\nSomething else.\r\n";
        let mut f = fake().answer(said(false, 2, other));
        f.webclient = WebClient::Stopped;
        let e = mount(&f, URL, 'Z').unwrap_err();
        assert!(
            e.starts_with("Windows could not open the folder: Something else."),
            "{e}"
        );
        assert!(e.contains("Start-Service WebClient"), "{e}");
        // the same error with a running service is only said
        let f = fake().answer(said(false, 2, other));
        let e = mount(&f, URL, 'Z').unwrap_err();
        assert_eq!(e, "Windows could not open the folder: Something else.");
    }

    #[test]
    fn the_error_number_is_read_in_any_language() {
        assert_eq!(
            system_error(
                "System error 67 has occurred.\r\n\r\nThe network name cannot be found.\r\n"
            ),
            Some(67)
        );
        assert_eq!(system_error("\r\nSystemfehler 85 aufgetreten.\r\n\r\nDer lokale Gerätename wird bereits verwendet.\r\n"), Some(85));
        assert_eq!(system_error("Erreur système 2401."), Some(2401));
        assert_eq!(system_error("The command completed successfully."), None);
        assert_eq!(system_error(""), None);
    }

    #[test]
    fn what_sc_says_is_read_by_its_number_and_a_missing_service_by_its_code() {
        let ok = |text: &str| parse_sc(&said(true, 0, text));
        assert_eq!(ok("SERVICE_NAME: WebClient\r\n        TYPE               : 20  WIN32_SHARE_PROCESS\r\n        STATE              : 4  RUNNING\r\n"), WebClient::Running);
        assert_eq!(
            ok("        STATE              : 1  STOPPED\r\n"),
            WebClient::Stopped
        );
        assert_eq!(
            ok("        STATE              : 2  START_PENDING\r\n"),
            WebClient::Stopped
        );
        assert_eq!(ok("nothing like it"), WebClient::Unknown);
        assert_eq!(
            parse_sc(&said(
                false,
                1060,
                "The specified service does not exist as an installed service."
            )),
            WebClient::Missing
        );
        assert_eq!(
            parse_sc(&said(false, 5, "Access is denied.")),
            WebClient::Unknown
        );
        assert_eq!(
            parse_sc(&Err("sc did not finish within 10 seconds".into())),
            WebClient::Unknown
        );
    }

    #[test]
    fn the_limits_are_said_in_plain_words() {
        let all = limits_words().join("\n");
        assert!(all.contains("WebClient service must be running"), "{all}");
        assert!(all.contains("Start-Service WebClient"), "{all}");
        assert!(all.contains("over 50 MB"), "{all}");
        assert!(all.contains(" cp"), "{all}");
        assert!(all.contains("slow"), "{all}");
        assert!(all.contains("deprecated"), "{all}");
    }

    // ---- what is said ----

    #[test]
    fn the_secret_and_the_address_are_never_in_what_is_said() {
        let f = fake().answer(said(
            false,
            2,
            &format!(
                "System error 1 has occurred.\r\n\r\nCould not open {URL} at all ({SECRET}).\r\n"
            ),
        ));
        let e = mount(&f, URL, 'Z').unwrap_err();
        assert!(!e.contains(SECRET) && !e.contains("127.0.0.1"), "{e}");
        assert!(e.contains("(local address)"), "{e}");
        // a tool that did not clean it itself is cleaned here
        #[derive(Debug)]
        struct Leaky;
        impl Sys for Leaky {
            fn net(&self, a: &[String], _: Duration, _: &[&str]) -> Result<Done, String> {
                if a == ["use"] {
                    return said(true, 0, "");
                }
                said(
                    false,
                    2,
                    &format!("System error 1 has occurred.\r\n\r\nno {URL}\r\n"),
                )
            }
            fn webclient(&self) -> WebClient {
                WebClient::Running
            }
            fn drive_exists(&self, _: char) -> bool {
                false
            }
        }
        let e = mount(&Leaky, URL, 'Z').unwrap_err();
        assert!(!e.contains(SECRET), "{e}");
        let e = mount(&fake().answer(Err(format!("net said {URL}"))), URL, 'Z').unwrap_err();
        assert!(!e.contains(SECRET), "{e}");
    }

    #[test]
    fn a_net_that_does_not_answer_is_reported_plainly() {
        let f = fake().answer(Err("net.exe did not finish within 30 seconds".into()));
        let e = mount(&f, URL, 'Z').unwrap_err();
        assert!(
            e.starts_with(
                "Windows did not open the folder: net.exe did not finish within 30 seconds."
            ),
            "{e}"
        );
        assert!(e.contains("Restart-Service WebClient"), "{e}");
        // and a list that could not be had is not a list without the folder
        let f = fake();
        *f.listing.lock().unwrap() = None;
        assert_eq!(open_now(&f, 50123, 'Z'), None);
        let e = unmount_ours(&f, 'Z', 50123, false).unwrap_err();
        assert!(e.contains("nothing was disconnected"), "{e}");
        assert!(f.acts().is_empty());
    }

    // ---- the list ----

    #[test]
    fn net_use_lists_the_drives_with_what_they_are_connected_to() {
        let m = parse_net_use(LISTING);
        assert_eq!(
            m.iter()
                .map(|m| (m.letter, m.status.as_str()))
                .collect::<Vec<_>>(),
            [('Z', "OK"), ('Y', "Disconnected"), ('X', "Unavailable")]
        );
        assert!(is_ours(&m[0], 50123) && !is_ours(&m[0], 50124));
        assert!(!is_ours(&m[1], 50123), "a network drive is not ours");
        assert!(is_ours(&m[2], 50999));
        assert!(parse_net_use("").is_empty());
        assert!(parse_net_use("There are no entries in the list.").is_empty());
    }

    #[test]
    fn a_folder_is_open_only_for_our_port_and_letter() {
        assert!(is_open(LISTING, 50123, 'Z'));
        assert!(!is_open(LISTING, 50123, 'Y'), "another letter");
        assert!(!is_open(LISTING, 50124, 'Z'), "another port");
        assert!(!is_open(LISTING, 445, 'Y'), "a share that is not ours");
        assert!(!is_open("", 50123, 'Z'));
    }

    // ---- unmount ----

    #[test]
    fn unmount_removes_our_letter_and_only_ours() {
        let f = fake().listing(LISTING);
        unmount_ours(&f, 'Z', 50123, false).unwrap();
        assert_eq!(f.acts(), vec![vec!["use", "Z:", "/delete"]]);
        // forced: Windows is told yes to closing what is open
        let f = fake().listing(LISTING);
        unmount_ours(&f, 'Z', 50123, true).unwrap();
        assert_eq!(f.acts(), vec![vec!["use", "Z:", "/delete", "/y"]]);
        // a network drive, a letter nobody uses, another server's folder: left alone
        for (letter, port) in [('Y', 50123), ('Q', 50123), ('Z', 50999), ('X', 50123)] {
            let f = fake().listing(LISTING);
            let e = unmount_ours(&f, letter, port, true).unwrap_err();
            assert!(e.contains("is not a folder this program opened"), "{e}");
            assert!(f.acts().is_empty(), "{letter}: nothing was deleted");
        }
    }

    #[test]
    fn unmount_says_when_files_are_open_and_is_content_when_it_is_already_gone() {
        let f = fake().answer(said(
            false,
            2,
            "System error 2401 has occurred.\r\n\r\nThere are open files.\r\n",
        ));
        let e = unmount(&f, 'Z', false).unwrap_err();
        assert!(e.contains("Z: is in use; close what is open in it"), "{e}");
        let f = fake().answer(said(
            false,
            2,
            "System error 2250 has occurred.\r\n\r\nThe network connection could not be found.\r\n",
        ));
        assert!(unmount(&f, 'Z', true).is_ok());
        let f = fake().answer(said(
            false,
            2,
            "System error 59 has occurred.\r\n\r\nAn unexpected network error occurred.\r\n",
        ));
        assert_eq!(
            unmount(&f, 'Z', true).unwrap_err(),
            "could not close Z: An unexpected network error occurred."
        );
        let f = fake().answer(Err("net.exe did not finish within 30 seconds".into()));
        assert!(unmount(&f, 'Z', true)
            .unwrap_err()
            .contains("did not finish within 30 seconds"));
    }

    /// A tool that ignores what it is asked to clean, and says what it is told to.
    #[derive(Debug)]
    struct Leaky {
        listing: Option<String>,
        said: Result<Done, String>,
    }
    impl Sys for Leaky {
        fn net(&self, a: &[String], _: Duration, _: &[&str]) -> Result<Done, String> {
            if a == ["use"] {
                return match &self.listing {
                    Some(t) => said(true, 0, t),
                    None => Err("net did not finish within 10 seconds".into()),
                };
            }
            match &self.said {
                Ok(d) => said(d.ok, d.code.unwrap_or(2), &d.said),
                Err(e) => Err(e.clone()),
            }
        }
        fn webclient(&self) -> WebClient {
            WebClient::Running
        }
        fn drive_exists(&self, _: char) -> bool {
            false
        }
    }

    #[test]
    fn a_disconnect_that_fails_does_not_say_the_secret() {
        let remote = format!("\\\\127.0.0.1@50123\\{SECRET}\\");
        for answer in [
            said(
                false,
                2,
                &format!("System error 59 has occurred.\r\n\r\nCould not reach {remote} now.\r\n"),
            ),
            said(
                false,
                2,
                &format!("System error 59 has occurred.\r\n\r\nCould not reach {SECRET} now.\r\n"),
            ),
            Err(format!("net said {remote}")),
        ] {
            // by our own mapping, and the plain disconnect used when a folder fails to open
            let f = Leaky {
                listing: Some(LISTING.into()),
                said: answer.clone(),
            };
            for e in [
                unmount_ours(&f, 'Z', 50123, true).unwrap_err(),
                unmount(&f, 'Z', true).unwrap_err(),
            ] {
                assert!(!e.contains(SECRET) && !e.contains("127.0.0.1"), "{e}");
            }
            // the list could not be had, so the address is not known: an address in what it says is still taken out
            let f = Leaky {
                listing: None,
                said: answer,
            };
            let e = unmount(&f, 'Z', true).unwrap_err();
            assert!(!e.contains(SECRET) && !e.contains("127.0.0.1"), "{e}");
        }
        // the words around it stay
        let f = Leaky {
            listing: Some(LISTING.into()),
            said: said(
                false,
                2,
                &format!("System error 59 has occurred.\r\n\r\nCould not reach {remote} now.\r\n"),
            ),
        };
        let e = unmount_ours(&f, 'Z', 50123, true).unwrap_err();
        assert!(
            e.starts_with("could not close Z: ") && e.contains("(local address)"),
            "{e}"
        );
    }

    // ---- the real tools, played by scripts (Linux and Mac) ----

    #[cfg(unix)]
    mod scripts {
        use super::*;
        use std::time::Instant;

        fn script(dir: &Path, name: &str, body: &str) {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn tmp(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("avr-win-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        #[test]
        fn net_gets_plain_arguments_and_the_secret_is_cleaned_out_of_what_it_says() {
            let d = tmp("args");
            let log = d.join("argv");
            // a mount fails and says its address
            script(
                &d,
                "net",
                &format!(
                    "for a in \"$@\"; do printf '%s\\n' \"$a\" >> {}; done; [ -n \"$2\" ] && echo \"System error 1 has occurred. $3\" >&2 && exit 2; exit 0",
                    log.display()
                ),
            );
            script(&d, "sc", "echo '        STATE              : 4  RUNNING'");
            let t = Tools::from_dir(&d);
            assert_eq!(t.webclient(), WebClient::Running);
            let e = mount(&t, URL, 'Q').unwrap_err();
            assert!(!e.contains(SECRET), "{e}");
            let got = std::fs::read_to_string(&log).unwrap();
            let lines: Vec<&str> = got.lines().collect();
            // the mount, one argument each
            assert_eq!(lines, ["use", "Q:", URL, "/persistent:no"], "{got}");
            let _ = std::fs::remove_dir_all(d);
        }

        /// A console tool speaks the computer's code page: bytes that are not UTF-8 around the drive's row do not take the row away.
        #[test]
        fn a_list_with_bytes_that_are_not_utf_8_still_has_its_drive_rows() {
            let d = tmp("oem");
            script(
                &d,
                "net",
                "printf 'Nouvelles connexions \\202t\\202 m\\202moris\\202es.\\n'; printf 'OK           Z:        \\\\\\\\127.0.0.1@50123\\\\0123456789abcdef0123456789abcdef\\\\\\n'; printf 'Commande ex\\202cut\\202e.\\n'",
            );
            let t = Tools::from_dir(&d);
            let text = list(&t).expect("the list is had");
            assert!(is_open(&text, 50123, 'Z'), "{text}");
            assert_eq!(open_now(&t, 50123, 'Z'), Some(true));
            let _ = std::fs::remove_dir_all(d);
        }

        #[test]
        fn a_net_that_never_finishes_is_stopped_and_said_so_within_its_deadline() {
            let d = tmp("slow");
            script(&d, "net", "sleep 30");
            let t = Tools::from_dir(&d);
            let began = Instant::now();
            let e = t
                .net(
                    &["use".into(), "Z:".into()],
                    Duration::from_millis(300),
                    &[],
                )
                .unwrap_err();
            assert!(e.contains("did not finish within"), "{e}");
            assert!(began.elapsed() < Duration::from_secs(5));
            let _ = std::fs::remove_dir_all(d);
        }

        #[test]
        fn a_drive_is_there_when_the_stand_in_says_so() {
            let d = tmp("drive");
            std::fs::write(d.join("drive-Z"), "").unwrap();
            let t = Tools::from_dir(&d);
            assert!(t.drive_exists('Z') && !t.drive_exists('Y'));
            let _ = std::fs::remove_dir_all(d);
        }
    }
}
