// SPDX-License-Identifier: GPL-3.0-only
//! The attachments of drafts (DraftFiles.kt), copied the moment you add them: what happens to the file itself
//! afterwards doesn't matter to the draft. Each copy is encrypted (AES-256-GCM) with a key of its own that is only
//! written down in the draft, so it's protected just like the draft, by the app PIN too when the app lock is on.
//!
//! The name of a copy starts with the id of its draft. A message that waits to be sent has the id of the draft it
//! was written as, so what belongs to neither can go ([tidy]) without opening anything.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};

use super::secret;

const LABEL: &[u8] = b"mailctrl:draft-file";
/// All attachments of a message together.
pub const MAX: u64 = 25 * 1024 * 1024;

/// An attachment of a draft: the copy called [id], and the key that opens it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DraftFile {
    pub id: String,
    pub key: String,
    pub name: String,
    pub size: u64,
}

#[derive(Debug, PartialEq)]
pub enum AddError {
    TooBig,
    Unreadable,
}

/// Drafts that are being written or sent right now, and how often: theirs stay, also before the draft is saved.
static HELD: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

/// Keeps the copies of a draft for as long as this is there.
pub struct Held(String);

pub fn hold(draft_id: &str) -> Held {
    let id = safe(draft_id);
    *HELD.lock().unwrap().get_or_insert_with(HashMap::new).entry(id.clone()).or_default() += 1;
    Held(id)
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut g = HELD.lock().unwrap();
        let Some(m) = g.as_mut() else { return };
        if let Some(n) = m.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.0);
            }
        }
    }
}

fn dir() -> PathBuf {
    super::data_dir().join("sealed").join("draft-files")
}

/// As drafts and waiting messages are named on storage.
fn safe(id: &str) -> String {
    id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(80).collect()
}

fn file(dir: &Path, f: &DraftFile) -> PathBuf {
    // The name is MailCtrl's own, but it's never followed out of the folder.
    dir.join(format!("{}.bin", f.id.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect::<String>()))
}

/// Copies [path] for [draft_id]. Nothing is left behind when that can't be done.
pub fn add(draft_id: &str, path: &Path) -> Result<DraftFile, AddError> {
    add_in(&dir(), draft_id, path, MAX)
}

fn add_in(dir: &Path, draft_id: &str, path: &Path, max: u64) -> Result<DraftFile, AddError> {
    use std::io::Read;
    let mut plain = vec![];
    let f = std::fs::File::open(path).map_err(|_| AddError::Unreadable)?;
    if !f.metadata().is_ok_and(|m| m.is_file()) {
        return Err(AddError::Unreadable);
    }
    f.take(max + 1).read_to_end(&mut plain).map_err(|_| AddError::Unreadable)?;
    if plain.len() as u64 > max {
        return Err(AddError::TooBig);
    }
    let mut key = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut key);
    let d = DraftFile {
        id: format!("{}_{}", safe(draft_id), crate::mail::mime::uuid_v4()),
        key: base64::engine::general_purpose::STANDARD.encode(key),
        name: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "attachment".into()),
        size: plain.len() as u64,
    };
    let target = file(dir, &d);
    if secret::write_atomic(&target, &secret::seal_with(&key, LABEL, &plain)).is_err() {
        let _ = std::fs::remove_file(target.with_extension("tmp"));
        return Err(AddError::Unreadable);
    }
    Ok(d)
}

/// What was copied; None when it's gone or damaged.
pub fn read(f: &DraftFile) -> Option<Vec<u8>> {
    read_in(&dir(), f)
}

fn read_in(dir: &Path, f: &DraftFile) -> Option<Vec<u8>> {
    let key: [u8; 32] = base64::engine::general_purpose::STANDARD.decode(&f.key).ok()?.try_into().ok()?;
    secret::open_with(&key, LABEL, &std::fs::read(file(dir, f)).ok()?)
}

pub fn has(f: &DraftFile) -> bool {
    file(&dir(), f).is_file()
}

pub fn remove(f: &DraftFile) {
    let _ = std::fs::remove_file(file(&dir(), f));
}

/// Removes the copies whose message was sent or thrown away.
pub fn tidy() {
    // The drafts first: one that is being sent is in the outbox before it stops being a draft (and those that
    // couldn't be written before that: they're written before they leave that list).
    tidy_in(&dir(), || {
        let unsaved = super::drafts::unsaved_ids();
        Some(names(&super::drafts::dir())?.into_iter().chain(names(&super::later::dir())?).chain(unsaved).chain(put_aside(&super::data_dir())?).collect())
    });
}

