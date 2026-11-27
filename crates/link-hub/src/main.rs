// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! link-hub: a meeting point and relay for Link, one program to run on a server. See `docs/hub.md`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use link_hub::{AcmeSettings, Hub, HubConfig, Limits, TlsMode};

#[derive(Parser)]
#[command(
    name = "link-hub",
    version = link_core::version_tail().leak() as &str,
    about = "Meeting point and relay for Link: STUN, a relay for two programs that dial out, a pairing mailbox",
    after_help = "One command to run it: link-hub --domain hub.example.com (needs ports 443/tcp and 3478/udp open and the name pointing here).\nNothing is kept but counts; nothing is written to disk except the certificate cache of --domain."
)]
struct Cli {
    /// Get a certificate from Let's Encrypt for this name and serve over TLS (port 443 unless --bind says otherwise).
    #[arg(long, value_name = "NAME", conflicts_with_all = ["cert", "key", "plain"])]
    domain: Option<String>,
    /// A contact address for Let's Encrypt's expiry notices (with --domain).
    #[arg(long, value_name = "EMAIL", requires = "domain")]
    acme_email: Option<String>,
    /// Where the certificate and the account key are kept between runs (with --domain).
    #[arg(
        long,
        value_name = "DIR",
        default_value = "/var/lib/link-hub",
        requires = "domain"
    )]
    acme_cache: PathBuf,
    /// Use Let's Encrypt's test directory: certificates nobody trusts, for trying the setup (with --domain).
    #[arg(long, requires = "domain")]
    acme_test_directory: bool,
    /// Serve over TLS with this certificate chain (PEM).
    #[arg(long, value_name = "FILE", requires = "key")]
    cert: Option<PathBuf>,
    /// The private key (PEM) of --cert.
    #[arg(long, value_name = "FILE", requires = "cert")]
    key: Option<PathBuf>,
    /// No TLS here: only behind your own TLS proxy (listens on 127.0.0.1:8080 unless --bind says otherwise).
    #[arg(long)]
    plain: bool,
    /// Address for the relay and the mailbox (TCP).
    #[arg(long, value_name = "ADDR")]
    bind: Option<SocketAddr>,
    /// Address for STUN (UDP).
    #[arg(long, value_name = "ADDR", default_value = "0.0.0.0:3478")]
    stun_bind: SocketAddr,
    /// No STUN.
    #[arg(long)]
    no_stun: bool,
    /// The fair-use numbers of a hosted hub: 20 GB of relayed data a month and 10 Mbit/s for each pair.
    #[arg(long)]
    hosted_limits: bool,
    /// Relayed bytes a pair may use in a calendar month (UTC). Default: no cap.
    #[arg(long, value_name = "BYTES")]
    monthly_bytes: Option<u64>,
    /// Relayed speed for a pair in megabits a second, both directions together. Default: no limit.
    #[arg(long, value_name = "MBIT")]
    rate_mbit: Option<f64>,
    /// Open connections from one address (an IPv6 address counts as its /64).
    #[arg(long, value_name = "N", default_value_t = 256)]
    max_per_address: usize,
    /// Open connections in all.
    #[arg(long, value_name = "N", default_value_t = 20_000)]
    max_connections: usize,
    /// Seconds a relayed pair may pass nothing before it is closed.
    #[arg(long, value_name = "SECS", default_value_t = 300)]
    idle_secs: u64,
    /// Seconds between pings of a waiting connection.
    #[arg(long, value_name = "SECS", default_value_t = 60)]
    ping_secs: u64,
    /// Seconds a joining program is held for a host that is not here yet.
    #[arg(long, value_name = "SECS", default_value_t = 10)]
    join_wait_secs: u64,
    /// Pairing mailboxes at once.
    #[arg(long, value_name = "N", default_value_t = 1024)]
    mailbox_max: usize,
    /// Print a systemd unit that runs this command line as a service (install it as /usr/local/bin/link-hub) and exit.
    #[arg(long)]
    print_systemd_unit: bool,
}

