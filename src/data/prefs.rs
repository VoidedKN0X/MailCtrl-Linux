// SPDX-License-Identifier: GPL-3.0-only
//! The app's settings (AppSettings.kt): a JSON file in ~/.config/mailctrl.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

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
    pub app_lock: bool,
    pub app_lock_fingerprint: bool,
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
            app_lock: false,
            app_lock_fingerprint: false,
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

fn path() -> PathBuf {
    super::config_dir().join("settings.json")
}

thread_local! {
    static CACHE: std::cell::RefCell<Option<(std::time::SystemTime, Prefs)>> = const { std::cell::RefCell::new(None) };
}

pub fn load() -> Prefs {
    let p = path();
    let modified = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
    if let Some(m) = modified {
        if let Some(c) = CACHE.with(|c| c.borrow().as_ref().filter(|(t, _)| *t == m).map(|(_, v)| v.clone())) {
            return c;
        }
    }
    let mut v: Prefs = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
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
        CACHE.with(|c| c.replace(Some((m, v.clone()))));
    }
    v
}

pub fn save(p: &Prefs) {
    let path = path();
    if let Ok(j) = serde_json::to_vec_pretty(p) {
        let _ = super::secret::write_atomic(&path, &j);
    }
    CACHE.with(|c| c.replace(None));
}

pub fn update(f: impl FnOnce(&mut Prefs)) -> Prefs {
    let mut p = load();
    f(&mut p);
    save(&p);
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
