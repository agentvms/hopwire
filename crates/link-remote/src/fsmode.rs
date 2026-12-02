// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! File modes across platforms. The copy protocol carries a Unix mode (`0o644`); on Windows there is no such thing, so a mode is
//! made up from the read-only flag when sending and applied as the read-only flag when receiving. Nothing here changes what Unix does.

use std::fs::Metadata;
use std::path::Path;

/// The mode to send for a file or folder.
pub fn of(md: &Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        md.permissions().mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        windows_mode(md.is_dir(), md.permissions().readonly())
    }
}

#[cfg_attr(unix, allow(dead_code))] // used on Windows; the Unix build tests it
/// The mode Windows files and folders are sent with: folders 0755, files 0644, or 0444 when the read-only flag is set.
pub fn windows_mode(dir: bool, readonly: bool) -> u32 {
    match (dir, readonly) {
        (true, _) => 0o755,
        (false, true) => 0o444,
        (false, false) => 0o644,
    }
}

#[cfg_attr(unix, allow(dead_code))]
/// Does a received mode mean "read-only" on a platform without Unix modes (no write bit anywhere)?
pub fn means_readonly(mode: u32) -> bool {
    mode & 0o222 == 0
}

/// Make a file that is still being received private to its owner while it is partial (Unix: mode 0600; Windows: the folder's own
/// access list applies, the part file is never shared with anyone the folder is not).
pub fn private(opts: &mut tokio::fs::OpenOptions) {
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    {
        let _ = opts;
    }
}

/// Apply a received file's mode before it is renamed into place (Unix only; the same order as before).
pub async fn apply_file_before_rename(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).await;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
}

/// Apply a received file's mode after the rename (Windows only: a read-only file cannot be replaced by a rename).
pub async fn apply_file_after_rename(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        let _ = (path, mode);
    }
    #[cfg(not(unix))]
    {
        if means_readonly(mode) {
            if let Ok(md) = tokio::fs::metadata(path).await {
                let mut p = md.permissions();
                p.set_readonly(true);
                let _ = tokio::fs::set_permissions(path, p).await;
            }
        }
    }
}

/// Apply a received folder's mode once its contents are in (Unix only; a folder's read-only flag means nothing on Windows).
pub fn apply_dir(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_modes_follow_the_read_only_flag() {
        assert_eq!(windows_mode(true, false), 0o755);
        assert_eq!(windows_mode(true, true), 0o755);
        assert_eq!(windows_mode(false, false), 0o644);
        assert_eq!(windows_mode(false, true), 0o444);
    }

    #[test]
    fn a_mode_without_a_write_bit_means_read_only() {
        assert!(means_readonly(0o444));
        assert!(means_readonly(0o555));
        assert!(!means_readonly(0o644));
        assert!(!means_readonly(0o200));
    }
}
