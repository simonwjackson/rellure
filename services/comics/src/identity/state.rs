//! Persisted identity state and the pure access rule.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    /// Classified members by node ID. An absent member is unverified.
    #[serde(default)]
    pub members: BTreeMap<String, Member>,
    /// Sticky until a person resolves them; nothing clears them by itself.
    #[serde(default)]
    pub conflicts: BTreeMap<String, Conflict>,
    /// IDs with a local save that was kept off the node while held.
    #[serde(default)]
    pub unpublished: BTreeSet<String>,
    /// IDs another member marked as conflicted with verified evidence.
    /// Revalidated whenever the bridge reads the marker, and on every full
    /// pass, which runs after each membership change: evidence whose origin
    /// or endorser left the group lifts its mark. `conflicts` stay.
    #[serde(default)]
    pub marked: BTreeSet<String>,
    /// IDs whose stored place was hidden before marks named their row:
    /// whichever row is stored, until this server decides about that exact
    /// row again. Read only; new marks go to `hidden_rows`.
    #[serde(default)]
    pub hidden: BTreeSet<String>,
    /// Hidden places, by ID: the key of the exact stored row a replay found
    /// may not show here (its head came from another author, or names
    /// other bytes). The row stays; reads do not show it. A later row under
    /// the same ID, a save's included, is not covered.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hidden_rows: BTreeMap<String, String>,
}

