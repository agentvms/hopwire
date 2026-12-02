// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The command line of the person-side program: parsing, the commands, and the service that shares a folder.
//! What belongs to the other side's platform comes from the provider (`crate::provider`).

use crate::provider::{self, provider, words, Ask};
use crate::{
    anyend, cloud, cmds, config, credential, fingerprint, keys, live, mount, peers, picker,
    platform, remote, route, said, service, store, ui, view,
};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use link_core::{Client, ClientConfig, KeyPair, LinkState, PublicKey, Registry, Secret};

/// What `{bin} cp` shows first: in `--help`, and when it is given too few names.
const CP_EXAMPLES: &str = "  {bin} cp notes.txt :            to the machine's home folder\n  {bin} cp :notes.txt .           from the machine to here\n  {bin} cp -r :project/out .      a folder from the machine\n  (a name starting with \":\" is on the machine; the last name is where it goes)\n";

#[derive(Parser)]
#[command(name = crate::provider::BINARY_NAME, version = link_core::version_tail().leak() as &str, about = "{product}: share a folder with your machine, and use the machine from this computer",
    after_help = "With no command, `{bin}` opens a shell on the machine (same as `{bin} shell`). With several machines set up, `{bin}` asks which\n(in a terminal) and `{bin} <name>` opens a shell on that one.\n\nExamples:\n  {bin}                          a shell on the machine\n  {bin} bear                     a shell on the machine called bear\n  {bin} run -- make test         run a command there; exit code comes back\n  {bin} run bear -- make test    ... on bear\n  {bin} cp notes.txt :work/      copy a file to the machine\n  {bin} cp notes.txt bear:work/  ... to bear\n  {bin} cp -r :project/out .     copy a folder from the machine")]
