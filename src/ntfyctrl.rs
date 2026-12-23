// SPDX-License-Identifier: GPL-3.0-only
//! NtfyCtrl hand-over (copied unchanged into every Ctrl app as src/ntfyctrl.rs; the original lives in
//! NtfyCtrl-Linux/client/ntfyctrl.rs).
//!
//! With NtfyCtrl installed and switched on (~/.config/ntfyctrl/handover), a Ctrl app doesn't run in
//! the background for its notifications any more: it writes what it listens to and how often it
//! checks into ~/.config/ntfyctrl/apps.d/<app id>.json, and NtfyCtrl's small service (ntfyctrld)
//! holds the ntfy streams and the timer for every app. On a push or a due check it activates the
//! app's "ntfyctrl" action (starting the app with --gapplication-service, without a window, when it
//! isn't running), and the app's own code checks and notifies exactly as before.
//!
//! Notifications then go through NtfyCtrl (`send`), with the very arguments GLib's notification
//! backend would send (same app name, icon, title, body, actions, hints), so they look the same, and a
//! tap still reaches the app even after the process that posted them has ended. Without NtfyCtrl (or
//! when its service doesn't answer), `send` is gio's own send_notification and the app works alone,
//! as it always did.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

const OBJECT_PATH: &str = "/com/vknxworks/NtfyCtrl";
const INTERFACE: &str = "com.vknxworks.NtfyCtrl1";

/// A test instance (app id …Test) talks to NtfyCtrl's test instance only.
fn test_mode() -> bool {
    if !cfg!(feature = "testhooks") {
        return false;
    }
    crate::app_id().ends_with(".Test")
}

fn bus_name() -> &'static str {
    if test_mode() { "com.vknxworks.NtfyCtrl.Test.Daemon" } else { "com.vknxworks.NtfyCtrl.Daemon" }
}

fn config_dir() -> std::path::PathBuf {
    glib::user_config_dir().join("ntfyctrl")
}

/// ntfyctrld is installed next to this app, in ~/.local/bin or system-wide.
fn daemon_installed() -> bool {
    let mut dirs: Vec<std::path::PathBuf> = vec![];
    if let Some(d) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        dirs.push(d);
    }
    dirs.push(glib::home_dir().join(".local/bin"));
    dirs.push("/usr/local/bin".into());
    dirs.push("/usr/bin".into());
    dirs.iter().any(|d| d.join("ntfyctrld").is_file())
}

/// NtfyCtrl's service runs now, or starts at login (its systemd user service is enabled).
fn service_expected() -> bool {
    let units = glib::user_config_dir().join("systemd/user");
    let enabled = ["graphical-session.target.wants", "default.target.wants"].iter().any(|w| units.join(w).join("ntfyctrl.service").exists());
    enabled || service_running()
}

thread_local! {
    static IN_USE: std::cell::Cell<Option<(bool, i64)>> = const { std::cell::Cell::new(None) };
}

/// NtfyCtrl takes over this app's background notifications: switched on, installed, and its service
/// running or enabled. Stop or disable the service and each app works alone again. (Remembered for
/// five seconds.)
pub fn in_use() -> bool {
    let now = glib::monotonic_time();
    if let Some((v, at)) = IN_USE.with(|c| c.get()) {
        if now - at < 5_000_000 {
            return v;
        }
    }
    let v = config_dir().join("handover").exists() && daemon_installed() && service_expected();
    IN_USE.with(|c| c.set(Some((v, now))));
    v
}

/// Started by NtfyCtrl (or D-Bus) without a window: `app --gapplication-service`.
pub fn service_mode() -> bool {
    std::env::args().nth(1).as_deref() == Some("--gapplication-service")
}

// ---------------------------------------------------------------- registration

/// What the app hands over.
pub struct Registration {
    /// Display name ("ArrCtrl").
    pub name: &'static str,
    /// The app's notifications are on at all.
    pub enabled: bool,
    /// (server, topic): "https://ntfy.sh", "upAbC123…"
    pub topics: Vec<(String, String)>,
    /// Background checks every so many minutes (0: none).
    pub check_every_min: u32,
    /// The first check this long after login (0: at the first interval).
    pub first_check_after_s: u32,
    /// A push wakes the app at most once in this many seconds (0: every push), as its own stream did.
    pub push_min_gap_s: u32,
    /// More checks with times of their own, woken as `Trigger::CheckKind(kind)`.
    pub extra_checks: Vec<Extra>,
    /// The app still has to run in the background for something else (NtfyCtrl starts it at
    /// login with `background_args`).
    pub resident: bool,
    pub background_args: Vec<String>,
    /// (id, label, on) of the app's notification categories, shown in NtfyCtrl.
    pub categories: Vec<(String, String, bool)>,
    /// The detailed action that opens the app's notification settings ("app.open::notifications").
    pub settings_action: String,
}