const INSTALLED_AS: &str = "/usr/local/bin/link-hub";

fn limits(c: &Cli) -> Limits {
    let mut l = if c.hosted_limits {
        Limits::hosted()
    } else {
        Limits::default()
    };
    if let Some(b) = c.monthly_bytes {
        l.monthly_bytes = Some(b);
    }
    if let Some(m) = c.rate_mbit {
        l.bytes_per_sec = Some((m * 125_000.0) as u64);
    }
    l.per_address = c.max_per_address;
    l.max_connections = c.max_connections;
    l.idle = Duration::from_secs(c.idle_secs.max(1));
    l.ping_interval = Duration::from_secs(c.ping_secs.max(1));
    l.join_wait = Duration::from_secs(c.join_wait_secs);
    l.mailbox.max_boxes = c.mailbox_max;
    l
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let tls = match (&cli.domain, &cli.cert, &cli.key, cli.plain) {
        (Some(d), None, None, false) => TlsMode::Acme(AcmeSettings {
            domain: d.clone(),
            email: cli.acme_email.clone(),
            cache: cli.acme_cache.clone(),
            test_directory: cli.acme_test_directory,
        }),
        (None, Some(c), Some(k), false) => TlsMode::Cert {
            cert: c.clone(),
            key: k.clone(),
        },
        (None, None, None, true) => TlsMode::Plain,
        _ => {
            eprintln!("link-hub: say how to secure it: --domain NAME (a certificate from Let's Encrypt), or --cert FILE --key FILE, or --plain (behind your own TLS proxy).");
            return ExitCode::from(2);
        }
    };
    let bind = cli.bind.unwrap_or_else(|| match tls {
        TlsMode::Plain => ([127, 0, 0, 1], 8080).into(),
        _ => ([0, 0, 0, 0], 443).into(),
    });
    if cli.print_systemd_unit {
        let args: Vec<String> = std::env::args()
            .skip(1)
            .filter(|a| a != "--print-systemd-unit")
            .collect();
        print!(
            "{}",
            link_hub::unit::systemd_unit(
                INSTALLED_AS,
                &args,
                cli.domain.is_some(),
                bind.port() < 1024
            )
        );
        return ExitCode::SUCCESS;
    }
    let cfg = HubConfig {
        bind,
        tls: tls.clone(),
        stun: (!cli.no_stun).then_some(cli.stun_bind),
        limits: limits(&cli),
    };
    let hub = match Hub::start(cfg).await {
        Ok(h) => h,
        Err(e) => {
            eprintln!("link-hub: cannot start: {e}");
            return ExitCode::FAILURE;
        }
    };
    let how = if matches!(tls, TlsMode::Plain) {
        "plain"
    } else {
        "TLS"
    };
    eprintln!("link-hub: relay and mailbox on {} ({how})", hub.addr());
    match hub.stun_addr() {
        Some(s) => eprintln!("link-hub: STUN on {s}"),
        None => eprintln!("link-hub: STUN is off"),
    }
    // Counts, once a minute, only when something changed. Never an address, an id or a name.
    let report = async {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        let mut before = hub.stats();
        loop {
            tick.tick().await;
            let s = hub.stats();
            if s != before {
                eprintln!(
                    "link-hub: {} connections, {} hosts waiting, {} pairs relaying ({} so far), {} bytes passed, {} mailboxes, {} refused, STUN {} answered",
                    s.connections, s.waiting_hosts, s.pairs_open, s.pairs_total, s.forwarded, s.mailboxes, s.refused, s.stun_answered
                );
                before = s;
            }
        }
    };
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    tokio::select! {
        _ = report => {}
        _ = tokio::signal::ctrl_c() => {}
        _ = async { match term.as_mut() { Some(t) => { t.recv().await; } None => std::future::pending().await } } => {}
    }
    ExitCode::SUCCESS
}