struct Cli {
    /// Where this computer's key and settings live (default: ~/{config_dir})
    #[arg(long, global = true)]
    config_dir: Option<PathBuf>,
    /// Do not touch the background service (containers, tests); share with `{bin} run` instead.
    #[arg(long, global = true)]
    no_service: bool,
    /// Started by the background service: give up the console window it was started with (Windows).
    #[arg(long, global = true, hide = true)]
    service: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Set this computer up with the one-time code from the machine's page: sign in, pick the folder, start sharing in the background.
    Setup {
        /// The one-time code (single use; never printed). Not needed on a computer that is already set up.
        code: Option<String>,
        /// Share this folder; skips the question.
        #[arg(long)]
        folder: Option<PathBuf>,
        /// Share the current folder without asking.
        #[arg(long)]
        yes: bool,
        /// Share nothing for now: stay signed in and connected, create no folder. `{bin} share <folder>` starts sharing later.
        #[arg(long, conflicts_with_all = ["folder", "yes"])]
        no_share: bool,
        /// Open the cloud machine's folder on this computer (the Cloud folder), without asking. Linux only for now.
        #[arg(long)]
        cloud_folder: bool,
        /// Do not open the Cloud folder, and do not ask.
        #[arg(long, conflicts_with = "cloud_folder")]
        no_cloud_folder: bool,
        /// The installer has already printed the header and the "Installed" line.
        #[arg(long, hide = true)]
        after_install: bool,
        /// The machine's key from its page: setup refuses a machine with any other key.
        #[arg(long)]
        machine_key: Option<String>,
        /// The {provider} platform address (default: {platform_default}; env LINK_PLATFORM_URL).
        #[arg(long)]
        platform: Option<String>,
        /// The name shown for this computer (default: its host name).
        #[arg(long)]
        name: Option<String>,
    },
    /// Share the saved folder in this window until Ctrl-C (the background service runs this), or, with
    /// `-- <command>`, run that command on the machine: stdout and stderr come back separately and `{bin}`
    /// exits with the command's exit code (255 if the link failed). No prompts; works in scripts.
    #[command(
        after_help = "Examples:\n  {bin} run -- uname -a\n  {bin} run -- sh -c 'echo out; echo err >&2; exit 3'\n  {bin} run -- cat < notes.txt"
    )]
    Run {
        /// Which machine, when this computer has several (the name `{bin} status` shows).
        machine: Option<String>,
        #[arg(last = true, value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// Open a shell on the machine: raw keys, window resizes, Ctrl-C and arrows work. `{bin}` alone does the same.
    #[command(
        after_help = "Examples:\n  {bin} shell\n  {bin} shell --shell /bin/bash   (must be listed in the machine's /etc/shells)\n  {bin} shell --shell cmd   (a Windows computer: powershell or cmd)\n\nSeveral shells at once are fine; each is its own connection. Exits with the shell's exit code,\nor 255 if the connection was lost or the machine went away."
    )]
    Shell {
        /// Which machine, when this computer has several.
        machine: Option<String>,
        /// A shell on the machine to start instead of your login shell; it must be listed in the machine's /etc/shells (on a Windows computer: powershell, cmd, or the full path of a shell program).
        #[arg(long)]
        shell: Option<String>,
    },
    /// Open the machine's desktop in your browser, through Link (nothing is exposed on the network).
    #[command(
        after_help = "Examples:\n  {bin} desktop                 open the desktop in your browser\n  {bin} desktop --no-browser    print the address only\n\nThe address works once and only on this computer. Press Ctrl-C to close the desktop. Picture and sound travel\nover the same signed-in connection as `{bin} shell`, so a lossy network can make the picture lag.\nExit code 1 when the machine has no desktop, 255 if the link failed."
    )]
    Desktop {
        /// Which machine, when this computer has several.
        machine: Option<String>,
        /// Print the media counters and the route every 2 seconds on stderr (for the speed measurement).
        #[arg(long)]
        stats: bool,
        /// Print the address instead of opening a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Reach a port on the machine (or a host it can reach) from this computer, like `ssh -L`: nothing but this computer's loopback listens.
    #[command(
        after_help = "Examples:\n  {bin} forward 3000                 http://127.0.0.1:3000 here is the machine's port 3000\n  {bin} forward 3000:8080            the machine's 3000 on this computer's 8080\n  {bin} forward 3000 5432            several at once\n  {bin} forward db.internal:5432     a host the machine can reach, as the machine sees it\n\nA PORT alone is a port on the machine itself. The local port is the same number if it is free, else a free one (printed).\nOnly this computer's loopback listens, and only while this command runs (Ctrl-C stops it). Same sign-in as every other\ncommand. Exit code 1 when a forward cannot start, 255 if the link failed."
    )]
    Forward {
        /// PORT, PORT:LOCALPORT, HOST:PORT or HOST:PORT:LOCALPORT; one or more.
        #[arg(required = true, value_name = "FORWARD")]
        forwards: Vec<String>,
        /// Which machine, when this computer has several.
        #[arg(long, short = 'm')]
        machine: Option<String>,
    },
    /// Let the machine reach a service on this computer, like `ssh -R`: the machine listens on its own loopback only.
    #[command(
        after_help = "Examples:\n  {bin} expose 3000                  on the machine, 127.0.0.1:3000 is this computer's port 3000\n  {bin} expose 3000:5173             the machine's 3000 is this computer's dev server on 5173\n  {bin} expose 3000:/run/app.sock    ... or a Unix socket on this computer\n\nThe machine opens the port only while this command runs and closes it when you press Ctrl-C or the connection ends.\nPorts below 1024 are refused. Exit code 1 when the machine refuses (for example the port is in use), 255 if the link failed."
    )]
    Expose {
        /// PORT, PORT:LOCALPORT, PORT:HOST:PORT or PORT:/socket/path; one or more. PORT is on the machine.
        #[arg(required = true, value_name = "EXPOSE")]
        exposes: Vec<String>,
        /// Which machine, when this computer has several.
        #[arg(long, short = 'm')]
        machine: Option<String>,
    },
    /// Copy files and folders to or from the machine. A name starting with `:` is on the machine (relative to its home folder, or absolute); `bear:` names the machine when there are several.
    #[command(
        before_help = CP_EXAMPLES,
        after_help = "More examples:\n  {bin} cp notes.txt :work/            one file to the machine's work/ folder\n  {bin} cp notes.txt bear:work/        ... to the machine called bear (with several machines, `:` alone asks which)\n  {bin} cp -r ./site :                 a folder into the machine's home folder\n  {bin} cp :build.log .                one file back to this folder\n  {bin} cp -r :project/out ./out       a folder back\n\nEvery file's SHA-256 is checked by the receiver; a mismatch deletes the partial file and fails the copy.\nProgress shows on a terminal (turn it off with --quiet). Exit code 0 when everything copied, 1 when not, 255 if the link failed."
    )]
    Cp {
        /// Copy folders and what is inside them.
        #[arg(short = 'r', long)]
        recursive: bool,
        /// No progress line.
        #[arg(long)]
        quiet: bool,
        /// One or more sources, then the destination. Exactly one side is on the machine (`:` prefix).
        #[arg(num_args = 0.., value_name = "SOURCE... DEST")]
        paths: Vec<String>,
    },
    /// Show every machine set up here: how it is connected, which folder is shared, and the versions. Asks {provider} too when run in a terminal.
    Status {
        /// Also the technical reasons, for support.
        #[arg(long)]
        detail: bool,
        /// The {provider} platform address to ask (default: the one this computer signed in at; env LINK_PLATFORM_URL).
        #[arg(long)]
        platform: Option<String>,
    },
    /// Stop sharing with one machine (name it when there are several; or name the folder) and turn its background service off.
    Stop {
        /// The machine's name, or the folder being shared.
        what: Option<String>,
    },
    /// Forget a machine on this computer: its saved sign-in and background service go. The shared folder and its files are never touched.
    Remove {
        /// The machine's name (as `{bin} status` shows it) or id.
        machine: String,
    },
    /// Change the short name a machine goes by here.
    Rename { from: String, to: String },
    /// Print this device's public key (made on first use). Add it on the machine with `{machine_program} devices add`.
    Id,
    /// List the machines this computer's sign-in may reach, with their state and whether Link is on (also `{bin} list`, `{bin} ls`).
    #[command(visible_aliases = ["list", "ls"])]
    Machines {
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// The {provider} platform address (default: {platform_default}; env LINK_PLATFORM_URL).
        #[arg(long)]
        platform: Option<String>,
    },
    /// Wake a machine if it is stopped and connect to it once it is running.
    /// Exit codes: 0 connected; 2 refused (the platform's reason is printed) or no such machine; 3 timed out; 1 any other error.
    Wait {
        /// The machine's name or id, as `{bin} machines` shows it.
        machine: String,
        /// Give up after this many seconds (default 300).
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// The {provider} platform address (default: {platform_default}; env LINK_PLATFORM_URL).
        #[arg(long)]
        platform: Option<String>,
    },
    /// Sign this computer in to a machine: shows a code and a link, you approve in the browser, link saves the rest.
    Connect {
        /// The machine: its environment id or its address name.
        machine: String,
        /// The machine's public key, from `{machine_program} id` on the machine.
        #[arg(long)]
        machine_key: String,
        /// The {provider} platform address (default: {platform_default}; env LINK_PLATFORM_URL).
        #[arg(long)]
        platform: Option<String>,
        /// The name shown on the approval page (default: this computer's host name).
        #[arg(long)]
        name: Option<String>,
    },
    /// Pair this computer with another one by a short code: with no code it shows one and waits, with a code it pairs with the computer that showed it. (With `--machine-key` it saves a machine's address, its key and the sign-in credential for later `{bin} share` runs.)
    #[command(
        after_help = "Examples:\n  {bin} pair                         show a code and wait (on the first computer)\n  {bin} pair 7-violet-anchor         pair with the computer that showed it (on the second)\n  echo 7-violet-anchor | {bin} pair -   the same, with the code read from the standard input\n\nThe code works once and for 10 minutes. Both computers need the same hub: --hub wss://..., or one line in the file 'hub' in the config folder.\nPaired computers are listed in the file 'peers' there; `{bin} unpair <name>` removes one."
    )]
    Pair {
        /// The code the other computer shows (like 7-violet-anchor), or `-` to read it from the standard input.
        #[arg(conflicts_with_all = ["machine", "machine_key", "credential_file"])]
        code: Option<String>,
        /// The hub that carries the pairing (wss://...). Default: the first line of the file 'hub' in the config folder.
        #[arg(long, conflicts_with_all = ["machine", "machine_key", "credential_file"])]
        hub: Option<String>,
        /// The name the other computer lists this one under (default: this computer's host name).
        #[arg(long, conflicts_with_all = ["machine", "machine_key", "credential_file"])]
        name: Option<String>,
        /// The machine's sync address (https:// or wss://). Default: `address` in the {device_file}.
        #[arg(long)]
        machine: Option<String>,
        /// The machine's public key, from `{machine_program} id` on the machine.
        #[arg(long)]
        machine_key: Option<String>,
        /// File holding the per-device credential: the file `{device_connect}` saves, or a file with just the key (or set LINK_DEVICE_CREDENTIAL).
        #[arg(long)]
        credential_file: Option<PathBuf>,
    },
    /// Remove a computer you paired with: it can no longer open anything here. This computer does not tell it.
    Unpair {
        /// The name `{bin} pair` printed.
        name: String,
    },
    /// Open the cloud machine's folder on this computer as an ordinary folder, in place: files are fetched when you open them,
    /// and what you change goes back. Runs in the background until `{bin} unmount`. On Linux (needs FUSE), on a Mac, and on Windows (as a drive letter).
    #[command(
        after_help = "Examples:\n  {bin} mount                     open it at ~/cloud-<machine name>\n  {bin} mount bear ~/bear         a named machine, at a place you choose\n\nThe place must be empty (or new), and not inside the folder this computer shares with a cloud machine. If the cloud machine\nstops, files you already opened keep opening, other files give an error within 10 seconds, and it reconnects by itself when\nthe cloud machine is back; the same when this computer sleeps.\n\nOn Windows the folder opens as a drive letter, not a folder: `{bin} mount bob X:`, or `{bin} mount bob` for the first free letter from Z down; `{bin} unmount X:` closes it.\nWindows opens it through its built-in WebDAV client (no installer, no administrator), which has limits:\n  - The WebClient service must be running. If a folder does not open, start it from a PowerShell opened as administrator: Start-Service WebClient\n  - Windows refuses files over 50 MB by default. Move big files with `{bin} cp`.\n  - A big folder is slow: Windows asks for every listing and fetches a file whole when it opens it.\n  - Microsoft has marked WebDAV in Windows as deprecated: it works today and may be taken out of a later Windows."
    )]
    Mount {
        /// The machine (when this computer has several) and/or the place to open it; the place is the one that is not a machine name (on Windows a drive letter such as X:).
        #[arg(num_args = 0..=2, value_name = "MACHINE] [FOLDER")]
        args: Vec<String>,
        /// The background process itself; `{bin} mount` starts it.
        #[arg(long, hide = true)]
        serve: bool,
    },
    /// Close the cloud machine's folder opened with `{bin} mount`, after unsent changes have reached the cloud machine.
    Unmount {
        /// The machine's name, or the place it is open at. Needed only when several are open.
        what: Option<String>,
        /// Close the folder even if some changes you saved cannot reach the cloud machine now; they are dropped (the count is said).
        #[arg(long)]
        discard: bool,
    },
    /// Share this folder with the machine (replaces the one shared now) and keep it shared in the background.
    Share {
        folder: PathBuf,
        /// Which machine, when this computer has several.
        #[arg(conflicts_with = "with")]
        machine_name: Option<String>,
        /// Share this folder with a paired computer instead of a machine (the name `{bin} pair` printed). It stays off for every other computer.
        #[arg(long, value_name = "PEER", conflicts_with_all = ["foreground", "machine", "machine_key", "credential_file"])]
        with: Option<String>,
        /// With `--with`: the paired computer may read the folder but not change it.
        #[arg(long, requires = "with")]
        read_only: bool,
        /// For debugging: share in this window until Ctrl-C, from the flags below, without the background service.
        #[arg(long)]
        foreground: bool,
        #[arg(long)]
        machine: Option<String>,
        #[arg(long)]
        machine_key: Option<String>,
        #[arg(long)]
        credential_file: Option<PathBuf>,
    },
    /// Let a paired computer do more on this computer: open a shell here (also run commands and copy files), or forward ports. Asks you first, at a terminal.
    #[command(
        after_help = "Examples:\n  {bin} allow bob shell\n  {bin} allow bob ports\n\nEverything is off for a paired computer until you allow it. `{bin} share <folder> --with bob` shares a folder.\n`{bin} deny bob shell` takes it back. `{bin} status` shows what each paired computer may do."
    )]
    Allow {
        /// The paired computer (the name `{bin} pair` printed).
        peer: String,
        /// shell (a shell, `run` and `cp`) or ports.
        what: String,
    },
    /// Take back what a paired computer may do here: shell, ports, or the shared folder. Open shells, copies and forwards end within a few seconds.
    Deny {
        /// The paired computer.
        peer: String,
        /// shell, ports or folder.
        what: String,
    },
    /// Show how this computer is connected to a paired computer right now: every live connection with its route (direct or relay), the two addresses and the bytes sent and received.
    #[command(
        after_help = "Example:\n  {bin} route bob\n\nThe numbers come from the connections themselves (the background service, a mount, a command that is running), not from a status line. A connection counts from zero when it starts."
    )]
    Route {
        /// The paired computer (the name `{bin} pair` printed).
        peer: String,
    },
    /// The background service that lets paired computers reach this one (the unit runs it).
    #[command(hide = true)]
    Host,
    /// `{bin} <name>`: a shell on that machine.
    #[command(external_subcommand)]
    Machine(Vec<String>),
}

