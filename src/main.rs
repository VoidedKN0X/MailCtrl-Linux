// SPDX-License-Identifier: GPL-3.0-only
//! MailCtrl for Linux phones: your email over IMAP and SMTP, private and Google-free, on GTK4/libadwaita.

// (zbus 6.12 nests its types deeper than the compiler follows by default.)
#![recursion_limit = "256"]

/// A test or debug hook from the environment (`<APP>_TAB`, …): only in builds with the
/// `testhooks` feature; release builds don't read (or contain) them.
#[macro_export]
macro_rules! hook {
    ($name:literal) => {{
        #[cfg(feature = "testhooks")]
        let v = std::env::var($name);
        #[cfg(not(feature = "testhooks"))]
        let v: ::std::result::Result<String, ::std::env::VarError> = Err(std::env::VarError::NotPresent);
        v
    }};
}

/// Forgets a test hook once it has been used (testhooks builds only).
#[macro_export]
macro_rules! unhook {
    ($name:literal) => {{
        #[cfg(feature = "testhooks")]
        unsafe {
            std::env::remove_var($name)
        };
    }};
}

mod actions;
mod bg;
mod crypto;
mod data;
mod events;
mod haptic;
mod http;
mod i18n;
// (Shared with the other apps: each uses the part it needs.)
#[allow(dead_code)]
mod intact;
mod mail;
mod ntfyctrl;
mod picsize;
mod refused;
mod rt;
#[cfg(feature = "selftest")]
mod selftest;
mod theme;
mod ui;

use adw::prelude::*;
use gtk::{gio, glib};

pub const APP_ID: &str = "com.vknxworks.MailCtrl";

/// MAILCTRL_TEST=1: a separate instance for testing (its own app ID and keyring items; point
/// XDG_CONFIG_HOME, XDG_DATA_HOME and XDG_CACHE_HOME at a temporary folder too). It never
/// touches the MailCtrl you use or its accounts.
pub fn test_mode() -> bool {
    if !cfg!(feature = "testhooks") {
        return false;
    }
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| crate::hook!("MAILCTRL_TEST").ok().is_some())
}

/// The application ID (also the keyring items' "application" attribute).
pub fn app_id() -> &'static str {
    if test_mode() { "com.vknxworks.MailCtrl.Test" } else { APP_ID }
}

/// Something another app, a notification or a shortcut asked MailCtrl to open (AppContainer.kt PendingAction).
#[derive(Clone, Debug)]
pub enum Pending {
    Open(String, String, u32),
    Inbox,
    /// Write a new message, with some fields and files ready (mailto: links, files opened with MailCtrl).
    Compose(ComposeRequest),
}

#[derive(Clone, Debug, Default)]
pub struct ComposeRequest {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub files: Vec<std::path::PathBuf>,
}

/// MailCtrl locked: decrypted things leave memory.
pub fn on_locked() {
    crypto::service::forget();
    mail::client::forget_bodies();
    mail::store::prune_attachments(mail::store::KEEP_ATTACHMENTS_MS);
    rt::rt().spawn(async {
        if data::accounts::any_sealed().await {
            mail::client::close_all();
        }
    });
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// A "mailto:" link (RFC 6068) as fields to write with.
pub fn parse_mailto(url: &str) -> ComposeRequest {
    let rest = &url[url.find(':').map(|i| i + 1).unwrap_or(0)..];
    let (to, query) = rest.split_once('?').unwrap_or((rest, ""));
    let split = |v: &str| -> Vec<String> { percent_decode(v).split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect() };
    let mut r = ComposeRequest { to: split(to), ..Default::default() };
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        match k.to_lowercase().as_str() {
            "to" => r.to.extend(split(v)),
            "cc" => r.cc.extend(split(v)),
            "bcc" => r.bcc.extend(split(v)),
            "subject" => r.subject = percent_decode(&v.replace('+', " ")),
            "body" => r.body = percent_decode(v),
            _ => {}
        }
    }
    r
}

fn check_lock() {
    let settled = data::lock::reconcile();
    gtk::glib::MainContext::default().invoke(move || {
        data::prefs::repair();
        lock_settled(settled);
    });
}

/// What the keyring said about the app lock.
pub fn lock_settled(s: data::lock::Settled) {
    use data::lock::Settled;
    match (s, ui::window::Window::current()) {
        (Settled::Nothing, _) => {}
        (Settled::TurnedOn, Some(w)) => {
            if !ui::lock::answered(&w) {
                w.show_lock();
            }
        }
        (Settled::TurnedOn, None) => data::lock::lock(),
        (Settled::Open, Some(w)) => {
            ui::lock::answered(&w);
        }
        (Settled::Open, None) => data::lock::unlocked(),
    }
}

/// The keyring answered after MailCtrl had started: what it keeps can be read now.
fn key_came() {
    use events::Event;
    data::cache::reload();
    for e in [Event::Accounts, Event::Settings, Event::Later, Event::Keys] {
        events::emit(e);
    }
    for a in data::accounts::all() {
        events::emit(Event::Folders { account: a.id });
    }
    std::thread::spawn(check_lock);
    gtk::glib::MainContext::default().invoke(|| {
        bg::outbox_changed();
        bg::notify_lost();
    });
}

