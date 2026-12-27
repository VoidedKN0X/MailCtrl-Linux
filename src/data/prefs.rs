// SPDX-License-Identifier: GPL-3.0-only
//! The app's settings (AppSettings.kt): a JSON file in ~/.config/mailctrl.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::intact::{self, State};
use super::lock;

/// Lock again after this many seconds away; -1 only when the app restarts.
pub const LOCK_TIMEOUTS: [i64; 6] = [0, 60, 300, 900, 3600, -1];
/// Minutes between background checks; 0 = only when ntfy wakes MailCtrl.
pub const INTERVALS: [u32; 5] = [15, 30, 60, 180, 0];
/// How long a key passphrase is remembered, in seconds; 0 = not at all, -1 = until MailCtrl locks or closes.
pub const PASSPHRASE_TIMES: [i64; 6] = [0, 60, 300, 900, 3600, -1];
/// Undo send: seconds a message waits; 0 = off.
pub const UNDO_TIMES: [u32; 5] = [0, 5, 10, 20, 30];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotificationContent {
    #[serde(rename = "SENDER_AND_SUBJECT")]
    SenderAndSubject,
    #[serde(rename = "SENDER_ONLY")]
    SenderOnly,
    #[serde(rename = "NOTHING")]
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RemoteContent {
    /// Blocked; a button loads them for one message.
    #[default]
    #[serde(rename = "ASK")]
    Ask,
    /// Loaded straight away (senders can see that you opened their mail).
    #[serde(rename = "ALWAYS")]
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SwipeAction {
    #[serde(rename = "NONE")]
    None,
    #[serde(rename = "ARCHIVE")]
    Archive,
    #[serde(rename = "DELETE")]
    Delete,
    #[serde(rename = "READ")]
    Read,
    #[serde(rename = "FLAG")]
    Flag,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    // Appearance
    /// "system", "light", "dark" or "black".
    pub theme: String,
    /// "Colour from wallpaper" (on by default since Ctrl Island): the tones come from the phone's accent
    /// colour instead of MailCtrl's indigo. A new key, so the old switch (off by default before) doesn't
    /// carry over, as on Android.
    pub wallpaper_colour: bool,
    pub reduce_transparency: bool,
    // Privacy and security
    /// The app lock's switch as versions before 1.0.27 kept it; lock.json has it now. Still written, for such a
    /// version that is installed again.
    pub app_lock: Option<bool>,
    pub app_lock_fingerprint: bool,
    /// The fingers that were enrolled then (fprint.rs). None: turned on by a version that didn't look.
    pub app_lock_fingers: Option<String>,
    pub lock_timeout: i64,
    /// Kept for settings files from Android; Phosh can't hide windows from screenshots or the app switcher.
    pub hide_screenshots: bool,
    pub hide_recents: bool,
    // Notifications
    pub notify_enabled: bool,
    /// "Run in the background": MailCtrl keeps running after its window closes and starts at login
    /// (notifications, sending later, snoozed messages). Off: nothing runs while it's closed.
    pub run_in_background: bool,
    pub notify_interval: u32,
    /// What notifications show, as you chose it; None when you never picked one.
    pub notification_content: Option<NotificationContent>,
    /// Wake-ups through ntfy.
    pub push_enabled: bool,
    /// The ntfy server MailCtrl subscribes to (e.g. https://ntfy.sh).
    pub ntfy_server: String,
    /// The secret topic of MailCtrl's push address.
    pub ntfy_topic: String,
    /// A connection to each inbox stays open (IMAP IDLE).
    pub idle: bool,
    // Reading
    pub remote_content: RemoteContent,
    pub mark_read_on_open: bool,
    pub keep_messages: bool,
    pub dark_messages: bool,
    // Lists
    pub unified_inbox: bool,
    pub swipe_right: SwipeAction,
    pub swipe_left: SwipeAction,
    pub confirm_delete: bool,
    pub conversations: bool,
    // Writing
    /// The account new messages are written from (id), or empty for the first one.
    pub default_account: String,
    pub suggest_recipients: bool,
    /// Suggestions from the phone's address book too (asked for: MailCtrl leaves it alone otherwise).
    pub suggest_contacts: bool,
    pub undo_send: u32,
    // OpenPGP
    pub pgp_passphrase: i64,
    pub wkd_lookup: bool,
    pub encrypt_subject: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            wallpaper_colour: true,
            reduce_transparency: false,
            app_lock: None,
            app_lock_fingerprint: false,
            app_lock_fingers: None,
            lock_timeout: 0,
            hide_screenshots: false,
            hide_recents: false,
            notify_enabled: true,
            run_in_background: true,
            notify_interval: 15,
            notification_content: None,
            push_enabled: false,
            // No server until you enter one: nothing is sent to someone else's service unasked.
            ntfy_server: String::new(),
            ntfy_topic: String::new(),
            idle: false,
            remote_content: RemoteContent::Ask,
            mark_read_on_open: true,
            keep_messages: true,
            dark_messages: true,
            unified_inbox: true,
            swipe_right: SwipeAction::Read,
            swipe_left: SwipeAction::Archive,
            confirm_delete: false,
            conversations: true,
            default_account: String::new(),
            suggest_recipients: true,
            suggest_contacts: false,
            undo_send: 0,
            pgp_passphrase: 300,
            wkd_lookup: true,
            encrypt_subject: true,
        }
    }
}

