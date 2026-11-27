// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The credential file and the machine address, as `pair` and `share` read them.
//!
//! The file is either one line holding the key, or the JSON file the other side's own command line saves
//! (`{"address": ..., "credential": ..., ...}`). Errors never quote the file.

pub struct CredentialFile {
    pub credential: String,
    /// `address` from that file, when there is one.
    pub address: Option<String>,
}

impl std::fmt::Debug for CredentialFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialFile")
            .field("credential", &"<redacted>")
            .field("address", &self.address)
            .finish()
    }
}

pub fn parse_credential_file(text: &str) -> Result<CredentialFile, String> {
    let t = text.trim();
    if !t.starts_with('{') {
        return Ok(CredentialFile {
            credential: t.to_string(),
            address: None,
        });
    }
    // Fixed messages only: a parser error could echo part of the file.
    let v: serde_json::Value = serde_json::from_str(t)
        .map_err(|_| "credential file looks like JSON but is not valid JSON")?;
    let credential = match v.get("credential").and_then(|c| c.as_str()) {
        Some(c) if !c.trim().is_empty() => c.trim().to_string(),
        _ => return Err("credential file is JSON but has no \"credential\" field".into()),
    };
    let address = v
        .get("address")
        .and_then(|a| a.as_str())
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(str::to_string);
    Ok(CredentialFile {
        credential,
        address,
    })
}

/// https -> wss, http -> ws, ws and wss as they are; path and query stay.
pub fn normalise_address(addr: &str) -> Result<String, String> {
    let a = addr.trim();
    if let Some(r) = a.strip_prefix("https://") {
        Ok(format!("wss://{r}"))
    } else if let Some(r) = a.strip_prefix("http://") {
        Ok(format!("ws://{r}"))
    } else if a.starts_with("wss://") || a.starts_with("ws://") {
        Ok(a.to_string())
    } else {
        Err("the machine address must start with https://, http://, wss:// or ws://".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_line_is_the_key() {
        let c = parse_credential_file("  k1 \n").unwrap();
        assert_eq!(c.credential, "k1");
        assert!(c.address.is_none());
    }

    #[test]
    fn json_gives_credential_and_address() {
        let c = parse_credential_file("{\"credential\":\"k2\",\"address\":\"https://a\"}").unwrap();
        assert_eq!(c.credential, "k2");
        assert_eq!(c.address.as_deref(), Some("https://a"));
    }

    #[test]
    fn bad_json_errors_do_not_quote_the_file() {
        for b in [
            "{\"credential\":\"leak\" x",
            "{\"a\":\"leak\"}",
            "{\"credential\":7}",
        ] {
            let e = parse_credential_file(b).unwrap_err();
            assert!(!e.contains("leak"), "{e}");
        }
    }

    #[test]
    fn schemes() {
        assert_eq!(normalise_address("https://a/b?c").unwrap(), "wss://a/b?c");
        assert_eq!(normalise_address("http://a").unwrap(), "ws://a");
        assert_eq!(normalise_address("wss://a").unwrap(), "wss://a");
        assert_eq!(normalise_address("ws://a").unwrap(), "ws://a");
        assert!(normalise_address("ftp://a").is_err());
    }
}
