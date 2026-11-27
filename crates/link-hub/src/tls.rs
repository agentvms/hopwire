// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! How a connection to the hub is secured: not at all (behind a TLS proxy of the operator's, or on loopback in tests), with a
//! certificate and key the operator gives, or with a certificate the hub gets for its own name from Let's Encrypt (TLS-ALPN-01 on
//! the same port, rustls with the ring provider only). The only thing the hub ever writes to disk is that certificate's cache.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::StreamExt;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use rustls_acme::caches::DirCache;
use rustls_acme::AcmeConfig;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

use crate::http::Io;

#[derive(Clone, Debug)]
pub struct AcmeSettings {
    /// The name the hub answers to; the certificate is for it. Its port 443 must be reachable from the internet.
    pub domain: String,
    /// A contact for Let's Encrypt (expiry notices). Optional.
    pub email: Option<String>,
    /// Where the certificate and the account key are kept between runs (so a restart does not ask again).
    pub cache: PathBuf,
    /// Use Let's Encrypt's test directory (certificates no browser trusts, much higher limits).
    pub test_directory: bool,
}

#[derive(Clone, Debug)]
pub enum TlsMode {
    /// Plain TCP. Only behind the operator's own TLS proxy, or on loopback.
    Plain,
    /// A certificate chain and a private key in PEM files.
    Cert {
        cert: PathBuf,
        key: PathBuf,
    },
    Acme(AcmeSettings),
}

pub enum Acceptor {
    Plain,
    Tls(TlsAcceptor),
    Acme {
        default: Arc<ServerConfig>,
        challenge: Arc<ServerConfig>,
    },
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn bad(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

impl Acceptor {
    /// Set up the mode. For `Acme` also the task that gets and renews the certificate (the caller keeps and aborts it).
    pub fn new(mode: &TlsMode) -> io::Result<(Acceptor, Option<JoinHandle<()>>)> {
        match mode {
            TlsMode::Plain => Ok((Acceptor::Plain, None)),
            TlsMode::Cert { cert, key } => {
                let certs = CertificateDer::pem_file_iter(cert)
                    .map_err(bad)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(bad)?;
                let key = PrivateKeyDer::from_pem_file(key).map_err(bad)?;
                let cfg = ServerConfig::builder_with_provider(provider())
                    .with_safe_default_protocol_versions()
                    .map_err(bad)?
                    .with_no_client_auth()
                    .with_single_cert(certs, key)
                    .map_err(bad)?;
                Ok((Acceptor::Tls(TlsAcceptor::from(Arc::new(cfg))), None))
            }
            TlsMode::Acme(a) => {
                let mut state = AcmeConfig::new([a.domain.as_str()])
                    .contact(a.email.iter().map(|e| format!("mailto:{e}")))
                    .cache(DirCache::new(a.cache.clone()))
                    .directory_lets_encrypt(!a.test_directory)
                    .state();
                let acc = Acceptor::Acme {
                    default: state.default_rustls_config(),
                    challenge: state.challenge_rustls_config(),
                };
                let task = tokio::spawn(async move {
                    // What the certificate machinery reports: nothing about a visitor.
                    while let Some(ev) = state.next().await {
                        match ev {
                            Ok(ok) => eprintln!("link-hub: certificate: {ok:?}"),
                            Err(e) => eprintln!("link-hub: certificate trouble: {e:?}"),
                        }
                    }
                });
                Ok((acc, Some(task)))
            }
        }
    }

    /// Secure one accepted connection. `None`: it failed, or it was Let's Encrypt checking the name (answered and closed).
    pub async fn accept(&self, tcp: TcpStream) -> Option<Io> {
        match self {
            Acceptor::Plain => Some(Box::new(tcp)),
            Acceptor::Tls(a) => Some(Box::new(a.accept(tcp).await.ok()?)),
            Acceptor::Acme { default, challenge } => {
                let start = tokio_rustls::LazyConfigAcceptor::new(Default::default(), tcp)
                    .await
                    .ok()?;
                if rustls_acme::is_tls_alpn_challenge(&start.client_hello()) {
                    let mut s = start.into_stream(challenge.clone()).await.ok()?;
                    let _ = s.shutdown().await;
                    return None;
                }
                Some(Box::new(start.into_stream(default.clone()).await.ok()?))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `--domain` mode is set up here and never run: this test makes no connection to Let's Encrypt or anyone (the certificate task
    /// is stopped before the runtime can poll it; the runtime of this test is single-threaded and nothing awaits in between).
    #[tokio::test]
    async fn the_certificate_mode_is_configured_without_contacting_anyone_and_writes_nothing() {
        let cache =
            std::env::temp_dir().join(format!("link-hub-acme-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        let mode = TlsMode::Acme(AcmeSettings {
            domain: "hub.example.com".into(),
            email: Some("ops@example.com".into()),
            cache: cache.clone(),
            test_directory: true,
        });
        let (acceptor, task) = Acceptor::new(&mode).unwrap();
        assert!(matches!(acceptor, Acceptor::Acme { .. }));
        task.expect("the certificate task").abort();
        assert!(
            !cache.exists(),
            "nothing is written until a certificate is asked for"
        );
    }

    #[test]
    fn a_missing_certificate_file_is_an_error_not_a_panic() {
        let mode = TlsMode::Cert {
            cert: "/nonexistent/cert.pem".into(),
            key: "/nonexistent/key.pem".into(),
        };
        assert!(Acceptor::new(&mode).is_err());
    }
}