/// Another check with a time of its own: every `every_min` minutes, or (with `every_min` 0) once a
/// day at `daily_at_min` minutes after local midnight; the first `first_after_s` seconds after login.
pub struct Extra {
    pub kind: String,
    pub every_min: u32,
    pub first_after_s: u32,
    pub daily_at_min: Option<u32>,
}

fn reg_file(app_id: &str) -> std::path::PathBuf {
    config_dir().join("apps.d").join(format!("{app_id}.json"))
}

/// "https://ntfy.sh/" → "https://ntfy.sh"
fn norm_server(s: &str) -> String {
    let s = s.trim().trim_end_matches('/');
    if s.starts_with("http://") || s.starts_with("https://") { s.to_string() } else { format!("https://{s}") }
}

/// Splits a push address ("https://ntfy.sh/mytopic") into server and topic.
pub fn split_endpoint(endpoint: &str) -> Option<(String, String)> {
    let e = endpoint.trim().trim_end_matches('/');
    let (scheme, rest) = e.split_once("://")?;
    let (host, path) = rest.split_once('/')?;
    let topic = path.rsplit('/').next()?.to_string();
    let base = path.rsplit_once('/').map(|(b, _)| format!("/{b}")).unwrap_or_default();
    let ok = !topic.is_empty() && topic.len() <= 64 && topic.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    ok.then(|| (format!("{scheme}://{host}{base}"), topic))
}

/// A test instance hands NtfyCtrl its own folders and test switch, so it is started the same way.
fn test_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if !test_mode() {
        return env;
    }
    for (k, v) in std::env::vars() {
        let keep = k.ends_with("_TEST") || k.starts_with("XDG_") && k.ends_with("_HOME") || k == "HOME" || k == "LANG" || k == "LANGUAGE" || k.ends_with("_THEME") || k.ends_with("_LOG");
        if keep && k != "NTFYCTRL_TEST" {
            env.insert(k, v);
        }
    }
    env
}

/// This program's path for the registration. While a new version is being installed over a running
/// one, Linux reports the old file as "… (deleted)": then the installed copy in ~/.local/bin is the
/// one NtfyCtrl should start.
fn stable_exe() -> String {
    let own = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let own = own.trim_end_matches(" (deleted)").to_string();
    let path = std::path::Path::new(&own);
    if !own.is_empty() && path.is_file() {
        return own;
    }
    match path.file_name() {
        Some(name) => {
            let installed = glib::home_dir().join(".local/bin").join(name);
            if installed.is_file() { installed.display().to_string() } else { own }
        }
        None => own,
    }
}

/// Writes (or, with nothing to hand over, removes) this app's registration and tells NtfyCtrl.
pub fn register(r: &Registration) {
    let app_id = crate::app_id();
    let path = reg_file(app_id);
    if !r.enabled || (r.topics.is_empty() && r.check_every_min == 0 && r.extra_checks.is_empty() && !r.resident) {
        unregister();
        return;
    }
    let exec = stable_exe();
    let subs: Vec<serde_json::Value> = r.topics.iter().map(|(s, t)| serde_json::json!({ "server": norm_server(s), "topic": t })).collect();
    let extra: Vec<serde_json::Value> = r.extra_checks.iter().map(|x| serde_json::json!({ "kind": x.kind, "every_min": x.every_min, "first_check_after_s": x.first_after_s, "daily_at_min": x.daily_at_min })).collect();
    let cats: Vec<serde_json::Value> = r.categories.iter().map(|(id, l, on)| serde_json::json!({ "id": id, "label": l, "on": on })).collect();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let v = serde_json::json!({
        "version": 1,
        "app_id": app_id,
        "name": r.name,
        "exec": exec,
        "env": test_env(),
        "enabled": true,
        "subscriptions": subs,
        "check_every_min": r.check_every_min,
        "first_check_after_s": r.first_check_after_s,
        "push_min_gap_s": r.push_min_gap_s,
        "extra_checks": extra,
        "resident": r.resident,
        "background_args": r.background_args,
        "categories": cats,
        "settings_action": r.settings_action,
        "updated": now,
    });
    // Unchanged apart from the time: leave the file alone (no reload, no reconnect).
    let same = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).is_some_and(|mut old| {
        if let Some(o) = old.as_object_mut() {
            o.insert("updated".into(), serde_json::json!(now));
        }
        old == v
    });
    if same {
        return;
    }
    let bytes = serde_json::to_vec_pretty(&v).unwrap_or_default();
    if write_private(&path, &bytes).is_ok() {
        reload();
    }
}

