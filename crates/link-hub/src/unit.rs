// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The systemd unit `--print-systemd-unit` writes: the hub as a service that survives a reboot, with nothing it does not need.

/// Quote one argument the way systemd reads `ExecStart=`.
fn quote(a: &str) -> String {
    if !a.is_empty()
        && a.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@,+".contains(c))
    {
        a.to_string()
    } else {
        format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// The unit for the program at `exe` started with `args` (the flags this run was given, without the one that asked for the unit).
pub fn systemd_unit(exe: &str, args: &[String], acme: bool, low_port: bool) -> String {
    let cmd: Vec<String> = std::iter::once(exe.to_string())
        .chain(args.iter().cloned())
        .map(|a| quote(&a))
        .collect();
    // Binding a port below 1024 (443 is the default with a certificate) needs the one capability, whichever way the certificate
    // comes; the certificate cache of `--domain` needs one writable directory (`StateDirectory`).
    let caps = if low_port {
        "AmbientCapabilities=CAP_NET_BIND_SERVICE\nCapabilityBoundingSet=CAP_NET_BIND_SERVICE\n"
    } else {
        "CapabilityBoundingSet=\n"
    };
    let state = if acme {
        "StateDirectory=link-hub\n"
    } else {
        ""
    };
    format!(
        "[Unit]
Description=link-hub: meeting point and relay for Link
After=network-online.target
Wants=network-online.target

[Service]
ExecStart={}
Restart=always
RestartSec=2
DynamicUser=yes
{state}{caps}NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_INET AF_INET6
MemoryMax=512M
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
",
        cmd.join(" ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_the_same_flags_and_quotes_what_needs_it() {
        let u = systemd_unit(
            "/usr/local/bin/link-hub",
            &[
                "--domain".into(),
                "hub.example.com".into(),
                "--acme-email".into(),
                "me and you".into(),
            ],
            true,
            true,
        );
        assert!(u.contains("ExecStart=/usr/local/bin/link-hub --domain hub.example.com --acme-email \"me and you\"\n"), "{u}");
        assert!(u.contains("StateDirectory=link-hub") && u.contains("CAP_NET_BIND_SERVICE"));
        assert!(u.contains("DynamicUser=yes") && u.contains("NoNewPrivileges=yes"));
        let p = systemd_unit("/x/link-hub", &["--plain".into()], false, false);
        assert!(!p.contains("StateDirectory") && p.contains("CapabilityBoundingSet=\n"));
        // a supplied certificate on the default port 443: the capability, but no certificate cache
        let c = systemd_unit(
            "/x/link-hub",
            &["--cert".into(), "/c.pem".into()],
            false,
            true,
        );
        assert!(
            c.contains("AmbientCapabilities=CAP_NET_BIND_SERVICE") && !c.contains("StateDirectory")
        );
        // a high port under ACME: the cache, no capability
        let h = systemd_unit("/x/link-hub", &["--domain".into(), "h".into()], true, false);
        assert!(h.contains("StateDirectory=link-hub") && !h.contains("CAP_NET_BIND_SERVICE"));
    }
}
