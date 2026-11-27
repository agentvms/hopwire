// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! What a program that brings its own other side (a hosted service that keeps the machine's address, sign-in and list) passes
//! to this library: its words (`Words`) and what only it can do (`Provider`). `run` installs it once; everything else reads
//! it through [`provider`]. Without one (`Plain`) the library has the neutral words and none of the platform's doing.
//!
//! The product's own name is defined here and nowhere else: `PRODUCT_NAME` and `BINARY_NAME` are the placeholders the
//! plain build uses; a flavour passes its own in `Words`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::Duration;

use link_core::answer::AnswerTable;
use link_core::{KeyPair, PublicKey, Secret};

use crate::store::Entry;

/// The placeholder for the product's name in text a person reads. A flavour passes its own through `Words::product`.
pub const PRODUCT_NAME: &str = "Hopwire";
/// The hub a program without another side meets its paired computers through, until a person names one (`pair --hub`, or the file
/// `hub` in the settings folder). A name, never an address: moving the hosted hub is a change of its DNS record. Self-hosting is first-class
/// (`docs/hub.md`); a flavour whose other side is a platform passes no default (`Provider::default_hub`).
pub const DEFAULT_HUB: &str = "wss://hub.tnyforge.com";
/// The placeholder for the program's file name in text a person reads. A flavour passes its own through `Words::bin`.
pub const BINARY_NAME: &str = "hopwire";

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
/// For work that stays on the thread that runs the command (it may hold the service manager across a wait).
pub type LocalFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Every word and name the library takes from the program that runs it.
#[derive(Debug, Clone)]
pub struct Words {
    /// The product's name as the header and the help say it.
    pub product: &'static str,
    /// The program's file name, as the help and the messages say it.
    pub bin: &'static str,
    /// The other side's name, as in "No answer from <provider>." Empty when there is none.
    pub provider: &'static str,
    /// Where the settings live, relative to the home folder (`.config/<name>`).
    pub config_dir: &'static str,
    /// The name of this program's folder under the cache folder.
    pub cache_dir: &'static str,
    /// A folder in the home folder that belongs to the other side: nothing is opened over it, and a setup with nobody to
    /// ask shares it.
    pub own_folder: &'static str,
    /// How a connection that goes through the other side is called in status lines (`through <provider>`).
    pub route_name: &'static str,
    /// launchd label of the background service, and the name it had before (only the migration reads that).
    pub label: &'static str,
    pub legacy_label: &'static str,
    /// systemd unit of the one-machine service older versions installed, and the one before that.
    pub unit: &'static str,
    pub legacy_unit: &'static str,
    /// `<prefix><machine id>.service`
    pub unit_prefix: &'static str,
    /// The description line of the systemd unit.
    pub unit_description: &'static str,
    /// What the help text calls the address of the other side's service, and the sign-in file it knows.
    pub platform_default_word: &'static str,
    /// The sign-in file of the other side's own command line, and the command that makes it.
    pub device_file: &'static str,
    pub device_connect: &'static str,
    /// The name of the program that answers on a machine of the other side, as the help and the messages call it (`{machine_program}`).
    pub machine_program: &'static str,
}

impl Words {
    /// The neutral words: the placeholders and no other side.
    pub const PLAIN: Words = Words {
        product: PRODUCT_NAME,
        bin: BINARY_NAME,
        provider: "Platform",
        config_dir: ".config/link",
        cache_dir: "link",
        own_folder: "Link",
        route_name: "through a relay",
        label: "link",
        legacy_label: "link.legacy",
        unit: "link.service",
        legacy_unit: "link-legacy.service",
        unit_prefix: "link-",
        unit_description: "share a folder with your machine",
        platform_default_word: "the default",
        device_file: "device file",
        device_connect: "device connect",
        machine_program: "program",
    };

    /// Help and message text with the program's words in it: `{product}`, `{bin}`, `{provider}`, `{config_dir}`,
    /// `{platform_default}`, `{device_file}`, `{device_connect}`, `{machine_program}`.
    pub fn apply(&self, text: &str) -> String {
        text.replace("{product}", self.product)
            .replace("{bin}", self.bin)
            .replace("{provider}", self.provider)
            .replace("{config_dir}", self.config_dir)
            .replace("{platform_default}", self.platform_default_word)
            .replace("{device_file}", self.device_file)
            .replace("{device_connect}", self.device_connect)
            .replace("{machine_program}", self.machine_program)
            .replace("{config_dir_name}", self.cache_dir)
    }
}

/// What the other side's list says about a machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub status: String,
    pub link_enabled: bool,
}

/// What the other side said when asked about a machine.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    /// The list could not be had.
    NoAnswer,
    /// The list refused this computer's sign-in.
    SignedOut,
    /// The list came, and the machine is in it (`Some`) or not (`None`).
    Answered(Option<Listed>),
}

