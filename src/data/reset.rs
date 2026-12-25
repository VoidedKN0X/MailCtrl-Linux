// SPDX-License-Identifier: GPL-3.0-only
//! "Forgot PIN?": everything behind the lock goes first, the app lock last.
//!
//! That a reset has started is written down first, in a file that survives MailCtrl being killed, and
//! MailCtrl starts again: nothing of the old run (open connections, copies in memory) can write
//! anything back. The erasing happens at that start, before a window shows, and is done again at the
//! next one if it was cut off. The lock is only taken off when everything is gone. Only MailCtrl's
//! own folders and keyring items are touched, never mail on a server.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::data::{guard, lock, prefs, secret};

/// The lock's own files (intact.rs): they go last.
const KEEP: [&str; 5] = ["lock.json", "lock.json.copy", "lock.json.tries", "lock.json.writer", "reset-started"];
/// The last try left something behind (the lock screen says so).
static FAILED: AtomicBool = AtomicBool::new(false);

fn marker() -> PathBuf {
    super::data_dir().join("reset-started")
}

/// Makes a new or removed file in [dir] survive a power cut.
fn sync_dir(dir: &Path) {
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// Test builds: CTRL_TEST_RESET_KILL=<step> ends the app at that step, with no chance to tidy up.
fn test_kill(step: &str) {
    if crate::hook!("CTRL_TEST_RESET_KILL").as_deref() == Ok(step) {
        std::process::abort();
    }
}

/// Writes down that everything has to go, and starts MailCtrl again to do it. Only returns when
/// that didn't work; nothing has changed then.
pub fn start() {
    if guard::write_private(&marker(), b"1").is_err() {
        return;
    }
    sync_dir(&super::data_dir());
    test_kill("started");
    use std::os::unix::process::CommandExt;
    let _ = std::process::Command::new(prefs::installed_exe()).exec();
    let _ = std::fs::remove_file(marker());
}

/// The right PIN was given after all: what's left stays.
pub fn cancel() {
    if marker().exists() {
        let _ = std::fs::remove_file(marker());
    }
    FAILED.store(false, Ordering::SeqCst);
}

pub fn failed() -> bool {
    FAILED.load(Ordering::SeqCst)
}

/// At the start, before anything else: finishes a reset that was started. Without one, nothing.
pub fn finish() {
    if !marker().exists() {
        return;
    }
    let ok = crate::rt::rt().block_on(async {
        if !erase().await {
            return false;
        }
        test_kill("erased");
        lock::reset().await
    });
    if !ok {
        FAILED.store(true, Ordering::SeqCst);
        return;
    }
    super::forget_unreadable();
    prefs::save(&prefs::Prefs::default());
    test_kill("unlocked");
    let _ = std::fs::remove_file(marker());
    sync_dir(&super::data_dir());
}

/// Deletes [file]. True when it isn't there any more.
pub(super) fn gone(file: &Path) -> bool {
    let _ = std::fs::remove_file(file);
    file.symlink_metadata().is_err()
}

/// Deletes what is in [dir] except [keep]. True when nothing else is left.
fn empty(dir: &Path, keep: &[&str]) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return !dir.exists() };
    let mut ok = true;
    for e in rd.flatten() {
        if keep.iter().any(|k| e.file_name() == *k) {
            continue;
        }
        // (A link is removed itself, not what it points to.)
        let r = if e.file_type().is_ok_and(|t| t.is_dir()) { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) };
        ok &= r.is_ok();
    }
    sync_dir(dir);
    ok
}

/// Accounts with their passwords, lists and copies of mail, drafts, waiting messages, remembered
/// addresses, OpenPGP and S/MIME keys. The lock's own state and settings.json (which says that the
/// lock is on) stay until all of it is gone.
async fn erase() -> bool {
    // Without the data key nothing in the sealed files can be read, even from a copy of the disk.
    let keys = secret::kr_erase("data-key").await & secret::kr_erase("password").await;
    let files = empty(&super::data_dir(), &KEEP) & empty(&super::cache_dir(), &[]) & empty(&super::config_dir(), &["settings.json"]);
    keys && files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empties_but_keeps() {
        let d = std::env::temp_dir().join(format!("mailctrl-reset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("own/sealed/lists")).unwrap();
        std::fs::create_dir_all(d.join("other")).unwrap();
        for f in ["own/lock.json", "own/sealed/lists/a.bin", "own/x.json", "other/kept.txt"] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink(d.join("other"), d.join("own/link")).unwrap();
        assert!(empty(&d.join("own"), &["lock.json"]));
        assert_eq!(std::fs::read_dir(d.join("own")).unwrap().count(), 1);
        assert!(d.join("other/kept.txt").exists(), "what a link points to stays");
        assert!(empty(&d.join("not-there"), &[]));
        let _ = std::fs::remove_dir_all(&d);
    }
}
