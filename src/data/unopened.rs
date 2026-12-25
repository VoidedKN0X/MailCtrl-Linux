// SPDX-License-Identifier: GPL-3.0-only
//! How many drafts and messages to send later can't be opened. Either not now (the keyring doesn't answer), or never
//! again: the keyring lost the key, and they were put aside ([super::secret]). Those are kept, and said until you've
//! seen it.

use std::path::{Path, PathBuf};

use super::{data_dir, drafts, later};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Drafts,
    Messages,
}

impl Kind {
    fn dir(self) -> &'static str {
        match self {
            Kind::Drafts => "drafts",
            Kind::Messages => "outbox",
        }
    }
    fn ends(self) -> &'static str {
        match self {
            Kind::Drafts => "bin",
            Kind::Messages => "msg",
        }
    }
}

fn files(dir: &Path, kind: Kind) -> usize {
    std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x == kind.ends())).count()
}

/// Can't be opened right now.
pub fn now(kind: Kind) -> usize {
    match kind {
        Kind::Drafts => drafts::unopened(),
        Kind::Messages if later::all().is_err() => files(&later::dir(), kind).max(1),
        Kind::Messages => 0,
    }
}

/// What was put aside, in [data].
pub(super) fn asides(data: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(data).into_iter().flatten().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("sealed-unreadable")).map(|e| e.path()).collect()
}

fn lost_in(data: &Path, kind: Kind, mark: &str) -> usize {
    asides(data).iter().filter(|a| !a.join(format!("{}-{mark}", kind.dir())).exists()).map(|a| files(&a.join(kind.dir()), kind)).sum()
}

fn mark_in(data: &Path, kind: Kind, mark: &str) {
    for a in asides(data) {
        let _ = std::fs::write(a.join(format!("{}-{mark}", kind.dir())), "");
    }
}

/// Can't be opened any more.
pub fn lost(kind: Kind) -> usize {
    lost_in(&data_dir(), kind, "seen")
}

/// You've seen it: not said again. The files stay.
pub fn seen(kind: Kind) {
    mark_in(&data_dir(), kind, "seen");
}

/// Messages that won't be sent any more, once: for a notification.
pub fn news() -> usize {
    let n = lost_in(&data_dir(), Kind::Messages, "told");
    if n > 0 {
        mark_in(&data_dir(), Kind::Messages, "told");
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_lost_is_counted_until_it_was_seen() {
        let d = std::env::temp_dir().join(format!("mailctrl-unopened-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(lost_in(&d, Kind::Drafts, "seen"), 0);
        let put = |f: &str| {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), "x").unwrap();
        };
        for f in ["sealed/drafts/now.bin", "sealed-unreadable/drafts/a.bin", "sealed-unreadable/drafts/a.tmp", "sealed-unreadable-2/drafts/b.bin", "sealed-unreadable-2/outbox/c.msg"] {
            put(f);
        }
        assert_eq!((lost_in(&d, Kind::Drafts, "seen"), lost_in(&d, Kind::Messages, "seen")), (2, 1));
        mark_in(&d, Kind::Drafts, "seen");
        assert_eq!((lost_in(&d, Kind::Drafts, "seen"), lost_in(&d, Kind::Messages, "seen")), (0, 1));
        // Lost once more: only the new ones.
        put("sealed-unreadable-3/drafts/d.bin");
        assert_eq!(lost_in(&d, Kind::Drafts, "seen"), 1);
        assert!(d.join("sealed-unreadable/drafts/a.bin").exists(), "nothing is deleted");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