/// What became of a machine whose dial failed, as the other side's list tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The list answered and the machine is not in it.
    Gone,
    /// In the list, stopped (or starting).
    SwitchedOff,
    /// In the list and running: the dial failed for a sign-in or Link reason.
    RunningButUnreachable,
    /// In the list, running, but Link is switched off for it.
    LinkOff,
    /// The list refused this computer's sign-in.
    SignInRefused,
    /// The list could not be had (no network, a timeout, an error). Never "gone".
    PlatformNoAnswer,
}

impl Verdict {
    /// Put the other side's answer to "what became of this machine?" into a verdict. Only an answered list that lacks the
    /// machine says gone; anything short of an answer never does.
    pub fn of(ask: &Ask) -> Verdict {
        match ask {
            Ask::NoAnswer => Verdict::PlatformNoAnswer,
            Ask::SignedOut => Verdict::SignInRefused,
            Ask::Answered(None) => Verdict::Gone,
            Ask::Answered(Some(m)) if m.status != "running" => Verdict::SwitchedOff,
            Ask::Answered(Some(m)) if !m.link_enabled => Verdict::LinkOff,
            Ask::Answered(Some(_)) => Verdict::RunningButUnreachable,
        }
    }
}

/// What the Cloud folder question is answered by at setup (the card's two boxes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choices {
    pub computer_folder: bool,
    pub cloud_folder: bool,
}

impl Choices {
    /// Is any box ticked?
    pub fn any(&self) -> bool {
        self.computer_folder || self.cloud_folder
    }
}

/// What a one-time code gets: the sign-in and the machine it is for.
pub struct Redeemed {
    pub credential: Secret,
    pub machine_address: String,
    pub machine_key: String,
    pub fingerprint: Option<String>,
    pub machine_version: Option<String>,
    pub machine_protocol: Option<u32>,
    pub machine_folder: Option<String>,
    pub machine_name: Option<String>,
    pub machine_id: Option<String>,
    pub choices: Option<Choices>,
}

impl std::fmt::Debug for Redeemed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redeemed")
            .field("credential", &"<redacted>")
            .field("machine_address", &self.machine_address)
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

/// How to reach a machine to wake it.
pub struct Wake {
    pub platform: String,
    pub credential: Secret,
    pub url: String,
    pub machine_key: PublicKey,
    pub key: KeyPair,
}

/// Why waking a machine did not end well; `code` is the exit status.
pub struct Failure {
    pub code: u8,
    pub why: String,
}

/// Where the program keeps what a command needs.
pub struct Context<'a> {
    /// The config directory (the device key and every machine's settings live under it).
    pub dir: &'a Path,
    pub key: &'a KeyPair,
    pub home: &'a Path,
    pub mgr: &'a dyn crate::service::ServiceManager,
}

/// What the service does for one machine besides sharing: ask the other side what became of it, and keep the Cloud
/// folder in step with it.
pub trait Watch: Send + Sync {
    /// Ask the other side's list about this machine now.
    fn ask(&self) -> BoxFuture<'_, Ask>;
    /// The machine's short name, as the messages call it.
    fn name(&self) -> &str;
    /// Keep the Cloud folder in step until the process ends.
    fn keep(self: std::sync::Arc<Self>, every: Duration) -> LocalFuture<'static, ()>;
}

/// The commands only the other side's flavour has.
pub enum Command {
    Machines {
        json: bool,
        platform: Option<String>,
    },
    Wait {
        machine: String,
        timeout: u64,
        platform: Option<String>,
    },
    Connect {
        machine: String,
        machine_key: String,
        platform: Option<String>,
        name: Option<String>,
    },
}

pub trait Provider: Send + Sync + 'static {
    fn words(&self) -> &Words;

    /// The words and statuses of the dial answers.
    fn answers(&self) -> &'static dyn AnswerTable;

    /// The STUN server the direct route uses when nothing is configured, for a sign-in at `platform`.
    fn default_stun(&self, platform: &str) -> Option<String>;

    /// The hub (`wss://<hub>`, no path) to use when none is given and none is written down; none by default.
    fn default_hub(&self) -> Option<String> {
        None
    }

    /// The address this machine's sign-in belongs to: the environment, else what setup saved, else the default.
    fn platform_for(&self, saved: Option<&str>) -> String;

    /// The address named by a flag, else the environment, else the default.
    fn platform_url(&self, flag: Option<String>) -> String;

    /// The name this computer goes by when none is given.
    fn default_device_name(&self) -> String;

    /// Redeem a one-time setup code.
    fn redeem<'a>(
        &'a self,
        platform: &'a str,
        code: &'a Secret,
        key: &'a KeyPair,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Redeemed, String>>;

    /// Is this error the one for a code that was already used or has expired?
    fn is_expired(&self, error: &str) -> bool;

    /// What the other side says about this machine, or None when this program has no other side or nothing to ask with.
    fn watch(
        &self,
        entry: &Entry,
        root: &Path,
        home: &Path,
        exe: &Path,
    ) -> Option<std::sync::Arc<dyn Watch>>;

    /// One machine's answer, for `status` and the picker.
    fn ask<'a>(&'a self, entry: &'a Entry, platform_flag: Option<&'a str>) -> BoxFuture<'a, Ask>;

    /// What became of a machine, from the other side's answer about it (one rule for every program: `Verdict::of`).
    fn verdict(&self, ask: &Ask) -> Verdict {
        Verdict::of(ask)
    }
    /// The sentence and the one thing to do for a verdict.
    fn verdict_row(&self, v: Verdict) -> (&'static str, &'static str);
    /// A verdict's words with the one thing to do in this program's own terms.
    fn verdict_words(&self, v: Verdict, name: &str) -> String;

    /// Wake a machine and wait until it answers.
    fn wake<'a>(
        &'a self,
        target: &'a Wake,
        names: &'a [String],
        own: bool,
        platform_id: Option<&'a str>,
        timeout: Duration,
        say: &'a (dyn Fn(&str) + Sync),
    ) -> BoxFuture<'a, Result<(), Failure>>;

    /// The commands only this flavour has.
    fn command<'a>(&'a self, cmd: Command, cx: Context<'a>) -> LocalFuture<'a, Result<u8, String>>;
}

