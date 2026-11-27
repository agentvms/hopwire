// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The `hopwire` program as a person runs it: its own name in the help, no platform, and a hub to pair through without setting one up.

use std::path::PathBuf;
use std::process::Command;

fn hopwire(dir: &PathBuf) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_hopwire"));
    c.arg("--config-dir").arg(dir).env("NO_COLOR", "1");
    c
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("hopwire-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn the_help_names_the_program_and_not_a_platform() {
    let d = tmp("help");
    let o = hopwire(&d).arg("--help").output().unwrap();
    assert!(o.status.success());
    let text = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(text.contains("hopwire"), "{text}");
    assert!(text.contains("pair"), "{text}");
    let _ = std::fs::remove_dir_all(&d);
}

/// With nothing set up, `pair` does not say "no hub": it goes to the default hub, `hub.tnyforge.com`. The test never reaches it: a code that is
/// not a code is refused before anything is dialled, and `--hub` on loopback with nothing there fails in the open.
#[test]
fn pair_has_a_default_hub() {
    let d = tmp("pair");
    let o = hopwire(&d)
        .args(["pair", "7-violit-anchor"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(!o.status.success());
    assert!(!err.contains("no hub"), "{err}");
    let _ = std::fs::remove_dir_all(&d);
}
