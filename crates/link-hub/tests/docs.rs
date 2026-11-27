// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `docs/hub.md` and `link-hub --help` agree: every flag the program has is in the page, so a person running their own hub is not told less than the program knows.

use std::collections::BTreeSet;
use std::process::Command;

/// Every `--long-flag` in a text.
fn flags(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
        if let Some(name) = word.strip_prefix("--") {
            if name.len() > 1 && name.chars().next().unwrap().is_ascii_lowercase() {
                out.insert(format!("--{name}"));
            }
        }
    }
    out
}

#[test]
fn every_flag_of_the_program_is_in_the_page() {
    let help = Command::new(env!("CARGO_BIN_EXE_link-hub"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    let have = flags(&String::from_utf8_lossy(&help.stdout));
    assert!(
        have.contains("--domain") && have.contains("--plain"),
        "{have:?}"
    );
    let page = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hub.md"))
        .expect("docs/hub.md");
    let documented = flags(&page);
    let missing: Vec<_> = have
        .difference(&documented)
        .filter(|f| *f != "--help" && *f != "--version")
        .collect();
    assert!(
        missing.is_empty(),
        "docs/hub.md does not mention: {missing:?}"
    );
}

/// The two ways the page promises for a server that already has something on 443 and for the hosted default are there to find.
#[test]
fn the_page_has_the_self_hosting_sections() {
    let page =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/hub.md")).unwrap();
    for heading in [
        "## Behind an existing reverse proxy",
        "## Point the programs at your hub",
        "## Future options",
    ] {
        assert!(page.contains(heading), "no section {heading}");
    }
    assert!(page.contains("link-hub --domain hub.example.com"));
    assert!(page.contains("Cloudflare Durable Object relay + stun.cloudflare.com."));
}
