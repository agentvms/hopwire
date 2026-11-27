// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The two commands: `<bin> pair [CODE]` and `<bin> unpair NAME` (`docs/pairing.md`, "What a person does").

use std::io::BufRead;
use std::path::Path;

use link_core::KeyPair;

use super::{Options, Paired};

/// The hub: `--hub`, else the first line of `<config dir>/hub`, else the program's default hub (the neutral program has one, a
/// flavour with a platform of its own has none). The default is a base address; the mailbox is at `/v1/pair` under it.
fn hub_address(dir: &Path, flag: Option<String>) -> Result<String, String> {
    if let Some(h) = flag {
        return Ok(h);
    }
    crate::anyend::written_hub(dir)
        .map(|h| {
            if h.ends_with("/v1/pair") {
                h
            } else {
                format!("{}/v1/pair", h.trim_end_matches('/'))
            }
        })
        .ok_or_else(|| {
            format!(
                "no hub to pair through: give --hub wss://<hub>/v1/pair, or put its address on one line in {}",
                dir.join("hub").display()
            )
        })
}

/// This computer's name as the other one will list it: `--name`, else the host name.
fn own_name(flag: Option<String>) -> String {
    flag.or_else(|| {
        ["HOSTNAME", "COMPUTERNAME", "HOST"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
            .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
    })
    .map(|n| n.trim().to_string())
    .filter(|n| !n.is_empty())
    .unwrap_or_else(|| "computer".into())
}

fn report(p: &Paired, own: &KeyPair) {
    println!("paired with {}", p.name);
    println!("  its key fingerprint:  {}", p.fingerprint);
    println!("  this computer's:      {}", own.public().fingerprint());
    println!("to be sure who it is, check out loud that \"its\" above is what the other computer shows as \"this computer's\", and the other way round");
    for n in &p.notes {
        eprintln!("note: {n}");
    }
}

/// `pair` with no code shows one and waits; with a code (or `-`: read it from stdin) it pairs with the computer that showed it.
pub async fn command(
    dir: &Path,
    key: &KeyPair,
    code: Option<String>,
    hub: Option<String>,
    name: Option<String>,
    bin: &str,
) -> Result<u8, String> {
    let hub_url = hub_address(dir, hub)?;
    let opts = Options::new(hub_url.clone(), own_name(name));
    let paired = match code {
        None => {
            super::open(dir, key, &opts, |code| {
                println!("pairing code: {code}");
                println!("on the other computer run:  {bin} pair {code}");
                println!("it works once, for 10 minutes. Waiting for the other computer...");
            })
            .await
        }
        Some(c) => {
            let typed = if c == "-" {
                let mut line = String::new();
                std::io::stdin()
                    .lock()
                    .read_line(&mut line)
                    .map_err(|e| format!("cannot read the code: {e}"))?;
                line
            } else {
                c
            };
            super::claim(dir, key, &opts, &typed).await
        }
    }
    .map_err(|e| e.message)?;
    report(&paired, key);
    // the background service that answers paired computers finds the hub here
    crate::anyend::remember_hub(dir, &hub_url);
    Ok(0)
}

/// `unpair NAME`: local removal only in this version. The other computer is not told; it finds out the next time it connects.
pub fn unpair(dir: &Path, name: &str) -> Result<u8, String> {
    let gone = crate::peers::remove(dir, name)?;
    println!(
        "removed {}: it can no longer open anything on this computer. It is not told, and will find out the next time it connects.",
        gone.name
    );
    if let Some(w) = gone.warning {
        eprintln!("note: {w}");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("avr-hubcli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The neutral program's default hub is the hosted one, by name: pairing and the relay both start from it with nothing set up.
    #[test]
    fn the_default_hub_is_the_hosted_name() {
        let d = dir("default");
        assert_eq!(
            hub_address(&d, None).unwrap(),
            "wss://hub.tnyforge.com/v1/pair"
        );
        assert_eq!(
            crate::anyend::hub_base(&d).unwrap(),
            "wss://hub.tnyforge.com"
        );
        assert_eq!(crate::provider::DEFAULT_HUB, "wss://hub.tnyforge.com");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A flag, then the written line, win over the default; a base address written by hand gets the mailbox path.
    #[test]
    fn a_flag_or_a_written_hub_wins() {
        let d = dir("written");
        assert_eq!(
            hub_address(&d, Some("wss://mine.test/v1/pair".into())).unwrap(),
            "wss://mine.test/v1/pair"
        );
        std::fs::write(d.join("hub"), "\nwss://self.test/\n").unwrap();
        assert_eq!(hub_address(&d, None).unwrap(), "wss://self.test/v1/pair");
        assert_eq!(crate::anyend::hub_base(&d).unwrap(), "wss://self.test");
        let _ = std::fs::remove_dir_all(&d);
    }
}
