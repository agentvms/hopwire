// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! What a failed dial can answer, in ONE table: the HTTP status (or no answer), the answer it stands for, the plain sentence
//! and the one thing to do. Nothing else maps an answer to words. The table is a value the program passes in
//! (`AnswerTable`): this crate holds the neutral rows (`Neutral`), a program with a front door of its own brings its own
//! words. Plain words never carry an HTTP number (the number stays in `Error`'s Display, for logs and bug reports).

use crate::client::LinkState;

/// What one failed dial says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// 401/403: the front door does not accept this computer's sign-in.
    Refused,
    /// 404: the front door never knew this address (or it is gone for good).
    AddressUnknown,
    /// 301/302/303/307/308: the front door sends the caller somewhere else.
    Redirected,
    /// 503: the machine is not there right now (switched off or starting); a later try may find it.
    Unavailable,
    /// Nothing answered in time.
    NoAnswer,
    /// Any other status: not understood, so shown as a plain failure.
    Other,
}

pub struct Row {
    pub answer: Answer,
    /// The HTTP statuses that mean it (none for `NoAnswer`, which is a missing answer; `Other` takes the rest).
    pub statuses: &'static [u16],
    /// What happened, as a sentence that stands alone.
    pub says: &'static str,
    /// The one thing to do (empty: nothing to do, it fixes itself).
    pub todo: &'static str,
    /// Does this answer mean "ask whoever runs the front door what became of the machine"?
    pub ask_provider: bool,
}

/// The words and the statuses of a program's dial answers. One value per program; `Neutral` is the one this crate brings.
pub trait AnswerTable: Send + Sync {
    /// The table: each status is in one row, every answer has a row.
    fn rows(&self) -> &'static [Row];

    /// The answer an HTTP status stands for.
    fn of_status(&self, status: u16) -> Answer {
        self.rows()
            .iter()
            .find(|r| r.statuses.contains(&status))
            .map_or(Answer::Other, |r| r.answer)
    }

    fn row(&self, a: Answer) -> &'static Row {
        self.rows()
            .iter()
            .find(|r| r.answer == a)
            .expect("every answer has a row")
    }
}

/// The rows with no one's name in them.
pub struct Neutral;

pub const NEUTRAL_ROWS: &[Row] = &[
    Row {
        answer: Answer::Refused,
        statuses: &[401, 403],
        says: "The sign-in of this computer was not accepted.",
        todo: "Set this computer up again.",
        ask_provider: true,
    },
    Row {
        answer: Answer::AddressUnknown,
        statuses: &[404],
        says: "The machine's address is not known.",
        todo: "Check the address.",
        ask_provider: true,
    },
    Row {
        answer: Answer::Redirected,
        statuses: &[301, 302, 303, 307, 308],
        says: "The machine's address sent this computer somewhere else.",
        todo: "Check the address.",
        ask_provider: true,
    },
    Row {
        answer: Answer::Unavailable,
        statuses: &[503],
        says: "This machine is not available.",
        todo: "",
        ask_provider: true,
    },
    Row {
        answer: Answer::NoAnswer,
        statuses: &[],
        says: "The machine did not answer.",
        todo: "Check this computer's network and try again.",
        ask_provider: false,
    },
    Row {
        answer: Answer::Other,
        statuses: &[],
        says: "Could not connect to the machine.",
        todo: "Try again in a minute.",
        ask_provider: false,
    },
];

impl AnswerTable for Neutral {
    fn rows(&self) -> &'static [Row] {
        NEUTRAL_ROWS
    }
}

/// The answer a link state stands for, when it is one of these.
pub fn of_state(s: &LinkState) -> Option<Answer> {
    Some(match s {
        LinkState::AddressUnknown => Answer::AddressUnknown,
        LinkState::Redirected => Answer::Redirected,
        LinkState::Refused => Answer::Refused,
        LinkState::NoAnswer => Answer::NoAnswer,
        LinkState::Unavailable => Answer::Unavailable,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Any table passes this: each status in one row, every answer words without a number.
    pub fn table_is_sound(t: &dyn AnswerTable) {
        assert_eq!(t.of_status(401), Answer::Refused);
        assert_eq!(t.of_status(403), Answer::Refused);
        assert_eq!(t.of_status(404), Answer::AddressUnknown);
        assert_eq!(t.of_status(302), Answer::Redirected);
        assert_eq!(t.of_status(307), Answer::Redirected);
        assert_eq!(t.of_status(503), Answer::Unavailable);
        assert_eq!(t.of_status(500), Answer::Other);
        let mut seen = std::collections::HashSet::new();
        for r in t.rows() {
            for s in r.statuses {
                assert!(seen.insert(*s), "status {s} is in two rows");
            }
            for text in [r.says, r.todo] {
                assert!(!text.chars().any(|c| c.is_ascii_digit()), "{text}");
            }
            assert!(!r.says.is_empty());
        }
        assert_eq!(t.rows().len(), 6);
    }

    #[test]
    fn each_status_has_one_row_and_every_answer_has_words_without_a_number() {
        table_is_sound(&Neutral);
    }
}