/// The program that has no other side: neutral words, nothing to ask.
pub struct Plain;

impl Provider for Plain {
    fn words(&self) -> &Words {
        &Words::PLAIN
    }
    fn answers(&self) -> &'static dyn AnswerTable {
        &link_core::answer::Neutral
    }
    fn default_stun(&self, _platform: &str) -> Option<String> {
        None
    }
    fn default_hub(&self) -> Option<String> {
        Some(DEFAULT_HUB.to_string())
    }
    fn platform_for(&self, saved: Option<&str>) -> String {
        saved.unwrap_or_default().to_string()
    }
    fn platform_url(&self, flag: Option<String>) -> String {
        flag.unwrap_or_default()
    }
    fn default_device_name(&self) -> String {
        "this computer".into()
    }
    fn redeem<'a>(
        &'a self,
        _platform: &'a str,
        _code: &'a Secret,
        _key: &'a KeyPair,
        _name: &'a str,
    ) -> BoxFuture<'a, Result<Redeemed, String>> {
        Box::pin(async { Err("this program has no one-time code to redeem".to_string()) })
    }
    fn is_expired(&self, _error: &str) -> bool {
        false
    }
    fn watch(&self, _: &Entry, _: &Path, _: &Path, _: &Path) -> Option<std::sync::Arc<dyn Watch>> {
        None
    }
    fn ask<'a>(&'a self, _: &'a Entry, _: Option<&'a str>) -> BoxFuture<'a, Ask> {
        Box::pin(async { Ask::NoAnswer })
    }
    fn verdict_row(&self, v: Verdict) -> (&'static str, &'static str) {
        match v {
            Verdict::Gone => (
                "This machine no longer exists.",
                "Remove it from this computer.",
            ),
            Verdict::SwitchedOff => ("This machine is switched off.", ""),
            Verdict::RunningButUnreachable => ("The machine is running but cannot be reached.", ""),
            Verdict::LinkOff => ("Sharing is switched off for this machine.", ""),
            Verdict::SignInRefused => (
                "Platform does not accept this computer's sign-in.",
                "Set this computer up again.",
            ),
            Verdict::PlatformNoAnswer => (
                "No answer from Platform.",
                "It keeps trying. Check this computer's network.",
            ),
        }
    }
    fn verdict_words(&self, v: Verdict, _name: &str) -> String {
        let (says, todo) = self.verdict_row(v);
        format!("{says} {todo}").trim_end().to_string()
    }
    fn wake<'a>(
        &'a self,
        _: &'a Wake,
        _: &'a [String],
        _: bool,
        _: Option<&'a str>,
        _: Duration,
        _: &'a (dyn Fn(&str) + Sync),
    ) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async {
            Err(Failure {
                code: 1,
                why: "there is no one to wake the machine".into(),
            })
        })
    }
    fn command<'a>(
        &'a self,
        _cmd: Command,
        _cx: Context<'a>,
    ) -> LocalFuture<'a, Result<u8, String>> {
        Box::pin(async { Err("this command is not part of this program".to_string()) })
    }
}

static PROVIDER: OnceLock<&'static dyn Provider> = OnceLock::new();

/// Install the program's provider. Once, before anything else; a second call is ignored.
pub fn install(p: &'static dyn Provider) {
    if PROVIDER.set(p).is_ok() {
        link_remote::connect::set_machine_program(p.words().machine_program);
    }
}

/// The provider this process runs with (`Plain` until `install`).
pub fn provider() -> &'static dyn Provider {
    PROVIDER.get().copied().unwrap_or(&Plain)
}

/// The program's file name as a person types it (`Words::bin`).
pub fn bin() -> &'static str {
    words().bin
}

/// The words of the provider.
pub fn words() -> &'static Words {
    provider().words()
}

/// Where the settings live when no `--config-dir` is given.
pub fn default_config_dir(home: &Path) -> PathBuf {
    home.join(words().config_dir)
}