/// The command line as clap knows it, with the program's own words in every help text (`Words::apply`).
fn command() -> clap::Command {
    localize(Cli::command())
}

fn localize(c: clap::Command) -> clap::Command {
    let w = words();
    let fix = |s: &clap::builder::StyledStr| w.apply(&s.to_string());
    let mut c = c;
    if let Some(s) = c.get_about().map(&fix) {
        c = c.about(s);
    }
    if let Some(s) = c.get_long_about().map(&fix) {
        c = c.long_about(s);
    }
    if let Some(s) = c.get_before_help().map(&fix) {
        c = c.before_help(s);
    }
    if let Some(s) = c.get_before_long_help().map(&fix) {
        c = c.before_long_help(s);
    }
    if let Some(s) = c.get_after_help().map(&fix) {
        c = c.after_help(s);
    }
    if let Some(s) = c.get_after_long_help().map(&fix) {
        c = c.after_long_help(s);
    }
    c = c.mut_args(|a| {
        let help = a.get_help().map(&fix);
        let long = a.get_long_help().map(&fix);
        let a = match help {
            Some(h) => a.help(h),
            None => a,
        };
        match long {
            Some(h) => a.long_help(h),
            None => a,
        }
    });
    let subs: Vec<String> = c
        .get_subcommands()
        .map(|s| s.get_name().to_string())
        .collect();
    for n in subs {
        c = c.mut_subcommand(n, localize);
    }
    c
}

fn parse_cli() -> Cli {
    let c = command().name(words().bin).bin_name(words().bin);
    Cli::from_arg_matches(&c.get_matches()).unwrap_or_else(|e| e.exit())
}

fn config_dir(cli: &Cli) -> Result<PathBuf, String> {
    match &cli.config_dir {
        Some(d) => Ok(d.clone()),
        None => platform::config_dir(&platform::System, words()),
    }
}

fn read_credential(file: Option<&Path>) -> Result<Option<credential::CredentialFile>, String> {
    if let Some(f) = file {
        let t = std::fs::read_to_string(f).map_err(|e| format!("credential file: {e}"))?;
        return credential::parse_credential_file(&t).map(Some);
    }
    Ok(std::env::var("LINK_DEVICE_CREDENTIAL")
        .ok()
        .map(|v| credential::CredentialFile {
            credential: v.trim().to_string(),
            address: None,
        }))
}

/// Write the settings `share` reads (0600) as this machine's entry; the folder, if one is saved, stays.
pub fn save_config(dir: &Path, machine: &str, machine_key: &str, cred: &str) -> Result<(), String> {
    let cfg = config::Config {
        machine: Some(machine.into()),
        machine_key: Some(machine_key.into()),
        credential: Some(cred.into()),
        ..Default::default()
    };
    let e = store::upsert(dir, cfg, &reserved_names())?;
    println!("saved (0600) in {}", config::Config::path(&e.dir).display());
    Ok(())
}

/// The program's own command words: a machine cannot take one as its name (the command wins).
pub fn reserved_names() -> Vec<String> {
    let mut v: Vec<String> = Cli::command()
        .get_subcommands()
        .flat_map(|c| {
            std::iter::once(c.get_name().to_string()).chain(c.get_all_aliases().map(str::to_string))
        })
        .collect();
    v.push("help".into());
    v
}

/// The paired computer a command names, when the name is one (a machine of the same name wins).
fn peer_named(dir: &Path, name: Option<&str>) -> Result<Option<anyend::Peer>, String> {
    match name {
        Some(n) if anyend::is_peer(dir, Some(n)) => anyend::peer(dir, n).map(Some),
        _ => Ok(None),
    }
}

/// How long the platform gets to answer for the picker and for `avr status`.
const ASK_WITHIN: std::time::Duration = std::time::Duration::from_secs(4);

/// Ask the platform's list about each machine at once; the answers arrive on the channel as `(machine id, answer)`.
fn ask_each(
    all: &[store::Entry],
    platform_flag: Option<&str>,
) -> std::sync::mpsc::Receiver<(String, view::Platform)> {
    let (tx, rx) = std::sync::mpsc::channel();
    for e in all {
        let tx = tx.clone();
        let entry = e.clone();
        let flag = platform_flag.map(str::to_string);
        tokio::spawn(async move {
            let a = match tokio::time::timeout(ASK_WITHIN, provider().ask(&entry, flag.as_deref()))
                .await
            {
                Ok(a) => a,
                Err(_) => Ask::NoAnswer,
            };
            let _ = tx.send((entry.id, view::Platform::Asked(a)));
        });
    }
    rx
}

/// The one machine a command talks to (see `store::select`). On a refusal it has said why on stderr and
/// gives the exit status: 2 when the person must say which machine, 1 when nothing is set up. With several machines,
/// no name and a terminal, it asks which (`picker`).
pub async fn pick(
    root: &Path,
    mgr: &dyn service::ServiceManager,
    want: Option<&str>,
) -> Result<store::Entry, u8> {
    let all = store::load_all(root);
    let terminal = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    if terminal && want.is_none() && all.len() > 1 {
        return pick_one(root, mgr, all).await;
    }
    store::select(&all, want).map_err(|e| {
        eprintln!("{bin}: {}", e.msg, bin = crate::provider::bin());
        e.code
    })
}

