// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! End-to-end handshake inside the WebSocket (Noise XX). The platform carries the bytes and
//! cannot read them. The device checks the machine against the key it pinned at pairing; the
//! machine checks the device against its list of allowed device keys.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use snow::StatelessTransportState;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::error::{Error, Result};
use crate::keys::{KeyPair, PublicKey, NOISE_PARAMS};

const PROLOGUE: &[u8] = b"agentvms-link/protocol-1";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT: &[u8] = b"ok";

pub struct Established {
    pub transport: Arc<StatelessTransportState>,
    pub remote: PublicKey,
}

fn hs(e: impl std::fmt::Display) -> Error {
    Error::Handshake(e.to_string())
}

async fn recv_bin<S>(ws: &mut WebSocketStream<S>) -> Result<Vec<u8>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        match ws.next().await {
            Some(Ok(Message::Binary(b))) => return Ok(b.to_vec()),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(_)) | None => return Err(Error::Closed),
            Some(Err(e)) => return Err(hs(e)),
        }
    }
}

async fn send_bin<S>(ws: &mut WebSocketStream<S>, data: Vec<u8>) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    ws.send(Message::Binary(data.into())).await.map_err(hs)
}

fn prologue(extra: &[u8]) -> Vec<u8> {
    let mut p = PROLOGUE.to_vec();
    p.extend_from_slice(extra);
    p
}

fn builder<'a>(key: &'a KeyPair, prologue: &'a [u8]) -> Result<snow::Builder<'a>> {
    snow::Builder::new(NOISE_PARAMS.parse().map_err(hs)?)
        .local_private_key(key.private_bytes())
        .map_err(hs)?
        .prologue(prologue)
        .map_err(hs)
}

fn remote_key(h: &snow::HandshakeState) -> Result<PublicKey> {
    let r = h.get_remote_static().ok_or_else(|| hs("no remote key"))?;
    Ok(PublicKey(r.try_into().map_err(|_| hs("bad remote key"))?))
}

/// Device side. `pinned` is the machine key stored at pairing; `None` accepts any machine (pairing only).
pub async fn initiate<S>(
    ws: &mut WebSocketStream<S>,
    key: &KeyPair,
    pinned: Option<PublicKey>,
) -> Result<Established>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    initiate_bound(ws, key, pinned, &[]).await
}

/// Like `initiate`, with `extra` mixed into the handshake prologue: both sides must pass the same
/// bytes (the direct route binds the two QUIC certificate pins here).
pub async fn initiate_bound<S>(
    ws: &mut WebSocketStream<S>,
    key: &KeyPair,
    pinned: Option<PublicKey>,
    extra: &[u8],
) -> Result<Established>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let mut h = builder(key, &prologue(extra))?
            .build_initiator()
            .map_err(hs)?;
        let mut buf = vec![0u8; 1024];
        let n = h.write_message(&[], &mut buf).map_err(hs)?;
        send_bin(ws, buf[..n].to_vec()).await?;
        let m2 = recv_bin(ws).await?;
        h.read_message(&m2, &mut buf).map_err(hs)?;
        let remote = remote_key(&h)?;
        if let Some(p) = pinned {
            if p != remote {
                return Err(Error::WrongMachine);
            }
        }
        let n = h.write_message(&[], &mut buf).map_err(hs)?;
        send_bin(ws, buf[..n].to_vec()).await?;
        let transport = Arc::new(h.into_stateless_transport_mode().map_err(hs)?);
        // The machine answers only a device it accepts; a close here means it refused.
        let reply = match recv_bin(ws).await {
            Ok(r) => r,
            Err(Error::Closed) => return Err(Error::DeviceRejected),
            Err(e) => return Err(e),
        };
        let mut out = vec![0u8; reply.len()];
        let n = transport.read_message(0, &reply, &mut out).map_err(hs)?;
        if &out[..n] != ACCEPT {
            return Err(Error::DeviceRejected);
        }
        Ok(Established { transport, remote })
    })
    .await
    .map_err(|_| Error::Timeout)?
}

/// Machine side. `allowed` decides whether a device key may connect.
pub async fn respond<S>(
    ws: &mut WebSocketStream<S>,
    key: &KeyPair,
    allowed: &(dyn Fn(&PublicKey) -> bool + Send + Sync),
) -> Result<Established>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    respond_bound(ws, key, allowed, &[]).await
}

pub async fn respond_bound<S>(
    ws: &mut WebSocketStream<S>,
    key: &KeyPair,
    allowed: &(dyn Fn(&PublicKey) -> bool + Send + Sync),
    extra: &[u8],
) -> Result<Established>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    respond_inner(ws, key, allowed, extra, None).await
}

/// Like `respond`, for a connection this side dialled and has been waiting on (a hub holds it until the far end arrives): the
/// first handshake message was read by the waiting loop, which has no deadline of its own; the handshake from here has the usual one.
pub(crate) async fn respond_first<S>(
    ws: &mut WebSocketStream<S>,
    key: &KeyPair,
    allowed: &(dyn Fn(&PublicKey) -> bool + Send + Sync),
    first: Vec<u8>,
) -> Result<Established>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    respond_inner(ws, key, allowed, &[], Some(first)).await
}

async fn respond_inner<S>(
    ws: &mut WebSocketStream<S>,
    key: &KeyPair,
    allowed: &(dyn Fn(&PublicKey) -> bool + Send + Sync),
    extra: &[u8],
    first: Option<Vec<u8>>,
) -> Result<Established>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let mut h = builder(key, &prologue(extra))?
            .build_responder()
            .map_err(hs)?;
        let mut buf = vec![0u8; 1024];
        let m1 = match first {
            Some(m) => m,
            None => recv_bin(ws).await?,
        };
        h.read_message(&m1, &mut buf).map_err(hs)?;
        let n = h.write_message(&[], &mut buf).map_err(hs)?;
        send_bin(ws, buf[..n].to_vec()).await?;
        let m3 = recv_bin(ws).await?;
        h.read_message(&m3, &mut buf).map_err(hs)?;
        let remote = remote_key(&h)?;
        if !allowed(&remote) {
            return Err(Error::DeviceRejected);
        }
        let transport = Arc::new(h.into_stateless_transport_mode().map_err(hs)?);
        let mut out = vec![0u8; ACCEPT.len() + 16];
        let n = transport.write_message(0, ACCEPT, &mut out).map_err(hs)?;
        send_bin(ws, out[..n].to_vec()).await?;
        Ok(Established { transport, remote })
    })
    .await
    .map_err(|_| Error::Timeout)?
}
