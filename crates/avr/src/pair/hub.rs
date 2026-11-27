// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The WebSocket to the hub, as a `Wire`.

use futures_util::{SinkExt, StreamExt};
use link_core::session::BoxIo;
use tokio_tungstenite::tungstenite::http::Uri;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use super::wire::MAX;
use super::{Kind, Options, PairError, Wire};

/// `wss://` always; `ws://` only to a loopback address (tests).
pub fn check_url(url: &str) -> Result<(), PairError> {
    let bad = |m: &str| PairError::new(Kind::Local, m.to_string());
    let uri: Uri = url
        .parse()
        .map_err(|_| bad("the hub address is not an address"))?;
    match uri.scheme_str() {
        Some("wss") => Ok(()),
        Some("ws") => {
            let host = uri
                .host()
                .unwrap_or("")
                .trim_matches(|c| c == '[' || c == ']');
            let loopback = host == "localhost"
                || host
                    .parse::<std::net::IpAddr>()
                    .map(|ip| ip.is_loopback())
                    .unwrap_or(false);
            if loopback {
                Ok(())
            } else {
                Err(bad(
                    "the hub address must start with wss:// (ws:// is for this computer only)",
                ))
            }
        }
        _ => Err(bad("the hub address must start with wss://")),
    }
}

pub struct WsWire(WebSocketStream<BoxIo>);

pub async fn connect(opts: &Options) -> Result<WsWire, PairError> {
    check_url(&opts.hub)?;
    link_core::connect_ws(&opts.hub, opts.timeouts.connect, MAX)
        .await
        .map(WsWire)
        .map_err(|e| PairError::new(Kind::Connect, format!("cannot reach the hub: {e}")))
}

impl Wire for WsWire {
    async fn send(&mut self, frame: Vec<u8>) -> Result<(), String> {
        self.0
            .send(Message::Binary(frame.into()))
            .await
            .map_err(|e| e.to_string())
    }

    async fn recv(&mut self) -> Option<Vec<u8>> {
        loop {
            match self.0.next().await {
                Some(Ok(Message::Binary(b))) => return Some(b.to_vec()),
                // A text message is not the protocol: an empty frame never decodes.
                Some(Ok(Message::Text(_))) => return Some(Vec::new()),
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
                Some(Ok(_)) => continue,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_wss_or_loopback_ws_is_allowed() {
        for ok in [
            "wss://hub.example/v1/pair",
            "ws://127.0.0.1:9/v1/pair",
            "ws://[::1]:9/v1/pair",
            "ws://localhost/v1/pair",
        ] {
            assert!(check_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "ws://hub.example/v1/pair",
            "http://127.0.0.1/",
            "hub.example",
            "ws://10.0.0.1/x",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
    }
}