async fn pick_one(
    root: &Path,
    mgr: &dyn service::ServiceManager,
    all: Vec<store::Entry>,
) -> Result<store::Entry, u8> {
    let facts = ui::Facts::detect(2);
    let home = platform::home_dir(&platform::System);
    let ui = ui::Ui::new(ui::looks(&facts), facts.cols, home.as_deref());
    let legacy = all.len() == 1;
    let rows: Vec<picker::Row> = all
        .iter()
        .map(|e| picker::Row {
            entry: e.clone(),
            facts: view::Facts::local(mgr, e, legacy),
            waiting: true,
        })
        .collect();
    let rx = ask_each(&all, None);
    let total = all.len();
    let mut answered = 0usize;
    let rx = std::cell::RefCell::new(rx);
    let answered_cell = std::cell::Cell::new(answered);
    let mut live = keys::Live::new();
    let mut err = std::io::stderr();
    let names = store::names(&all);
    // the terminal is read (and the platform's answers waited for) on this thread; the runtime goes on without it
    let picked = tokio::task::block_in_place(|| {
        picker::run(
            &ui,
            &mut live,
            &mut err,
            picker::Picker::new(rows),
            &mut || {
                let got: Vec<_> = rx.borrow().try_iter().collect();
                answered_cell.set(answered_cell.get() + got.len());
                got
            },
            &mut || answered_cell.get() < total,
            &mut |e: &store::Entry| cmds::remove(root, mgr, e),
        )
    });
    answered = answered_cell.get();
    let _ = answered;
    match picked {
        Ok(Some(e)) => Ok(e),
        Ok(None) => {
            eprintln!(
                "{bin}: no machine is set up here any more: {}",
                cmds::INSTALL_AGAIN,
                bin = crate::provider::bin()
            );
            Err(1)
        }
        Err(keys::Stop::Interrupted) => Err(130),
        Err(keys::Stop::Ended) => {
            eprintln!(
                "{bin}: no machine picked. Machines: {names}",
                bin = crate::provider::bin()
            );
            Err(2)
        }
    }
}

/// Split `bear:notes.txt` into the machine and `:notes.txt`. A name before `:` counts only when it is one of
/// the machines set up here; an unknown `word:` that is not a local file is an error rather than a guess.
fn split_cp_paths(
    paths: Vec<String>,
    names: &[String],
) -> Result<(Option<String>, Vec<String>), String> {
    let mut want: Option<String> = None;
    let mut out = Vec::new();
    for p in paths {
        let Some((prefix, rest)) = p.split_once(':') else {
            out.push(p);
            continue;
        };
        if prefix.is_empty() {
            out.push(p);
            continue;
        }
        // `C:\Users\Ann\notes.txt` is a file on a drive, not the machine called C
        if cfg!(windows) && platform::is_windows_drive_path(&p) {
            out.push(p);
            continue;
        }
        let is_name = prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
        if !is_name {
            out.push(p);
            continue;
        }
        match names.iter().find(|n| n.eq_ignore_ascii_case(prefix)) {
            Some(n) => {
                if want.as_deref().is_some_and(|w| w != n) {
                    return Err(
                        "copy goes between this computer and one machine; two machines were named"
                            .into(),
                    );
                }
                want = Some(n.clone());
                out.push(format!(":{rest}"));
            }
            None if std::path::Path::new(&p).exists() || names.is_empty() => out.push(p),
            None => {
                return Err(format!(
                    "no machine called \"{prefix}\" is set up here. Machines: {}",
                    names.join(", ")
                ))
            }
        }
    }
    Ok((want, out))
}

/// The platform this machine's sign-in belongs to: the environment, else what setup saved, else the default.
pub fn platform_for(cfg: &config::Config) -> String {
    provider().platform_for(cfg.platform.as_deref())
}

/// The sign-in saved for a machine, when it is whole.
pub fn signed_in_credential(cfg: &config::Config) -> Option<Secret> {
    match (&cfg.credential, cfg.is_signed_in()) {
        (Some(c), true) => Some(Secret::new(c.clone())),
        _ => None,
    }
}

/// A name that is safe to paste into a shell line (printed only; never run).
pub fn shell_word(s: &str) -> String {
    let ok: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if ok.is_empty() {
        "computer".into()
    } else {
        ok
    }
}

