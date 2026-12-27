// SPDX-License-Identifier: GPL-3.0-only
//! The saved sign-ins that a server refused, so that nothing sends them again by itself: servers block an account or an
//! address after a few tries. Kept in a small file, because with NtfyCtrl every due check is a new process without a
//! window. The same file in every Ctrl app that signs in somewhere.
//!
//! At the start: [keep_in], and [start_anew] when a window opens. Before sending without a tap: [is]. After the server's
//! own refusal (not a proxy's page, a timeout or a 5xx): [remember]. When it was taken, on "Retry", a new sign-in, or
//! when the server is removed: [forget].
//!
//! `stored` is the sign-in as it stands ENCRYPTED in the app's file: another text after every new sign-in. Never give a
//! password, key or token itself. The file has only SHA-256 sums, of the server's id too. When it can't be read or
//! written, the marks hold as long as this process runs; that is never an error for the user.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

static MARKS: Mutex<Marks> = Mutex::new(Marks { file: None, here: BTreeMap::new(), anew: false });

fn marks() -> MutexGuard<'static, Marks> {
    MARKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where the marks are kept: a file in the app's own folder. Once, before the first check.
pub fn keep_in(file: PathBuf) {
    marks().file = Some(file);
}

/// A window opens: each sign-in may go out once more.
pub fn start_anew() {
    marks().start_anew();
}

/// The server refused exactly this sign-in: don't send it.
pub fn is(id: &str, stored: &str) -> bool {
    marks().is(id, stored)
}

pub fn remember(id: &str, stored: &str) {
    marks().set(id, Some(stored));
}

pub fn forget(id: &str) {
    marks().set(id, None);
}

/// By server: the sums of its id and of its sign-in.
type Sums = BTreeMap<String, String>;

struct Marks {
    file: Option<PathBuf>,
    /// What this process found out; it counts before the file. None: not refused (any more).
    here: BTreeMap<String, Option<String>>,
    /// The file's marks are from before the window opened.
    anew: bool,
}

impl Marks {
    fn is(&self, id: &str, stored: &str) -> bool {
        let id = sum(id);
        let mark = match self.here.get(&id) {
            Some(m) => m.clone(),
            None if self.anew => None,
            None => self.file.as_deref().and_then(|f| read(f).remove(&id)),
        };
        mark.is_some_and(|m| m == sum(stored))
    }

    fn set(&mut self, id: &str, stored: Option<&str>) {
        let (id, mark) = (sum(id), stored.map(sum));
        self.here.insert(id.clone(), mark.clone());
        let Some(file) = self.file.as_deref() else { return };
        let before = read(file);
        let mut after = before.clone();
        match mark {
            Some(m) => after.insert(id, m),
            None => after.remove(&id),
        };
        if after != before && write(file, &after).is_err() && stored.is_none() {
            // A full phone. A mark that stayed would keep quiet about a sign-in that works; without the file the other
            // servers are only asked once more.
            let _ = std::fs::remove_file(file);
        }
    }

    fn start_anew(&mut self) {
        self.here.clear();
        // (Also when the file can't be emptied.)
        self.anew = true;
        if let Some(file) = self.file.as_deref().filter(|f| !read(f).is_empty())
            && write(file, &Sums::new()).is_err()
        {
            let _ = std::fs::remove_file(file);
        }
    }
}

fn sum(text: &str) -> String {
    gtk::glib::compute_checksum_for_string(gtk::glib::ChecksumType::Sha256, text).map(|s| s.to_string()).unwrap_or_default()
}

/// One server a line. Anything else in it is skipped: a damaged mark costs one request.
fn read(file: &Path) -> Sums {
    let whole = |s: &&str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let text = std::fs::read(file).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once(' ')).filter(|(id, m)| whole(id) && whole(m)).map(|(id, m)| (id.into(), m.into())).collect()
}

