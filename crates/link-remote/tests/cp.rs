// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! `cp` both ways over the fake front door: files, trees, empty folders, modes, checksums, hostile machines.

mod common;
use common::*;
use link_core::msg;
use link_core::Liveness;
use link_remote::cp::{download, upload, CpError, Summary};
use link_remote::proto::Msg;
use link_remote::CP;
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn make_tree(root: &Path) {
    std::fs::create_dir_all(root.join("sub/deeper")).unwrap();
    std::fs::create_dir_all(root.join("empty")).unwrap();
    std::fs::write(root.join("top.txt"), "top").unwrap();
    std::fs::write(root.join("sub/a.txt"), "a contents").unwrap();
    std::fs::write(root.join("sub/deeper/b.bin"), vec![7u8; 100_000]).unwrap();
    let big: Vec<u8> = (0..20_000_000u32).map(|i| (i % 253) as u8).collect();
    std::fs::write(root.join("sub/big.bin"), big).unwrap();
    std::fs::write(root.join("run.sh"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn sum(p: &Path) -> Vec<u8> {
    Sha256::digest(std::fs::read(p).unwrap()).to_vec()
}

fn same_tree(a: &Path, b: &Path) {
    let mut names = vec![];
    fn walk(d: &Path, base: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            out.push(p.strip_prefix(base).unwrap().to_path_buf());
            if p.is_dir() {
                walk(&p, base, out);
            }
        }
    }
    walk(a, a, &mut names);
    names.sort();
    assert!(names.len() >= 8);
    for n in names {
        let (x, y) = (a.join(&n), b.join(&n));
        assert_eq!(x.is_dir(), y.is_dir(), "{n:?}");
        if x.is_file() {
            assert_eq!(sum(&x), sum(&y), "{n:?}");
            assert_eq!(
                x.metadata().unwrap().permissions().mode() & 0o777,
                y.metadata().unwrap().permissions().mode() & 0o777,
                "mode of {n:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_folder_tree_goes_up_and_comes_back_with_checksums_and_modes() {
    let w = world("cp-tree", Liveness::default()).await;
    let src = w.dir.join("src");
    make_tree(&src);
    let machine_home = w.dir.join("machine-dest");
    std::fs::create_dir_all(&machine_home).unwrap();

    let mut ticks = 0u32;
    let s = w.open(CP).await;
    let up: Summary = upload(
        s,
        vec![src.clone()],
        format!("{}/", machine_home.display()),
        true,
        &mut |p| {
            ticks += 1;
            assert!(p.done_bytes <= p.total_bytes);
        },
    )
    .await
    .unwrap();
    assert_eq!(up.files, 5);
    assert!(ticks > 100, "progress is reported as data moves");
    same_tree(&src, &machine_home.join("src"));
    assert!(machine_home.join("src/empty").is_dir());

    let back = w.dir.join("back");
    std::fs::create_dir_all(&back).unwrap();
    let s = w.open(CP).await;
    let down = download(
        s,
        vec![machine_home.join("src").display().to_string()],
        back.clone(),
        false,
        true,
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(down.files, 5);
    assert!(down.skipped.is_empty());
    same_tree(&src, &back.join("src"));
}

#[tokio::test]
async fn one_file_can_take_a_new_name_and_a_folder_needs_dash_r() {
    let w = world("cp-one", fast()).await;
    let f = w.dir.join("note.txt");
    std::fs::write(&f, "hello").unwrap();
    let dest = w.dir.join("renamed.txt");
    let s = w.open(CP).await;
    upload(
        s,
        vec![f.clone()],
        dest.display().to_string(),
        false,
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "hello");
    let s = w.open(CP).await;
    let e = upload(s, vec![w.dir.clone()], "x".into(), false, &mut |_| {})
        .await
        .unwrap_err();
    assert!(
        matches!(e, CpError::Failed(ref t) if t.contains("-r")),
        "{e:?}"
    );
    // a missing machine file is a plain message, nothing is written
    let s = w.open(CP).await;
    let e = download(
        s,
        vec![w.dir.join("nope").display().to_string()],
        w.dir.clone(),
        true,
        false,
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert!(
        matches!(e, CpError::Failed(ref t) if t.contains("no such file")),
        "{e:?}"
    );
}

/// A machine that names things it must not: `..`, absolute, through a symlink, and a hidden name.
fn hostile(bad: &'static str) -> impl FnOnce(&link_core::Registry) {
    move |reg| {
        reg.handle(CP, move |stream| {
            tokio::spawn(async move {
                let (tx, mut rx) = msg::split(stream);
                let _ = rx.recv().await;
                let send = |m: Msg| {
                    let b = m.encode();
                    let tx = &tx;
                    async move { tx.send(&b).await }
                };
                let _ = send(Msg::Started).await;
                // 1. a hidden name and a symlink escape are skipped; the good file lands
                for (rel, body) in [
                    (".env", "SECRET=1"),
                    ("link/escaped.txt", "x"),
                    ("good.txt", "ok"),
                ] {
                    let _ = send(Msg::CpFile {
                        rel: rel.into(),
                        size: body.len() as u64,
                        mode: 0o644,
                    })
                    .await;
                    let _ = send(Msg::CpData(body.as_bytes().to_vec())).await;
                    let sha: [u8; 32] = Sha256::digest(body.as_bytes()).into();
                    let _ = send(Msg::CpFileEnd { sha256: sha }).await;
                }
                // 2. then a name that climbs out: the copy is refused
                let _ = send(Msg::CpFile {
                    rel: bad.into(),
                    size: 1,
                    mode: 0o644,
                })
                .await;
                let _ = send(Msg::CpData(b"x".to_vec())).await;
                let sha: [u8; 32] = Sha256::digest(b"x").into();
                let _ = send(Msg::CpFileEnd { sha256: sha }).await;
                let _ = send(Msg::CpEnd).await;
            });
        })
    }
}

#[tokio::test]
async fn a_hostile_machine_cannot_write_outside_the_destination() {
    for bad in ["../outside.txt", "/tmp/avr-abs-escape.txt"] {
        let _ = std::fs::remove_file("/tmp/avr-abs-escape.txt");
        let w = world_with("cp-hostile", fast(), hostile(bad)).await;
        let area = w.dir.join("area");
        let dest = area.join("dest");
        let outside = w.dir.join("outside-target");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dest.join("link")).unwrap();
        let s = w.open(CP).await;
        let e = download(s, vec!["x".into()], dest.clone(), true, true, &mut |_| {})
            .await
            .unwrap_err();
        assert!(
            matches!(e, CpError::Failed(ref t) if t.contains("unsafe name")),
            "{bad}: {e:?}"
        );
        assert!(!area.join("outside.txt").exists(), "climbed out");
        assert!(
            !Path::new("/tmp/avr-abs-escape.txt").exists(),
            "absolute path written"
        );
        assert!(
            !outside.join("escaped.txt").exists(),
            "went through the symlink"
        );
        assert!(!dest.join(".env").exists(), "hidden name written");
        assert_eq!(
            std::fs::read_to_string(dest.join("good.txt")).unwrap(),
            "ok"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&dest)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(leftovers.is_empty());
    }
}

#[tokio::test]
async fn a_partly_received_file_is_private_until_it_is_complete() {
    let w = world_with("cp-partial", fast(), |reg| {
        reg.handle(CP, |stream| {
            tokio::spawn(async move {
                let (tx, mut rx) = msg::split(stream);
                let _ = rx.recv().await;
                let _ = tx.send(&Msg::Started.encode()).await;
                let _ = tx
                    .send(
                        &Msg::CpFile {
                            rel: "secret.txt".into(),
                            size: 10,
                            mode: 0o600,
                        }
                        .encode(),
                    )
                    .await;
                let _ = tx.send(&Msg::CpData(b"half".to_vec()).encode()).await;
                tokio::time::sleep(Duration::from_secs(3)).await;
            });
        })
    })
    .await;
    let dest = w.dir.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    let s = w.open(CP).await;
    let d2 = dest.clone();
    let t = tokio::spawn(async move {
        let _ = download(s, vec!["x".into()], d2, true, true, &mut |_| {}).await;
    });
    let mut seen = None;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Some(e) = std::fs::read_dir(&dest)
            .unwrap()
            .filter_map(Result::ok)
            .find(|e| e.file_name().to_string_lossy().ends_with(".part"))
        {
            seen = Some(e.metadata().unwrap().permissions().mode() & 0o777);
            break;
        }
    }
    t.abort();
    assert_eq!(seen, Some(0o600), "partial file mode while in flight");
}
