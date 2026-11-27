// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The everyday commands: `setup`, `status`, `share`, `stop` and the service wiring.
//! Everything here takes an `Env` (paths, the service manager, who is typing) so tests can drive it.

use std::io::Write;
use std::path::{Path, PathBuf};

use link_core::{KeyPair, PublicKey};

use crate::cloud;
use crate::config::Config;
use crate::keys::{Input, Stop};
use crate::said;
use crate::service::{self, ServiceDef, ServiceManager};
use crate::store;
use crate::ui::{Mark, Mode, Ui};
use crate::view;
use crate::wizard;

/// The plain sentence and the one thing to do for an answer (no HTTP number).
pub fn answer_line(a: link_core::answer::Answer) -> String {
    let r = crate::provider::provider().answers().row(a);
    if r.todo.is_empty() {
        r.says.to_string()
    } else {
        format!("{} {}", r.says, r.todo)
    }
}

pub const INSTALL_AGAIN: &str = "run the install command from the machine's page again";

#[derive(Clone, Copy)]
pub struct Env<'a> {
    /// The config dir: the device key lives here, and the service is told to use it.
    pub root: &'a Path,
    /// The machine's own folder (`<root>/machines/<id>`): its `config` and `route`.
    pub dir: &'a Path,
    /// The machine's id; empty when no machine is chosen yet.
    pub id: &'a str,
    pub home: &'a Path,
    pub cwd: &'a Path,
    pub exe: &'a Path,
    pub default_dir: &'a Path,
    pub mgr: &'a dyn ServiceManager,
    /// Opens the Cloud folder (the real one runs `avr mount`; tests give a fake).
    pub cloud: &'a dyn cloud::CloudFolder,
}

impl Env<'_> {
    fn def(&self) -> ServiceDef {
        ServiceDef {
            exe: self.exe.to_path_buf(),
            config_dir: (self.root != self.default_dir).then(|| self.root.to_path_buf()),
            machine: (!self.id.is_empty()).then(|| self.id.to_string()),
            log: self.home.join("Library/Logs/avr.log"),
        }
    }
}

/// Plain words when this program and the machine speak different protocol versions; `None` when they agree
/// or the machine's version is not known.
pub fn mismatch_words(machine_protocol: Option<u32>) -> Option<String> {
    let ours = link_core::PROTOCOL_VERSION;
    let theirs = machine_protocol?;
    if theirs == ours {
        return None;
    }
    let v = env!("CARGO_PKG_VERSION");
    Some(if theirs > ours {
        format!(
            "Your computer has {bin} {v}, which speaks protocol {ours}; the machine speaks protocol {theirs}. Update this computer: {INSTALL_AGAIN}.",
            bin = crate::provider::bin()
        )
    } else {
        format!(
            "Your computer has {bin} {v}, which speaks protocol {ours}; the machine's helper speaks the older protocol {theirs}. Update the machine helper ({program}), then try again.",
            bin = crate::provider::bin(),
            program = crate::provider::words().machine_program
        )
    })
}

/// The hint to show beside a failed handshake. Only a failure of the Noise exchange itself (the keys or the
/// protocol name do not agree) is evidence of different versions. A socket that broke or was reset while signing in
/// (the machine's helper starting or restarting, the network) is not: that says so, and that avr keeps trying.
pub fn handshake_hint(reason: &str) -> Option<String> {
    let rest = reason.strip_prefix("handshake failed")?;
    let broke = [
        "WebSocket",
        "IO error",
        "onnection",
        "HTTP",
        "TLS",
        "reset",
        "closed",
    ]
    .iter()
    .any(|m| rest.contains(m));
    Some(if broke {
        format!("The connection to the machine broke while signing in. This often happens while the machine's Link helper is starting or restarting; {bin} keeps trying by itself. If it goes on, check that Link is on for this machine and compare versions with `{bin} status`.", bin = crate::provider::bin())
    } else {
        format!(
            "The machine and this computer could not agree on how to talk. This usually means different versions: update this computer ({INSTALL_AGAIN}) and the machine helper ({program}).",
            program = crate::provider::words().machine_program
        )
    })
}

/// A setup that stopped: what happened and the one thing to do. Shown in the look of the terminal; the whole of it
/// is also one sentence (`Display`), which is what a script sees.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupError {
    pub title: &'static str,
    pub what: String,
    pub todo: String,
}

impl SetupError {
    pub fn new(title: &'static str, what: &str, todo: &str) -> SetupError {
        SetupError {
            title,
            what: what.into(),
            todo: todo.into(),
        }
    }
}

#[cfg(test)]
impl SetupError {
    fn contains(&self, s: &str) -> bool {
        self.to_string().contains(s)
    }
}

impl From<String> for SetupError {
    fn from(what: String) -> SetupError {
        SetupError {
            title: "Setup failed",
            what,
            todo: String::new(),
        }
    }
}

impl From<&str> for SetupError {
    fn from(what: &str) -> SetupError {
        SetupError::from(what.to_string())
    }
}

impl std::fmt::Display for SetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.todo.is_empty() {
            write!(f, "{}", self.what)
        } else {
            write!(f, "{} {}", self.what, self.todo)
        }
    }
}

/// The error for a setup code the platform refused.
pub fn sign_in_error(e: String) -> SetupError {
    if crate::provider::provider().is_expired(&e) {
        SetupError::new(said::T_SIGN_IN, said::EXPIRED_WHAT, said::EXPIRED_TODO)
    } else {
        SetupError::new(said::T_SIGN_IN, &e, "")
    }
}

/// What a sign-in did, for the words about it.
#[derive(Debug)]
pub struct SignedIn {
    pub entry: store::Entry,
    /// How many machines were set up here before this one was added (0 when it was already there).
    pub others: usize,
    pub pinned: bool,
}

/// Save the result of a redeemed code. A pinned key that differs from the machine's refuses and saves nothing.
pub fn save_sign_in(
    root: &Path,
    reserved: &[String],
    got: &crate::provider::Redeemed,
    pin: Option<&str>,
    code_hash: Option<String>,
    platform: Option<&str>,
) -> Result<SignedIn, SetupError> {
    let key = PublicKey::from_hex(&got.machine_key).ok_or_else(said::bad_machine_code)?;
    if let Some(p) = pin {
        let want = PublicKey::from_hex(p).ok_or(said::PIN_FORMAT)?;
        if want != key {
            return Err(SetupError::new(
                said::T_CHECK,
                said::PINNED_DIFFERS_WHAT,
                said::PINNED_DIFFERS_TODO,
            ));
        }
    }
    // The fingerprint the person compares is worked out from the key we will trust, not copied from the answer.
    let fingerprint = key.fingerprint();
    if let Some(theirs) = &got.fingerprint {
        if !crate::fingerprint::same(theirs, &fingerprint) {
            return Err(SetupError::new(
                said::T_CHECK,
                &said::shown_differs_what(),
                &said::shown_differs_todo(),
            ));
        }
    }
    let address = crate::credential::normalise_address(&got.machine_address)?;
    let all = store::load_all(root);
    let known = all.iter().find(|e| e.id == store::id_of(&key.to_hex()));
    let mut cfg = known.map(|e| e.cfg.clone()).unwrap_or_default();
    let others = if known.is_none() { all.len() } else { 0 };
    cfg.machine = Some(address);
    cfg.machine_key = Some(key.to_hex());
    cfg.credential = Some(got.credential.expose().to_string());
    cfg.fingerprint = Some(fingerprint);
    cfg.code_hash = code_hash;
    cfg.machine_version = got.machine_version.clone();
    cfg.machine_protocol = got.machine_protocol;
    cfg.machine_folder = got.machine_folder.clone();
    if got.machine_id.is_some() {
        cfg.platform_id = got.machine_id.clone();
    }
    if let Some(p) = platform {
        cfg.platform = Some(p.to_string());
    }
    if known.is_none() {
        // the platform's machine name when it gave one, else the first part of the machine's address
        cfg.name = got.machine_name.as_deref().map(|n| {
            let taken: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
            store::unique_name(n, &taken, reserved)
        });
    }
    let entry = store::upsert(root, cfg, reserved)?;
    Ok(SignedIn {
        entry,
        others,
        pinned: pin.is_some(),
    })
}

fn put(out: &mut dyn Write, s: &str) {
    let _ = out.write_all(s.as_bytes());
}

/// A line the person should notice (a caution): a mark in the fancy and plain looks, the bare words with no terminal.
fn note(ui: &Ui, out: &mut dyn Write, line: &str) {
    put(
        out,
        &if ui.mode == Mode::None {
            format!("{line}\n")
        } else {
            ui.warning(line)
        },
    );
}

/// The "Signed in" and "Cloud machine checked" steps (the plain lines when nobody is there to read them).
pub fn say_signed_in(ui: &Ui, out: &mut dyn Write, si: &SignedIn) {
    let name = store::display_name(&si.entry.name);
    let fp = si.entry.cfg.fingerprint.clone().unwrap_or_default();
    let why = if si.pinned {
        said::CODE_PROVES_PINNED
    } else {
        said::CODE_PROVES
    };
    if ui.mode == Mode::None {
        if si.others > 0 {
            put(out, &format!("{}\n", said::added_next_to(si.others)));
        }
        put(
            out,
            &format!("{} {} {why}\n", said::can_reach(&name), said::its_code(&fp)),
        );
        return;
    }
    let added = said::added_next_to(si.others);
    let detail: Vec<&str> = if si.others > 0 {
        vec![added.as_str()]
    } else {
        vec![]
    };
    put(
        out,
        &ui.step(
            Mark::Done,
            said::SIGNED_IN,
            &said::can_reach(&name),
            &detail,
        ),
    );
    say_fingerprint(ui, out, &fp, si.pinned);
}

