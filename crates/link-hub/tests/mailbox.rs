// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The pairing mailbox (`docs/mailbox.md`): the frames step 3's client speaks, its caps, its lifetime, and a source that sprays tries.

mod common;
use common::*;
use futures_util::{SinkExt, StreamExt};
use link_hub::Hub;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const OPEN: u8 = 1;
const OPENED: u8 = 2;
const CLAIM: u8 = 3;
const CLAIMED: u8 = 4;
const JOINED: u8 = 5;
const MSG: u8 = 6;
const CLOSE: u8 = 7;
const ERR: u8 = 8;

async fn conn(hub: &Hub) -> Raw {
    tokio_tungstenite::connect_async(format!("ws://{}/v1/pair", hub.addr()))
        .await
        .unwrap()
        .0
}

async fn open(hub: &Hub) -> (Raw, u32, u32) {
    let mut a = conn(hub).await;
    send(&mut a, &[OPEN]).await;
    let f = next_binary(&mut a, 3).await.expect("Opened");
    assert_eq!((f[0], f.len()), (OPENED, 9), "{f:?}");
    let n = u32::from_be_bytes(f[1..5].try_into().unwrap());
    let ttl = u32::from_be_bytes(f[5..9].try_into().unwrap());
    (a, n, ttl)
}

async fn claim(hub: &Hub, n: u32) -> (Raw, Vec<u8>) {
    let mut b = conn(hub).await;
    let mut f = vec![CLAIM];
    f.extend_from_slice(&n.to_be_bytes());
    send(&mut b, &f).await;
    let r = next_binary(&mut b, 3).await.expect("an answer");
    (b, r)
}

#[tokio::test]
async fn two_sides_open_claim_pass_messages_both_ways_and_close() {
    let hub = hub().await;
    let (mut a, n, ttl) = open(&hub).await;
    assert!((1..=99_999).contains(&n));
    assert_eq!(ttl, 600);
    let (mut b, claimed) = claim(&hub, n).await;
    assert_eq!(claimed[0], CLAIMED);
    assert!((595..=600).contains(&u32::from_be_bytes(claimed[1..5].try_into().unwrap())));
    assert_eq!(next_binary(&mut a, 3).await.unwrap(), [JOINED]);
    send(&mut a, &[MSG, 1, 2, 3]).await;
    assert_eq!(next_binary(&mut b, 3).await.unwrap(), [MSG, 1, 2, 3]);
    send(&mut b, &[MSG, 9]).await;
    assert_eq!(next_binary(&mut a, 3).await.unwrap(), [MSG, 9]);
    let big = [&[MSG][..], &vec![5u8; 2047]].concat();
    send(&mut a, &big).await;
    assert_eq!(next_binary(&mut b, 3).await.unwrap(), big);
    assert_eq!(hub.stats().mailboxes, 1);
    send(&mut a, &[CLOSE, 0]).await;
    assert_eq!(next_binary(&mut b, 3).await.unwrap(), [CLOSE, 4]);
    until("forgotten", 3, || hub.stats().mailboxes == 0).await;
    // the number is not given out again, and a late claim finds nothing
    let (_b2, r) = claim(&hub, n).await;
    assert_eq!(r, [ERR, 1]);
}

#[tokio::test]
async fn a_third_side_is_told_full_and_the_mailbox_is_undisturbed() {
    let hub = hub().await;
    let (mut a, n, _) = open(&hub).await;
    let (mut b, _) = claim(&hub, n).await;
    assert_eq!(next_binary(&mut a, 3).await.unwrap(), [JOINED]);
    let (_c, r) = claim(&hub, n).await;
    assert_eq!(r, [ERR, 2]);
    send(&mut a, &[MSG, 42]).await;
    assert_eq!(next_binary(&mut b, 3).await.unwrap(), [MSG, 42]);
    assert_eq!(hub.stats().mailboxes, 1);
}

#[tokio::test]
async fn a_claim_for_a_number_nobody_opened_is_unknown() {
    let hub = hub().await;
    let (_b, r) = claim(&hub, 4242).await;
    assert_eq!(r, [ERR, 1]);
}