pub fn unregister() {
    if std::fs::remove_file(reg_file(crate::app_id())).is_ok() {
        reload();
    }
}

fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(d) = path.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(d)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
    }
    std::fs::rename(&tmp, path)
}

/// Asks the service to read apps.d again (it also notices by itself).
fn reload() {
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else { return };
    conn.call(Some(bus_name()), OBJECT_PATH, INTERFACE, "Reload", None, None, gio::DBusCallFlags::NO_AUTO_START, 2000, gio::Cancellable::NONE, |_| {});
}

/// Runs the app's background check now through NtfyCtrl (Check now while handed over).
pub fn check_now() {
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else { return };
    conn.call(Some(bus_name()), OBJECT_PATH, INTERFACE, "CheckNow", Some(&(crate::app_id(),).to_variant()), None, gio::DBusCallFlags::NO_AUTO_START, 5000, gio::Cancellable::NONE, |_| {});
}

/// Whether NtfyCtrl's service is running now (for the app's settings screen).
pub fn service_running() -> bool {
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else { return false };
    conn.call_sync(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", Some(&(bus_name(),).to_variant()), None, gio::DBusCallFlags::NONE, 1000, gio::Cancellable::NONE)
        .ok()
        .and_then(|v| v.child_value(0).get::<bool>())
        .unwrap_or(false)
}

/// The state of NtfyCtrl's stream for one of the app's topics: "connected", "connecting", "waiting"
/// or "failed"; None when the service isn't running or doesn't have the topic (yet).
pub fn stream_state(server: &str, topic: &str) -> Option<String> {
    let conn = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let v = conn.call_sync(Some(bus_name()), OBJECT_PATH, INTERFACE, "Status", None, Some(glib::VariantTy::new("(s)").expect("type")), gio::DBusCallFlags::NO_AUTO_START, 1000, gio::Cancellable::NONE).ok()?;
    let json: serde_json::Value = serde_json::from_str(v.child_value(0).str()?).ok()?;
    let server = norm_server(server);
    json.get("streams")?.as_array()?.iter().find(|s| s.get("server").and_then(|x| x.as_str()) == Some(server.as_str()) && s.get("topics").and_then(|t| t.as_array()).is_some_and(|t| t.iter().any(|x| x.as_str() == Some(topic)))).and_then(|s| s.get("state")?.as_str().map(str::to_string))
}

// ---------------------------------------------------------------- the wake-up

/// What NtfyCtrl woke the app for.
#[derive(Clone, Debug)]
pub enum Trigger {
    /// A message on one of the app's topics: its "message" field as sent, `text` (the same, or
    /// decoded when ntfy sent it base64-encoded), its title, and the whole ntfy message (JSON).
    Push { topic: String, message: String, text: String, title: String, raw: String },
    /// The app's background check fell due.
    Check,
    /// One of the registration's `extra_checks` fell due.
    CheckKind(String),
}

pub fn parse_trigger(s: &str) -> Option<Trigger> {
    let v: serde_json::Value = serde_json::from_str(s).ok()?;
    match v.get("trigger")?.as_str()? {
        "check" => match v.get("kind").and_then(|k| k.as_str()) {
            Some(k) if !k.is_empty() => Some(Trigger::CheckKind(k.to_string())),
            _ => Some(Trigger::Check),
        },
        "push" => {
            let m = v.get("message").cloned().unwrap_or_default();
            let g = |k: &str| m.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
            let message = g("message");
            let text = if g("encoding") == "base64" { String::from_utf8_lossy(&glib::base64_decode(message.trim())).to_string() } else { message.clone() };
            Some(Trigger::Push { topic: g("topic"), message, text, title: g("title"), raw: m.to_string() })
        }
        _ => None,
    }
}

/// Keeps the app running while it works on a wake-up: `finish` (or dropping it) lets it go; after
/// two minutes it is let go anyway.
pub struct Work(std::rc::Rc<RefCell<Option<gio::ApplicationHoldGuard>>>);

impl Work {
    pub fn finish(self) {
        self.0.borrow_mut().take();
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.0.borrow_mut().take();
    }
}

/// Adds the "ntfyctrl" action NtfyCtrl activates. `f` gets the trigger and a `Work` to finish when
/// the check is done; a process started only for this (service mode) ends ten seconds later. A daily
/// check never reaches `f` before its time.
pub fn install_action(app: &impl IsA<gio::Application>, f: impl Fn(Trigger, Work) + 'static) {
    let app = app.upcast_ref::<gio::Application>().clone();
    if service_mode() {
        // Pushes that follow each other closely land in the same process.
        app.set_inactivity_timeout(10_000);
    }
    let action = gio::SimpleAction::new("ntfyctrl", Some(glib::VariantTy::STRING));
    let (a, f) = (app.clone(), std::rc::Rc::new(f));
    action.connect_activate(move |_, v| {
        let Some(t) = v.and_then(|v| v.str()).and_then(parse_trigger) else { return };
        let work = {
            let a = a.clone();
            move || {
                let held = std::rc::Rc::new(RefCell::new(Some(a.hold())));
                let h2 = held.clone();
                glib::timeout_add_seconds_local_once(120, move || {
                    h2.borrow_mut().take();
                });
                Work(held)
            }
        };
        match &t {
            Trigger::CheckKind(kind) if early(kind) > 0 => {
                let (f, hold) = (f.clone(), a.hold());
                glib::spawn_future_local(async move {
                    let _hold = hold;
                    let Trigger::CheckKind(kind) = &t else { return };
                    // In short steps: the phone may sleep, or its clock may be set, in between.
                    loop {
                        match early(kind) {
                            0 => break,
                            s => glib::timeout_future_seconds(s.min(10)).await,
                        }
                    }
                    f(t, work());
                });
            }
            _ => f(t, work()),
        }
    });
    app.add_action(&action);
}

/// NtfyCtrl 1.0.9 and older could wake an app for a daily check up to a minute before its time, and
/// then only came back the next day.
const EARLY_S: i64 = 150;

/// How many seconds before its time the daily check `kind` has come (0: it is its time, or later).
fn early(kind: &str) -> u32 {
    let at_min = std::fs::read(reg_file(crate::app_id())).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|v| {
        let x = v.get("extra_checks")?.as_array()?.iter().find(|x| x.get("kind").and_then(|k| k.as_str()) == Some(kind))?;
        (x.get("every_min").and_then(|e| e.as_u64()).unwrap_or(0) == 0).then(|| x.get("daily_at_min")?.as_i64())?
    });
    let Some(at_min) = at_min else { return 0 };
    let Ok(now) = glib::DateTime::now_local() else { return 0 };
    seconds_early((now.hour() * 3600 + now.minute() * 60 + now.second()) as i64, at_min)
}