fn say_fingerprint(ui: &Ui, out: &mut dyn Write, fp: &str, pinned: bool) {
    let why = if pinned {
        said::CODE_PROVES_PINNED
    } else {
        said::CODE_PROVES
    };
    put(
        out,
        &ui.step(Mark::Done, said::CHECKED, &said::its_code(fp), &[why]),
    );
}

/// The same computer set up again: nothing changes, and the words say so.
pub fn say_kept(ui: &Ui, out: &mut dyn Write, e: &store::Entry) {
    let name = store::display_name(&e.name);
    if ui.mode == Mode::None {
        put(out, &format!("{}\n", said::ALREADY_SET_UP));
        return;
    }
    put(
        out,
        &ui.step(
            Mark::Done,
            said::SIGNED_IN,
            &said::already_with(&name),
            &[said::KEPT_SIGN_IN],
        ),
    );
    if let Some(fp) = &e.cfg.fingerprint {
        say_fingerprint(ui, out, fp, false);
    }
}

/// With no terminal there is nobody to ask: keep the folder already shared, else share the provider's own folder in the home folder
/// (made empty if missing, reused as it is if present) rather than the unpredictable current folder.
fn no_terminal_folder(
    env: &Env,
    current: Option<&Path>,
    out: &mut dyn Write,
) -> Result<PathBuf, String> {
    let (path, created) = match current {
        Some(c) => (c.to_path_buf(), false),
        None => {
            let d = env.home.join(crate::provider::words().own_folder);
            let made = !d.exists();
            if made {
                std::fs::create_dir_all(&d)
                    .map_err(|_| said::no_terminal_make_failed(&d.display().to_string()))?;
            }
            (d, made)
        }
    };
    let folder = wizard::check_folder(&path).map_err(|e| said::no_terminal_check_failed(&e))?;
    let _ = writeln!(
        out,
        "{}",
        said::no_terminal_sharing(&folder.display().to_string(), created)
    );
    Ok(folder)
}

/// Start this machine's background service. An older version ran one service for the one machine; it is
/// replaced here by one service per machine (each machine's own unit, so stopping or refusing one never touches
/// another): every machine that shares a folder gets its unit, then the old one goes.
fn install_service(env: &Env) -> Result<(), String> {
    if env.mgr.state(None) != service::State::NotInstalled {
        for e in store::load_all(env.root) {
            if e.id != env.id && e.cfg.folder.is_some() {
                let d = Env {
                    dir: &e.dir,
                    id: &e.id,
                    ..*env
                };
                env.mgr.install(&d.def())?;
            }
        }
        env.mgr.install(&env.def())?;
        env.mgr.stop(None)?;
        return Ok(());
    }
    env.mgr.install(&env.def())
}

/// How the setup was asked to settle the folder.
#[derive(Debug, Clone, PartialEq)]
pub enum Share {
    /// Ask (or, with nobody to ask, keep the folder already shared or share the provider's own folder in the home folder).
    Ask,
    /// `--folder` / `--yes`: this folder.
    Folder(PathBuf),
    /// `--no-share`: nothing shared.
    Nothing,
}

pub struct SetupOpts {
    pub share: Share,
    pub no_service: bool,
    /// The machine's name as shown.
    pub name: String,
    /// What the card said (the redeem answer's `choices`); `None` when it said nothing (an older platform, no new code).
    pub choices: Option<crate::provider::Choices>,
    /// `--cloud-folder` / `--no-cloud-folder`: the Cloud folder asked for in words; it wins over the card.
    pub cloud: Option<bool>,
}

/// How the setup ended.
#[derive(Debug, PartialEq)]
pub enum Done {
    Finished,
    /// Ctrl-C at a question: the terminal is back and the words said what was and was not saved.
    Interrupted,
}

/// What Ctrl-C leaves behind, in words: what is saved and what is not.
pub fn interrupted_lines(name: &str, shared: Option<&Path>) -> Vec<String> {
    let mut v = vec![said::STOPPED_NOTHING_ELSE.to_string()];
    v.push(said::saved_signed_in(name));
    match shared {
        Some(f) => v.push(said::not_saved_still_shared(&f.display().to_string())),
        None => v.push(said::NOT_SAVED_NOTHING_SHARED.to_string()),
    }
    v.push(said::run_setup_again());
    v
}

fn stopped_by_ctrl_c(ui: &Ui, out: &mut dyn Write, name: &str, shared: Option<&Path>) -> Done {
    let lines = interrupted_lines(name, shared);
    let mut s = String::new();
    for (i, l) in lines.iter().enumerate() {
        if i == 0 {
            s.push_str(&ui.warning(l));
        } else {
            for w in crate::ui::wrap(l, ui.cols.saturating_sub(ui.margin().len() + 2)) {
                s.push_str(&format!("{}  {w}\n", ui.margin()));
            }
        }
    }
    put(out, &s);
    Done::Interrupted
}

fn folder_step(ui: &Ui, out: &mut dyn Write, value: &str) {
    put(out, &ui.step(Mark::Done, said::FOLDER, value, &[]));
}

/// What became of the Cloud folder in this setup.
#[derive(Debug, Clone, PartialEq)]
pub enum CloudEnd {
    /// Nobody asked for it.
    NotWanted,
    Open(PathBuf),
    /// Asked for, but it could not open now (the words said why and what to do).
    NotOpen,
}

/// The end of the setup: what is connected, what is shared, the Cloud folder, and the commands for later.
fn summary(
    ui: &Ui,
    out: &mut dyn Write,
    name: &str,
    shared: Option<&Path>,
    started: bool,
    cloud: &CloudEnd,
) {
    let colon = |l: &str| {
        if ui.mode == Mode::Plain {
            format!("{l}:")
        } else {
            l.to_string()
        }
    };
    let sharing = shared.map_or(said::NOTHING.to_string(), |p| ui.path(p));
    let mut head = String::from("\n");
    head.push_str(&ui.rule());
    let all_set = if shared.is_some() || *cloud != CloudEnd::NotWanted {
        said::ALL_SET
    } else if ui.mode == Mode::Plain {
        said::ALL_SET_NONE_SHARED
    } else {
        "All set · nothing is shared"
    };
    match ui.mode {
        Mode::Fancy => head.push_str(&format!(
            "{}{} {}\n\n",
            ui.margin(),
            ui.mark(Mark::Done),
            ui.bold(all_set)
        )),
        _ => head.push_str(&format!("{all_set}.\n").replace("..", ".")),
    }
    put(out, &head);
    let mut rows: Vec<(String, String)> = vec![
        (colon(said::CONNECTED_TO), name.to_string()),
        (colon(said::SHARING), sharing),
    ];
    if shared.is_some() && started {
        rows.push((String::new(), said::KEEPS_GOING.to_string()));
    }
    match cloud {
        CloudEnd::NotWanted => {}
        CloudEnd::Open(p) => rows.push((
            colon(said::CLOUD_FOLDER),
            said::cloud_open_value(&ui.path(p)),
        )),
        CloudEnd::NotOpen => rows.push((colon(said::CLOUD_FOLDER), said::NOT_OPEN_YET.to_string())),
    }
    let refs: Vec<(&str, &str)> = rows.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    put(out, &ui.rows(&refs, 2));
    put(out, "\n");
    let bin = crate::provider::bin();
    let mut cmds: Vec<(&str, String)> = Vec::new();
    if shared.is_some() {
        cmds.push((said::CMD_SHELL, bin.to_string()));
        cmds.push((said::CMD_SHARE_OTHER, format!("{bin} share <folder>")));
        cmds.push((said::CMD_STOP, format!("{bin} stop")));
    } else {
        cmds.push((said::CMD_SHARE_LATER, format!("{bin} share <folder>")));
        cmds.push((said::CMD_SHELL, bin.to_string()));
    }
    if matches!(cloud, CloudEnd::Open(_)) {
        cmds.push((said::CMD_CLOSE_CLOUD, format!("{bin} unmount")));
    }
    cmds.push((said::CMD_STATUS, format!("{bin} status")));
    cmds.push((said::CMD_HELP, format!("{bin} --help")));
    let labelled: Vec<(String, &str)> = cmds.iter().map(|(l, c)| (colon(l), c.as_str())).collect();
    let refs: Vec<(&str, &str)> = labelled.iter().map(|(l, c)| (l.as_str(), *c)).collect();
    put(out, &ui.rows(&refs, 2));
}