pub async fn main() -> std::process::ExitCode {
    let cli = parse_cli();
    if let Some(Cmd::Cp { paths, .. }) = &cli.cmd {
        if paths.len() < 2 {
            eprint!(
                "{}",
                words().apply(&format!(
                    "{CP_EXAMPLES}\n{{bin}} cp needs at least one source and a destination.\n"
                ))
            );
            return std::process::ExitCode::from(2);
        }
    }
    let dir = match config_dir(&cli) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}: {e}", words().bin);
            return std::process::ExitCode::FAILURE;
        }
    };
    match run(cli, dir).await {
        Ok(0) => std::process::ExitCode::SUCCESS,
        Ok(code) => std::process::ExitCode::from(code),
        Err(e) => {
            eprintln!("{}: {e}", words().bin);
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli, dir: PathBuf) -> Result<u8, String> {
    if cli.service {
        link_remote::term::detach_console();
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let reserved = reserved_names();
    // an older single-machine config moves into the machines folder, silently, before anything reads it
    store::migrate(&dir, &reserved)?;
    let key = cmds::device_key(&dir)?;
    let home = platform::home_dir(&platform::System).ok_or(if cfg!(windows) {
        "USERPROFILE is not set"
    } else {
        "HOME is not set"
    })?;
    let default_dir = platform::config_dir(&platform::System, words())?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map(|p| {
            if cfg!(windows) {
                platform::plain_windows_path(&p)
            } else {
                p
            }
        })
        .map_err(|e| e.to_string())?;
    let native = service::native(&home);
    let real_cloud = cloud::Real {
        root: &dir,
        exe: &exe,
    };
    let pv = provider();
    let none = service::NoService;
    let mgr: &dyn service::ServiceManager = if cli.no_service {
        &none
    } else {
        native.as_ref()
    };
    macro_rules! env_for {
        ($m:expr) => {{
            let m: Option<&store::Entry> = $m;
            cmds::Env {
                root: &dir,
                dir: m.map_or(dir.as_path(), |e| e.dir.as_path()),
                id: m.map_or("", |e| e.id.as_str()),
                home: &home,
                cwd: &cwd,
                exe: &exe,
                default_dir: &default_dir,
                mgr,
                cloud: &real_cloud,
            }
        }};
    }
    macro_rules! cx {
        () => {
            provider::Context {
                dir: &dir,
                key: &key,
                home: &home,
                mgr,
            }
        };
    }
    // `pick!(name)`: the machine to use, or leave with the exit status the rule gives
    macro_rules! pick {
        ($want:expr) => {
            match pick(&dir, mgr, $want).await {
                Ok(e) => e,
                Err(code) => return Ok(code),
            }
        };
    }
    let cmd = cli.cmd.unwrap_or(Cmd::Shell {
        machine: None,
        shell: None,
    });
    match cmd {
        Cmd::Setup {
            code,
            folder,
            yes,
            no_share,
            cloud_folder,
            no_cloud_folder,
            machine_key,
            platform,
            name,
            after_install,
        } => {
            let share = match (folder.or_else(|| yes.then(|| cwd.clone())), no_share) {
                (Some(f), _) => cmds::Share::Folder(f),
                (None, true) => cmds::Share::Nothing,
                (None, false) => cmds::Share::Ask,
            };
            // Nobody to ask (no terminal, or a flag gave the answer): plain lines, no questions, no colour.
            let facts = ui::Facts::detect(1);
            let mode = if !std::io::stdin().is_terminal() || share != cmds::Share::Ask {
                ui::Mode::None
            } else {
                ui::looks(&facts)
            };
            let ui = ui::Ui::new(mode, facts.cols, Some(&home));
            let mut out = std::io::stdout();
            if !after_install {
                use std::io::Write;
                let _ = out.write_all(ui.header("setup", env!("CARGO_PKG_VERSION")).as_bytes());
            }
            let no_service = cli.no_service;
            let all = store::load_all(&dir);
            let this_code = code.as_deref().map(fingerprint::code_hash);
            // the card's two boxes, when the platform's answer carries them (a new code only)
            let mut choices: Option<provider::Choices> = None;
            let outcome: Result<cmds::Done, cmds::SetupError> = async {
                // Already set up: the machine this run is about (the pinned key, or the only one)
                let keep = |e: &store::Entry, out: &mut std::io::Stdout| -> store::Entry {
                    cmds::say_kept(&ui, out, e);
                    e.clone()
                };
                let pinned = |pin: &str| {
                    all.iter().find(|e| {
                        e.cfg
                            .machine_key
                            .as_deref()
                            .is_some_and(|k| k.eq_ignore_ascii_case(pin))
                    })
                };
                let not_for_that = || cmds::SetupError::from(said::NOT_FOR_THAT);
                let entry = match code {
                    None => match (&machine_key, all.len()) {
                        // a first install: nothing saved yet, so the one thing to do, in words that do not read as a crash
                        (_, 0) => {
                            return Err(cmds::SetupError::new(
                                said::T_NOT_CONNECTED,
                                &said::not_connected_what(),
                                said::NEED_CODE,
                            ))
                        }
                        (Some(pin), _) => match pinned(pin) {
                            Some(e) => keep(e, &mut out),
                            None => return Err(not_for_that()),
                        },
                        (None, 1) => keep(&all[0], &mut out),
                        // an update run again with no code: every sign-in stays, and there is nothing to pick
                        (None, _) => {
                            let names: Vec<String> =
                                all.iter().map(|e| store::display_name(&e.name)).collect();
                            return cmds::keep_all(
                                &env_for!(Some(&all[0])),
                                no_service,
                                &names,
                                &mut out,
                                &ui,
                            );
                        }
                    },
                    Some(code) => {
                        let platform = pv.platform_url(platform);
                        let name = name.unwrap_or_else(|| pv.default_device_name());
                        match pv.redeem(&platform, &Secret::new(code), &key, &name).await {
                            Ok(got) => {
                                choices = got.choices;
                                let si = cmds::save_sign_in(
                                    &dir,
                                    &reserved,
                                    &got,
                                    machine_key.as_deref(),
                                    this_code,
                                    Some(&platform),
                                )?;
                                cmds::say_signed_in(&ui, &mut out, &si);
                                si.entry
                            }
                            // the very command this computer already ran: carry on with what it saved
                            Err(e) if pv.is_expired(&e) && this_code.is_some() => {
                                match all.iter().find(|s| s.cfg.code_hash == this_code) {
                                    Some(s)
                                        if machine_key.as_deref().is_some_and(|p| {
                                            s.cfg
                                                .machine_key
                                                .as_deref()
                                                .is_none_or(|k| !p.eq_ignore_ascii_case(k))
                                        }) =>
                                    {
                                        return Err(not_for_that())
                                    }
                                    Some(s) => keep(s, &mut out),
                                    None => return Err(cmds::sign_in_error(e)),
                                }
                            }
                            Err(e) => return Err(cmds::sign_in_error(e)),
                        }
                    }
                };
                let opts = cmds::SetupOpts {
                    share,
                    no_service,
                    name: store::display_name(&entry.name),
                    choices,
                    cloud: if cloud_folder {
                        Some(true)
                    } else if no_cloud_folder {
                        Some(false)
                    } else {
                        None
                    },
                };
                let mut input: Box<dyn keys::Input> = if ui.asks() {
                    Box::new(keys::Live::new())
                } else {
                    Box::new(keys::Typed::new(b""))
                };
                cmds::finish_setup(
                    &env_for!(Some(&entry)),
                    &opts,
                    entry.cfg.clone(),
                    input.as_mut(),
                    &mut out,
                    &ui,
                )
            }
            .await;
            match outcome {
                Ok(cmds::Done::Finished) => {}
                // Ctrl-C at a question: what was and was not saved is said; 130 as a shell reports it
                Ok(cmds::Done::Interrupted) => return Ok(130),
                Err(e) => {
                    eprint!("{}", ui.problem(e.title, &e.what, &e.todo));
                    return Ok(1);
                }
            }
        }
        Cmd::Shell { machine, shell } => {
            if let Some(p) = peer_named(&dir, machine.as_deref())? {
                let code =
                    remote::shell(key, p.target, &p.entry.dir, shell.unwrap_or_default()).await?;
                std::process::exit(code & 0xff);
            }
            let m = pick!(machine.as_deref());
            let to = Target::from_config(&m.cfg)?;
            let code = remote::shell(key, to, &m.dir, shell.unwrap_or_default()).await?;
            std::process::exit(code & 0xff);
        }
        Cmd::Machine(args) => {
            // `avr <name>`: a shell on that machine
            let [name] = args.as_slice() else {
                let all = store::load_all(&dir);
                eprintln!(
                    "{bin}: unknown command `{}`. A machine name stands alone ({bin} <name>). Machines: {}",
                    args.join(" "),
                    store::names(&all)
                , bin = crate::provider::bin());
                return Ok(2);
            };
            if let Some(p) = peer_named(&dir, Some(name.as_str()))? {
                let code = remote::shell(key, p.target, &p.entry.dir, String::new()).await?;
                std::process::exit(code & 0xff);
            }
            let m = pick!(Some(name.as_str()));
            let to = Target::from_config(&m.cfg)?;
            let code = remote::shell(key, to, &m.dir, String::new()).await?;
            std::process::exit(code & 0xff);
        }
        Cmd::Desktop {
            machine,
            no_browser,
            stats,
        } => {
            let m = pick!(machine.as_deref());
            let to = Target::from_config(&m.cfg)?;
            let code = remote::desktop(key, to, &m.dir, no_browser, stats).await;
            std::process::exit(code & 0xff);
        }
        Cmd::Forward { forwards, machine } => {
            let specs = forwards
                .iter()
                .map(|a| remote::parse_forward(a))
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(p) = peer_named(&dir, machine.as_deref())? {
                let code = remote::forward(key, p.target, &p.entry.dir, specs).await;
                std::process::exit(code & 0xff);
            }
            let m = pick!(machine.as_deref());
            let to = Target::from_config(&m.cfg)?;
            let code = remote::forward(key, to, &m.dir, specs).await;
            std::process::exit(code & 0xff);
        }
        Cmd::Expose { exposes, machine } => {
            let specs = exposes
                .iter()
                .map(|a| remote::parse_expose(a))
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(p) = peer_named(&dir, machine.as_deref())? {
                let code = remote::expose(key, p.target, &p.entry.dir, specs).await;
                std::process::exit(code & 0xff);
            }
            let m = pick!(machine.as_deref());
            let to = Target::from_config(&m.cfg)?;
            let code = remote::expose(key, to, &m.dir, specs).await;
            std::process::exit(code & 0xff);
        }
        Cmd::Cp {
            recursive,
            quiet,
            paths,
        } => {
            let mut names: Vec<String> =
                store::load_all(&dir).into_iter().map(|e| e.name).collect();
            // a paired computer's name works before the colon too (a machine of the same name wins)
            names.extend(peers::list(&dir).into_iter().map(|(_, n)| n));
            let (want, paths) = match split_cp_paths(paths, &names) {
                Ok(x) => x,
                Err(e) => {
                    eprintln!("{bin}: {e}", bin = crate::provider::bin());
                    return Ok(2);
                }
            };
            if let Some(p) = peer_named(&dir, want.as_deref())? {
                let code =
                    remote::copy(key, p.target, &p.entry.dir, paths, recursive, quiet).await?;
                std::process::exit(code & 0xff);
            }
            let m = pick!(want.as_deref());
            let to = Target::from_config(&m.cfg)?;
            let code = remote::copy(key, to, &m.dir, paths, recursive, quiet).await?;
            std::process::exit(code & 0xff);
        }
        Cmd::Status { detail, platform } => {
            let all = store::load_all(&dir);
            let facts = ui::Facts::detect(1);
            let ui = ui::Ui::new(ui::looks(&facts), facts.cols, Some(&home));
            // a person looking (or an explicit address) gets the provider's answer too, within a few seconds; scripts get this computer's facts
            let mut asked = std::collections::HashMap::new();
            if !all.is_empty() && (platform.is_some() || facts.out_tty) {
                let rx = ask_each(&all, platform.as_deref());
                let mut left = all.len();
                while left > 0 {
                    let Ok((id, a)) = tokio::task::block_in_place(|| {
                        rx.recv_timeout(ASK_WITHIN + std::time::Duration::from_secs(1))
                    }) else {
                        break;
                    };
                    asked.insert(id, a);
                    left -= 1;
                }
            }
            let paired = anyend::status_text(&dir, mgr);
            if all.is_empty() && paired.is_some() {
                // only paired computers here: no machine to report
                println!(
                    "{} {} (protocol {})",
                    words().bin,
                    env!("CARGO_PKG_VERSION"),
                    link_core::PROTOCOL_VERSION
                );
            } else {
                cmds::status(&dir, mgr, &mut std::io::stdout(), &ui, detail, &asked)?
            }
            if let Some(t) = paired {
                println!("\n{t}");
            }
            if detail {
                if let Some(t) = live::detail_text(&dir) {
                    println!("\n{t}");
                }
            }
        }
        Cmd::Remove { machine } => {
            let all = store::load_all(&dir);
            let m = match store::find(&all, &machine) {
                Ok(m) => m.clone(),
                Err(e) => {
                    eprintln!("{bin}: {e}", bin = crate::provider::bin());
                    return Ok(2);
                }
            };
            println!("{}", cmds::remove(&dir, mgr, &m)?);
        }
        Cmd::Stop { what } => {
            let all = store::load_all(&dir);
            // a machine's name, else a folder being shared with one of them
            let by_name = what.as_deref().and_then(|w| store::find(&all, w).ok());
            let (m, folder) = match (&what, by_name) {
                (Some(_), Some(m)) => (m.clone(), None),
                (Some(w), None) => {
                    let given = std::fs::canonicalize(w).unwrap_or_else(|_| PathBuf::from(w));
                    match all
                        .iter()
                        .find(|e| e.cfg.folder.as_deref() == Some(given.as_path()))
                    {
                        Some(m) => (m.clone(), Some(PathBuf::from(w))),
                        None if all.len() == 1 => (all[0].clone(), Some(PathBuf::from(w))),
                        None => {
                            eprintln!(
                                "{bin}: {w} is neither a machine nor a folder being shared. Machines: {}",
                                store::names(&all)
                            , bin = crate::provider::bin());
                            return Ok(2);
                        }
                    }
                }
                (None, _) => (pick!(None), None),
            };
            let facts = ui::Facts::detect(1);
            let ui = ui::Ui::new(ui::looks(&facts), facts.cols, Some(&home));
            cmds::stop(
                &env_for!(Some(&m)),
                folder.as_deref(),
                &mut std::io::stdout(),
                &ui,
            )?
        }
        Cmd::Rename { from, to } => {
            store::rename(&dir, &from, &to, &reserved)?;
            println!("{from} is now called {to}.");
        }
        Cmd::Run { machine, command } => {
            // `avr run` alone is the sharing service (the installed units call it); `avr run --` with
            // nothing after it is a mistake, never the service.
            let dashes = std::env::args()
                .skip_while(|a| a != "run")
                .any(|a| a == "--");
            if dashes && command.is_empty() {
                return Err(format!(
                    "nothing to run: give a command after `--`, e.g. {bin} run -- ls",
                    bin = crate::provider::bin()
                ));
            }
            if !command.is_empty() {
                if let Some(p) = peer_named(&dir, machine.as_deref())? {
                    let code = remote::run_command(key, p.target, &p.entry.dir, command).await;
                    std::process::exit(code & 0xff);
                }
            }
            let m = pick!(machine.as_deref());
            if !command.is_empty() {
                let to = Target::from_config(&m.cfg)?;
                let code = remote::run_command(key, to, &m.dir, command).await;
                std::process::exit(code & 0xff);
            }
            let cfg = &m.cfg;
            if let Some(w) = cmds::mismatch_words(cfg.machine_protocol) {
                eprintln!("{w}");
            }
            let to = Target::from_config(cfg)?;
            // what the other side says about this machine, and the Cloud folder that follows the card's second box
            let watch = pv.watch(&m, &dir, &home, &exe);
            match (cfg.folder.clone(), watch) {
                (Some(folder), watch) => serve_folder(key, folder, to, &m.dir, watch).await?,
                // nothing shared, but this computer can open the Cloud folder: keep watching the card
                (None, Some(watch)) => serve_cloud_only(watch).await,
                (None, _) => {
                    return Err(words().apply("no folder is shared yet: run `{bin} share <folder>`"))
                }
            }
        }
        Cmd::Id => println!("{}", key.public()),
        Cmd::Machines { json, platform } => {
            return pv
                .command(provider::Command::Machines { json, platform }, cx!())
                .await
        }
        Cmd::Wait {
            machine,
            timeout,
            platform,
        } => {
            return pv
                .command(
                    provider::Command::Wait {
                        machine,
                        timeout,
                        platform,
                    },
                    cx!(),
                )
                .await
        }
        Cmd::Mount { args, serve } => {
            // a machine is called by its name, its id or the name it is shown as (`store::find`)
            let all = store::load_all(&dir);
            let (want, dir_arg) = match args.as_slice() {
                [] => (None, None),
                [a, b] => (Some(a.clone()), Some(PathBuf::from(b))),
                [a] if store::find(&all, a).is_ok() || anyend::is_peer(&dir, Some(a)) => {
                    (Some(a.clone()), None)
                }
                [a] => (None, Some(PathBuf::from(a))),
                _ => return Err("give a machine and/or a folder".into()),
            };
            if let Some(p) = peer_named(&dir, want.as_deref())? {
                if serve {
                    let point = dir_arg.ok_or("the background process needs the folder to open")?;
                    return mount::serve(key, p.target, &p.entry, &point, &home).await;
                }
                // a folder opens at a drive letter on Windows: none given is the first free one
                let dir_arg = if cfg!(windows) {
                    dir_arg
                } else {
                    dir_arg.or_else(|| Some(home.join(format!("from-{}", p.entry.name))))
                };
                return mount::start(mount::StartArgs {
                    root: &dir,
                    entry: &p.entry,
                    dir_arg,
                    home: &home,
                    exe: &exe,
                    wake: None,
                    names: Vec::new(),
                    wake_timeout: std::time::Duration::from_secs(0),
                })
                .await;
            }
            let m = pick!(want.as_deref());
            let to = Target::from_config(&m.cfg)?;
            if serve {
                let point = dir_arg.ok_or("the background process needs the folder to open")?;
                return mount::serve(key, to, &m, &point, &home).await;
            }
            let credential = signed_in_credential(&m.cfg).ok_or_else(said::not_signed_in)?;
            let wake_names = vec![
                m.name.clone(),
                store::name_from_address(m.cfg.machine.as_deref().unwrap_or("")),
            ];
            let wake = provider::Wake {
                platform: platform_for(&m.cfg),
                credential,
                url: to.url,
                machine_key: to.machine_key,
                key,
            };
            return mount::start(mount::StartArgs {
                root: &dir,
                entry: &m,
                dir_arg,
                home: &home,
                exe: &exe,
                wake: Some(wake),
                names: wake_names,
                wake_timeout: std::time::Duration::from_secs(300),
            })
            .await;
        }
        Cmd::Unmount { what, discard } => {
            return mount::unmount(&dir, what.as_deref(), discard).await
        }
        Cmd::Pair {
            code,
            hub,
            name,
            machine,
            machine_key,
            credential_file,
        } => {
            // Without any of the older flags this is pairing by code; with one it is the older `pair`, unchanged.
            if machine.is_none() && machine_key.is_none() && credential_file.is_none() {
                let done =
                    crate::pair::cli::command(&dir, &key, code, hub, name, words().bin).await?;
                // paired: the background service lets the other computer reach this one
                if let Some(n) = anyend::ensure_service(&dir, mgr, &exe, &home, &default_dir) {
                    eprintln!("note: {n}");
                }
                return Ok(done);
            }
            let machine_key =
                machine_key.ok_or("give --machine-key: the machine's key from its page")?;
            PublicKey::from_hex(&machine_key).ok_or("the machine key must be 64 hex characters")?;
            let file = read_credential(credential_file.as_deref())?
                .ok_or("give --credential-file or set LINK_DEVICE_CREDENTIAL")?;
            let machine = machine.or(file.address).ok_or_else(|| {
                words().apply(
                    "no machine address: give --machine or use the {device_file}, which has one",
                )
            })?;
            let machine = credential::normalise_address(&machine)?;
            let cred = file.credential;
            save_config(&dir, &machine, &machine_key, &cred)?;
            println!("this device's key: {}", key.public());
            println!(
                "add it on the machine:  {} devices add {} --name <this computer>",
                words().machine_program,
                key.public()
            );
        }
        Cmd::Unpair { name } => return crate::pair::cli::unpair(&dir, &name),
        Cmd::Allow { peer, what } => {
            let thing = anyend::parse_thing(&what)?;
            let (changed, said) = anyend::allow(&dir, &peer, thing, &mut anyend::Terminal)?;
            println!("{said}");
            if changed {
                if let Some(n) = anyend::ensure_service(&dir, mgr, &exe, &home, &default_dir) {
                    eprintln!("note: {n}");
                }
            }
            return Ok(if changed { 0 } else { 1 });
        }
        Cmd::Deny { peer, what } => {
            println!(
                "{}",
                anyend::deny(&dir, &peer, anyend::parse_thing(&what)?)?
            );
        }
        Cmd::Host => return anyend::run_host(&dir, key).await,
        Cmd::Route { peer } => print!("{}", live::route_text(&dir, &peer)?),
        Cmd::Connect {
            machine,
            machine_key,
            platform,
            name,
        } => {
            return pv
                .command(
                    provider::Command::Connect {
                        machine,
                        machine_key,
                        platform,
                        name,
                    },
                    cx!(),
                )
                .await
        }
        Cmd::Share {
            folder,
            machine_name,
            with,
            read_only,
            foreground,
            machine,
            machine_key,
            credential_file,
        } => {
            if let Some(peer) = with {
                println!("{}", anyend::share_with(&dir, &peer, &folder, read_only)?);
                if let Some(n) = anyend::ensure_service(&dir, mgr, &exe, &home, &default_dir) {
                    eprintln!("note: {n}");
                }
                return Ok(0);
            }
            if !foreground {
                if machine.is_some() || machine_key.is_some() || credential_file.is_some() {
                    return Err("--machine, --machine-key and --credential-file only work with --foreground".into());
                }
                let m = pick!(machine_name.as_deref());
                let facts = ui::Facts::detect(1);
                let ui = ui::Ui::new(ui::looks(&facts), facts.cols, Some(&home));
                cmds::share(&env_for!(Some(&m)), &folder, &mut std::io::stdout(), &ui)?;
                return Ok(0);
            }
            let (saved, mdir) = if store::load_all(&dir).is_empty() {
                (config::Config::default(), dir.clone())
            } else {
                let m = pick!(machine_name.as_deref());
                (m.cfg, m.dir)
            };
            let file = read_credential(credential_file.as_deref())?;
            let url = machine
                .or(file.as_ref().and_then(|f| f.address.clone()))
                .or(saved.machine)
                .ok_or_else(|| {
                    format!(
                        "no machine address: run `{bin} setup` first or give --machine",
                        bin = crate::provider::bin()
                    )
                })?;
            let url = credential::normalise_address(&url)?;
            let mkey = machine_key.or(saved.machine_key).ok_or_else(|| {
                format!(
                    "no machine key: run `{bin} setup` first or give --machine-key",
                    bin = crate::provider::bin()
                )
            })?;
            let mkey =
                PublicKey::from_hex(&mkey).ok_or("the machine key must be 64 hex characters")?;
            let cred = file.map(|f| f.credential).or(saved.credential);
            let root_path = folder;
            serve_folder(
                key,
                root_path,
                Target {
                    url,
                    machine_key: mkey,
                    credential: cred,
                    relay: None,
                    peers_dir: None,
                },
                &mdir,
                None,
            )
            .await?;
        }
    }
    Ok(0)
}

/// Where and as whom to connect.
pub struct Target {
    pub url: String,
    pub machine_key: PublicKey,
    pub credential: Option<String>,
    /// A paired computer reached through this hub (`wss://<hub>`): the relay's join side, no credential (`docs/anyend.md`).
    pub relay: Option<String>,
    /// For a paired computer: the config folder whose peer list is read again at every open and every tick, so unpairing here ends the
    /// connection (`docs/anyend.md`). `None` for a machine.
    pub peers_dir: Option<std::path::PathBuf>,
}

impl Target {
    pub fn from_config(c: &config::Config) -> Result<Target, String> {
        Ok(Target {
            url: credential::normalise_address(c.machine.as_deref().ok_or("no machine address")?)?,
            machine_key: PublicKey::from_hex(c.machine_key.as_deref().ok_or("no machine key")?)
                .ok_or("the saved machine key is not valid")?,
            credential: c.credential.clone(),
            relay: None,
            peers_dir: None,
        })
    }
}

/// Seconds from the environment (tests shorten the waits), else the default.
fn secs_env(key: &str, default: u64) -> std::time::Duration {
    let s = std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s > 0)
        .unwrap_or(default);
    std::time::Duration::from_secs(s)
}

/// How often the Cloud folder is looked at: `AVR_CLOUD_EVERY` seconds, 60 at most.
fn cloud_every() -> std::time::Duration {
    secs_env("AVR_CLOUD_EVERY", 60).min(std::time::Duration::from_secs(60))
}

/// Keep the Cloud folder in step with the card on a thread of its own, so a slow mount never holds up the sharing.
fn spawn_keeper(w: Arc<dyn provider::Watch>) {
    let _ = std::thread::Builder::new()
        .name("cloud-folder".into())
        .spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(w.keep(cloud_every()));
            }
        });
}

