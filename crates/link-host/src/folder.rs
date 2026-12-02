// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The host's own folder, served to a signed-in computer on the `mfs` channel.
//!
//! Same messages as the computer's share (`link_files::serve`), roles reversed: the computer opens the stream and the
//! host answers from a [`Root`], so every path the computer sends is checked by `Root::resolve` (relative, normalised,
//! symlink-safe, the ignore list). The channel lives in the registry like every other, so it exists only after the
//! front-door credential and the device-key handshake.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use link_core::Registry;
use link_files::proto::MACHINE_CHANNEL;
use link_files::{Root, Service};

/// The folder served when none is named: the home directory of the user the host runs as.
pub fn default_folder() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// What a served folder hides besides the always-hidden list: the host's own key and device list (`state_dir`, when it
/// lies inside the folder) and `extra` (the program's own files, anchored at the folder).
fn hidden_for(root: &Path, state_dir: &Path, extra: &[String]) -> Vec<String> {
    let mut hidden: Vec<String> = extra.to_vec();
    let state = state_dir
        .canonicalize()
        .unwrap_or_else(|_| state_dir.to_path_buf());
    if let Some(rel) = state.strip_prefix(root).ok().and_then(Path::to_str) {
        if !rel.is_empty() {
            hidden.push(anchored(rel, cfg!(windows)));
        }
    }
    hidden
}

/// A path below the folder as one line of ignore syntax anchored at the folder: `/a/b`. Windows separators are `/` here (a backslash would
/// be an escape), and the characters ignore syntax gives a meaning (`* ? [ ]`) are escaped so the line names exactly that path.
fn anchored(rel: &str, windows: bool) -> String {
    let mut out = String::from("/");
    for c in rel.chars() {
        match c {
            '\\' if windows => out.push('/'),
            '\\' | '*' | '?' | '[' | ']' => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

/// The folder as a [`Root`] with everything this host hides already hidden: what `serve` answers from.
pub fn open_root(folder: &Path, state_dir: &Path, extra_hidden: &[String]) -> Result<Root, String> {
    let canon = folder
        .canonicalize()
        .map_err(|e| format!("the folder to serve, {}: {e}", folder.display()))?;
    Root::open_hiding(&canon, hidden_for(&canon, state_dir, extra_hidden))
        .map_err(|e| format!("the folder to serve, {}: {e}", folder.display()))
}

/// Serve `folder` on the `mfs` channel. A folder the system cannot watch (too many files for its watch limit) is still
/// served; the computer then lists it again from time to time.
pub fn serve(
    registry: &Registry,
    folder: &Path,
    state_dir: &Path,
    extra_hidden: &[String],
) -> Result<Service, String> {
    let root = open_root(folder, state_dir, extra_hidden)?;
    link_files::serve::serve_on(registry, MACHINE_CHANNEL, Arc::new(root), false)
        .map_err(|e| format!("cannot serve {}: {e}", folder.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_folder_is_named_in_ignore_syntax_whatever_the_separator() {
        assert_eq!(
            anchored(".config/link-host-state", false),
            "/.config/link-host-state"
        );
        assert_eq!(
            anchored(r"AppData\Roaming\hopwire", true),
            "/AppData/Roaming/hopwire"
        );
        // on Unix a backslash is a letter of the name, and ignore syntax needs it escaped like any other
        assert_eq!(anchored(r"a\b", false), r"/a\\b");
        assert_eq!(anchored("we[ir]d*?", false), r"/we\[ir\]d\*\?");
        // and the line really hides that folder (and not its lookalikes), in the NTFS rules too
        let dir = std::env::temp_dir().join(format!("link-anchored-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("AppData/Roaming/hopwire")).unwrap();
        std::fs::create_dir_all(dir.join("AppData/Roaming/other")).unwrap();
        let root =
            Root::open_for(&dir, vec![anchored(r"AppData\Roaming\hopwire", true)], true).unwrap();
        assert!(root
            .resolve("AppData/Roaming/hopwire/device.key", false)
            .is_err());
        assert!(root.resolve("appdata/roaming/HOPWIRE", false).is_err());
        assert!(root.resolve("AppData/Roaming/other/x", false).is_ok());
    }

    #[test]
    fn the_machine_key_folder_is_hidden_when_it_lies_inside_the_served_folder() {
        let dir = std::env::temp_dir().join(format!("link-folder-hidden-{}", std::process::id()));
        let state = dir.join(".config/link-host-state");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("machine.key"), "k").unwrap();
        std::fs::write(dir.join("notes.txt"), "n").unwrap();
        let canon = dir.canonicalize().unwrap();
        let root = Root::open_hiding(&canon, hidden_for(&canon, &state, &[])).unwrap();
        assert!(root.entry("notes.txt").is_some());
        assert!(root.entry(".config/link-host-state/machine.key").is_none());
        assert!(root
            .resolve(".config/link-host-state/machine.key", true)
            .is_err());
        // and the same folder elsewhere is not affected
        assert!(hidden_for(&canon, Path::new("/somewhere/else"), &[]).is_empty());
        // what the program names is hidden too
        let extra = vec!["/own-files".to_string()];
        assert_eq!(
            hidden_for(&canon, Path::new("/somewhere/else"), &extra),
            extra
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
