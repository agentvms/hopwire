// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! A flipped byte in transit fails the copy and leaves no partial file. Its own file: the test hook is process-wide.

mod common;
use common::*;
use link_core::Liveness;
use link_remote::cp::{download, upload, CpError, CORRUPT_SENDING};
use link_remote::CP;
use std::sync::atomic::Ordering;

#[tokio::test]
async fn a_corrupted_transfer_fails_and_leaves_no_partial_file_either_way() {
    let w = world("cp-corrupt", Liveness::default()).await;
    let src = w.dir.join("data.bin");
    std::fs::write(&src, vec![42u8; 300_000]).unwrap();
    let dest = w.dir.join("landed");
    std::fs::create_dir_all(&dest).unwrap();
    CORRUPT_SENDING.store(true, Ordering::Relaxed);

    let s = w.open(CP).await;
    let e = upload(
        s,
        vec![src.clone()],
        format!("{}/", dest.display()),
        false,
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert!(
        matches!(e, CpError::Failed(ref t) if t.contains("checksum")),
        "{e:?}"
    );
    assert_eq!(
        std::fs::read_dir(&dest).unwrap().count(),
        0,
        "partial file left on the machine"
    );

    let s = w.open(CP).await;
    let back = w.dir.join("back");
    std::fs::create_dir_all(&back).unwrap();
    let e = download(
        s,
        vec![src.display().to_string()],
        back.clone(),
        true,
        false,
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert!(
        matches!(e, CpError::Failed(ref t) if t.contains("checksum")),
        "{e:?}"
    );
    assert_eq!(
        std::fs::read_dir(&back).unwrap().count(),
        0,
        "partial file left on the computer"
    );

    CORRUPT_SENDING.store(false, Ordering::Relaxed);
    let s = w.open(CP).await;
    let ok = download(
        s,
        vec![src.display().to_string()],
        back.clone(),
        true,
        false,
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(ok.files, 1);
}
