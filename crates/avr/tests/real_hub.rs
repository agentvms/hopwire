// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The pairing client against the real `link-hub` crate (step 2) on loopback port 0, not only the fake hub of `pair.rs`.

mod common;

use avr::pair::{self, Kind};
use common::Computer;
use link_hub::{Hub, HubConfig};

#[tokio::test]
async fn two_computers_pair_through_the_real_hub_and_a_wrong_code_gets_one_guess() {
    let hub = Hub::start(HubConfig::loopback()).await.unwrap();
    let url = format!("ws://{}/v1/pair", hub.addr());
    for wrong in [false, true] {
        let (a, b) = (Computer::new("alice"), Computer::new("bob"));
        let (dir, key, opts) = (a.dir.clone(), a.key.clone(), a.opts(&url));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let ta = tokio::spawn(async move {
            let mut tx = Some(tx);
            pair::open(&dir, &key, &opts, move |c| {
                let _ = tx.take().map(|t| t.send(c.to_string()));
            })
            .await
        });
        let code = rx.await.unwrap();
        let typed = if wrong {
            let (head, last) = code.rsplit_once('-').unwrap();
            format!("{head}-{}", if last == "zebra" { "acorn" } else { "zebra" })
        } else {
            code.clone()
        };
        let rb = pair::claim(&b.dir, &b.key, &b.opts(&url), &typed).await;
        let ra = ta.await.unwrap();
        if wrong {
            assert_eq!(ra.unwrap_err().kind, Kind::Mismatch);
            assert_eq!(rb.unwrap_err().kind, Kind::Mismatch);
            assert!(a.peers().is_empty() && b.peers().is_empty());
            // the mailbox is closed: the right code now finds nothing
            let late = pair::claim(&b.dir, &b.key, &b.opts(&url), &code)
                .await
                .unwrap_err();
            assert_eq!(late.kind, Kind::Unknown, "{late}");
        } else {
            let (pa, pb) = (ra.unwrap(), rb.unwrap());
            assert_eq!((pa.key, pb.key), (b.key.public(), a.key.public()));
            assert_eq!(a.peers().len(), 1);
            assert_eq!(b.peers().len(), 1);
        }
    }
}
