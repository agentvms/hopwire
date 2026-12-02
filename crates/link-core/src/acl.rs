// SPDX-License-Identifier: FSL-1.1-ALv2
// Copyright 2026 Carsten Winsnes
//! Who may open a key file on Windows: the access list a new key file is made with, and the check that refuses to load one other people can read.
//!
//! This file is the decision, with no system call in it, so it is tested on every platform. `winacl.rs` (Windows only) reads and sets the real access lists
//! and hands them over as the plain values below. The Unix side makes a key file mode 0600 and has nothing else to say; Windows has no modes, so the
//! same promise is kept with an access list that names the person and nobody else, with inheritance cut off.
//!
//! The decision (recorded for review):
//! * a new key file gets exactly one entry: the signed-in user, full control, inheritance removed (`D:P(A;;FA;;;<sid>)`). Nobody else is named, not even
//!   SYSTEM or Administrators;
//! * loading refuses a file whose list is missing (everyone gets in), inherits from its folder (a later change to the folder would open it), has an
//!   allow entry for anyone but the person, SYSTEM or the Administrators group (the people who can take the file anyway, as root can on Unix), or is
//!   owned by someone else. The message says how to fix it.

use std::io;
use std::path::Path;

/// The SID of the Windows SYSTEM account.
pub const SYSTEM_SID: &str = "S-1-5-18";
/// The SID of the built-in Administrators group.
pub const ADMINISTRATORS_SID: &str = "S-1-5-32-544";

/// One entry of an access list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ace {
    /// Who, as the text form of a SID (`S-1-5-21-...`).
    pub sid: String,
    /// `true`: this entry lets the SID in; `false`: it keeps the SID out.
    pub allow: bool,
    /// The entry was passed down from the folder, not set on the file itself.
    pub inherited: bool,
    /// The entry is only for what is made inside a folder, not for the object it is on.
    pub inherit_only: bool,
}

/// An access list as read from a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dacl {
    /// Inheritance from the folder is cut off (the list is "protected").
    pub protected: bool,
    pub aces: Vec<Ace>,
}

/// What a file's security says, as the check needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSecurity {
    /// The SID that owns the file.
    pub owner: String,
    /// `None`: the file has no access list at all, which lets everyone in.
    pub dacl: Option<Dacl>,
}

/// Why a key file was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    NoList,
    Inherits,
    OwnedByOther(String),
    Open(String),
    NobodyNamed,
}

impl Problem {
    fn words(&self) -> String {
        match self {
            Problem::NoList => "it has no access list, so everyone can open it".into(),
            Problem::Inherits => {
                "it takes its access from its folder, so a change there can open it".into()
            }
            Problem::OwnedByOther(s) => format!("it is owned by {s}, not by you"),
            Problem::Open(s) => format!("{s} can open it"),
            Problem::NobodyNamed => "it does not give you access".into(),
        }
    }
}

/// Is `s` the text form of a SID (`S-1-5-21-1-2-3-1001`) and nothing else? Only such text is ever put into an access-list string.
pub fn is_sid(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("S-1-") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('-').collect();
    !parts.is_empty()
        && parts.len() <= 15
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 20 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The access list a new key file is made with, in the text form the system reads: protected, one entry, full control for `owner_sid`.
pub fn owner_only_sddl(owner_sid: &str) -> io::Result<String> {
    if !is_sid(owner_sid) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the account's identifier is not in a form that can be used",
        ));
    }
    Ok(format!("D:P(A;;FA;;;{owner_sid})"))
}

/// Decide whether a key file owned and listed like `sec` may be loaded by the person whose SID is `me`.
pub fn check(sec: &FileSecurity, me: &str) -> Result<(), Problem> {
    if sec.owner != me && sec.owner != ADMINISTRATORS_SID && sec.owner != SYSTEM_SID {
        return Err(Problem::OwnedByOther(sec.owner.clone()));
    }
    let Some(dacl) = &sec.dacl else {
        return Err(Problem::NoList);
    };
    if !dacl.protected || dacl.aces.iter().any(|a| a.inherited && !a.inherit_only) {
        return Err(Problem::Inherits);
    }
    let mut named = false;
    for a in dacl.aces.iter().filter(|a| a.allow && !a.inherit_only) {
        if a.sid == me {
            named = true;
        } else if a.sid != SYSTEM_SID && a.sid != ADMINISTRATORS_SID {
            return Err(Problem::Open(who(&a.sid)));
        }
    }
    if named {
        Ok(())
    } else {
        Err(Problem::NobodyNamed)
    }
}

fn who(sid: &str) -> String {
    match sid {
        "S-1-1-0" => "Everyone".into(),
        "S-1-5-11" => "Authenticated Users".into(),
        "S-1-5-32-545" => "Users".into(),
        "S-1-5-4" => "Interactive users".into(),
        other => format!("another account ({other})"),
    }
}

/// The system calls the check needs, so a test can stand in for Windows.
pub trait KeyFileSecurity {
    /// The SID of the signed-in user (the process's token).
    fn current_user(&self) -> io::Result<String>;
    /// The owner and access list of the file.
    fn inspect(&self, path: &Path) -> io::Result<FileSecurity>;
}