/// Everything after the sign-in: the two questions, the folder, the Cloud folder, the service, the closing words.
/// Safe to run again.
///
/// What is ticked decides what is asked: with the card's boxes in hand (a new code) the setup does what is ticked and asks
/// only which folder; with none (an older platform, no new code, or nothing ticked) a terminal gets the card's two questions
/// in the card's words. A flag always wins, and with no terminal nothing is asked.
pub fn finish_setup(
    env: &Env,
    opts: &SetupOpts,
    mut cfg: Config,
    input: &mut dyn Input,
    out: &mut dyn Write,
    ui: &Ui,
) -> Result<Done, SetupError> {
    let none = ui.mode == Mode::None;
    if let Some(w) = mismatch_words(cfg.machine_protocol) {
        note(ui, out, &w);
    }
    let avail = env.cloud.avail();
    // nothing ticked is the same as no answer: ask
    let ticked = opts.choices.filter(|c| c.any());
    let mut share = opts.share.clone();
    let mut cloud_wanted: Option<bool> = opts.cloud;
    if let Some(c) = ticked {
        if share == Share::Ask && !c.computer_folder {
            share = Share::Nothing;
        }
        cloud_wanted = cloud_wanted.or(Some(c.cloud_folder));
    }
    if ui.asks() && ticked.is_none() {
        put(out, "\n");
        let r: Result<(), Stop> = (|| {
            if share == Share::Ask
                && !wizard::yes_no(ui, input, out, said::BOX1, said::BOX1_HINT, true)?
            {
                share = Share::Nothing;
            }
            if cloud_wanted.is_none() {
                cloud_wanted = Some(wizard::yes_no(
                    ui,
                    input,
                    out,
                    said::BOX2,
                    said::BOX2_HINT,
                    false,
                )?);
            }
            Ok(())
        })();
        match r {
            Ok(()) => {}
            Err(Stop::Interrupted) => {
                return Ok(stopped_by_ctrl_c(
                    ui,
                    out,
                    &opts.name,
                    cfg.folder.as_deref(),
                ))
            }
            Err(Stop::Ended) => return Err(no_answer()),
        }
    }
    let pick = match &share {
        Share::Folder(f) => wizard::Pick::Folder(wizard::check_folder(f)?),
        Share::Nothing => wizard::Pick::Nothing,
        Share::Ask if !ui.asks() => {
            wizard::Pick::Folder(no_terminal_folder(env, cfg.folder.as_deref(), out)?)
        }
        Share::Ask => {
            if ticked.is_some() {
                put(out, "\n");
            }
            let ctx = wizard::Ctx {
                cwd: env.cwd,
                home: Some(env.home),
                current: cfg.folder.as_deref(),
            };
            match wizard::choose(ui, input, out, &ctx) {
                Ok(p) => p,
                Err(Stop::Interrupted) => {
                    return Ok(stopped_by_ctrl_c(
                        ui,
                        out,
                        &opts.name,
                        cfg.folder.as_deref(),
                    ))
                }
                Err(Stop::Ended) => return Err(no_answer()),
            }
        }
    };
    let shared: Option<PathBuf> = match pick {
        wizard::Pick::Nothing => None,
        wizard::Pick::Keep(f) | wizard::Pick::Folder(f) => Some(f),
    };
    let was_shared = cfg.folder.is_some();
    match &shared {
        None => {
            // nothing shared: a folder shared before stops being shared (the same as avr stop), nothing is created
            if was_shared {
                cfg.folder = None;
                cfg.save(env.dir)?;
            }
        }
        Some(folder) => {
            if none {
                if let Some(w) = wizard::home_warning(folder, env.home) {
                    put(out, &format!("{w}\n"));
                }
            }
            if let Some(old) = &cfg.folder {
                if old != folder {
                    note(
                        ui,
                        out,
                        &said::now_sharing_instead(
                            &folder.display().to_string(),
                            &old.display().to_string(),
                        ),
                    );
                }
            }
            cfg.folder = Some(folder.clone());
            cfg.save(env.dir)?;
        }
    }
    // The service is another process: leave it the answer given here (a flag, or the wizard's question), so it does not
    // undo it at its first look. The card's box wins again when it changes.
    cloud::Answer::from_setup(opts.choices.map(|c| c.cloud_folder), cloud_wanted).save(env.dir);
    // The Cloud folder opens before the service starts: the service then finds it open and has nothing to do.
    let cloud_end = match cloud_wanted {
        Some(true) => match avail {
            cloud::Avail::NeedsFuse => {
                note(ui, out, &said::cloud_not_opened(&said::fuse_needed()));
                CloudEnd::NotOpen
            }
            cloud::Avail::Yes => {
                if !none {
                    put(
                        out,
                        &ui.step(Mark::Idle, said::CLOUD_FOLDER, said::CLOUD_OPENING, &[]),
                    );
                }
                match env.cloud.open(env.id) {
                    Ok(p) => {
                        cloud::mark(env.dir, true);
                        CloudEnd::Open(p)
                    }
                    Err(_) => {
                        note(
                            ui,
                            out,
                            &format!(
                                "{} {}",
                                said::cloud_not_opened(said::CHECK_MACHINE_ON),
                                said::cloud_try_later(&opts.name)
                            ),
                        );
                        CloudEnd::NotOpen
                    }
                }
            }
        },
        _ => CloudEnd::NotWanted,
    };
    let mut started = false;
    // the service runs even with nothing shared: it watches the card's second box for the Cloud folder
    if opts.no_service {
        if shared.is_some() {
            note(ui, out, &said::no_service());
        }
    } else {
        started = start_service(env, ui, out, |out| {
            if none && shared.is_some() {
                put(out, &format!("{}\n", said::SHARING_NOW_BACKGROUND));
            }
        })?;
    }
    if none {
        match &shared {
            Some(folder) => {
                let on_machine = cfg
                    .machine_folder
                    .clone()
                    .unwrap_or_else(|| "~/shared".into());
                put(
                    out,
                    &format!("{}\n", said::sharing_line(&folder.display().to_string())),
                );
                put(out, &format!("{}\n", said::files_on_machine(&on_machine)));
            }
            None => put(out, &format!("{}\n", said::nothing_shared_line())),
        }
        match &cloud_end {
            CloudEnd::Open(p) => put(
                out,
                &format!("{}\n", said::cloud_folder_here(&p.display().to_string())),
            ),
            CloudEnd::NotOpen | CloudEnd::NotWanted => {}
        }
        if shared.is_some() || matches!(cloud_end, CloudEnd::Open(_)) {
            put(
                out,
                &format!("{}\n", said::check_any_time(&service::how_to_stop())),
            );
        }
    } else {
        match &shared {
            Some(folder) => folder_step(ui, out, &said::sharing_value(&ui.path(folder))),
            None => folder_step(ui, out, said::NONE_SHARED),
        }
        summary(ui, out, &opts.name, shared.as_deref(), started, &cloud_end);
    }
    Ok(Done::Finished)
}

/// The background service, for a setup and for an update with no code: the old avlink service goes first, then the new one is
/// installed. If the old one cannot be stopped this fails: two services would share at once, and install.sh must not report
/// success (it keeps the old program on a failed setup). `started_say` runs when the new one started, before the advice.
/// Returns whether the service started.
fn start_service(
    env: &Env,
    ui: &Ui,
    out: &mut dyn Write,
    started_say: impl FnOnce(&mut dyn Write),
) -> Result<bool, SetupError> {
    let removed = env
        .mgr
        .remove_legacy()
        .map_err(|e| said::old_service_failed(&e))?;
    if let Some(said) = removed {
        note(ui, out, &said);
    }
    match install_service(env) {
        Ok(()) => {
            started_say(out);
            if let Some(a) = env.mgr.advice() {
                note(ui, out, &a);
            }
            Ok(true)
        }
        Err(e) => {
            note(ui, out, &said::service_failed(&e));
            Ok(false)
        }
    }
}

/// An update run again with no code on a computer set up with several cloud machines: every sign-in and folder stays as it
/// is and nothing is asked, but the background service is brought up to date the way a setup does (the old avlink service
/// goes first, and a failure there is a failed run). `env` is any one of the machines.
pub fn keep_all(
    env: &Env,
    no_service: bool,
    names: &[String],
    out: &mut dyn Write,
    ui: &Ui,
) -> Result<Done, SetupError> {
    if !no_service {
        start_service(env, ui, out, |_| {})?;
    }
    put(out, &format!("{}\n", said::several_kept(names)));
    Ok(Done::Finished)
}

fn no_answer() -> SetupError {
    SetupError::new(
        said::T_STOPPED,
        said::NO_ANSWER_NO_FOLDER_WHAT,
        said::NO_ANSWER_NO_FOLDER_TODO,
    )
}

/// `avr status`: this program's version, then every machine set up here with what is known about it. `asked` holds
/// what the platform's list said about each machine (by id), when it was asked; the facts this computer already has are never
/// replaced by it. With no terminal (`none`) every fact is a `key:  value` line.
pub fn status(
    root: &Path,
    mgr: &dyn ServiceManager,
    out: &mut dyn Write,
    ui: &Ui,
    detail: bool,
    asked: &std::collections::HashMap<String, view::Platform>,
) -> Result<(), String> {
    let all = store::load_all(root);
    if all.is_empty() {
        return Err(format!("This computer is not set up yet: {INSTALL_AGAIN}."));
    }
    let version = format!(
        "{bin} {} (protocol {})",
        env!("CARGO_PKG_VERSION"),
        link_core::PROTOCOL_VERSION,
        bin = crate::provider::bin()
    );
    let none = ui.mode == Mode::None;
    let legacy = all.len() == 1;
    let mut mismatches: Vec<String> = Vec::new();
    if none {
        put(out, &format!("{version}\n"));
    } else {
        put(out, &format!("\n{}{}\n", ui.margin(), ui.dim(&version)));
    }
    for e in &all {
        let f = view::Facts::local(mgr, e, legacy).with_platform(
            asked
                .get(&e.id)
                .cloned()
                .unwrap_or(view::Platform::NotAsked),
        );
        if let Some(w) = mismatch_words(e.cfg.machine_protocol) {
            mismatches.push(w);
        }
        if none {
            let text = view::status_lines_plain(&f, detail);
            if legacy {
                put(out, &text);
            } else {
                put(out, &format!("\n{}\n", f.name));
                for l in text.lines() {
                    put(
                        out,
                        &if l.is_empty() {
                            "\n".to_string()
                        } else {
                            format!("  {l}\n")
                        },
                    );
                }
            }
        } else {
            put(out, &format!("\n{}{}\n", ui.margin(), ui.bold(&f.name)));
            put(out, &view::status_block(ui, &f, detail));
        }
    }
    for w in mismatches {
        put(
            out,
            &if none {
                format!("\n{w}\n")
            } else {
                format!("\n{}", ui.warning(&w))
            },
        );
    }
    Ok(())
}