impl Prefs {
    /// The notification content in effect: your own choice, or the default for the app lock's state.
    pub fn notification_content_for(&self, lock_on: bool) -> NotificationContent {
        self.notification_content.unwrap_or(if lock_on { NotificationContent::Nothing } else { NotificationContent::SenderAndSubject })
    }
}

/// What stands in for each setting that couldn't be read: hides, asks first, and does nothing by itself. How new mail
/// is looked for isn't in it.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct Careful(Prefs);

impl Default for Careful {
    fn default() -> Self {
        Careful(Prefs {
            lock_timeout: 0,
            hide_screenshots: true,
            hide_recents: true,
            notification_content: Some(NotificationContent::Nothing),
            remote_content: RemoteContent::Ask,
            mark_read_on_open: false,
            // (The copies that are there stay, see store::start.)
            keep_messages: false,
            swipe_right: SwipeAction::None,
            swipe_left: SwipeAction::None,
            confirm_delete: true,
            suggest_recipients: false,
            suggest_contacts: false,
            undo_send: 10,
            pgp_passphrase: 0,
            wkd_lookup: false,
            encrypt_subject: true,
            ..Prefs::default()
        })
    }
}

pub fn path() -> PathBuf {
    super::config_dir().join("settings.json")
}

thread_local! {
    static CACHE: std::cell::RefCell<Option<(std::time::SystemTime, Prefs, State)>> = const { std::cell::RefCell::new(None) };
}

pub fn load() -> Prefs {
    read().0
}

/// The settings are there but can't be read or written in this run: [load] gives the careful ones, and what your own
/// started or stopped stays as it is.
pub fn unreadable() -> bool {
    read().1 == State::Untouchable
}

fn read() -> (Prefs, State) {
    let p = path();
    let modified = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
    if let Some(m) = modified {
        if let Some(c) = CACHE.with(|c| c.borrow().as_ref().filter(|(t, _, _)| *t == m).map(|(_, v, s)| (v.clone(), *s))) {
            return c;
        }
    }
    let (mut v, state) = read_in(&p);
    if !LOCK_TIMEOUTS.contains(&v.lock_timeout) {
        v.lock_timeout = 0;
    }
    if !INTERVALS.contains(&v.notify_interval) {
        v.notify_interval = 15;
    }
    if !PASSPHRASE_TIMES.contains(&v.pgp_passphrase) {
        v.pgp_passphrase = 300;
    }
    v.undo_send = v.undo_send.min(60);
    if let Some(m) = modified {
        CACHE.with(|c| c.replace(Some((m, v.clone(), state))));
    }
    (v, state)
}

fn read_in(path: &std::path::Path) -> (Prefs, State) {
    let (Careful(p), state) = intact::load_checked(path);
    (if state == State::Missing { Prefs::default() } else { p }, state)
}

/// The app lock's switch as versions before 1.0.27 kept it here, and how the settings were found.
pub fn lock_switch() -> (bool, State) {
    switch_in(&path())
}

pub(super) fn switch_in(path: &std::path::Path) -> (bool, State) {
    let (p, state) = read_in(path);
    match p.app_lock {
        Some(on) => (on, state),
        None => (false, if state.suspect() { state } else { State::Missing }),
    }
}

/// Settings that could only partly be read are written again (the file as it was is kept, intact.rs).
pub fn repair() {
    if read().1 == State::Damaged {
        save(&load());
    }
}

