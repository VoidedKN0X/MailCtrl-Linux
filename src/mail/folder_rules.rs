// SPDX-License-Identifier: GPL-3.0-only
//! What may be done to which folder (FolderRules.kt): only folders of your own can be renamed or deleted, never
//! Inbox, Sent, Trash and the like.

use super::{FolderInfo, FolderRole, encode_mutf7};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Empty,
    Character,
    Standard,
    Exists,
}

/// What a folder is for by its name, for servers that don't say it (RFC 6154).
pub fn role_of_name(name: &str) -> FolderRole {
    match name.to_lowercase().as_str() {
        "inbox" => FolderRole::Inbox,
        "sent" | "sent items" | "sent mail" | "sent messages" | "verzonden" | "verzonden items" | "gesendet" | "envoyés" => FolderRole::Sent,
        "drafts" | "draft" | "concepten" | "entwürfe" | "brouillons" => FolderRole::Drafts,
        "trash" | "deleted" | "deleted items" | "deleted messages" | "bin" | "prullenbak" | "papierkorb" | "corbeille" => FolderRole::Trash,
        "junk" | "spam" | "junk e-mail" | "ongewenst" => FolderRole::Junk,
        "archive" | "archives" | "archief" | "archiv" => FolderRole::Archive,
        _ => FolderRole::Other,
    }
}

/// What's wrong with [name] for a new folder next to folders with the names [there]; None: nothing.
pub fn problem(name: &str, there: &[String]) -> Option<Problem> {
    let n = name.trim();
    if n.is_empty() {
        Some(Problem::Empty)
    } else if n.chars().any(|c| "/\\.%*\"".contains(c)) || super::has_control_chars(n) || n.chars().count() > 100 {
        // The usual separators (a folder in a folder), what IMAP uses for "all", and what can't be shown.
        Some(Problem::Character)
    } else if role_of_name(n) != FolderRole::Other {
        // MailCtrl would take it for the folder of that kind.
        Some(Problem::Standard)
    } else if there.iter().any(|x| x.to_lowercase() == n.to_lowercase()) {
        Some(Problem::Exists)
    } else {
        None
    }
}

/// Whether [f] is in [parent], at any depth.
pub fn is_in(f: &FolderInfo, parent: &FolderInfo) -> bool {
    let own = encode_mutf7(&f.name).len();
    f.depth > parent.depth
        && f.full_name.len() > own
        && f.full_name.strip_prefix(&parent.full_name).and_then(|r| r.chars().next()).is_some_and(|c| f.full_name[..f.full_name.len() - own].ends_with(c))
}

/// Only a folder of your own, that has no standard folder in it.
pub fn may_rename(f: &FolderInfo, all: &[FolderInfo]) -> bool {
    f.role == FolderRole::Other && !all.iter().any(|x| x.role != FolderRole::Other && is_in(x, f))
}

/// As [may_rename], and with no folders in it: those go first, one by one.
pub fn may_delete(f: &FolderInfo, all: &[FolderInfo]) -> bool {
    f.role == FolderRole::Other && !all.iter().any(|x| is_in(x, f))
}

/// The names in [parent] or, with None, at the top.
pub fn inside(parent: Option<&FolderInfo>, all: &[FolderInfo]) -> Vec<String> {
    all.iter().filter(|x| parent.map_or(x.depth == 0, |p| x.depth == p.depth + 1 && is_in(x, p))).map(|x| x.name.clone()).collect()
}

/// The names next to [f], its own left out.
pub fn beside(f: &FolderInfo, all: &[FolderInfo]) -> Vec<String> {
    let parent = all.iter().find(|p| p.depth + 1 == f.depth && is_in(f, p));
    inside(parent, all).into_iter().filter(|n| *n != f.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(full: &str) -> FolderInfo {
        let name = full.rsplit('/').next().unwrap();
        FolderInfo { full_name: encode_mutf7(full), name: name.into(), role: role_of_name(name), depth: full.matches('/').count() as u32, unread: 0, total: 0, selectable: true }
    }

    #[test]
    fn standard_folders_stay_as_they_are() {
        let all: Vec<FolderInfo> = ["INBOX", "Sent", "Trash", "Work", "Work/Bills", "Work/Bills/2026", "Workshop", "Workshop/Tools", "Old", "Old/Sent", "Été", "Été/Mer"].map(f).to_vec();
        let named = |n: &str| all.iter().find(|x| x.full_name == encode_mutf7(n)).unwrap();
        for n in ["INBOX", "Sent", "Trash", "Old/Sent"] {
            assert!(!may_rename(named(n), &all) && !may_delete(named(n), &all), "{n}");
        }
        // The server says it's the Sent folder, whatever its name.
        assert!(!may_delete(&FolderInfo { role: FolderRole::Sent, ..f("Post") }, &all));
        // With a standard folder in it, or any folder.
        assert!(!may_rename(named("Old"), &all) && !may_delete(named("Old"), &all));
        assert!(may_rename(named("Work"), &all) && !may_delete(named("Work"), &all));
        assert!(may_delete(named("Work/Bills/2026"), &all));
        assert!(!is_in(named("Workshop/Tools"), named("Work")));
        assert!(is_in(named("Été/Mer"), named("Été")) && !may_delete(named("Été"), &all));
        assert_eq!(inside(Some(named("Work")), &all), ["Bills"]);
        assert_eq!(beside(named("Work"), &all), ["INBOX", "Sent", "Trash", "Workshop", "Old", "Été"]);
    }

    #[test]
    fn names_of_folders() {
        let there = ["Work".to_string(), "Été".to_string()];
        assert_eq!(problem("  ", &there), Some(Problem::Empty));
        for n in ["a/b", "a.b", "a*", "a%", "a\\b", "a\"b", "a\nb"] {
            assert_eq!(problem(n, &there), Some(Problem::Character), "{n}");
        }
        for n in ["inbox", "Trash", "Verzonden", " sent "] {
            assert_eq!(problem(n, &there), Some(Problem::Standard), "{n}");
        }
        for n in ["work", " Work", "été"] {
            assert_eq!(problem(n, &there), Some(Problem::Exists), "{n}");
        }
        for n in ["Workshop", "Größe & Maß", "日本"] {
            assert_eq!(problem(n, &there), None, "{n}");
        }
    }
}
