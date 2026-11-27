// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The serving half of the machine side, as a library: the list of devices allowed in, the channels every machine
//! answers (shell, run, copy, forward, desktop), the folder it lets a signed-in computer open, the route file, and the
//! farewell when it stops. A program for a hosted platform adds what is its own: where it listens behind which front
//! door, what it mounts, what it hides.
//!
//! Nothing here listens beyond loopback except the one exception of `docs/direct.md` (a UDP socket for an introduced peer).

pub mod devices;
pub mod folder;
pub mod grants;
pub mod peer;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use link_core::{KeyPair, Liveness, Registry, Server};
use link_files::Service;

/// What a host is started with.
pub struct HostOptions {
    /// The loopback port it listens on (0: any free one, for tests).
    pub port: u16,
    /// The folder a signed-in computer may open in place. Default: the home directory.
    pub serve_folder: Option<PathBuf>,
    /// Names hidden in that folder besides the always-hidden list, anchored at the folder (`/.name`).
    pub hidden: Vec<String>,
    /// The desktop channel's ports and media address.
    pub desktop: link_remote::desktop::DesktopConfig,
}

/// How the direct route is offered (`Host::enable_direct`).
pub struct DirectOptions {
    /// STUN server (`host:port`). Without one only host addresses are offered.
    pub stun: Option<String>,
    /// UDP ports the direct route may use, one per attempt. Default: an ephemeral port per attempt.
    pub ports: Option<(u16, u16)>,
    /// Extra addresses to offer, comma separated.
    pub advertise: Option<String>,
}

/// A running host: the server on loopback with every channel registered.
pub struct Host {
    pub server: Server,
    pub registry: Arc<Registry>,
    pub served: PathBuf,
    state_dir: PathBuf,
    route_file: PathBuf,
    _folder: Service,
}

impl Host {
    /// Listen on 127.0.0.1, register the channels and serve the folder. The key is the machine's; `state_dir` holds the
    /// device list (`devices`) and the route file; a change of the device list is seen at the next connection.
    pub async fn bind(state_dir: &Path, key: KeyPair, opts: HostOptions) -> Result<Host, String> {
        let registry = Registry::new();
        let allow_file = state_dir.join(devices::FILE);
        let allow: link_core::server::Allow = Arc::new(move |k| devices::allowed(&allow_file, k));
        let port = opts.port;
        let server = Server::bind(port, key, allow, registry.clone(), Liveness::default())
            .await
            .map_err(|e| format!("cannot listen on 127.0.0.1:{port}: {e}"))?;
        link_remote::serve_all_with(&registry, opts.desktop);
        // The host's own folder, for the computer to open in place: registered like every other channel, so it is
        // reachable only after the front-door credential and the device-key handshake.
        let served = opts
            .serve_folder
            .or_else(folder::default_folder)
            .ok_or("no folder to serve: HOME is not set; give --serve-folder")?;
        let service = folder::serve(&registry, &served, state_dir, &opts.hidden)?;
        let route_file = state_dir.join("route");
        let _ = std::fs::write(&route_file, "platform (direct off)\n");
        Ok(Host {
            server,
            registry,
            served,
            state_dir: state_dir.to_path_buf(),
            route_file,
            _folder: service,
        })
    }

    pub fn local_addr(&self) -> std::net::SocketAddr {
        self.server.local_addr()
    }

    /// Offer a direct route besides the front door's, and keep the route file and the log in step with it.
    pub fn enable_direct(&self, opts: DirectOptions) {
        let (stun, stun_check) = link_core::stun::resolve_servers(opts.stun.as_deref());
        let direct = self.server.enable_direct(link_core::direct::DirectConfig {
            stun,
            stun_check,
            ports: opts.ports,
            extra_hosts: opts
                .advertise
                .unwrap_or_default()
                .split(',')
                .filter_map(|p| p.trim().parse().ok())
                .collect(),
            ..Default::default()
        });
        let mut rx = direct.watch_route();
        let file = self.route_file.clone();
        let _ = std::fs::write(&file, format!("{}\n", rx.borrow().describe()));
        tokio::spawn(async move {
            let _keep = direct;
            while rx.changed().await.is_ok() {
                let words = rx.borrow().describe();
                let _ = std::fs::write(&file, format!("{words}\n"));
                eprintln!("route: {words}");
            }
        });
    }

    /// Leave on purpose. The service manager signals every program of this service at the same moment: say so first, so
    /// an open shell or command reports "the machine is stopping" instead of the status of the program it killed. Then
    /// tell every open shell, command and copy this side is leaving, so the other side ends at once instead of waiting
    /// for a timeout.
    pub async fn stop(&self) {
        link_remote::stopping::begin();
        link_remote::stopping::farewell(self.server.sessions().sessions()).await;
        let _ = std::fs::remove_file(&self.route_file);
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }
}