/// Refuse (as `PermissionDenied`, in plain words) a key file that other people can read; `Ok` when only the person can.
pub fn verify(sys: &dyn KeyFileSecurity, path: &Path) -> io::Result<()> {
    let me = sys.current_user()?;
    let sec = sys.inspect(path)?;
    check(&sec, &me).map_err(|p| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "key file {} is not private ({}); it was not loaded. Make it yours alone with: icacls \"{}\" /inheritance:r /grant:r \"%USERNAME%:F\"",
                path.display(),
                p.words(),
                path.display()
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "S-1-5-21-111-222-333-1001";
    const OTHER: &str = "S-1-5-21-111-222-333-1002";
    const EVERYONE: &str = "S-1-1-0";
    const USERS: &str = "S-1-5-32-545";
    const AUTH_USERS: &str = "S-1-5-11";

    fn ace(sid: &str) -> Ace {
        Ace {
            sid: sid.into(),
            allow: true,
            inherited: false,
            inherit_only: false,
        }
    }

    fn sec(owner: &str, protected: bool, aces: Vec<Ace>) -> FileSecurity {
        FileSecurity {
            owner: owner.into(),
            dacl: Some(Dacl { protected, aces }),
        }
    }

    #[test]
    fn a_new_key_file_is_listed_for_its_owner_alone_and_protected() {
        assert_eq!(
            owner_only_sddl(ME).unwrap(),
            "D:P(A;;FA;;;S-1-5-21-111-222-333-1001)"
        );
    }

    #[test]
    fn only_a_sid_is_ever_put_into_the_access_list_text() {
        for bad in [
            "",
            "S-1-",
            "S-1-5-21-1)(A;;FA;;;WD",
            "WD",
            "S-1-5-21-1-x",
            "s-1-5-18",
            "S-1-5--1",
            "S-1-5-21-1 ",
            "S-2-5-18",
        ] {
            assert!(!is_sid(bad), "{bad:?}");
            assert!(owner_only_sddl(bad).is_err(), "{bad:?}");
        }
        for ok in [ME, SYSTEM_SID, ADMINISTRATORS_SID, "S-1-1-0"] {
            assert!(is_sid(ok), "{ok}");
        }
    }

    #[test]
    fn a_file_listed_for_its_owner_alone_is_accepted() {
        assert_eq!(check(&sec(ME, true, vec![ace(ME)]), ME), Ok(()));
    }

    #[test]
    fn system_and_administrators_may_be_listed_too() {
        let s = sec(
            ME,
            true,
            vec![ace(ME), ace(SYSTEM_SID), ace(ADMINISTRATORS_SID)],
        );
        assert_eq!(check(&s, ME), Ok(()));
        // a file made by an elevated program is owned by the Administrators group
        assert_eq!(
            check(&sec(ADMINISTRATORS_SID, true, vec![ace(ME)]), ME),
            Ok(())
        );
    }

    #[test]
    fn everyone_users_and_authenticated_users_are_refused() {
        for who in [EVERYONE, USERS, AUTH_USERS, OTHER] {
            let s = sec(ME, true, vec![ace(ME), ace(who)]);
            assert!(matches!(check(&s, ME), Err(Problem::Open(_))), "{who}");
        }
        let words = Problem::Open(super::who(EVERYONE)).words();
        assert!(words.contains("Everyone"), "{words}");
    }

    #[test]
    fn a_file_that_takes_its_access_from_its_folder_is_refused() {
        // not protected, even with only the owner listed
        assert_eq!(
            check(&sec(ME, false, vec![ace(ME)]), ME),
            Err(Problem::Inherits)
        );
        // protected, but an entry came down from the folder
        let mut inherited = ace(ME);
        inherited.inherited = true;
        assert_eq!(
            check(&sec(ME, true, vec![inherited]), ME),
            Err(Problem::Inherits)
        );
    }

    #[test]
    fn a_file_with_no_list_or_no_entry_for_the_owner_or_another_owner_is_refused() {
        let none = FileSecurity {
            owner: ME.into(),
            dacl: None,
        };
        assert_eq!(check(&none, ME), Err(Problem::NoList));
        assert_eq!(check(&sec(ME, true, vec![]), ME), Err(Problem::NobodyNamed));
        assert_eq!(
            check(&sec(ME, true, vec![ace(SYSTEM_SID)]), ME),
            Err(Problem::NobodyNamed)
        );
        assert_eq!(
            check(&sec(OTHER, true, vec![ace(ME)]), ME),
            Err(Problem::OwnedByOther(OTHER.into()))
        );
    }

    #[test]
    fn entries_that_only_keep_people_out_or_only_reach_children_do_not_count() {
        let mut deny = ace(EVERYONE);
        deny.allow = false;
        let mut kids = ace(EVERYONE);
        kids.inherit_only = true;
        assert_eq!(check(&sec(ME, true, vec![ace(ME), deny, kids]), ME), Ok(()));
    }

    struct Fake(FileSecurity);

    impl KeyFileSecurity for Fake {
        fn current_user(&self) -> io::Result<String> {
            Ok(ME.into())
        }
        fn inspect(&self, _: &Path) -> io::Result<FileSecurity> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn a_refusal_names_the_file_says_why_and_says_how_to_fix_it() {
        let path = Path::new(r"C:\Users\Ann\AppData\Roaming\link\device.key");
        assert!(verify(&Fake(sec(ME, true, vec![ace(ME)])), path).is_ok());
        let e = verify(&Fake(sec(ME, true, vec![ace(ME), ace(EVERYONE)])), path).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        let t = e.to_string();
        assert!(
            t.contains("device.key") && t.contains("Everyone") && t.contains("icacls"),
            "{t}"
        );
        assert!(t.contains("was not loaded"), "{t}");
    }
}