/// The service of a computer that shares no folder: it only keeps the Cloud folder in step with the card.
async fn serve_cloud_only(w: Arc<dyn provider::Watch>) {
    let mut term = crate::sig::Terminate::new();
    eprintln!("{}", said::SERVICE_CLOUD_ONLY);
    tokio::select! {
        _ = w.keep(cloud_every()) => {}
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

/// How a round of sharing ended.
enum Round {
    Quit,
    /// The platform's list does not have the machine any more: sharing stopped, the connection closed.
    Gone,
}

/// Share `folder` with the machine until Ctrl-C or the service is told to stop. Reconnects by itself. When the
/// machine's address stops answering the way a working one does, the platform's list says what became of the machine: if
/// it is gone, sharing stops, one line says so, and only a rare look at the list goes on (an hour apart).
async fn serve_folder(
    key: KeyPair,
    folder: PathBuf,
    to: Target,
    dir: &Path,
    watch: Option<Arc<dyn provider::Watch>>,
) -> Result<(), String> {
    if let Some(w) = &watch {
        spawn_keeper(w.clone());
    }
    let root = Arc::new(
        link_files::Root::open(&folder).map_err(|e| format!("{}: {e}", folder.display()))?,
    );
    let mut term = crate::sig::Terminate::try_new().map_err(|e| e.to_string())?;
    eprintln!("sharing {} (Ctrl-C to stop)", folder.display());
    loop {
        let round = serve_round(&key, &folder, &root, &to, dir, watch.as_ref(), &mut term).await?;
        let Round::Gone = round else { break };
        let Some(w) = &watch else { break };
        // Gone: no connection, no sharing. Look at the list now and then; resume if the machine is there again.
        let every = secs_env("AVR_GONE_CHECK", 60 * 60);
        let back = loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break false,
                _ = term.recv() => break false,
                _ = tokio::time::sleep(every) => {}
            }
            if let Ask::Answered(Some(_)) = w.ask().await {
                eprintln!(
                    "the machine is in the {} list again; sharing {} again",
                    words().provider,
                    folder.display()
                );
                break true;
            }
        };
        if !back {
            break;
        }
    }
    eprintln!("stopping");
    route::clear(dir);
    route::clear_state(dir);
    Ok(())
}

