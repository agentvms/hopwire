// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! How a client reaches the far end (`Dialer`), and the one way there is today: the machine's sync address over WebSocket
//! (TLS with rustls when the address is wss://), signed in with a bearer credential at the front door.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{header, HeaderValue, Uri};
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::WebSocketStream;

use crate::answer::{Answer, AnswerTable};
use crate::error::{Error, Result};
use crate::keys::Secret;
use crate::session::{Addrs, BoxIo};

/// One way of reaching the far end: an open WebSocket on which the Noise handshake then runs. A dial gives up after
/// `timeout` (`Error::Timeout`); what a refusal looks like is told in the `Error` it returns.
pub trait Dialer: Send + Sync {
    fn dial(
        &self,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<WebSocketStream<BoxIo>>> + Send + '_>>;

    /// The two addresses of the connection the last successful `dial` made (this side's, the far end's), when the dialer can
    /// say. Dials of one dialer follow one another, so this is the one just made.
    fn addrs(&self) -> Addrs {
        Addrs::default()
    }
}

/// The TLS WebSocket route to an address, with a bearer credential when there is one.
pub struct WsDialer {
    url: String,
    credential: Option<Secret>,
    answers: &'static dyn AnswerTable,
    last: std::sync::Mutex<Addrs>,
}

impl WsDialer {
    pub fn new(
        url: impl Into<String>,
        credential: Option<Secret>,
        answers: &'static dyn AnswerTable,
    ) -> WsDialer {
        WsDialer {
            url: url.into(),
            credential,
            answers,
            last: std::sync::Mutex::default(),
        }
    }
}

impl Dialer for WsDialer {
    fn dial(
        &self,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<WebSocketStream<BoxIo>>> + Send + '_>> {
        Box::pin(async move {
            let (ws, a) = dial(
                &self.url,
                self.credential.as_ref(),
                timeout,
                self.answers,
                false,
            )
            .await?;
            *self.last.lock().unwrap() = a;
            Ok(ws)
        })
    }

    fn addrs(&self) -> Addrs {
        *self.last.lock().unwrap()
    }
}

/// How long one attempt may take before it counts as "no answer" (a client can ask for less).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Used when a 503 carries no usable Retry-After.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(30);

fn tls_config() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(cfg)
}

/// Dial a relay hub's address (`crate::relay`): no credential, and a refusal that has words (HTTP 429) shows them.
pub(crate) async fn dial_hub(
    url: &str,
    timeout: Duration,
    answers: &dyn AnswerTable,
) -> Result<(WebSocketStream<BoxIo>, Addrs)> {
    dial(url, None, timeout, answers, true).await
}

/// The words of a hub's refusal: its short plain-text body, cut at 300 characters, or a stock sentence when it sent none.
fn plain_words(body: Option<&[u8]>) -> String {
    let text = body
        .and_then(|b| std::str::from_utf8(b).ok())
        .map(|t| t.trim().chars().take(300).collect::<String>())
        .unwrap_or_default();
    if text.is_empty() {
        "The hub refused this connection.".into()
    } else {
        text
    }
}

async fn dial(
    url: &str,
    credential: Option<&Secret>,
    timeout: Duration,
    answers: &dyn AnswerTable,
    hub: bool,
) -> Result<(WebSocketStream<BoxIo>, Addrs)> {
    let uri: Uri = url
        .parse()
        .map_err(|_| Error::Connect("bad address".into()))?;
    let tls = match uri.scheme_str() {
        Some("wss") => true,
        Some("ws") => false,
        _ => {
            return Err(Error::Connect(
                "address must start with ws:// or wss://".into(),
            ))
        }
    };
    let host = uri
        .host()
        .ok_or_else(|| Error::Connect("address has no host".into()))?
        .to_string();
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let mut req = url
        .into_client_request()
        .map_err(|e| Error::Connect(e.to_string()))?;
    if let Some(c) = credential {
        let v = HeaderValue::from_str(&format!("Bearer {}", c.expose()))
            .map_err(|_| Error::Connect("credential is not a valid header value".into()))?;
        req.headers_mut().insert(header::AUTHORIZATION, v);
    }
    let work = async {
        let (io, addrs) = raw_io(&host, port, tls).await?;
        match tokio_tungstenite::client_async(req, io).await {
            Ok((ws, _)) => Ok((ws, addrs)),
            Err(WsError::Http(resp)) => Err(match resp.status().as_u16() {
                s if answers.of_status(s) == Answer::Refused => Error::Unauthorized(s),
                s if answers.of_status(s) == Answer::AddressUnknown => Error::AddressUnknown,
                s if answers.of_status(s) == Answer::Redirected => Error::Redirected(s),
                s if answers.of_status(s) == Answer::Unavailable => Error::Unavailable(
                    resp.headers()
                        .get(header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .map_or(DEFAULT_RETRY_AFTER, Duration::from_secs),
                ),
                429 if hub => Error::Hub(plain_words(resp.body().as_deref())),
                s => Error::Connect(format!("unexpected HTTP {s}")),
            }),
            Err(e) => Err(Error::Connect(e.to_string())),
        }
    };
    tokio::time::timeout(timeout, work)
        .await
        .map_err(|_| Error::Timeout)?
}

/// A TCP connection, with TLS (the built-in roots, rustls with ring) when `tls`.
async fn raw_io(host: &str, port: u16, tls: bool) -> Result<(BoxIo, Addrs)> {
    let tcp = TcpStream::connect((host, port))
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    let _ = tcp.set_nodelay(true);
    let addrs = Addrs {
        local: tcp.local_addr().ok(),
        remote: tcp.peer_addr().ok(),
    };
    if tls {
        let name = rustls::pki_types::ServerName::try_from(host.to_string())
            .map_err(|_| Error::Connect("bad host name".into()))?;
        let s = tokio_rustls::TlsConnector::from(tls_config())
            .connect(name, tcp)
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        Ok((Box::new(s), addrs))
    } else {
        Ok((Box::new(tcp), addrs))
    }
}

/// A bare WebSocket to `url` (`wss://`, or `ws://`): no credential and no Noise handshake, for a service that is not a
/// machine. A message longer than `max_message` bytes ends the connection. Gives up after `timeout` (`Error::Timeout`).
pub async fn connect_ws(
    url: &str,
    timeout: Duration,
    max_message: usize,
) -> Result<WebSocketStream<BoxIo>> {
    let uri: Uri = url
        .parse()
        .map_err(|_| Error::Connect("bad address".into()))?;
    let tls = match uri.scheme_str() {
        Some("wss") => true,
        Some("ws") => false,
        _ => {
            return Err(Error::Connect(
                "address must start with ws:// or wss://".into(),
            ))
        }
    };
    let host = uri
        .host()
        .ok_or_else(|| Error::Connect("address has no host".into()))?
        .to_string();
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let req = url
        .into_client_request()
        .map_err(|e| Error::Connect(e.to_string()))?;
    let cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(max_message))
        .max_frame_size(Some(max_message));
    let work = async {
        let (io, _) = raw_io(&host, port, tls).await?;
        let (ws, _) = tokio_tungstenite::client_async_with_config(req, io, Some(cfg))
            .await
            .map_err(|e| Error::Connect(e.to_string()))?;
        Ok(ws)
    };
    tokio::time::timeout(timeout, work)
        .await
        .map_err(|_| Error::Timeout)?
}
