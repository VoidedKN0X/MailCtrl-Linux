// SPDX-License-Identifier: GPL-3.0-only
//! Before a settings file is written, and before one is read back: whether everything it is made of could be
//! read. A file that misses something would look like a good copy. (The same in the Ctrl apps for Linux.)

use std::path::{Path, PathBuf};

use adw::prelude::*;

use crate::i18n::t;
use crate::intact;

#[derive(Debug, PartialEq)]
enum Found {
    Whole,
    /// Read, but some of it may be missing: a copy of the damaged file is kept next to it.
    Part,
    /// There, but it can't be opened, or it is damaged and no copy could be kept.
    Closed,
}

/// (After the app has read [path]: that is when damage is found.)
fn look(path: &Path) -> Found {
    let there = match std::fs::File::open(path).and_then(|mut f| std::io::Read::read(&mut f, &mut [0u8; 1])) {
        Ok(_) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound && path.symlink_metadata().is_err(),
    };
    if !there {
        return Found::Closed;
    }
    if intact::complete(path) {
        return Found::Whole;
    }
    let start = format!("{}.unreadable-", path.file_name().unwrap_or_default().to_string_lossy());
    let kept = path.parent().and_then(|d| std::fs::read_dir(d).ok()).is_some_and(|l| l.flatten().any(|e| e.file_name().to_string_lossy().starts_with(&start)));
    if kept { Found::Part } else { Found::Closed }
}

/// False when one of [files] can't be opened now, or [silent] (it is encrypted and the keyring doesn't answer):
/// [title] and the reason are shown then, and nothing is to be written or replaced.
pub fn can(win: &impl IsA<gtk::Widget>, title: &str, files: &[(PathBuf, &str)], silent: bool) -> bool {
    let why = if silent {
        t("What this app saved is encrypted, and this phone's keyring doesn't answer. Try again when the keyring is unlocked.")
    } else if files.iter().any(|(p, _)| look(p) == Found::Closed) {
        t("Something this app saved can't be opened right now. Close the app, open it again and try once more.")
    } else {
        return true;
    };
    say(win, title, why);
    false
}

/// True when some of what is in [files] may be missing from the file just written: that was said then.
pub fn said_missing(win: &impl IsA<gtk::Widget>, files: &[(PathBuf, &str)]) -> bool {
    let mut lines: Vec<&str> = files.iter().filter(|(p, _)| look(p) != Found::Whole).map(|(_, l)| *l).collect();
    if lines.is_empty() {
        return false;
    }
    lines.insert(0, t("Something this app saved couldn't be read before, so the file doesn't have it either."));
    say(win, t("Saved, but something may be missing"), &lines.join("\n\n"));
    true
}

/// Why the list kept in [path] is empty, when that isn't because there is nothing in it. [silent]: it is
/// encrypted and the keyring doesn't answer.
#[allow(dead_code)]
pub fn why_empty(path: &Path, silent: bool) -> Option<&'static str> {
    if silent {
        return Some(t("They're encrypted, and this phone's keyring doesn't answer. They come back as soon as it does. Nothing was deleted."));
    }
    match look(path) {
        Found::Whole => None,
        Found::Part => Some(t("What you saved before couldn't be read, so this list is empty. What couldn't be read was not deleted.")),
        Found::Closed => Some(t("What you saved before can't be opened right now. Nothing was deleted. Close the app and open it again.")),
    }
}

fn say(win: &impl IsA<gtk::Widget>, title: &str, body: &str) {
    let d = adw::AlertDialog::new(Some(title), Some(body));
    d.add_response("ok", t("OK"));
    d.present(Some(win));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_or_closed_file_is_never_whole() {
        let d = std::env::temp_dir().join(format!("backup-whole-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("a.json");
        // Nothing saved yet is whole.
        assert_eq!(look(&p), Found::Whole);
        std::fs::write(&p, b"[1,2]").unwrap();
        assert_eq!(intact::load::<Vec<u32>>(&p), [1, 2]);
        assert_eq!(look(&p), Found::Whole);
        // Damaged: a copy is kept, and it stays "something may be missing" after the next save.
        std::fs::write(&p, b"[1,2").unwrap();
        intact::load::<Vec<u32>>(&p);
        assert_eq!(look(&p), Found::Part);
        intact::write(&p, b"[3]").unwrap();
        assert_eq!(look(&p), Found::Part);
        // There, but it can't be read (a folder can't be, also for root), or a link that leads nowhere.
        let q = d.join("b.json");
        std::fs::create_dir(&q).unwrap();
        assert_eq!(look(&q), Found::Closed);
        let l = d.join("c.json");
        std::os::unix::fs::symlink(d.join("gone"), &l).unwrap();
        assert_eq!(look(&l), Found::Closed);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