pub fn share(env: &Env, folder: &Path, out: &mut dyn Write, ui: &Ui) -> Result<(), String> {
    let none = ui.mode == Mode::None;
    let say = |out: &mut dyn Write, line: &str| {
        put(
            out,
            &if none {
                format!("{line}\n")
            } else {
                ui.warning(line)
            },
        )
    };
    let mut cfg = Config::load(env.dir);
    if !cfg.is_signed_in() {
        return Err(format!("This computer is not set up yet: {INSTALL_AGAIN}."));
    }
    let folder = wizard::check_folder(folder)?;
    if let Some(w) = wizard::home_warning(&folder, env.home) {
        say(out, &w);
    }
    if let Some(old) = cfg.folder.as_ref().filter(|o| **o != folder) {
        say(
            out,
            &format!(
                "Now sharing {} instead of {} (the machine shows one folder per computer).",
                folder.display(),
                old.display()
            ),
        );
    }
    cfg.folder = Some(folder.clone());
    cfg.save(env.dir)?;
    match install_service(env) {
        Ok(()) if none => put(out, &format!("Sharing {}.\n", folder.display())),
        Ok(()) => put(
            out,
            &ui.step(
                Mark::Done,
                "Sharing",
                &ui.path(&folder),
                &["Keeps going after you close this window or restart."],
            ),
        ),
        Err(e) => say(
            out,
            &format!("Saved, but the background service could not start: {e}\nShare in this window instead: {bin} run", bin = crate::provider::bin())
                .replace('\n', if none { "\n" } else { " " }),
        ),
    }
    Ok(())
}

/// Stop sharing with one machine: its service goes, its folder setting is cleared; every other machine is left as it is.
pub fn stop(env: &Env, folder: Option<&Path>, out: &mut dyn Write, ui: &Ui) -> Result<(), String> {
    let mut cfg = Config::load(env.dir);
    if let Some(f) = folder {
        let given = std::fs::canonicalize(f).unwrap_or_else(|_| f.to_path_buf());
        if cfg.folder.as_deref() != Some(given.as_path()) {
            return Err(format!(
                "{} is not being shared. See: {bin} status",
                f.display(),
                bin = crate::provider::bin()
            ));
        }
    }
    env.mgr.stop(Some(env.id))?;
    // the one-machine service of older versions serves this machine only when it is the only one
    if store::load_all(env.root).len() == 1 {
        env.mgr.stop(None)?;
    }
    cfg.folder = None;
    if cfg.is_signed_in() {
        cfg.save(env.dir)?;
    }
    // the service that kept the Cloud folder in step is off now; a folder that is open stays open
    if store::load_all(env.root)
        .iter()
        .find(|e| e.id == env.id)
        .and_then(cloud::open_at)
        .is_some()
    {
        note(ui, out, &said::cloud_stays_open());
    }
    if ui.mode == Mode::None {
        put(
            out,
            &format!("Stopped. Nothing is shared and the background service is off. Start again with: {bin} share <folder>\n", bin = crate::provider::bin()),
        );
    } else {
        put(
            out,
            &ui.step(
                Mark::Done,
                "Stopped",
                "nothing is shared and the background service is off",
                &[&format!(
                    "Start again with: {bin} share <folder>",
                    bin = crate::provider::bin()
                )],
            ),
        );
    }
    Ok(())
}

/// Forget one machine on this computer: its background service goes and so does its saved sign-in (the folder named
/// `machines/<id>`). The shared folder and every file in it are never touched, and neither is any other machine.
pub fn remove(root: &Path, mgr: &dyn ServiceManager, e: &store::Entry) -> Result<String, String> {
    // only a machine's own settings folder is ever deleted, and only when it is where it should be
    if e.dir != store::machines_dir(root).join(&e.id) || e.id.is_empty() {
        return Err("this machine is saved somewhere unexpected; nothing was removed".into());
    }
    mgr.stop(Some(&e.id))?;
    // the one-machine service of older versions serves this machine only when it is the only one
    if store::load_all(root).len() == 1 {
        mgr.stop(None)?;
    }
    std::fs::remove_dir_all(&e.dir).map_err(|er| format!("{}: {er}", e.dir.display()))?;
    let name = store::display_name(&e.name);
    let kept = match &e.cfg.folder {
        Some(f) => format!(
            " The folder {} and its files were not touched.",
            f.display()
        ),
        None => String::new(),
    };
    Ok(format!(
        "Removed \"{name}\" from this computer. Its sign-in and background service are gone.{kept}"
    ))
}