fn main() -> glib::ExitCode {
    // The main thread owns the main context from here on: a thread that is ready before run() starts would take it otherwise, and the app wouldn't open.
    let context = gtk::glib::MainContext::default();
    let _main = context.acquire();
    #[cfg(feature = "selftest")]
    if crate::hook!("MAILCTRL_SELFTEST").ok().is_some() {
        rt::rt().block_on(selftest::run());
        return glib::ExitCode::SUCCESS;
    }
    data::guard::harden_process();
    data::lock::init();
    refused::keep_in(data::data_dir().join("refused"));
    let _ = rt::rt();
    // "Forgot PIN?": what it started is finished before anything shows.
    data::reset::finish();
    // The app lock's state in the keyring and in the app's files are brought in line, off the start
    // path (it asks the keyring). A lock that was taken off by deleting a file comes back on.
    std::thread::spawn(check_lock);
    glib::set_application_name("MailCtrl");
    gio::resources_register_include!("mailctrl.gresource").expect("bundled resources");
    let app = adw::Application::builder().application_id(app_id()).flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE).build();
    app.connect_startup(|app| {
        // The phone locks its screen or goes to sleep: MailCtrl locks with it.
        data::guard::on_screen_lock(|| {
            if data::lock::enabled() {
                match ui::window::Window::current() {
                    Some(w) => w.show_lock(),
                    None => data::lock::lock(),
                }
            }
        });
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::IconTheme::for_display(&display).add_resource_path("/com/vknxworks/MailCtrl/icons");
        }
        #[cfg(feature = "testhooks")]
        ui::soak::font("MAILCTRL_TEST_FONT");
        events::start();
        let p = data::prefs::load();
        theme::init("/com/vknxworks/MailCtrl", &p.theme, p.wallpaper_colour, p.reduce_transparency);
        // The data key is needed to read anything kept on the phone.
        let ok = data::secret::start(std::time::Duration::from_secs(2), key_came);
        if !ok {
            eprintln!("MailCtrl: the keyring doesn't answer yet; what is kept on this phone can't be read until it does");
        }
        mail::store::start(p.keep_messages);
        // Attachment files from an earlier run are removed (decrypted ones too).
        mail::store::prune_attachments(0);
        // And copies of attachments whose message is gone, when MailCtrl ended before that was done.
        std::thread::spawn(data::draft_files::tidy);
        let quit = gio::SimpleAction::new("quit", None);
        let a = app.clone();
        quit.connect_activate(move |_, _| a.quit());
        app.add_action(&quit);
        let show = gio::SimpleAction::new("show", None);
        let a = app.clone();
        show.connect_activate(move |_, _| activate(&a, true, Some(Pending::Inbox)));
        app.add_action(&show);
        // NtfyCtrl wakes MailCtrl for a push or a due check (see ntfyctrl.rs).
        ntfyctrl::install_action(app, bg::on_wake);
        bg::start(app);
    });
    // .desktop actions (Android's app shortcut "Write"), mailto: links and files opened with MailCtrl.
    app.connect_command_line(|app, cl| {
        let args: Vec<String> = cl.arguments().iter().skip(1).map(|a| a.to_string_lossy().to_string()).collect();
        let background = args.iter().any(|a| a == "--background");
        let mut pending = None;
        let mut files = vec![];
        let mut i = 0;
        while i < args.len() {
            let a = &args[i];
            if a == "--shortcut" {
                if args.get(i + 1).map(String::as_str) == Some("write") {
                    pending = Some(Pending::Compose(ComposeRequest::default()));
                }
                i += 1;
            } else if a.to_lowercase().starts_with("mailto:") {
                pending = Some(Pending::Compose(parse_mailto(a)));
            } else if !a.starts_with("--") {
                let path = if let Some(p) = a.strip_prefix("file://") { std::path::PathBuf::from(percent_decode(p)) } else { cl.cwd().map(|c| c.join(a)).unwrap_or_else(|| a.into()) };
                if path.is_file() {
                    files.push(path);
                }
            }
            i += 1;
        }
        if !files.is_empty() {
            let mut r = match pending.take() {
                Some(Pending::Compose(r)) => r,
                _ => ComposeRequest::default(),
            };
            r.files = files;
            pending = Some(Pending::Compose(r));
        }
        activate(app, !background, pending);
        glib::ExitCode::SUCCESS
    });
    let args: Vec<String> = std::env::args().collect();
    app.run_with_args(&args)
}

/// Shows the window (unless only the background work was asked for), and then what was asked for.
pub fn activate(app: &adw::Application, show: bool, pending: Option<Pending>) {
    if let Some(w) = ui::window::Window::current() {
        if show {
            // Somebody is here: a password that was refused goes out once more.
            if !w.widget().is_visible() {
                bg::ask_refused_again();
            }
            // Locked before it's on the screen again, not once it is.
            if data::lock::needs_unlock() {
                w.show_lock();
            }
            w.present();
        }
        if let Some(p) = pending {
            w.pending(p);
        }
        return;
    }
    if !show {
        // Background only: no window until MailCtrl is opened.
        return;
    }
    bg::ask_refused_again();
    let win = ui::window::Window::new(app);
    win.present();
    win.start();
    if let Some(p) = pending {
        win.pending(p);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mailto() {
        let r = super::parse_mailto("mailto:a@b.org,c@d.org?subject=Hello%20there&cc=e@f.org&body=Line%0Atwo");
        assert_eq!(r.to, vec!["a@b.org", "c@d.org"]);
        assert_eq!(r.cc, vec!["e@f.org"]);
        assert_eq!(r.subject, "Hello there");
        assert_eq!(r.body, "Line\ntwo");
    }
}