/// Drafts that were put aside because they don't open ([secret]): kept, and so are their files. None when it can't be
/// looked at.
fn put_aside(data: &Path) -> Option<HashSet<String>> {
    super::unopened::asides(data).iter().try_fold(HashSet::new(), |mut all, a| {
        all.extend(names(&a.join("drafts"))?);
        Some(all)
    })
}

/// The names in [dir] without what comes after the dot; None when it can't be looked at.
fn names(dir: &Path) -> Option<HashSet<String>> {
    match std::fs::read_dir(dir) {
        Ok(rd) => rd.map(|e| e.ok()?.path().file_stem().map(|s| s.to_string_lossy().to_string())).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(HashSet::new()),
        Err(_) => None,
    }
}

fn tidy_in(dir: &Path, in_use: impl FnOnce() -> Option<HashSet<String>>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let all: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    if all.is_empty() {
        return;
    }
    // Held first: one that is let go meanwhile is saved by then, and shows up in what is asked for next.
    let held: HashSet<String> = HELD.lock().unwrap().iter().flat_map(|m| m.keys().cloned()).collect();
    let Some(in_use) = in_use() else { return };
    for p in all {
        let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let id = name.split('_').next().unwrap_or_default();
        if !held.contains(id) && !in_use.contains(id) {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mailctrl-draft-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_copy_is_encrypted_and_only_its_draft_opens_it() {
        let d = folder("copy");
        let (plan, store) = (d.join("plan.txt"), d.join("store"));
        std::fs::write(&plan, "the made-up plan").unwrap();
        let f = add_in(&store, "d1", &plan, 100).unwrap();
        std::fs::remove_file(&plan).unwrap();
        assert_eq!(read_in(&store, &f).unwrap(), b"the made-up plan");
        assert_eq!((f.name.as_str(), f.size), ("plan.txt", 16));
        let stored = std::fs::read(file(&store, &f)).unwrap();
        assert!(!stored.windows(7).any(|w| w == b"made-up"));
        assert!(read_in(&store, &DraftFile { key: base64::engine::general_purpose::STANDARD.encode([1; 32]), ..f.clone() }).is_none());
        // Not out of its folder, whatever a draft says.
        std::fs::write(d.join("other.bin"), stored).unwrap();
        assert!(read_in(&store, &DraftFile { id: "../other".into(), ..f }).is_none());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn nothing_is_left_of_a_file_that_cant_be_copied() {
        let d = folder("refused");
        let (big, store) = (d.join("big"), d.join("store"));
        std::fs::write(&big, [0; 101]).unwrap();
        assert_eq!(add_in(&store, "d1", &big, 100), Err(AddError::TooBig));
        assert_eq!(add_in(&store, "d1", &d, 100), Err(AddError::Unreadable));
        assert_eq!(add_in(&store, "d1", &d.join("none"), 100), Err(AddError::Unreadable));
        assert!(!store.exists());
        assert_eq!(add_in(&store, "d1", &big, 101).unwrap().size, 101);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn copies_go_with_their_message() {
        let d = folder("tidy");
        let (plan, store) = (d.join("plan.txt"), d.join("store"));
        std::fs::write(&plan, "x").unwrap();
        let [kept, sent, writing] = ["t-1", "t-2", "t-3"].map(|id| add_in(&store, id, &plan, 9).unwrap());
        let there = |f: &DraftFile| read_in(&store, f).is_some();
        let (one, two) = (hold("t-3"), hold("t-3"));
        drop(one);
        // It isn't known what is in use: nothing goes.
        tidy_in(&store, || None);
        assert!(there(&sent));
        tidy_in(&store, || Some(HashSet::from(["t-1".to_string()])));
        assert!(there(&kept) && !there(&sent) && there(&writing), "one that is being written stays");
        drop(two);
        tidy_in(&store, || Some(HashSet::from(["t-1".to_string()])));
        assert!(there(&kept) && !there(&writing));
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Every folder MailCtrl puts things aside in counts, not only the first.
    #[test]
    fn files_of_a_draft_that_was_put_aside_stay() {
        let d = std::env::temp_dir().join(format!("mailctrl-aside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let put = |f: &str| {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), "x").unwrap();
        };
        for f in ["sealed-unreadable/drafts/a.bin", "sealed-unreadable-2/drafts/b.bin", "sealed-unreadable-3/outbox.bin", "files/a_1.bin", "files/b_1.bin", "files/c_1.bin"] {
            put(f);
        }
        tidy_in(&d.join("files"), || put_aside(&d));
        assert_eq!(names(&d.join("files")).unwrap(), HashSet::from(["a_1".to_string(), "b_1".to_string()]));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