#[tokio::test]
async fn a_mailbox_expires_for_both_sides_and_its_number_stays_closed() {
    let hub = hub_with(|l| l.mailbox.lifetime = Duration::from_millis(600)).await;
    let (mut a, n, _) = open(&hub).await;
    let (mut b, _) = claim(&hub, n).await;
    assert_eq!(next_binary(&mut a, 3).await.unwrap(), [JOINED]);
    assert_eq!(next_binary(&mut a, 3).await.unwrap(), [CLOSE, 3]);
    assert_eq!(next_binary(&mut b, 3).await.unwrap(), [CLOSE, 3]);
    until("gone", 3, || hub.stats().mailboxes == 0).await;
    let (_c, r) = claim(&hub, n).await;
    assert_eq!(r, [ERR, 1]);
}

#[tokio::test]
async fn a_message_before_the_other_side_is_there_and_rubbish_are_malformed() {
    let hub = hub().await;
    let (mut a, _, _) = open(&hub).await;
    send(&mut a, &[MSG, 1]).await;
    assert_eq!(next_binary(&mut a, 3).await.unwrap(), [ERR, 5]);
    until("closed with it", 3, || hub.stats().mailboxes == 0).await;

    let mut t = conn(&hub).await;
    t.send(Message::Text("hello".into())).await.unwrap();
    assert_eq!(next_binary(&mut t, 3).await.unwrap(), [ERR, 5]);

    let mut u = conn(&hub).await;
    send(&mut u, &[99]).await;
    assert_eq!(next_binary(&mut u, 3).await.unwrap(), [ERR, 5]);

    let (mut a, n, _) = open(&hub).await;
    let (_b, _) = claim(&hub, n).await;
    assert_eq!(next_binary(&mut a, 3).await.unwrap(), [JOINED]);
    send(&mut a, &[MSG, 0]).await;
    send(&mut a, &[CLAIM, 0]).await; // not a frame a side may send now
    let mut seen_err = false;
    while let Some(f) = next_binary(&mut a, 2).await {
        seen_err |= f == [ERR, 5];
    }
    assert!(seen_err);
}

#[tokio::test]
async fn a_connection_with_no_first_message_is_closed() {
    let hub = hub_with(|l| l.mailbox.first_frame = Duration::from_millis(300)).await;
    let mut a = conn(&hub).await;
    let r = tokio::time::timeout(Duration::from_secs(3), a.next())
        .await
        .expect("closed in time");
    assert!(
        matches!(r, None | Some(Err(_)) | Some(Ok(Message::Close(_)))),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_source_that_sprays_claims_over_numbers_is_cut_off() {
    let hub = hub_with(|l| l.mailbox.tries_per_minute = 5).await;
    let mut answers = Vec::new();
    for n in 1..=12u32 {
        let (_b, r) = claim(&hub, n).await;
        answers.push(r);
    }
    let unknown = answers.iter().filter(|r| **r == [ERR, 1]).count();
    let busy = answers.iter().filter(|r| **r == [ERR, 6]).count();
    assert_eq!((unknown, busy), (5, 7), "{answers:?}");
    // Opens count in the same bucket: this source is cut off from opening too
    let mut a = conn(&hub).await;
    send(&mut a, &[OPEN]).await;
    assert_eq!(next_binary(&mut a, 3).await.unwrap(), [ERR, 6]);
    assert_eq!(hub.stats().mailboxes, 0);
}

#[tokio::test]
async fn a_side_that_does_not_read_gets_the_mailbox_closed_and_the_other_is_told() {
    let hub = hub_with(|l| l.stall = Duration::from_millis(500)).await;
    let (a, n, _) = open(&hub).await; // never read from here on
    let (b, _) = claim(&hub, n).await;
    let frame = [&[MSG][..], &vec![7u8; 2000]].concat();
    let (mut tx, mut rx) = b.split();
    let reader = tokio::spawn(async move {
        while let Some(m) = rx.next().await {
            if let Ok(Message::Binary(f)) = m {
                if f.to_vec() == [CLOSE, 4] {
                    return true;
                }
            }
        }
        false
    });
    let mut sent = 0;
    while sent < 40_000 {
        match tokio::time::timeout(
            Duration::from_secs(3),
            tx.send(Message::Binary(frame.clone().into())),
        )
        .await
        {
            Ok(Ok(())) => sent += 1,
            _ => break,
        }
    }
    assert!(tokio::time::timeout(Duration::from_secs(10), reader)
        .await
        .expect("told in time")
        .unwrap());
    until("closed", 5, || hub.stats().mailboxes == 0).await;
    assert!(
        sent < 40_000,
        "the hub took {sent} frames from a side whose peer reads nothing"
    );
    drop(a);
}