async fn serve_round(
    key: &KeyPair,
    folder: &Path,
    root: &Arc<link_files::Root>,
    to: &Target,
    dir: &Path,
    watch: Option<&Arc<dyn provider::Watch>>,
    term: &mut crate::sig::Terminate,
) -> Result<Round, String> {
    let registry = Registry::new();
    let service = link_files::serve(&registry, root.clone())
        .map_err(|e| link_files::limits::watch_error_text(&e, crate::provider::bin()))?;
    let mut cfg = ClientConfig::new(to.url.clone(), key.clone());
    cfg.credential = to.credential.clone().map(Secret::new);
    cfg.machine_key = Some(to.machine_key);
    cfg.answers = provider().answers();
    cfg.direct = route::direct_config(&config::Config::load(dir));
    let client = Client::start(cfg, registry);
    let mut route_rx = client.watch_route();
    route::write(dir, &route_rx.borrow());
    let mut state = client.watch_state();
    let mut last = String::new();
    // what the platform said about the machine while the connection fails
    let (vtx, mut vrx) = tokio::sync::mpsc::unbounded_channel::<provider::Verdict>();
    let mut said: Option<(route::LinkKind, String)> = None;
    let mut asking = false;
    let ask_every = secs_env("AVR_ASK_EVERY", 5 * 60);
    let mut tick = tokio::time::interval(ask_every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_ask: Option<std::time::Instant> = None;
    let outcome = loop {
        let now = state.borrow().clone();
        let failing = matches!(
            now,
            LinkState::AddressUnknown
                | LinkState::Redirected
                | LinkState::Refused
                | LinkState::Unavailable
        );
        if !failing {
            said = None;
        }
        // a failing address: ask the platform's list what became of the machine (now, then every few minutes)
        if let (true, Some(w), false) = (failing, watch, asking) {
            if last_ask.is_none_or(|t| t.elapsed() >= ask_every) {
                asking = true;
                last_ask = Some(std::time::Instant::now());
                let (w, tx) = (w.clone(), vtx.clone());
                tokio::spawn(async move {
                    let _ = tx.send(provider().verdict(&w.ask().await));
                });
            }
        }
        let (kind, line) = match (&now, &said) {
            (_, Some((k, l))) if failing => (*k, l.clone()),
            (LinkState::Connecting, _) => (route::LinkKind::Connecting, "connecting".to_string()),
            (LinkState::Online, _) => (
                route::LinkKind::Connected,
                "connected: the machine can see the folder".to_string(),
            ),
            (LinkState::Offline(why), _) => {
                let hint = cmds::handshake_hint(why)
                    .map(|h| format!(" {h}"))
                    .unwrap_or_default();
                (
                    route::LinkKind::Offline,
                    format!("not connected ({why}); retrying.{hint}"),
                )
            }
            (LinkState::Unavailable, _) => (
                route::LinkKind::Stopped,
                "the machine is stopped; it is waking. Will try again shortly".to_string(),
            ),
            (s, _) => {
                let a = link_core::answer::of_state(s).expect("an answer");
                let kind = match a {
                    link_core::answer::Answer::Refused => route::LinkKind::Refused,
                    link_core::answer::Answer::NoAnswer => route::LinkKind::NoAnswer,
                    _ => route::LinkKind::Offline,
                };
                (kind, cmds::answer_line(a))
            }
        };
        if line != last {
            eprintln!("{line}");
            route::write_link(dir, kind, &line);
            last = line;
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break Round::Quit,
            _ = term.recv() => break Round::Quit,
            r = state.changed() => if r.is_err() { break Round::Quit },
            _ = tick.tick() => { asking = false; }
            v = vrx.recv() => {
                asking = false;
                use provider::Verdict;
                let Some(v) = v else { break Round::Quit };
                let name = watch.map_or("<name>", |w| w.name());
                let words = provider().verdict_words(v, name);
                match v {
                    Verdict::Gone => {
                        let line = format!("{words} Sharing {} stopped; nothing in it was changed.", folder.display());
                        eprintln!("{line}");
                        route::write_link(dir, route::LinkKind::Gone, &line);
                        break Round::Gone;
                    }
                    Verdict::SwitchedOff => said = Some((route::LinkKind::Stopped, words)),
                    Verdict::SignInRefused => said = Some((route::LinkKind::Refused, words)),
                    Verdict::PlatformNoAnswer => said = Some((route::LinkKind::NoAnswer, words)),
                    Verdict::RunningButUnreachable | Verdict::LinkOff => {
                        said = Some((route::LinkKind::Offline, words))
                    }
                }
            }
            r = route_rx.changed() => {
                if r.is_err() { break Round::Quit }
                let info = route_rx.borrow().clone();
                route::write(dir, &info);
                eprintln!("route: {}", info.describe());
            }
        }
    };
    drop(service);
    client.shutdown().await;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    /// What the help of `mount` says about Windows is what the command says when a folder opens: the same four limits.
    #[test]
    fn the_help_of_mount_names_every_limit_the_command_says_on_windows() {
        let mut c = super::command();
        let help = c
            .find_subcommand_mut("mount")
            .unwrap()
            .render_long_help()
            .to_string();
        for phrase in [
            "WebClient service must be running",
            "Start-Service WebClient",
            "files over 50 MB",
            "A big folder is slow",
            "deprecated",
            "drive letter",
        ] {
            assert!(help.contains(phrase), "{phrase}: {help}");
            if phrase != "drive letter" {
                assert!(
                    crate::winmount::limits_words().join("\n").contains(phrase),
                    "the command's own words lack: {phrase}"
                );
            }
        }
    }

    #[test]
    fn no_machine_can_be_called_mount_or_unmount() {
        let r = super::reserved_names();
        for w in ["mount", "unmount"] {
            assert!(r.iter().any(|n| n == w), "{w} must be a reserved name");
        }
    }

    /// The words of the program that runs this library reach every help text and every message: with the neutral words nothing says `avr`
    /// (a help snapshot of the program that brings its own words would not show a name that is only right because it is that program's).
    #[test]
    fn with_the_neutral_words_no_help_or_message_names_avr() {
        fn walk(c: &mut clap::Command, path: &str, out: &mut Vec<(String, String)>) {
            out.push((path.to_string(), c.render_long_help().to_string()));
            let names: Vec<String> = c
                .get_subcommands()
                .map(|s| s.get_name().to_string())
                .collect();
            for n in names {
                if let Some(s) = c.find_subcommand_mut(&n) {
                    walk(s, &format!("{path} {n}"), out);
                }
            }
        }
        let mut helps = Vec::new();
        walk(&mut super::command(), "", &mut helps);
        assert!(helps.len() > 10, "{} helps", helps.len());
        let mut all: Vec<(String, String)> = helps;
        all.extend(
            crate::said::all()
                .into_iter()
                .map(|s| ("said".to_string(), s)),
        );
        let bin = crate::provider::bin();
        assert_eq!(bin, crate::BINARY_NAME);
        for (what, text) in &all {
            for word in text.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')) {
                assert_ne!(word, "avr", "`avr` in the neutral words of{what}: {text}");
            }
        }
        assert!(
            all.iter().any(|(_, t)| t.contains(bin)),
            "the program's name is in the help"
        );
    }
}
