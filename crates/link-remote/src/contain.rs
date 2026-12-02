// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Containment of a process the machine starts on Windows: it is created suspended, put in its job object, and only then allowed to run, so
//! nothing it starts can be outside the job. If the job cannot be made or the process cannot join it, the process is ended and the start fails
//! (it is never left running unwatched). The order and the failure rule are here, over a small trait, so they are tested on every system;
//! `exec` and `conpty_win` give it the real handles. Only Windows uses it outside tests.

use std::io;

/// A process that exists but has not run a single instruction yet.
pub trait Suspended {
    /// Put the process in its job. An error means it is not contained.
    fn assign(&self) -> io::Result<()>;
    /// Let it run (only ever after `assign` worked).
    fn resume(&self) -> io::Result<()>;
    /// End the process (and the job).
    fn terminate(&self);
}

/// Contain the process, then let it run. On any failure the process is ended and the error returned: nothing runs uncontained.
pub fn release(p: &dyn Suspended) -> io::Result<()> {
    if let Err(e) = p.assign() {
        p.terminate();
        return Err(e);
    }
    if let Err(e) = p.resume() {
        p.terminate();
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake {
        fail_assign: bool,
        fail_resume: bool,
        log: RefCell<Vec<&'static str>>,
        /// What the process did the moment it ran: it started a child. True only when it was already in the job.
        child_in_job: RefCell<Option<bool>>,
    }

    impl Suspended for Fake {
        fn assign(&self) -> io::Result<()> {
            self.log.borrow_mut().push("assign");
            if self.fail_assign {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                Ok(())
            }
        }
        fn resume(&self) -> io::Result<()> {
            self.log.borrow_mut().push("resume");
            // a process that starts a child as its first act: the child is in the job only if the process joined it before it ran
            *self.child_in_job.borrow_mut() =
                Some(self.log.borrow().contains(&"assign") && !self.fail_assign);
            if self.fail_resume {
                Err(io::Error::from(io::ErrorKind::Other))
            } else {
                Ok(())
            }
        }
        fn terminate(&self) {
            self.log.borrow_mut().push("terminate");
        }
    }

    #[test]
    fn the_process_joins_the_job_before_it_runs_so_a_child_it_starts_at_once_is_contained() {
        let p = Fake::default();
        release(&p).unwrap();
        assert_eq!(*p.log.borrow(), ["assign", "resume"]);
        assert_eq!(*p.child_in_job.borrow(), Some(true));
    }

    #[test]
    fn a_process_that_cannot_join_the_job_is_ended_and_never_runs() {
        let p = Fake {
            fail_assign: true,
            ..Fake::default()
        };
        assert_eq!(
            release(&p).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(*p.log.borrow(), ["assign", "terminate"]);
        assert_eq!(*p.child_in_job.borrow(), None);
    }

    #[test]
    fn a_process_that_cannot_be_resumed_is_ended() {
        let p = Fake {
            fail_resume: true,
            ..Fake::default()
        };
        assert!(release(&p).is_err());
        assert_eq!(*p.log.borrow(), ["assign", "resume", "terminate"]);
    }
}