/// In one step: a full phone leaves the marks from before.
fn write(file: &Path, sums: &Sums) -> std::io::Result<()> {
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut beside = file.as_os_str().to_owned();
    beside.push(".new");
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&beside)?;
    for (id, m) in sums {
        writeln!(f, "{id} {m}")?;
    }
    f.sync_all()?;
    std::fs::rename(&beside, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ctrl-refused-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A process of its own with this file.
    fn process(file: &Path) -> Marks {
        Marks { file: Some(file.into()), here: BTreeMap::new(), anew: false }
    }

    #[test]
    fn the_next_process_knows_it() {
        let d = folder("next");
        let file = d.join("made/refused");
        let mut a = process(&file);
        assert!(!a.is("nas-1", "sealed-old"));
        a.set("nas-1", Some("sealed-old"));
        a.set("nas-2", Some("sealed-two"));
        assert!(a.is("nas-1", "sealed-old"));
        // Three wakes, each a new process: refused at all of them, but not for a new sign-in or another server.
        for _ in 0..3 {
            let p = process(&file);
            assert!(p.is("nas-1", "sealed-old") && !p.is("nas-1", "sealed-new") && !p.is("nas-3", "sealed-old"));
        }
        // The new one is taken: its mark goes, the other server's stays.
        process(&file).set("nas-1", None);
        let p = process(&file);
        assert!(!p.is("nas-1", "sealed-old") && p.is("nas-2", "sealed-two"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_window_asks_once_more() {
        let d = folder("window");
        let file = d.join("refused");
        process(&file).set("nas", Some("sealed"));
        let mut w = process(&file);
        w.start_anew();
        assert!(!w.is("nas", "sealed"));
        // Still refused: from now on for the window's own process and the ones after it.
        w.set("nas", Some("sealed"));
        assert!(w.is("nas", "sealed") && process(&file).is("nas", "sealed"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn only_sums_are_kept_and_only_for_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let d = folder("sums");
        let file = d.join("refused");
        process(&file).set("https://nas.example", Some("sealed-text"));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("nas") && !text.contains("sealed") && text.lines().count() == 1, "{text}");
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_mark_goes_also_when_nothing_can_be_written() {
        let d = folder("full");
        let file = d.join("refused");
        // (A folder in the way stands for a full phone: this also holds for root.)
        let in_the_way = d.join("refused.new");
        for take_away in [|m: &mut Marks| m.set("nas-1", None), Marks::start_anew] {
            process(&file).set("nas-1", Some("sealed"));
            process(&file).set("nas-2", Some("sealed"));
            std::fs::create_dir(&in_the_way).unwrap();
            // A new mark that can't be written costs nothing of the ones before.
            let mut p = process(&file);
            p.set("nas-3", Some("sealed"));
            assert!(p.is("nas-3", "sealed"));
            let next = process(&file);
            assert!(next.is("nas-1", "sealed") && next.is("nas-2", "sealed") && !next.is("nas-3", "sealed"));
            take_away(&mut p);
            assert!(!p.is("nas-1", "sealed") && !process(&file).is("nas-1", "sealed"));
            std::fs::remove_dir(&in_the_way).unwrap();
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn without_a_usable_file_it_holds_in_this_process() {
        let d = folder("none");
        // (A folder in its place: this also holds for root.)
        let blocked = d.join("refused");
        std::fs::create_dir_all(blocked.join("x")).unwrap();
        for file in [None, Some(blocked)] {
            let mut m = Marks { file, here: BTreeMap::new(), anew: false };
            m.set("nas", Some("sealed"));
            assert!(m.is("nas", "sealed"));
            m.set("nas", None);
            assert!(!m.is("nas", "sealed"));
        }
        // A damaged file: what is whole in it counts.
        let file = d.join("damaged");
        process(&file).set("nas", Some("sealed"));
        let good = std::fs::read(&file).unwrap();
        std::fs::write(&file, [b"\xff\x00 broken\nabc def\n".as_slice(), &good].concat()).unwrap();
        assert!(process(&file).is("nas", "sealed"));
        std::fs::write(&file, &good[..90]).unwrap();
        assert!(!process(&file).is("nas", "sealed"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