impl State {
    /// Found here, or marked by another member.
    pub fn conflicted(&self, id: &str) -> bool {
        self.conflicts.contains_key(id) || self.marked.contains(id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
pub enum Member {
    /// Holds no library; said so explicitly.
    Reader,
    /// Offered a complete index. `checked` names each local title, at the
    /// version (see `titles::Title::version`) the last complete check
    /// resolved without a conflict. `offered` names the titles, at that
    /// version, for which the member positively offered the same bytes
    /// with a validated proof: only for those may its heads apply. A
    /// complete pass replaces both, so an omitted ID loses its evidence.
    Library {
        checked: BTreeMap<String, String>,
        #[serde(default)]
        offered: BTreeMap<String, String>,
    },
}

/// One holder's version of an ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Side {
    pub origin: String,
    pub name: String,
    pub bytes: u64,
    pub digest: Option<String>,
    /// The origin's signed manifest of this version, when it was proven.
    /// Evidence for a published marker needs one on each side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<mirror_proof::Claim>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub local: Side,
    pub remote: Vec<Side>,
    /// Seconds since the Unix epoch.
    pub detected: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// Not a local title, or every member is classified and every library
    /// member's last check agrees. Heads by classified authors apply.
    Open,
    /// A check is missing. Only this server's own heads apply, and saves
    /// stay local until the check completes.
    Held(Reason),
    /// Another origin holds a different file under this ID. Only this
    /// server's own heads apply, and saves stay local.
    Quarantined,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// This member never proved what it holds.
    Unverified(String),
    /// This library member's last check did not cover the title as it is now.
    Unchecked(String),
}

/// The local title an ID names, at its current version. None when the
/// title cannot be opened safely; no check can cover it.
pub struct Local<'a> {
    pub id: &'a str,
    pub version: Option<&'a str>,
    /// For a verified mirror copy, its origin. The copy's validated proof
    /// shows that this origin holds this ID with these bytes, whether or
    /// not this server ever reached it.
    pub copy_origin: Option<&'a str>,
}

/// Decide what may reach this server's place for one ID. `members`
/// includes this server. A conflict quarantines an ID whether or not it is
/// a local title, so a title added later starts quarantined.
pub fn access(
    state: &State,
    me: &str,
    members: &[String],
    id: &str,
    title: Option<Local<'_>>,
) -> Access {
    if state.conflicted(id) {
        return Access::Quarantined;
    }
    let Some(title) = title else {
        return Access::Open;
    };
    for member in members.iter().filter(|m| m.as_str() != me) {
        if title.copy_origin == Some(member.as_str()) {
            // Proven by the copy: this member's title is this one.
            continue;
        }
        match state.members.get(member) {
            None => return Access::Held(Reason::Unverified(member.clone())),
            Some(Member::Reader) => {}
            Some(Member::Library { checked, .. }) => {
                let current = title.version;
                if current.is_none() || checked.get(title.id).map(String::as_str) != current {
                    return Access::Held(Reason::Unchecked(member.clone()));
                }
            }
        }
    }
    Access::Open
}

/// A member that is classified at all (any role).
pub fn trusted(state: &State, me: &str, author: &str) -> bool {
    author == me || state.members.contains_key(author)
}

/// May a head by `author` apply to this ID? This server's own heads and an
/// explicit reader's always may. A library member's may apply to a local
/// title only with positive evidence for its current version; to an ID
/// with no local title, once the member is classified. Nobody else's may.
/// Admission asks this only for an ID with no local title: on a local
/// title `Authors::admits` takes a head only when it names the title's
/// bytes, whoever its author, so an unbound head never applies (D27).
pub fn applies(state: &State, me: &str, author: &str, id: &str, title: Option<&Local<'_>>) -> bool {
    if author == me {
        return true;
    }
    // The copy's proof is positive evidence for its origin's own heads, and
    // only for that origin: no other author is inferred from it.
    if title.is_some_and(|t| t.copy_origin == Some(author)) {
        return true;
    }
    match (state.members.get(author), title) {
        (None, _) => false,
        (Some(Member::Reader), _) => true,
        (Some(Member::Library { .. }), None) => true,
        (Some(Member::Library { offered, .. }), Some(title)) => {
            title.version.is_some() && offered.get(id).map(String::as_str) == title.version
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local<'a>(id: &'a str, version: &'a str) -> Option<Local<'a>> {
        Some(Local {
            id,
            version: Some(version),
            copy_origin: None,
        })
    }

    #[test]
    fn unknown_members_hold_local_titles_but_not_other_ids() {
        let state = State::default();
        let members = ["me".to_string(), "x".to_string()];
        assert_eq!(access(&state, "me", &members, "a", None), Access::Open);
        assert_eq!(
            access(&state, "me", &members, "a", local("a", "g")),
            Access::Held(Reason::Unverified("x".into()))
        );
        assert!(!trusted(&state, "me", "x"));
        assert!(trusted(&state, "me", "me"));
    }

    #[test]
    fn readers_open_and_library_checks_follow_the_local_generation() {
        let mut state = State::default();
        let members = ["me".to_string(), "r".to_string(), "l".to_string()];
        state.members.insert("r".into(), Member::Reader);
        state.members.insert(
            "l".into(),
            Member::Library {
                checked: [("a".to_string(), "g1".to_string())].into(),
                offered: BTreeMap::new(),
            },
        );
        assert_eq!(
            access(&state, "me", &members, "a", local("a", "g1")),
            Access::Open
        );
        assert_eq!(
            access(&state, "me", &members, "a", local("a", "g2")),
            Access::Held(Reason::Unchecked("l".into()))
        );
        assert_eq!(
            access(&state, "me", &members, "b", local("b", "g1")),
            Access::Held(Reason::Unchecked("l".into()))
        );
        let unopened = Some(Local {
            id: "a",
            version: None,
            copy_origin: None,
        });
        assert_eq!(
            access(&state, "me", &members, "a", unopened),
            Access::Held(Reason::Unchecked("l".into()))
        );
    }

    #[test]
    fn a_library_members_heads_need_evidence_for_the_local_version() {
        let mut state = State::default();
        state.members.insert(
            "l".into(),
            Member::Library {
                checked: [("a".to_string(), "g1".to_string())].into(),
                offered: [("b".to_string(), "g1".to_string())].into(),
            },
        );
        state.members.insert("r".into(), Member::Reader);
        let a = Local {
            id: "a",
            version: Some("g1"),
            copy_origin: None,
        };
        let b = Local {
            id: "b",
            version: Some("g1"),
            copy_origin: None,
        };
        let b2 = Local {
            id: "b",
            version: Some("g2"),
            copy_origin: None,
        };
        assert!(
            !applies(&state, "me", "l", "a", Some(&a)),
            "absent is no evidence"
        );
        assert!(applies(&state, "me", "l", "b", Some(&b)));
        assert!(
            !applies(&state, "me", "l", "b", Some(&b2)),
            "bound to the version"
        );
        assert!(applies(&state, "me", "l", "c", None));
        assert!(applies(&state, "me", "r", "a", Some(&a)));
        assert!(applies(&state, "me", "me", "a", Some(&a)));
        assert!(!applies(&state, "me", "x", "c", None));
    }

    #[test]
    fn a_verified_copy_proves_its_origin_and_only_its_origin() {
        let state = State::default();
        let copy = Local {
            id: "a",
            version: Some("g"),
            copy_origin: Some("o"),
        };
        let members = ["me".to_string(), "o".to_string()];
        assert_eq!(
            access(&state, "me", &members, "a", Some(copy)),
            Access::Open
        );
        let copy = Local {
            id: "a",
            version: Some("g"),
            copy_origin: Some("o"),
        };
        assert!(applies(&state, "me", "o", "a", Some(&copy)));
        assert!(!applies(&state, "me", "x", "a", Some(&copy)));
        let members = ["me".to_string(), "o".to_string(), "x".to_string()];
        assert_eq!(
            access(&state, "me", &members, "a", Some(copy)),
            Access::Held(Reason::Unverified("x".into()))
        );
    }

    #[test]
    fn a_received_marker_quarantines_even_an_id_with_no_title() {
        let mut state = State::default();
        state.marked.insert("a".into());
        assert_eq!(
            access(&state, "me", &["me".into()], "a", None),
            Access::Quarantined
        );
        assert_eq!(
            access(&state, "me", &["me".into()], "b", None),
            Access::Open
        );
    }

    #[test]
    fn a_conflict_quarantines_whatever_the_members_say() {
        let mut state = State::default();
        let side = Side {
            origin: "o".into(),
            name: "n.cbz".into(),
            bytes: 1,
            digest: None,
            claim: None,
        };
        state.conflicts.insert(
            "a".into(),
            Conflict {
                local: side.clone(),
                remote: vec![side],
                detected: 0,
            },
        );
        assert_eq!(
            access(&state, "me", &["me".into()], "a", local("a", "g")),
            Access::Quarantined
        );
    }
}