fn seconds_early(now_s: i64, at_min: i64) -> u32 {
    // Across midnight too: 00:00's check at 23:59:30.
    let left = (at_min * 60 - now_s).rem_euclid(86_400);
    if (1..=EARLY_S).contains(&left) { left as u32 } else { 0 }
}

// ---------------------------------------------------------------- notifications

/// A notification, built like a gio::Notification (same methods), sent with `send`.
#[derive(Clone)]
pub struct Note {
    title: String,
    body: Option<String>,
    priority: gio::NotificationPriority,
    icon: Option<gio::Icon>,
    category: Option<String>,
    default: Option<(String, Option<glib::Variant>)>,
    buttons: Vec<(String, String, Option<glib::Variant>)>,
}

impl Note {
    pub fn new(title: &str) -> Self {
        Note { title: title.to_string(), body: None, priority: gio::NotificationPriority::Normal, icon: None, category: None, default: None, buttons: vec![] }
    }
    pub fn set_title(&mut self, title: &str) {
        self.title = title.to_string();
    }
    pub fn set_body(&mut self, body: Option<&str>) {
        self.body = body.map(str::to_string);
    }
    pub fn set_priority(&mut self, p: gio::NotificationPriority) {
        self.priority = p;
    }
    pub fn set_icon(&mut self, icon: &impl IsA<gio::Icon>) {
        self.icon = Some(icon.clone().upcast());
    }
    pub fn set_category(&mut self, c: Option<&str>) {
        self.category = c.map(str::to_string);
    }
    pub fn set_default_action(&mut self, detailed: &str) {
        if let Ok((a, t)) = gio::Action::parse_detailed_name(detailed) {
            self.default = Some((a.to_string(), t));
        }
    }
    pub fn set_default_action_and_target_value(&mut self, action: &str, target: Option<&glib::Variant>) {
        self.default = Some((action.to_string(), target.cloned()));
    }
    pub fn add_button(&mut self, label: &str, detailed: &str) {
        if let Ok((a, t)) = gio::Action::parse_detailed_name(detailed) {
            self.buttons.push((label.to_string(), a.to_string(), t));
        }
    }
    pub fn add_button_with_target_value(&mut self, label: &str, action: &str, target: Option<&glib::Variant>) {
        self.buttons.push((label.to_string(), action.to_string(), target.cloned()));
    }

