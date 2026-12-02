// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Being told to stop. On Unix that is SIGTERM (the service manager's stop); on Windows the console closing, the user logging off or the
//! machine shutting down. Ctrl-C is separate (`tokio::signal::ctrl_c`, the same on both).

/// Resolves in `recv` when this process is asked to stop. When the system will not hand the notice out, `recv` never resolves (Ctrl-C and
/// the service manager's hard stop still work).
pub struct Terminate {
    #[cfg(unix)]
    sig: Option<tokio::signal::unix::Signal>,
    #[cfg(windows)]
    sig: Option<(
        tokio::signal::windows::CtrlClose,
        tokio::signal::windows::CtrlShutdown,
        tokio::signal::windows::CtrlLogoff,
    )>,
}

impl Terminate {
    /// Listen for the notice; an error is the system refusing.
    pub fn try_new() -> std::io::Result<Terminate> {
        #[cfg(unix)]
        {
            let sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            Ok(Terminate { sig: Some(sig) })
        }
        #[cfg(windows)]
        {
            let sig = (
                tokio::signal::windows::ctrl_close()?,
                tokio::signal::windows::ctrl_shutdown()?,
                tokio::signal::windows::ctrl_logoff()?,
            );
            Ok(Terminate { sig: Some(sig) })
        }
    }

    /// Like `try_new`; when the system refuses, the notice never comes.
    pub fn new() -> Terminate {
        Terminate::try_new().unwrap_or(Terminate { sig: None })
    }

    pub async fn recv(&mut self) {
        #[cfg(unix)]
        match self.sig.as_mut() {
            Some(s) => {
                s.recv().await;
            }
            None => std::future::pending::<()>().await,
        }
        #[cfg(windows)]
        match self.sig.as_mut() {
            Some((close, shutdown, logoff)) => {
                tokio::select! {
                    _ = close.recv() => {}
                    _ = shutdown.recv() => {}
                    _ = logoff.recv() => {}
                }
            }
            None => std::future::pending::<()>().await,
        }
    }
}

impl Default for Terminate {
    fn default() -> Terminate {
        Terminate::new()
    }
}
