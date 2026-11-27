// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Comparing fingerprints and hiding setup codes. The fingerprint itself is `PublicKey::fingerprint` in link-core.

/// Same fingerprint, ignoring case, dashes and spaces?
pub fn same(a: &str, b: &str) -> bool {
    let n = |s: &str| {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>()
    };
    n(a) == n(b)
}

/// SHA-256 of a setup code, hex: lets a re-run of the same command be told from another code without keeping the code.
pub fn code_hash(code: &str) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, code.as_bytes());
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_ignores_case_dashes_and_spaces() {
        assert!(same("3f2a-91bc", "3F2A 91BC"));
        assert!(!same("3f2a-91bc", "3f2a-91bd"));
    }
}