    /// The same notification as gio's own.
    pub fn to_gio(&self) -> gio::Notification {
        let n = gio::Notification::new(&self.title);
        if let Some(b) = &self.body {
            n.set_body(Some(b));
        }
        n.set_priority(self.priority);
        if let Some(i) = &self.icon {
            n.set_icon(i);
        }
        if let Some(c) = &self.category {
            set_category(&n, c);
        }
        if let Some((a, t)) = &self.default {
            n.set_default_action_and_target_value(a, t.as_ref());
        }
        for (l, a, t) in &self.buttons {
            n.add_button_with_target_value(l, a, t.as_ref());
        }
        n
    }

    /// The arguments of NtfyCtrl's Notify: what GLib's org.freedesktop.Notifications backend
    /// (gfdonotificationbackend.c, call_notify) would send for this notification.
    fn to_ntfyctrl(&self, app: &gio::Application, tag: &str) -> glib::Variant {
        let app_id = app.application_id().map(|s| s.to_string()).unwrap_or_default();
        let mut actions: Vec<String> = vec![];
        if self.default.is_some() {
            actions.push("default".into());
            actions.push(String::new());
        }
        let mut buttons: Vec<(String, Vec<glib::Variant>)> = vec![];
        for (label, action, target) in &self.buttons {
            let mut detailed = gio::Action::print_detailed_name(action, target.as_ref()).to_string();
            if detailed == "default" {
                detailed = gio::dbus_generate_guid().to_string();
            }
            actions.push(detailed);
            actions.push(label.clone());
            buttons.push((action.clone(), target.iter().cloned().collect()));
        }
        let urgency: u8 = match self.priority {
            gio::NotificationPriority::Low => 0,
            gio::NotificationPriority::Urgent => 2,
            _ => 1,
        };
        let mut hints: Vec<(String, glib::Variant)> = vec![("desktop-entry".into(), app_id.to_variant()), ("urgency".into(), urgency.to_variant())];
        if let Some(c) = &self.category {
            hints.push(("category".into(), c.to_variant()));
        }
        if let Some(icon) = &self.icon {
            if let Some(fi) = icon.downcast_ref::<gio::FileIcon>() {
                if let Some(p) = fi.file().path() {
                    hints.push(("image-path".into(), p.display().to_string().to_variant()));
                }
            } else if let Some(ti) = icon.downcast_ref::<gio::ThemedIcon>() {
                if let Some(n) = ti.names().first() {
                    hints.push(("image-path".into(), n.to_string().to_variant()));
                }
            }
        }
        let app_name = glib::application_name().map(|s| s.to_string()).unwrap_or_default();
        let (default_action, default_target): (String, Vec<glib::Variant>) = match &self.default {
            Some((a, t)) => (a.clone(), t.iter().cloned().collect()),
            None => (String::new(), vec![]),
        };
        let hints_v = glib::Variant::array_from_iter_with_type(glib::VariantTy::new("(sv)").expect("type"), hints.iter().map(|(k, v)| glib::Variant::tuple_from_iter([k.to_variant(), glib::Variant::from_variant(v)])));
        let av = |l: &[glib::Variant]| glib::Variant::array_from_iter_with_type(glib::VariantTy::VARIANT, l.iter().map(glib::Variant::from_variant));
        let buttons_v = glib::Variant::array_from_iter_with_type(glib::VariantTy::new("(sav)").expect("type"), buttons.iter().map(|(a, t)| glib::Variant::tuple_from_iter([a.to_variant(), av(t)])));
        glib::Variant::tuple_from_iter([
            app_id.to_variant(),
            tag.to_variant(),
            app_name.to_variant(),
            self.title.to_variant(),
            self.body.clone().unwrap_or_default().to_variant(),
            actions.to_variant(),
            hints_v,
            default_action.to_variant(),
            av(&default_target),
            buttons_v,
        ])
    }
}

