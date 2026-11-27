// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! The code a person carries from one computer to the other: `<n>-<word>-<word>` (`docs/pairing.md`, section 1).

use ring::rand::{SecureRandom, SystemRandom};

use crate::pairwords::WORDS;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Code {
    /// The mailbox number the hub assigned. Public.
    pub n: u32,
    words: [u8; 2],
}

/// The words are the PAKE password: they never print.
impl std::fmt::Debug for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Code({}-<redacted>)", self.n)
    }
}

impl Code {
    /// Two words drawn uniformly and independently from the ring CSPRNG.
    pub fn generate(n: u32) -> Code {
        let mut b = [0u8; 2];
        SystemRandom::new().fill(&mut b).expect("system randomness");
        Code { n, words: b }
    }

    /// The canonical form, the PAKE password: `7-violet-anchor`.
    pub fn canonical(&self) -> String {
        format!(
            "{}-{}-{}",
            self.n, WORDS[self.words[0] as usize], WORDS[self.words[1] as usize]
        )
    }

    /// What a person typed: trimmed, lower-cased, `-`, space or `_` between the three parts. A shape that does not parse, or a
    /// word that is not in the list, is refused here, before the hub is contacted.
    pub fn parse(s: &str) -> Result<Code, String> {
        let s = s.trim().to_ascii_lowercase();
        let parts: Vec<&str> = s.split(['-', ' ', '_']).collect();
        let [n, w1, w2] = parts[..] else {
            return Err("a code looks like 7-violet-anchor: a number and two words".into());
        };
        let n: u32 = n
            .parse()
            .ok()
            .filter(|n| *n >= 1)
            .ok_or("the first part of the code must be a number")?;
        let word = |w: &str| {
            WORDS
                .iter()
                .position(|x| *x == w)
                .map(|i| i as u8)
                .ok_or_else(|| {
                    format!("\"{w}\" is not a word of the code list; check how it was typed")
                })
        };
        Ok(Code {
            n,
            words: [word(w1)?, word(w2)?],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_parses_in_every_spelling_and_rejects_the_rest() {
        let c = Code::parse("7-violet-anchor").unwrap();
        assert_eq!(c.canonical(), "7-violet-anchor");
        for s in ["  7 Violet ANCHOR ", "7_violet_anchor", "007-violet-anchor"] {
            assert_eq!(Code::parse(s).unwrap(), c, "{s}");
        }
        for s in [
            "",
            "7",
            "7-violet",
            "violet-anchor-7",
            "0-violet-anchor",
            "7-violet-anchor-extra",
            "7-violit-anchor",
            "-1-violet-anchor",
        ] {
            assert!(Code::parse(s).is_err(), "{s:?} must not parse");
        }
    }

    #[test]
    fn a_generated_code_parses_back_to_itself() {
        let c = Code::generate(31337);
        assert_eq!(Code::parse(&c.canonical()).unwrap(), c);
    }
}
