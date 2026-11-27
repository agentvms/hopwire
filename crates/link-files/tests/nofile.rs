// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The open-file limit, on the real system. Each case lowers the soft limit of its own process, so it runs in a child copy of this
//! test program (the other tests here are untouched by it).
#![cfg(unix)]

use link_files::limits::{open_files, raise_to, OpenFiles};

/// Run `body` in a child process of this test binary with the soft open-file limit lowered to `soft`.
fn in_child(name: &str, soft: u64, body: impl FnOnce()) {
    if std::env::var("LINK_NOFILE_CHILD").as_deref() == Ok(name) {
        let have = open_files().unwrap();
        let r = libc::rlimit {
            rlim_cur: soft.min(have.hard),
            rlim_max: have.hard,
        };
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &r) }, 0);
        assert_eq!(open_files().unwrap().soft, soft.min(have.hard));
        body();
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--test-threads=1", "--nocapture"])
        .env("LINK_NOFILE_CHILD", name)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && said.contains("1 passed"),
        "child failed (or ran nothing):\n{said}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_soft_limit_of_256_is_raised_and_stays_within_the_hard_limit() {
    in_child(
        "a_soft_limit_of_256_is_raised_and_stays_within_the_hard_limit",
        256,
        || {
            let before = open_files().unwrap();
            assert_eq!(before.soft, 256);
            let after = link_files::limits::raise_open_files().unwrap();
            assert!(after.soft > 256, "{after:?}");
            assert!(after.soft <= after.hard, "{after:?}");
            assert_eq!(after.hard, before.hard, "the hard limit is not touched");
            assert_eq!(open_files().unwrap(), after);
        },
    );
}

#[test]
fn the_cap_is_never_exceeded() {
    in_child("the_cap_is_never_exceeded", 256, || {
        let hard = open_files().unwrap().hard;
        let after = raise_to(1000).unwrap();
        assert_eq!(after.soft, hard.min(1000), "{after:?}");
    });
}

#[test]
fn a_higher_soft_limit_is_never_lowered() {
    in_child("a_higher_soft_limit_is_never_lowered", 2048, || {
        let before = open_files().unwrap();
        let after = raise_to(1000).unwrap();
        assert_eq!(after, OpenFiles { ..before });
    });
}