/// Make the device key and say nothing; used by setup and `id`.
pub fn device_key(dir: &Path) -> Result<KeyPair, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    KeyPair::load_or_create(&dir.join("device.key")).map_err(|e| format!("device key: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Typed;
    use crate::service::fake::Fake;

    fn none() -> Ui {
        Ui::new(Mode::None, Some(80), None)
    }

    struct T {
        dir: PathBuf,
        home: PathBuf,
        share: PathBuf,
        share2: PathBuf,
        cloud: crate::cloud::fake::Fake,
    }

    fn t(name: &str) -> T {
        let root = std::env::temp_dir().join(format!("avr-cmds-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mk = |p: &str| {
            let d = root.join(p);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::canonicalize(d).unwrap()
        };
        T {
            dir: mk("cfg dir"),
            home: mk("home"),
            share: mk("my files"),
            share2: mk("other files"),
            cloud: crate::cloud::fake::Fake::default(),
        }
    }

    use link_core::Secret;

    fn redeemed(protocol: Option<u32>) -> crate::provider::Redeemed {
        crate::provider::Redeemed {
            credential: Secret::new("CRED-secret-1"),
            machine_address: "https://m.example/sync".into(),
            machine_key: "ab".repeat(32),
            fingerprint: None,
            machine_version: Some("0.2.0".into()),
            machine_protocol: protocol,
            machine_folder: None,
            machine_name: None,
            machine_id: None,
            choices: None,
        }
    }

    /// Sign in once (a new machine) and say where it lives.
    fn signed(t: &T, protocol: Option<u32>) -> store::Entry {
        save_sign_in(&t.dir, &[], &redeemed(protocol), None, None, None)
            .unwrap()
            .entry
    }

    fn env<'a>(
        t: &'a T,
        m: &'a dyn ServiceManager,
        exe: &'a Path,
        ent: &'a store::Entry,
    ) -> Env<'a> {
        Env {
            root: &t.dir,
            dir: &ent.dir,
            id: &ent.id,
            home: &t.home,
            cwd: &t.share,
            exe,
            default_dir: &t.home,
            mgr: m,
            cloud: &t.cloud,
        }
    }

    fn opts(folder: Option<&Path>) -> SetupOpts {
        SetupOpts {
            share: folder.map_or(Share::Ask, |f| Share::Folder(f.to_path_buf())),
            no_service: false,
            name: "bear".into(),
            choices: None,
            // these tests are about the first question and the folder: the Cloud folder's question is answered by the flag
            cloud: Some(false),
        }
    }

    #[test]
    fn setup_twice_with_the_same_folder_changes_no_file() {
        let t = t("same");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        let mut out = Vec::new();
        let cfg = ent.cfg.clone();
        finish_setup(
            &e,
            &opts(Some(&t.share)),
            cfg,
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap();
        let first = std::fs::read_to_string(Config::path(&ent.dir)).unwrap();
        let svc = m.installed.lock().unwrap().clone();
        let cfg = Config::load(&ent.dir);
        finish_setup(
            &e,
            &opts(Some(&t.share)),
            cfg,
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap();
        assert_eq!(
            first,
            std::fs::read_to_string(Config::path(&ent.dir)).unwrap()
        );
        assert_eq!(svc, *m.installed.lock().unwrap());
        assert_eq!(first.matches("folder=").count(), 1);
    }

    #[test]
    fn a_computer_set_up_as_avlink_keeps_its_sign_in_and_folder_and_ends_with_one_service() {
        let t = t("legacy");
        let m = Fake {
            has_legacy: true,
            ..Fake::default()
        };
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        // what avlink 0.1.3 left: a signed-in config in the same place, with the folder
        let old = Config {
            machine: Some("wss://m.example/sync".into()),
            machine_key: Some("ab".repeat(32)),
            credential: Some("CRED-old".into()),
            folder: Some(t.share.clone()),
            ..Config::default()
        };
        old.save(&ent.dir).unwrap();
        let mut out = Vec::new();
        finish_setup(
            &e,
            &opts(Some(&t.share)),
            Config::load(&ent.dir),
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("Removed the old background service"), "{out}");
        assert_eq!(
            *m.calls.lock().unwrap(),
            vec!["remove_legacy", "install"],
            "the old one goes before the new one starts"
        );
        let c = Config::load(&ent.dir);
        assert_eq!(c.credential.as_deref(), Some("CRED-old"));
        assert_eq!(c.folder.as_deref(), Some(t.share.as_path()));
    }

    #[test]
    fn an_old_service_that_will_not_stop_fails_setup_before_the_new_one_starts() {
        let t = t("stuck");
        let m = Fake {
            has_legacy: true,
            legacy_stuck: true,
            ..Fake::default()
        };
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        let mut out = Vec::new();
        let cfg = ent.cfg.clone();
        let err = finish_setup(
            &e,
            &opts(Some(&t.share)),
            cfg,
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("The old avlink service did not stop"), "{err}");
        assert_eq!(*m.calls.lock().unwrap(), vec!["remove_legacy"]);
        assert!(m.installed.lock().unwrap().is_empty());
    }

    /// Two machines set up here, each with its folder.
    fn two_machines(t: &T) -> (store::Entry, store::Entry) {
        let a = signed(t, Some(1));
        let mut r = redeemed(Some(1));
        r.machine_key = "cd".repeat(32);
        let b = save_sign_in(&t.dir, &[], &r, None, None, None)
            .unwrap()
            .entry;
        for e in [&a, &b] {
            let mut c = Config::load(&e.dir);
            c.folder = Some(t.share.clone());
            c.save(&e.dir).unwrap();
        }
        (a, b)
    }

    #[test]
    fn an_update_with_no_code_and_several_machines_still_moves_the_old_service_over() {
        let t = t("keep-all");
        let m = Fake {
            has_legacy: true,
            ..Fake::default()
        };
        let exe = PathBuf::from("/x/avr");
        let (a, b) = two_machines(&t);
        let e = env(&t, &m, &exe, &a);
        let mut out = Vec::new();
        let names = ["one".to_string(), "two".to_string()];
        keep_all(&e, false, &names, &mut out, &none()).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("Removed the old background service"), "{out}");
        assert!(
            out.contains("set up with 2 cloud machines: one, two"),
            "{out}"
        );
        assert_eq!(m.calls.lock().unwrap()[0], "remove_legacy");
        assert!(
            !m.installed.lock().unwrap().is_empty(),
            "the new service is in"
        );
        for x in [&a, &b] {
            assert_eq!(
                Config::load(&x.dir).folder.as_deref(),
                Some(t.share.as_path()),
                "folders stay"
            );
        }
    }

    #[test]
    fn an_update_with_no_code_and_several_machines_fails_when_the_old_service_will_not_stop() {
        let t = t("keep-all-stuck");
        let m = Fake {
            has_legacy: true,
            legacy_stuck: true,
            ..Fake::default()
        };
        let exe = PathBuf::from("/x/avr");
        let (a, _) = two_machines(&t);
        let e = env(&t, &m, &exe, &a);
        let mut out = Vec::new();
        let err = keep_all(&e, false, &["one".into(), "two".into()], &mut out, &none())
            .unwrap_err()
            .to_string();
        assert!(err.contains("The old avlink service did not stop"), "{err}");
        assert!(out.is_empty(), "no success line: {:?}", out);
        assert_eq!(*m.calls.lock().unwrap(), vec!["remove_legacy"]);
        assert!(m.installed.lock().unwrap().is_empty());
    }

    #[test]
    fn an_update_with_no_code_and_no_service_asked_touches_no_service() {
        let t = t("keep-all-none");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let (a, _) = two_machines(&t);
        let e = env(&t, &m, &exe, &a);
        let mut out = Vec::new();
        keep_all(&e, true, &["one".into(), "two".into()], &mut out, &none()).unwrap();
        assert!(m.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn setup_again_with_another_folder_switches_the_one_shared_folder() {
        let t = t("other");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        let mut out = Vec::new();
        let cfg = ent.cfg.clone();
        finish_setup(
            &e,
            &opts(Some(&t.share)),
            cfg,
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap();
        let cfg = Config::load(&ent.dir);
        finish_setup(
            &e,
            &opts(Some(&t.share2)),
            cfg,
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap();
        let c = Config::load(&ent.dir);
        assert_eq!(c.folder.as_deref(), Some(t.share2.as_path()));
        assert!(c.is_signed_in(), "keys and sign-in kept");
        assert!(String::from_utf8(out).unwrap().contains("instead of"));
    }

    #[test]
    fn wizard_runs_without_folder_flag_and_the_flag_skips_it() {
        let t = t("wiz");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        let mut out = Vec::new();
        let cfg = ent.cfg.clone();
        let fancy = Ui::new(Mode::Fancy, Some(80), Some(&t.home));
        // Enter takes the first choice: this folder
        let r = finish_setup(
            &e,
            &opts(None),
            cfg.clone(),
            &mut Typed::new(b"\r\r"),
            &mut out,
            &fancy,
        )
        .unwrap();
        assert_eq!(r, Done::Finished);
        let s = crate::ui::strip_escapes(&String::from_utf8(out.clone()).unwrap());
        // the card's first question in the card's words (Enter is Yes), then the folder question
        assert!(
            s.contains(said::BOX1) && s.contains(said::BOX1_HINT) && s.contains("1  Yes"),
            "{s}"
        );
        assert!(
            s.contains(said::FOLDER_Q) && s.contains("1  Share this folder"),
            "{s}"
        );
        assert!(s.contains("✔ Folder") && s.contains("✔ All set"), "{s}");
        assert_eq!(
            Config::load(&ent.dir).folder.as_deref(),
            Some(t.share.as_path())
        );
        // with --folder nothing is asked even with no input
        let mut out2 = Vec::new();
        finish_setup(
            &e,
            &opts(Some(&t.share2)),
            cfg,
            &mut Typed::new(b""),
            &mut out2,
            &none(),
        )
        .unwrap();
        assert!(!String::from_utf8(out2)
            .unwrap()
            .contains("Share this folder"));
    }

    #[test]
    fn dont_share_leaves_the_computer_signed_in_with_nothing_shared_and_no_folder_made() {
        let t = t("noshare");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        let o = SetupOpts {
            share: Share::Nothing,
            no_service: false,
            name: "bear".into(),
            choices: None,
            cloud: None,
        };
        for (ui, want) in [(
            none(),
            vec![
                "Sharing: nothing.",
                &format!("run: {bin} share <folder>", bin = crate::provider::bin()),
            ],
        )] {
            let mut out = Vec::new();
            finish_setup(&e, &o, ent.cfg.clone(), &mut Typed::new(b""), &mut out, &ui).unwrap();
            let s = String::from_utf8(out).unwrap();
            for w in want {
                assert!(s.contains(w), "{s}");
            }
        }
        // the question's third choice does the same, in both looks, and ends with the summary
        for (ui, typed) in [
            (Ui::new(Mode::Fancy, Some(80), Some(&t.home)), &b"2\r"[..]),
            (Ui::new(Mode::Plain, Some(80), None), &b"1\n3\n"[..]),
        ] {
            let mut out = Vec::new();
            let r = finish_setup(
                &e,
                &opts(None),
                ent.cfg.clone(),
                &mut Typed::new(typed),
                &mut out,
                &ui,
            )
            .unwrap();
            assert_eq!(r, Done::Finished);
            let s = crate::ui::strip_escapes(&String::from_utf8(out).unwrap());
            assert!(
                s.contains("none shared") && s.contains("Nothing") || s.contains("nothing"),
                "{s}"
            );
            assert!(
                s.contains(&format!(
                    "{bin} share <folder>",
                    bin = crate::provider::bin()
                )) && s.contains(&format!("{bin} status", bin = crate::provider::bin()))
                    && s.contains(&format!("{bin} --help", bin = crate::provider::bin())),
                "{s}"
            );
        }
        assert!(Config::load(&ent.dir).folder.is_none(), "no folder saved");
        assert!(
            !t.home.join(crate::provider::words().own_folder).exists(),
            "no folder made"
        );
        assert!(
            !m.installed.lock().unwrap().is_empty(),
            "the service runs with nothing shared: it watches the card's second box for the Cloud folder"
        );
        assert!(Config::load(&ent.dir).is_signed_in(), "still signed in");
    }

    #[test]
    fn ctrl_c_at_the_question_says_what_was_and_was_not_saved_and_changes_nothing() {
        let t = t("ctrlc");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        for ui in [
            Ui::new(Mode::Fancy, Some(80), Some(&t.home)),
            Ui::new(Mode::Plain, Some(80), None),
        ] {
            let mut out = Vec::new();
            let typed: &[u8] = if ui.mode == Mode::Fancy { &[3] } else { b"" };
            let r = finish_setup(
                &e,
                &opts(None),
                ent.cfg.clone(),
                &mut Typed::new(typed),
                &mut out,
                &ui,
            );
            if ui.mode == Mode::Fancy {
                assert_eq!(r.unwrap(), Done::Interrupted);
                let s = crate::ui::strip_escapes(&String::from_utf8(out).unwrap());
                assert!(
                    s.contains("Saved: your computer is signed in to the cloud machine \"bear\"."),
                    "{s}"
                );
                assert!(
                    s.contains("Not saved: the folder choice, so nothing is shared yet."),
                    "{s}"
                );
                for l in s.lines() {
                    assert!(l.chars().count() <= 80, "{l:?}");
                }
            }
        }
        assert!(Config::load(&ent.dir).folder.is_none());
        assert!(m.installed.lock().unwrap().is_empty());
        // with a folder already shared, the words say it stays
        let lines = interrupted_lines("bear", Some(&t.share));
        assert!(
            lines.iter().any(|l| l.contains("Still shared:")),
            "{lines:?}"
        );
    }

    #[test]
    fn running_setup_again_and_choosing_dont_share_stops_sharing_without_touching_files() {
        let t = t("again");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        std::fs::write(t.share.join("keep.txt"), "mine").unwrap();
        finish_setup(
            &e,
            &opts(Some(&t.share)),
            ent.cfg.clone(),
            &mut Typed::new(b""),
            &mut Vec::new(),
            &none(),
        )
        .unwrap();
        let ui = Ui::new(Mode::Plain, Some(80), None);
        let mut out = Vec::new();
        // the folder already shared comes first and is the default; "Stop sharing" is last
        finish_setup(
            &e,
            &opts(None),
            Config::load(&ent.dir),
            &mut Typed::new(b"\n\n"),
            &mut out,
            &ui,
        )
        .unwrap();
        assert!(
            String::from_utf8_lossy(&out).contains("1) Keep sharing: "),
            "{}",
            String::from_utf8_lossy(&out)
        );
        assert_eq!(
            Config::load(&ent.dir).folder.as_deref(),
            Some(t.share.as_path()),
            "Enter keeps it"
        );
        let mut out = Vec::new();
        finish_setup(
            &e,
            &opts(None),
            Config::load(&ent.dir),
            &mut Typed::new(b"\n3\n"),
            &mut out,
            &ui,
        )
        .unwrap();
        assert!(Config::load(&ent.dir).folder.is_none());
        // the service stays on with nothing shared: it keeps the Cloud folder in step with the card
        assert!(
            m.calls
                .lock()
                .unwrap()
                .last()
                .is_some_and(|c| c.starts_with("install")),
            "{:?}",
            m.calls.lock().unwrap()
        );
        assert_eq!(
            std::fs::read_to_string(t.share.join("keep.txt")).unwrap(),
            "mine"
        );
    }

    fn no_tty_setup(t: &T, o: &SetupOpts) -> (Result<Done, SetupError>, String, store::Entry) {
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(t, None);
        let e = env(t, &m, &exe, &ent);
        let cfg = ent.cfg.clone();
        let mut out = Vec::new();
        let r = finish_setup(&e, o, cfg, &mut Typed::new(b""), &mut out, &none());
        (r, String::from_utf8(out).unwrap(), ent)
    }

    #[test]
    fn no_terminal_and_nothing_shared_creates_and_shares_the_default_folder() {
        let t = t("notty");
        let (r, s, ent) = no_tty_setup(&t, &opts(None));
        r.unwrap();
        let want = t.home.join(crate::provider::words().own_folder);
        assert!(want.is_dir());
        assert_eq!(
            Config::load(&ent.dir).folder.as_deref(),
            Some(want.as_path())
        );
        assert!(
            s.contains("No one is here to ask, so your computer shares"),
            "{s}"
        );
        assert!(
            s.contains(&want.display().to_string()) && s.contains("(made new)"),
            "{s}"
        );
        assert!(
            s.contains(&format!(
                "{bin} share <folder>",
                bin = crate::provider::bin()
            )),
            "{s}"
        );
    }

    #[test]
    fn the_default_folder_is_reused_with_its_files_untouched() {
        let t = t("notty-reuse");
        let d = t.home.join(crate::provider::words().own_folder);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("keep.txt"), "mine").unwrap();
        let (r, s, ent) = no_tty_setup(&t, &opts(None));
        r.unwrap();
        assert_eq!(std::fs::read_to_string(d.join("keep.txt")).unwrap(), "mine");
        assert!(!s.contains("made new"), "{s}");
        assert!(Config::load(&ent.dir).folder.is_some());
    }

    #[test]
    fn a_file_called_like_the_providers_own_folder_is_a_plain_error_and_left_alone() {
        let t = t("notty-file");
        let d = t.home.join(crate::provider::words().own_folder);
        std::fs::write(&d, "a file").unwrap();
        let (r, _, ent) = no_tty_setup(&t, &opts(None));
        let err = r.unwrap_err();
        assert!(
            err.contains(crate::provider::words().own_folder)
                && err.contains(&format!("{bin} share", bin = crate::provider::bin())),
            "{err}"
        );
        assert_eq!(std::fs::read_to_string(&d).unwrap(), "a file");
        assert!(Config::load(&ent.dir).is_signed_in());
    }

    #[test]
    fn no_terminal_keeps_the_folder_already_shared() {
        let t = t("notty-keep");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        let mut out = Vec::new();
        let mut cfg = ent.cfg.clone();
        cfg.folder = Some(t.share.clone());
        finish_setup(
            &e,
            &opts(None),
            cfg,
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap();
        assert_eq!(
            Config::load(&ent.dir).folder.as_deref(),
            Some(t.share.as_path())
        );
        assert!(!t.home.join(crate::provider::words().own_folder).exists());
    }

    #[test]
    fn folder_flag_wins_with_no_terminal_and_creates_nothing() {
        let t = t("notty-flag");
        let (r, _, ent) = no_tty_setup(&t, &opts(Some(&t.share2)));
        r.unwrap();
        assert_eq!(
            Config::load(&ent.dir).folder.as_deref(),
            Some(t.share2.as_path())
        );
        assert!(!t.home.join(crate::provider::words().own_folder).exists());
    }

    #[test]
    fn a_new_machine_named_from_its_address_drops_the_port_and_keeps_the_platform_id() {
        let t = t("port");
        let mut r = redeemed(None);
        r.machine_address = "https://chilly-mule-15-8765.pxy.example/".into();
        r.machine_id = Some("env-77".into());
        let si = save_sign_in(&t.dir, &[], &r, None, None, Some("https://p.example")).unwrap();
        assert_eq!(si.entry.name, "chilly-mule-15", "not chilly-mule-15-8765");
        assert_eq!(si.entry.cfg.platform_id.as_deref(), Some("env-77"));
        assert_eq!(si.entry.cfg.platform.as_deref(), Some("https://p.example"));
        // the platform's own name for the machine, when it sends one, is used as sent
        let t = t.dir.join("second");
        let mut r2 = redeemed(None);
        r2.machine_key = "cd".repeat(32);
        r2.machine_name = Some("Bear".into());
        let si = save_sign_in(&t, &[], &r2, None, None, None).unwrap();
        assert_eq!(si.entry.name, "bear");
        assert_eq!(si.others, 0);
    }

    #[test]
    fn a_pin_mismatch_refuses_and_saves_nothing() {
        let t = t("pin");
        let err = save_sign_in(
            &t.dir,
            &[],
            &redeemed(None),
            Some(&"cd".repeat(32)),
            None,
            None,
        )
        .unwrap_err();
        assert!(
            err.contains("does not match") && err.contains("Nothing was saved"),
            "{err}"
        );
        assert_eq!(err.title, said::T_CHECK);
        assert!(
            !err.todo.is_empty(),
            "what happened, then the one thing to do"
        );
        assert!(store::load_all(&t.dir).is_empty());
        let ok = save_sign_in(
            &t.dir,
            &[],
            &redeemed(None),
            Some(&"AB".repeat(32)),
            None,
            None,
        )
        .unwrap();
        assert!(ok.entry.cfg.is_signed_in() && ok.pinned);
    }

    #[test]
    fn the_service_runs_avr_run_and_no_config_dir_flag_for_the_default() {
        let t = t("def");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let mut e = env(&t, &m, &exe, &ent);
        e.default_dir = &t.dir;
        let mut out = Vec::new();
        let cfg = ent.cfg.clone();
        finish_setup(
            &e,
            &opts(Some(&t.share)),
            cfg,
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap();
        let d = m
            .installed
            .lock()
            .unwrap()
            .get(&Some(ent.id.clone()))
            .cloned()
            .unwrap();
        assert_eq!(d.config_dir, None);
        assert_eq!(d.exe, exe);
    }

    #[test]
    fn a_service_that_cannot_start_is_said_plainly_and_setup_still_succeeds() {
        let t = t("nosvc");
        let m = Fake {
            fail_install: true,
            ..Default::default()
        };
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        let mut out = Vec::new();
        let cfg = ent.cfg.clone();
        finish_setup(
            &e,
            &opts(Some(&t.share)),
            cfg,
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(
            s.contains("The background service did not start")
                && s.contains(&format!("{bin} run", bin = crate::provider::bin())),
            "{s}"
        );
    }

    #[test]
    fn status_share_stop_on_config_and_fake_service() {
        let t = t("day");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        let mut out = Vec::new();
        let nothing = std::env::temp_dir().join(format!("avr-cmds-none-{}", std::process::id()));
        assert!(
            status(&nothing, &m, &mut out, &none(), false, &Default::default())
                .unwrap_err()
                .contains("not set up")
        );
        let mut o = Vec::new();
        share(&e, &t.share, &mut o, &none()).unwrap();
        assert!(!m.installed.lock().unwrap().is_empty());
        let mut o = Vec::new();
        status(e.root, &m, &mut o, &none(), false, &Default::default()).unwrap();
        let s = String::from_utf8(o).unwrap();
        assert!(
            s.contains("running in the background") && s.contains(&t.share.display().to_string()),
            "{s}"
        );
        assert!(
            s.contains(&PublicKey::from_hex(&"ab".repeat(32)).unwrap().fingerprint())
                && s.contains(&format!(
                    "{} 0.2.0",
                    crate::provider::words().machine_program
                ))
                && !s.contains("CRED-secret"),
            "{s}"
        );
        assert!(
            stop(&e, Some(&t.share2), &mut Vec::new(), &none()).is_err(),
            "another folder is not shared"
        );
        stop(&e, Some(&t.share), &mut Vec::new(), &none()).unwrap();
        assert!(Config::load(&ent.dir).folder.is_none() && m.installed.lock().unwrap().is_empty());
        share(&e, &t.share, &mut Vec::new(), &none()).unwrap();
        stop(&e, None, &mut Vec::new(), &none()).unwrap();
        assert!(m.installed.lock().unwrap().is_empty());
    }

    #[test]
    fn share_and_stop_use_the_same_look_and_plain_lines_without_a_terminal() {
        let t = t("look");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        for (ui, shared, stopped) in [
            (
                Ui::new(Mode::Fancy, Some(80), Some(&t.home)),
                "✔ Sharing",
                "✔ Stopped",
            ),
            (
                Ui::new(Mode::Plain, Some(80), None),
                "[ok] Sharing",
                "[ok] Stopped",
            ),
            (none(), "Sharing ", "Stopped. Nothing is shared"),
        ] {
            let (mut a, mut b) = (Vec::new(), Vec::new());
            share(&e, &t.share, &mut a, &ui).unwrap();
            stop(&e, None, &mut b, &ui).unwrap();
            let (a, b) = (
                crate::ui::strip_escapes(&String::from_utf8(a).unwrap()),
                crate::ui::strip_escapes(&String::from_utf8(b).unwrap()),
            );
            assert!(a.contains(shared) && b.contains(stopped), "{a} / {b}");
            assert!(
                b.contains(&format!(
                    "{bin} share <folder>",
                    bin = crate::provider::bin()
                )),
                "{b}"
            );
            if ui.mode == Mode::None {
                assert!(!a.contains('✔') && !a.contains("[ok]"), "{a}");
            }
            if ui.mode != Mode::None {
                for l in a.lines().chain(b.lines()) {
                    assert!(l.chars().count() <= 80, "{l:?}");
                }
            }
        }
    }

    #[test]
    fn status_names_the_route_for_both_routes() {
        use link_core::direct::RouteInfo;
        let t = t("route");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        let text = |e: &Env| {
            let mut o = Vec::new();
            status(e.root, &m, &mut o, &none(), false, &Default::default()).unwrap();
            String::from_utf8(o).unwrap()
        };
        // not running: no route line at all
        assert!(!text(&e).contains("route:"), "{}", text(&e));
        share(&e, &t.share, &mut Vec::new(), &none()).unwrap();
        // running, nothing reported yet
        assert!(text(&e).contains("route:    connecting"), "{}", text(&e));
        crate::route::write(&ent.dir, &RouteInfo::platform());
        assert!(
            text(&e).contains(&format!(
                "route:    {}",
                crate::provider::words().route_name
            )),
            "{}",
            text(&e)
        );
        // a reason is two short lines: the route, then the plain reason; the full technical one is behind --detail
        crate::route::write(
            &ent.dir,
            &RouteInfo::platform_why(link_core::direct::Why::cannot(
                "no UDP got through between this computer and the machine: the UDP port of the machine is not reachable, or UDP is blocked on this network",
            )),
        );
        let s = text(&e);
        assert!(
            s.contains(&format!(
                "route:    {}\n          A direct connection is not possible from here.",
                crate::provider::words().route_name
            )),
            "{s}"
        );
        assert!(
            !s.contains("UDP port"),
            "the long reason is not in the plain status: {s}"
        );
        let mut o = Vec::new();
        status(e.root, &m, &mut o, &none(), true, &Default::default()).unwrap();
        let s = String::from_utf8(o).unwrap();
        assert!(
            s.contains("detail:   platform (direct not possible: no UDP got through"),
            "{s}"
        );
        crate::route::write(&ent.dir, &RouteInfo::platform());
        crate::route::write(&ent.dir, &RouteInfo::direct("srflx", None, None));
        assert!(
            text(&e).contains("route:    direct\n") || text(&e).contains("route:    direct"),
            "{}",
            text(&e)
        );
    }

    #[test]
    fn mismatch_is_said_in_plain_words_with_the_fix() {
        assert!(mismatch_words(Some(link_core::PROTOCOL_VERSION)).is_none());
        assert!(mismatch_words(None).is_none());
        let newer = mismatch_words(Some(link_core::PROTOCOL_VERSION + 1)).unwrap();
        assert!(
            newer.contains("Update this computer") && newer.contains("install command"),
            "{newer}"
        );
        let older = mismatch_words(Some(0)).unwrap();
        assert!(older.contains("Update the machine helper"), "{older}");
        assert!(handshake_hint("handshake failed: decrypt error")
            .unwrap()
            .contains("different versions"));
        for reset in [
            "handshake failed: WebSocket protocol error: Connection reset without closing handshake",
            "handshake failed: IO error: Broken pipe (os error 32)",
        ] {
            let h = handshake_hint(reset).unwrap();
            assert!(!h.contains("different versions"), "{reset}: {h}");
            assert!(h.contains("broke while signing in"), "{h}");
        }
        assert!(handshake_hint("not connected").is_none());
    }

    /// A second machine on the same computer, with its own folder, signed in as `n`.
    fn second(t: &T, n: u8) -> store::Entry {
        let mut r = redeemed(Some(1));
        r.machine_key = format!("{n:02x}").repeat(32);
        r.machine_address = format!("https://m{n}.example/sync");
        save_sign_in(&t.dir, &[], &r, None, None, None)
            .unwrap()
            .entry
    }

    #[test]
    fn two_machines_have_two_services_and_stopping_one_leaves_the_other() {
        let t = t("two");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let a = signed(&t, Some(1));
        let b = second(&t, 0xcd);
        assert_ne!(a.id, b.id);
        let mut out = Vec::new();
        let ea = env(&t, &m, &exe, &a);
        let eb = env(&t, &m, &exe, &b);
        finish_setup(
            &ea,
            &opts(Some(&t.share)),
            a.cfg.clone(),
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap();
        finish_setup(
            &eb,
            &opts(Some(&t.share2)),
            b.cfg.clone(),
            &mut Typed::new(b""),
            &mut out,
            &none(),
        )
        .unwrap();
        let ids: Vec<_> = m.installed.lock().unwrap().keys().cloned().collect();
        assert_eq!(ids.len(), 2, "one service per machine: {ids:?}");
        let def_b = m.installed.lock().unwrap()[&Some(b.id.clone())].clone();
        assert_eq!(def_b.machine.as_deref(), Some(b.id.as_str()));
        // stop the first: its service and folder go; the second's stay
        let a_file = std::fs::read(Config::path(&b.dir)).unwrap();
        stop(&ea, None, &mut Vec::new(), &none()).unwrap();
        assert!(!m
            .installed
            .lock()
            .unwrap()
            .contains_key(&Some(a.id.clone())));
        assert!(m
            .installed
            .lock()
            .unwrap()
            .contains_key(&Some(b.id.clone())));
        assert!(Config::load(&a.dir).folder.is_none());
        assert_eq!(
            Config::load(&b.dir).folder.as_deref(),
            Some(t.share2.as_path())
        );
        assert_eq!(std::fs::read(Config::path(&b.dir)).unwrap(), a_file);
        assert_eq!(
            Config::load(&a.dir).credential,
            a.cfg.credential,
            "sign-in kept"
        );
    }

    #[test]
    fn adding_a_machine_replaces_the_one_machine_service_with_one_per_machine() {
        let t = t("upgrade");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let a = signed(&t, Some(1));
        // what an older version left: the bare `avr run` service, for the one machine that shares a folder
        let mut cfg = a.cfg.clone();
        cfg.folder = Some(t.share.clone());
        cfg.save(&a.dir).unwrap();
        let old_def = ServiceDef {
            exe: exe.clone(),
            config_dir: None,
            machine: None,
            log: PathBuf::new(),
        };
        m.installed.lock().unwrap().insert(None, old_def);
        let b = second(&t, 0xcd);
        let eb = env(&t, &m, &exe, &b);
        finish_setup(
            &eb,
            &opts(Some(&t.share2)),
            b.cfg.clone(),
            &mut Typed::new(b""),
            &mut Vec::new(),
            &none(),
        )
        .unwrap();
        let keys: Vec<_> = m.installed.lock().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            {
                let mut k = vec![Some(a.id.clone()), Some(b.id.clone())];
                k.sort();
                k
            },
            "the old service is gone; both machines have their own"
        );
    }

    #[test]
    fn status_with_several_machines_names_each_and_says_which_link_is_down() {
        let t = t("status-two");
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let a = signed(&t, Some(1));
        let b = second(&t, 0xcd);
        for (e, f) in [(&a, &t.share), (&b, &t.share2)] {
            share(&env(&t, &m, &exe, e), f, &mut Vec::new(), &none()).unwrap();
        }
        crate::route::write_state(
            &b.dir,
            "not connected (handshake refused: credential revoked); retrying.",
        );
        crate::route::write_state(&a.dir, "connected: the machine can see the folder");
        let mut o = Vec::new();
        status(&t.dir, &m, &mut o, &none(), false, &Default::default()).unwrap();
        let s = String::from_utf8(o).unwrap();
        let block = |name: &str| {
            let at = s.find(&format!("\n{name}\n")).unwrap();
            s[at + 1..].split("\n\n").next().unwrap().to_string()
        };
        let (na, nb) = (a.name.as_str(), b.name.as_str());
        assert!(block(na).contains("connected: the machine can see"), "{s}");
        assert!(!block(na).contains("revoked"), "{s}");
        assert!(block(nb).contains("credential revoked"), "{s}");
        assert!(!s.contains("CRED-secret"), "{s}");
    }

    // ---- the card's choices decide what the setup does ----

    use crate::cloud::fake::Fake as FakeCloud;
    use crate::cloud::Avail;
    use crate::provider::Choices;

    fn card(computer_folder: bool, cloud_folder: bool) -> Option<Choices> {
        Some(Choices {
            computer_folder,
            cloud_folder,
        })
    }

    fn linux() -> FakeCloud {
        FakeCloud {
            avail: Avail::Yes,
            ..Default::default()
        }
    }

    /// One setup run with the card's choices; the answer is what was shown and what is saved.
    struct Run {
        out: String,
        result: Result<Done, SetupError>,
        shared: Option<PathBuf>,
        opened: Vec<String>,
        services: usize,
        marked: bool,
    }

    fn run(
        name: &str,
        cloud: FakeCloud,
        choices: Option<Choices>,
        share: Share,
        flag: Option<bool>,
        ui: Ui,
        typed: &[u8],
    ) -> Run {
        let mut t = t(name);
        t.cloud = cloud;
        let m = Fake::default();
        let exe = PathBuf::from("/x/avr");
        let ent = signed(&t, Some(1));
        let e = env(&t, &m, &exe, &ent);
        let o = SetupOpts {
            share,
            no_service: false,
            name: "bear".into(),
            choices,
            cloud: flag,
        };
        let mut out = Vec::new();
        let result = finish_setup(
            &e,
            &o,
            ent.cfg.clone(),
            &mut Typed::new(typed),
            &mut out,
            &ui,
        );
        let opened = t.cloud.opened.lock().unwrap().clone();
        let services = m.installed.lock().unwrap().len();
        Run {
            out: crate::ui::strip_escapes(&String::from_utf8(out).unwrap()),
            result,
            shared: Config::load(&ent.dir).folder,
            opened,
            services,
            marked: crate::cloud::marked(&ent.dir),
        }
    }

    fn fancy_ui(name: &str) -> Ui {
        let home =
            std::env::temp_dir().join(format!("avr-cmds-{name}-{}/home", std::process::id()));
        Ui::new(Mode::Fancy, Some(80), Some(&home))
    }

    #[test]
    fn only_the_computer_folder_ticked_asks_which_folder_and_opens_no_cloud_folder() {
        let r = run(
            "c1",
            linux(),
            card(true, false),
            Share::Ask,
            None,
            fancy_ui("c1"),
            b"\r",
        );
        assert_eq!(r.result.unwrap(), Done::Finished);
        // the folder question, no card question
        assert!(r.out.contains(said::FOLDER_Q), "{}", r.out);
        assert!(
            !r.out.contains(said::BOX1) && !r.out.contains(said::BOX2),
            "{}",
            r.out
        );
        assert!(r.shared.is_some(), "the folder is shared");
        assert!(r.opened.is_empty() && !r.marked, "no Cloud folder");
        assert!(!r.out.contains("Cloud folder"), "{}", r.out);
    }

    #[test]
    fn only_the_cloud_folder_ticked_shares_nothing_asks_nothing_and_opens_it() {
        // no typed answers at all: any question would end the setup with an error
        let r = run(
            "c2",
            linux(),
            card(false, true),
            Share::Ask,
            None,
            fancy_ui("c2"),
            b"",
        );
        assert_eq!(r.result.unwrap(), Done::Finished);
        assert!(r.shared.is_none(), "nothing shared");
        assert_eq!(r.opened.len(), 1, "the Cloud folder is opened once");
        assert!(r.marked, "Link opened it, so Link may close it");
        assert!(r.out.contains("/home/me/cloud-bear"), "{}", r.out);
        assert!(r.out.contains("open at"), "{}", r.out);
        assert!(r.services == 1, "the service stays: it watches the card");
    }

    #[test]
    fn both_ticked_does_both_and_says_where_each_is() {
        let r = run(
            "c4",
            linux(),
            card(true, true),
            Share::Ask,
            None,
            fancy_ui("c4"),
            b"\r",
        );
        assert_eq!(r.result.unwrap(), Done::Finished);
        assert!(r.shared.is_some() && r.opened.len() == 1, "{}", r.out);
        assert!(r.out.contains("Sharing"), "{}", r.out);
        assert!(
            r.out.contains("Cloud folder") && r.out.contains("cloud-bear"),
            "{}",
            r.out
        );
        // the lines with no terminal say it in plain sentences
        let n = run(
            "c4n",
            linux(),
            card(true, true),
            Share::Ask,
            None,
            none(),
            b"",
        );
        assert_eq!(n.result.unwrap(), Done::Finished);
        assert!(
            n.out
                .contains("Your files from this computer are on the cloud machine in ~/shared."),
            "{}",
            n.out
        );
        assert!(
            n.out
                .contains("The cloud machine's folder is here: /home/me/cloud-bear"),
            "{}",
            n.out
        );
    }

    #[test]
    fn nothing_ticked_or_no_choices_asks_the_cards_two_questions_in_the_cards_words() {
        for (i, choices) in [None, card(false, false)].into_iter().enumerate() {
            let plain = Ui::new(Mode::Plain, Some(80), None);
            // Yes to the computer's folder, Yes to the cloud folder, then this folder
            let r = run(
                &format!("c5{i}"),
                linux(),
                choices,
                Share::Ask,
                None,
                plain,
                b"\n1\n\n",
            );
            assert_eq!(r.result.unwrap(), Done::Finished, "{}", r.out);
            for want in [
                said::BOX1,
                said::BOX1_HINT,
                said::BOX2,
                said::BOX2_HINT,
                "1) Yes",
                "2) No",
            ] {
                assert!(r.out.contains(want), "{want:?} missing: {}", r.out);
            }
            assert!(r.shared.is_some() && r.opened.len() == 1, "{}", r.out);
            // no question about a port, a code or a second setup
            for bad in ["port", "second setup", "code"] {
                assert!(!r.out.to_lowercase().contains(bad), "{bad}: {}", r.out);
            }
        }
        // No to both: signed in, nothing shared, nothing opened, no folder created
        let plain = Ui::new(Mode::Plain, Some(80), None);
        let r = run("c5no", linux(), None, Share::Ask, None, plain, b"2\n\n");
        assert_eq!(r.result.unwrap(), Done::Finished, "{}", r.out);
        assert!(r.shared.is_none() && r.opened.is_empty(), "{}", r.out);
    }

    #[test]
    fn every_computer_is_asked_both_card_questions() {
        // a Mac opens the Cloud folder like Linux: the second question is asked there too, and with no FUSE it is still asked
        for (name, cloud) in [("c6", FakeCloud::default()), ("c6b", linux())] {
            let plain = Ui::new(Mode::Plain, Some(80), None);
            let r = run(name, cloud, None, Share::Ask, None, plain, b"\n\n\n");
            assert_eq!(r.result.unwrap(), Done::Finished, "{}", r.out);
            assert!(
                r.out.contains(said::BOX1) && r.out.contains(said::BOX2),
                "{}",
                r.out
            );
            assert!(r.shared.is_some() && r.opened.is_empty(), "{}", r.out);
        }
    }

    #[test]
    fn flags_win_over_the_card_and_with_no_terminal_nothing_is_asked() {
        // --no-share beats a ticked first box; --no-cloud-folder beats a ticked second box
        let r = run(
            "c7",
            linux(),
            card(true, true),
            Share::Nothing,
            Some(false),
            none(),
            b"",
        );
        assert_eq!(r.result.unwrap(), Done::Finished);
        assert!(r.shared.is_none() && r.opened.is_empty(), "{}", r.out);
        // --cloud-folder with no card answer and no terminal: opened, nothing asked
        let r = run(
            "c7b",
            linux(),
            None,
            Share::Nothing,
            Some(true),
            none(),
            b"",
        );
        assert_eq!(r.result.unwrap(), Done::Finished);
        assert_eq!(r.opened.len(), 1);
        // no terminal, no choices, no flag: the second box is off
        let r = run("c7c", linux(), None, Share::Ask, None, none(), b"");
        assert_eq!(r.result.unwrap(), Done::Finished);
        assert!(r.opened.is_empty(), "{}", r.out);
    }

    #[test]
    fn a_cloud_folder_that_cannot_open_is_said_with_what_to_do_and_setup_still_succeeds() {
        let failing = FakeCloud {
            avail: Avail::Yes,
            answer: Err("it did not open".into()),
            ..Default::default()
        };
        let r = run(
            "c8",
            failing,
            card(false, true),
            Share::Ask,
            None,
            none(),
            b"",
        );
        assert_eq!(r.result.unwrap(), Done::Finished);
        assert!(
            r.out.contains("The cloud folder is not open yet."),
            "{}",
            r.out
        );
        assert!(
            r.out.contains(&format!(
                "Open it later with: {bin} mount bear",
                bin = crate::provider::bin()
            )),
            "{}",
            r.out
        );
        assert!(!r.marked, "Link did not open it");
        let fuse = FakeCloud {
            avail: Avail::NeedsFuse,
            ..Default::default()
        };
        let r = run(
            "c8b",
            fuse,
            card(false, true),
            Share::Ask,
            None,
            none(),
            b"",
        );
        assert_eq!(r.result, Ok(Done::Finished));
        assert!(r.out.contains("fuse3") && r.opened.is_empty(), "{}", r.out);
    }
}