/// g_notification_set_category (GLib 2.70), called directly: not every app's gio bindings enable it.
fn set_category(n: &gio::Notification, category: &str) {
    use glib::translate::ToGlibPtr;
    unsafe extern "C" {
        fn g_notification_set_category(n: *mut gio::ffi::GNotification, category: *const std::ffi::c_char);
    }
    let c = std::ffi::CString::new(category).unwrap_or_default();
    // SAFETY: a valid GNotification and a NUL-terminated string that outlives the call (GLib copies it).
    unsafe { g_notification_set_category(n.to_glib_none().0, c.as_ptr()) }
}

/// Like `app.send_notification(id, n)`: through NtfyCtrl while it is in use, else gio's own.
/// GLib gives a notification without an id a fresh one; so does this.
pub fn send(app: &impl IsA<gio::Application>, id: Option<&str>, n: &Note) {
    let app = app.upcast_ref::<gio::Application>().clone();
    if !in_use() {
        app.send_notification(id, &n.to_gio());
        return;
    }
    let tag = id.map(str::to_string).unwrap_or_else(|| format!("unnamed-{}", glib::random_int()));
    let params = n.to_ntfyctrl(&app, &tag);
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        app.send_notification(id, &n.to_gio());
        return;
    };
    // Kept running until NtfyCtrl has it (a woken app may be about to end).
    let hold = app.hold();
    let fallback = n.clone();
    let id = id.map(str::to_string);
    conn.call(Some(bus_name()), OBJECT_PATH, INTERFACE, "Notify", Some(&params), Some(glib::VariantTy::new("(u)").expect("type")), gio::DBusCallFlags::NO_AUTO_START, 5000, gio::Cancellable::NONE, move |r| {
        if r.is_err() {
            // NtfyCtrl's service isn't answering: show it ourselves rather than lose it.
            app.send_notification(id.as_deref(), &fallback.to_gio());
        }
        drop(hold);
    });
}

/// Like `app.withdraw_notification(id)`, for notifications sent either way.
pub fn withdraw(app: &impl IsA<gio::Application>, id: &str) {
    let app = app.upcast_ref::<gio::Application>();
    app.withdraw_notification(id);
    if !in_use() {
        return;
    }
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else { return };
    let hold = app.hold();
    conn.call(Some(bus_name()), OBJECT_PATH, INTERFACE, "Withdraw", Some(&(app.application_id().map(|s| s.to_string()).unwrap_or_default(), id).to_variant()), None, gio::DBusCallFlags::NO_AUTO_START, 5000, gio::Cancellable::NONE, move |_| drop(hold));
}

/// `withdraw`, waiting for NtfyCtrl's answer: for an app on its way out (shutdown).
pub fn withdraw_now(app: &impl IsA<gio::Application>, id: &str) {
    let app = app.upcast_ref::<gio::Application>();
    app.withdraw_notification(id);
    if !in_use() {
        return;
    }
    let Ok(conn) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else { return };
    let _ = conn.call_sync(Some(bus_name()), OBJECT_PATH, INTERFACE, "Withdraw", Some(&(app.application_id().map(|s| s.to_string()).unwrap_or_default(), id).to_variant()), None, gio::DBusCallFlags::NO_AUTO_START, 2000, gio::Cancellable::NONE);
}

#[cfg(test)]
mod tests {
    use super::seconds_early;

    #[test]
    fn a_daily_check_waits_for_its_time() {
        let s = |h: i64, m: i64, s: i64| h * 3600 + m * 60 + s;
        assert_eq!(seconds_early(s(18, 59, 10), 19 * 60), 50);
        assert_eq!(seconds_early(s(18, 59, 59), 19 * 60), 1);
        assert_eq!(seconds_early(s(19, 0, 0), 19 * 60), 0);
        assert_eq!(seconds_early(s(19, 0, 1), 19 * 60), 0);
        assert_eq!(seconds_early(s(23, 59, 30), 0), 30);
        // Long before (just after login): at once, the app decides.
        assert_eq!(seconds_early(s(12, 0, 0), 19 * 60), 0);
    }
}
