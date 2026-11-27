// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The hub with a certificate it is given: a TLS connection reaches the same relay and mailbox.

use link_hub::{Hub, HubConfig, TlsMode};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn a_given_certificate_serves_the_banner_and_the_mailbox_over_tls() {
    let dir = std::env::temp_dir().join(format!("link-hub-tls-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ck = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    std::fs::write(dir.join("cert.pem"), ck.cert.pem()).unwrap();
    std::fs::write(dir.join("key.pem"), ck.signing_key.serialize_pem()).unwrap();

    let mut cfg = HubConfig::loopback();
    cfg.tls = TlsMode::Cert {
        cert: dir.join("cert.pem"),
        key: dir.join("key.pem"),
    };
    let hub = Hub::start(cfg).await.unwrap();

    let mut roots = rustls::RootCertStore::empty();
    roots.add(ck.cert.der().clone()).unwrap();
    let client = Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth(),
    );
    let connector = tokio_rustls::TlsConnector::from(client);
    let tls = || async {
        let tcp = tokio::net::TcpStream::connect(hub.addr()).await.unwrap();
        connector
            .connect("localhost".try_into().unwrap(), tcp)
            .await
            .unwrap()
    };

    let mut s = tls().await;
    s.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.ok();
    assert!(
        out.starts_with("HTTP/1.1 200") && out.contains("link-hub"),
        "{out}"
    );

    let (mut ws, _) = tokio_tungstenite::client_async("ws://localhost/v1/pair", tls().await)
        .await
        .unwrap();
    use futures_util::SinkExt;
    ws.send(tokio_tungstenite::tungstenite::Message::Binary(
        vec![1u8].into(),
    ))
    .await
    .unwrap();
    let f = match futures_util::StreamExt::next(&mut ws).await {
        Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(b))) => b.to_vec(),
        other => panic!("{other:?}"),
    };
    assert_eq!(f[0], 2, "Opened over TLS");

    // a plain connection to the TLS port gets nothing it can use
    let mut raw = tokio::net::TcpStream::connect(hub.addr()).await.unwrap();
    raw.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
    let mut buf = Vec::new();
    let _ =
        tokio::time::timeout(std::time::Duration::from_secs(3), raw.read_to_end(&mut buf)).await;
    assert!(!String::from_utf8_lossy(&buf).contains("link-hub"));
    let _ = std::fs::remove_dir_all(&dir);
}
