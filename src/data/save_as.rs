// SPDX-License-Identifier: GPL-3.0-only
//! Writes a file the user chose the place of. An older one there stays whole until the new one is: with a full
//! phone it isn't cut short. Where that can't be done (no second file may be made beside it, or replacing it would
//! change whose it is), it is written straight, as before.

use std::fs::File;
use std::io::{Error, ErrorKind, Result, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub fn write(path: &Path, content: &[u8]) -> Result<()> {
    // A link stays a link: what it leads to is replaced.
    let to = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let there = to.symlink_metadata().ok();
    if there.as_ref().is_some_and(|m| !m.is_file() || m.nlink() > 1) {
        return straight(path, content);
    }
    let Some(beside) = beside(&to) else { return Err(ErrorKind::InvalidInput.into()) };
    // (What an export that was cut off left.)
    let _ = std::fs::remove_file(&beside);
    let made = File::options().write(true).create_new(true).open(&beside);
    let mut f = match made {
        Ok(f) => f,
        Err(e) if full(&e) => return Err(e),
        Err(_) => return straight(path, content),
    };
    let done = (|| {
        if let Some(old) = &there {
            let new = f.metadata()?;
            if (new.uid(), new.gid()) != (old.uid(), old.gid()) {
                return Ok(false);
            }
            if new.mode() != old.mode() && f.set_permissions(old.permissions()).is_err() {
                return Ok(false);
            }
        }
        f.write_all(content)?;
        match f.sync_all() {
            // Some network folders don't know this.
            Err(e) if !matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::Unsupported) => return Err(e),
            _ => {}
        }
        Ok(std::fs::rename(&beside, &to).is_ok())
    })();
    if !matches!(done, Ok(true)) {
        let _ = std::fs::remove_file(&beside);
    }
    if done? { Ok(()) } else { straight(path, content) }
}

/// Over the file itself. A new one that couldn't be finished doesn't stay.
fn straight(path: &Path, content: &[u8]) -> Result<()> {
    let new = path.symlink_metadata().is_err();
    let done = std::fs::write(path, content);
    if done.is_err() && new {
        let _ = std::fs::remove_file(path);
    }
    done
}

fn beside(to: &Path) -> Option<PathBuf> {
    // (A name may be 255 bytes long.)
    let name: String = to.file_name()?.to_string_lossy().chars().take(50).collect();
    Some(to.with_file_name(format!(".{name}.unfinished-export")))
}

fn full(e: &Error) -> bool {
    matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::Permissions;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("save-as-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(d: &Path) -> Vec<String> {
        let mut l: Vec<_> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        l.sort();
        l
    }

    #[test]
    fn replaces_in_one_step_and_leaves_nothing_beside_it() {
        let d = folder("replace");
        let f = d.join("settings.json");
        assert!(write(&d.join("missing/settings.json"), b"1").is_err());
        std::fs::write(beside(&f).unwrap(), "cut off").unwrap();
        write(&f, b"a long first one").unwrap();
        std::fs::write(d.join("usual"), "").unwrap();
        let mode = |p: &Path| p.metadata().unwrap().mode();
        assert_eq!(mode(&f), mode(&d.join("usual")), "a new one gets the usual rights");
        std::fs::set_permissions(&f, Permissions::from_mode(0o600)).unwrap();
        symlink(&f, d.join("link")).unwrap();
        let before = f.metadata().unwrap().ino();
        write(&d.join("link"), b"2").unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"2");
        assert_ne!(f.metadata().unwrap().ino(), before, "replaced, not written over");
        assert_eq!(mode(&f) & 0o777, 0o600, "an existing one keeps its own");
        assert!(d.join("link").is_symlink());
        assert_eq!(names(&d), ["link", "settings.json", "usual"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn writes_straight_where_nothing_can_be_made_beside_it() {
        let d = folder("straight");
        let f = d.join("settings.json");
        std::fs::write(&f, "a long first one").unwrap();
        // (A folder in the way stands for a place that doesn't take a second file: this also holds for root.)
        let b = beside(&f).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let before = f.metadata().unwrap().ino();
        write(&f, b"2").unwrap();
        assert_eq!((std::fs::read(&f).unwrap(), f.metadata().unwrap().ino()), (b"2".to_vec(), before));
        std::fs::remove_dir(&b).unwrap();
        // One file under two names stays one file.
        std::fs::hard_link(&f, d.join("same")).unwrap();
        write(&f, b"3").unwrap();
        assert_eq!(std::fs::read(d.join("same")).unwrap(), b"3");
        // Can't be written at all: said, and nothing is left.
        std::fs::create_dir(d.join("taken")).unwrap();
        assert!(write(&d.join("taken"), b"4").is_err());
        assert_eq!(names(&d), ["same", "settings.json", "taken"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_full_disk_leaves_the_older_one_whole() {
        // (Always full; a folder can't be, so this is the straight way only.)
        assert!(full(&write(Path::new("/dev/full"), b"1").unwrap_err()));
        assert!(Path::new("/dev/full").exists());
    }
}