/// False: they are as they were (it's said by itself).
pub fn save(p: &Prefs) -> bool {
    // While it isn't known whether the lock is on, the switch can't be written either.
    if lock::asking() {
        return false;
    }
    let p = Prefs { app_lock: Some(lock::enabled()), ..p.clone() };
    let ok = serde_json::to_vec_pretty(&p).is_ok_and(|j| intact::write(&path(), &j).is_ok());
    CACHE.with(|c| c.replace(None));
    if !ok {
        crate::events::emit(crate::events::Event::NotSaved);
    }
    ok
}

/// The settings after it: as they were when they can't be saved.
pub fn update(f: impl FnOnce(&mut Prefs)) -> Prefs {
    let mut p = load();
    f(&mut p);
    if !save(&p) {
        p = load();
    }
    crate::bg::settings_changed();
    p
}

/// Runs MailCtrl at login with --background while notifications or waiting messages need it.
pub fn set_autostart(on: bool) {
    let dir = gtk::glib::user_config_dir().join("autostart");
    let file = dir.join("com.vknxworks.MailCtrl.Background.desktop");
    if !on {
        let _ = std::fs::remove_file(file);
        return;
    }
    let exe = installed_exe();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(
        file,
        format!("[Desktop Entry]\nType=Application\nName=MailCtrl (new mail)\nComment=Checks your inboxes for new mail and sends messages you scheduled\nExec={exe} --background\nIcon=com.vknxworks.MailCtrl\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n"),
    );
}


/// The path to start this app by (autostart entries, NtfyCtrl): the running binary's, without the
/// " (deleted)" Linux adds to /proc/self/exe while an update replaces the file; if that file is gone,
/// the installed one in ~/.local/bin, or just the program's name.
pub fn installed_exe() -> String {
    let exe = std::env::current_exe().ok().map(|p| p.display().to_string()).unwrap_or_default();
    let exe = exe.strip_suffix(" (deleted)").unwrap_or(&exe).to_string();
    let name = std::path::Path::new(&exe).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let local = gtk::glib::home_dir().join(".local/bin").join(&name);
    if !exe.is_empty() && std::path::Path::new(&exe).is_file() {
        exe
    } else if !name.is_empty() && local.is_file() {
        local.display().to_string()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_cannot_be_read_is_careful() {
        let d = std::env::temp_dir().join(format!("mailctrl-prefs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("settings.json");
        let look = |json: &str| {
            let _ = std::fs::remove_file(&p);
            intact::forget(&d);
            std::fs::write(&p, json).unwrap();
            (read_in(&p), switch_in(&p))
        };
        // None there: the standard ones, and nothing said about a lock.
        assert!(read_in(&p).0.keep_messages && switch_in(&p) == (false, State::Missing));
        // Good ones of an earlier version, with settings it didn't have yet.
        let ((v, s), switch) = look(r#"{"app_lock":true,"confirm_delete":false}"#);
        assert!(s == State::Good && switch == (true, State::Good) && v.keep_messages && v.swipe_left == SwipeAction::Archive && v.notification_content.is_none());
        assert_eq!(look(r#"{"theme":"dark"}"#).1, (false, State::Missing), "good, but no switch in it");
        // One bad field costs itself only; for it the careful value counts.
        let ((v, s), switch) = look(r#"{"app_lock":true,"theme":"dark","swipe_left":7,"undo_send":5,"wkd_lookup":true}"#);
        assert_eq!((s, switch, v.theme.as_str(), v.undo_send, v.wkd_lookup, v.swipe_left), (State::Damaged, (true, State::Damaged), "dark", 5, true, SwipeAction::None));
        assert!(!intact::complete(&p), "the file as it was is kept");
        for bad in ["", "{\"app_lock\":fal"] {
            let ((v, s), switch) = look(bad);
            assert_eq!((s, switch), (State::Damaged, (false, State::Damaged)));
            assert_eq!((v.notification_content, v.remote_content, v.swipe_left, v.swipe_right), (Some(NotificationContent::Nothing), RemoteContent::Ask, SwipeAction::None, SwipeAction::None));
            assert!(v.confirm_delete && v.hide_recents && v.hide_screenshots && v.encrypt_subject);
            assert!(!(v.keep_messages || v.mark_read_on_open || v.suggest_recipients || v.suggest_contacts || v.wkd_lookup));
            assert_eq!((v.pgp_passphrase, v.undo_send, v.lock_timeout), (0, 10, 0));
            assert_eq!(std::fs::read_to_string(&p).unwrap(), bad, "looking changes nothing");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
