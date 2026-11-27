// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! A STUN binding responder: tells a client which address and port it sent from. Stateless, no
//! logs of clients, answers only well-formed binding requests. Run one on a public UDP port so
//! computers and machines can learn their server-reflexive address (`docs/direct.md`).

use std::cell::RefCell;
use std::net::SocketAddr;
use std::time::Duration;

use clap::Parser;
use link_core::stun::Event;

#[derive(Parser)]
#[command(name = "link-stun", version = link_core::version_tail().leak() as &str, about = "STUN binding responder for the direct route")]
struct Cli {
    /// Address to answer on (UDP).
    #[arg(long, default_value = "0.0.0.0:3478")]
    bind: SocketAddr,
    /// Seconds between the one-line counts on stderr (printed only when there was something to count).
    #[arg(long, default_value_t = 60)]
    report_secs: u64,
}

#[derive(Default)]
struct Stats {
    answered: u64,
    ignored: u64,
    failed: u64,
    last_error: String,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let sock = match tokio::net::UdpSocket::bind(cli.bind).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("link-stun: cannot bind {}: {e}", cli.bind);
            return std::process::ExitCode::FAILURE;
        }
    };
    eprintln!(
        "link-stun answering on {}",
        sock.local_addr().unwrap_or(cli.bind)
    );
    // What happened, in numbers only (no client address is kept or shown). A request that could not be
    // answered is the one thing worth a line: a firewall or routing rule that eats the answers looks, from outside,
    // exactly like a server that never answers. Both futures run in this one task, so plain cells do.
    let stats = RefCell::new(Stats::default());
    let serve = link_core::stun::serve_with(sock, |e| {
        let mut s = stats.borrow_mut();
        match e {
            Event::Answered => s.answered += 1,
            Event::Ignored => s.ignored += 1,
            Event::SendFailed(err) => {
                s.failed += 1;
                s.last_error = err.to_string();
            }
        }
    });
    let report = async {
        let mut tick = tokio::time::interval(Duration::from_secs(cli.report_secs.max(1)));
        tick.tick().await;
        loop {
            tick.tick().await;
            let s = std::mem::take(&mut *stats.borrow_mut());
            if s.failed > 0 {
                eprintln!(
                    "link-stun: {} requests could not be answered ({} were); last error: {}",
                    s.failed, s.answered, s.last_error
                );
            } else if s.answered + s.ignored > 0 {
                eprintln!("link-stun: {} answered, {} ignored", s.answered, s.ignored);
            }
        }
    };
    tokio::select! {
        _ = serve => {}
        _ = report => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    std::process::ExitCode::SUCCESS
}
