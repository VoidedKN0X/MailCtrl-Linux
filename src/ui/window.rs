// SPDX-License-Identifier: GPL-3.0-only
//! The window (AppRoot.kt, MainActivity.kt): navigation, toasts, the app lock, the Undo send bar, and
//! what notifications, mailto: links and the "Write" shortcut asked for.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::Pending;
use crate::data::{accounts, lock};
use crate::i18n::{plural, t};

#[derive(Default)]
pub struct Hooks {
    pub select_tab: Option<Rc<dyn Fn(&str)>>,
    /// "All inboxes" in the Folders tab: the Inbox tab switches to it.
    pub show_all_inboxes: Option<Rc<dyn Fn()>>,
    /// The Compose screen open now: saves its draft right before the app lock closes it.
    pub before_lock: Option<Rc<dyn Fn()>>,
    /// Messages are being selected in a tab: its actions take the place of the tab bar.
    pub selecting: Option<Rc<dyn Fn(bool)>>,
}

#[derive(Clone)]
pub struct Window(Rc<Inner>);

struct Inner {
    win: adw::ApplicationWindow,
    nav: adw::NavigationView,
    toasts: adw::ToastOverlay,
    undo_bar: gtk::Box,
    hooks: RefCell<Hooks>,
    pending: RefCell<Option<Pending>>,
}

thread_local! {
    static CURRENT: RefCell<Option<Window>> = const { RefCell::new(None) };
}

impl Window {
    pub fn new(app: &adw::Application) -> Self {
        let nav = adw::NavigationView::new();
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&nav));
        let undo_bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        undo_bar.add_css_class("undo-bar");
        undo_bar.set_valign(gtk::Align::End);
        undo_bar.set_visible(false);
        overlay.add_overlay(&undo_bar);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&overlay));
        let win = adw::ApplicationWindow::builder().application(app).title("MailCtrl").default_width(400).default_height(800).width_request(360).height_request(120).build();
        crate::ui::cover::install(&win, &toasts);
        crate::ui::calm::dialogs(&win);
        crate::ui::inview::pages(&win);
        crate::ui::touchtext::install(&win);
        win.connect_close_request(|w| {
            if let Some(me) = Window::current() {
                me.save_compose();
            }
            if crate::bg::wanted() {
                // Notifications and waiting messages keep going; the app locks.
                lock::lock();
                w.set_visible(false);
                glib::Propagation::Stop
            } else {
                CURRENT.with(|c| c.replace(None));
                glib::Propagation::Proceed
            }
        });
        win.connect_is_active_notify(|w| {
            if w.is_active() {
                crate::data::secret::ask_again();
            }
            if !w.is_active() {
                lock::left_app();
            } else {
                if lock::needs_unlock() {
                    if let Some(me) = Window::current() {
                        me.show_lock();
                    }
                }
                lock::here();
            }
        });
        // Closed screens are freed (release.rs).
        crate::ui::release::watch(&win, &nav);
        let this = Self(Rc::new(Inner { win, nav, toasts, undo_bar, hooks: RefCell::new(Hooks::default()), pending: RefCell::new(None) }));
        CURRENT.with(|c| c.replace(Some(this.clone())));
        this.watch_undo();
        // A message still showing when you go back to the tabs moves above their bar.
        this.0.nav.connect_visible_page_notify(|_| {
            if let Some(w) = Window::current() {
                w.lift_toasts();
            }
        });
        this
    }

    pub fn current() -> Option<Window> {
        CURRENT.with(|c| c.borrow().clone())
    }
    pub fn present(&self) {
        self.0.win.present();
    }
    pub fn widget(&self) -> &adw::ApplicationWindow {
        &self.0.win
    }
    pub fn nav(&self) -> &adw::NavigationView {
        &self.0.nav
    }
    pub fn push(&self, p: &adw::NavigationPage) {
        self.0.nav.push(p);
    }
    pub fn pop(&self) {
        self.0.nav.pop();
    }
    pub fn hooks(&self) -> std::cell::RefMut<'_, Hooks> {
        self.0.hooks.borrow_mut()
    }
    /// Messages sit above the floating tab bar while the tabs show, not on it.
    fn lift_toasts(&self) {
        let home = self.0.nav.visible_page().and_then(|p| p.tag()).is_some_and(|t| t == "home");
        // On the Inbox the Write button floats above the bar: the message goes above that too.
        let (fab, bar) = (FAB_SHOWN.get(), BAR_SHOWN.get());
        // In a folder the Write button is as low as a bar; what you can do with selected messages is there too.
        for (class, on) in [("above-bar", !(home && fab) && (home || fab || bar)), ("above-fab", home && fab)] {
            if on {
                self.0.toasts.add_css_class(class);
            } else {
                self.0.toasts.remove_css_class(class);
            }
        }
    }
    pub fn toast(&self, text: &str) {
        self.note(text, 4);
    }
    pub fn toast_long(&self, text: &str) {
        self.note(text, 7);
    }
    /// Until its result is there: the caller dismisses it then, as the next message would wait for it.
    pub fn toast_busy(&self, text: &str) -> adw::Toast {
        self.note(text, 4)
    }
    /// What became of a message you sent: at once, in place of what is said now.
    pub fn toast_result(&self, text: &str) {
        let toast = self.new_toast(text, 7);
        toast.set_priority(adw::ToastPriority::High);
        self.0.toasts.add_toast(toast);
    }
    fn note(&self, text: &str, seconds: u32) -> adw::Toast {
        let toast = self.new_toast(text, seconds);
        self.0.toasts.add_toast(toast.clone());
        toast
    }
    fn new_toast(&self, text: &str, seconds: u32) -> adw::Toast {
        let toast = adw::Toast::new("");
        // A long text wraps instead of being cut off at the edge of the message. Fewer characters a line when the
        // text is large, or the message is measured wider than the screen, too low for its lines, and the first and
        // last line are cut off.
        let chars = (30.0 * 98304.0 / gtk::Settings::default().map_or(98304, |s| s.gtk_xft_dpi()).max(98304) as f64) as i32;
        let label = gtk::Label::builder().label(text).max_width_chars(chars).justify(gtk::Justification::Center).build();
        // A short one stays on its line: a label that may wrap is given less room than it has ("Send-ing…").
        if text.chars().count() as i32 > chars {
            label.set_wrap(true);
            label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
            label.set_width_chars(chars - 4);
        }
        toast.set_custom_title(Some(&label));
        toast.set_timeout(seconds);
        self.lift_toasts();
        toast
    }
    /// A toast with Undo: [commit] runs once it's gone without Undo (also when it's pushed away by
    /// another toast), [undo] when Undo is tapped.
    pub fn toast_undo(&self, text: &str, undo: impl Fn() + 'static, commit: impl Fn() + 'static) {
        let toast = adw::Toast::new("");
        toast.set_timeout(5);
        let undone = Rc::new(std::cell::Cell::new(false));
        let u = undone.clone();
        crate::ui::toast_button::set(&toast, text, t("Undo"), move || {
            u.set(true);
            undo();
        });
        toast.connect_dismissed(move |_| {
            if !undone.get() {
                commit();
            }
        });
        self.lift_toasts();
        self.0.toasts.add_toast(toast);
    }

    fn save_compose(&self) {
        let f = self.0.hooks.borrow().before_lock.clone();
        if let Some(f) = f {
            f();
        }
    }

    // ---------- Pages ----------

    pub fn start(&self) {
        if lock::needs_unlock() {
            lock::lock();
        }
        self.show_main();
        if lock::enabled() && lock::is_locked() {
            self.show_lock();
        } else {
            self.unlocked();
        }
    }

    /// Adding the first account when there's none, else the tabs.
    pub fn show_main(&self) {
        let before = self.0.hooks.borrow_mut().before_lock.take();
        *self.0.hooks.borrow_mut() = Hooks { before_lock: before, ..Default::default() };
        if accounts::all().is_empty() {
            self.0.nav.replace(&[crate::ui::setup::page(self, None, true)]);
            return;
        }
        self.0.nav.replace(&[crate::ui::home::page(self)]);
        self.run_pending();
    }

    pub fn show_lock(&self) {
        if crate::ui::cover::shown(&self.0.win) {
            return;
        }
        self.save_compose();
        lock::lock();
        crate::ui::lock::lock_screen(self);
    }

    /// After unlocking.
    pub fn unlocked(&self) {
        crate::bg::unlocked();
        let ids: Vec<String> = accounts::all().into_iter().map(|a| a.id).collect();
        crate::rt::rt().spawn(crate::mail::client::warm_up(ids));
        self.run_pending();
        crate::events::emit(crate::events::Event::Later);
        self.tell_unreadable();
        self.tell_no_trash();
    }

    /// Says once how many deleted messages are back (not behind the lock: unlocking calls this again).
    fn tell_no_trash(&self) {
        if lock::is_locked() || crate::ui::cover::shown(&self.0.win) {
            return;
        }
        let n = crate::actions::take_no_trash();
        if n > 0 {
            self.toast_long(&plural(n as i64, "A message you deleted is back in its list: this account has no Trash. Delete it again to delete it for good.", "{n} messages you deleted are back in their list: this account has no Trash. Delete them again to delete them for good.", &[]));
        }
        let n = crate::actions::take_given_up();
        if n > 0 {
            self.toast_long(&plural(n as i64, "A message you deleted or moved is back in its list: your mail server keeps answering incompletely, so it couldn't be done.", "{n} messages you deleted or moved are back in their list: your mail server keeps answering incompletely, so it couldn't be done.", &[]));
        }
    }

    /// Says once what of MailCtrl's own files couldn't be read.
    fn tell_unreadable(&self) {
        // (Not behind the lock: unlocking calls this again.)
        if lock::is_locked() || crate::ui::cover::shown(&self.0.win) {
            return;
        }
        let sealed = |name: &str| crate::data::sealed_dir().join(format!("{name}.bin"));
        crate::ui::unreadable::tell(&self.0.win, &[
            (accounts::path(), t("Accounts: some may be missing, or have lost a setting. Your mail is still on the server. Add them again.")),
            (sealed("pgp_keys"), t("OpenPGP keys: some may be missing. Import them again to read mail that was encrypted to them.")),
            (sealed("smime_certs"), t("S/MIME certificates: some may be missing. Import them again to read mail that was encrypted to them.")),
            (sealed("outbox"), t("Messages waiting to be sent: some may be missing, and aren't sent by themselves.")),
            (sealed("pending"), t("What you did to mail without a connection: some of it may not reach your mail server. Look at those folders again.")),
            (sealed("snoozed"), t("Snoozed messages: some are back in their list already.")),
            (sealed("picture_senders"), t("Senders whose pictures always load: some may be missing.")),
            (sealed("mailed_addresses"), t("Addresses you mailed: some may not be suggested any more.")),
            (crate::data::prefs::path(), t("Settings: what couldn't be read is set to the careful side. Notifications name nobody, pictures stay blocked, a swipe does nothing, and no copies of messages are added. Check them.")),
            (lock::lost_file(), t("App lock: what it saved was damaged, so the lock is off now. Set a PIN again.")),
        ]);
    }

    /// A notification, a mailto: link or the "Write" shortcut: opened once MailCtrl is unlocked.
    pub fn pending(&self, p: Pending) {
        self.0.pending.replace(Some(p));
        self.run_pending();
    }

    fn run_pending(&self) {
        if lock::is_locked() || accounts::all().is_empty() {
            return;
        }
        let Some(p) = self.0.pending.borrow_mut().take() else { return };
        let w = self.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
            if let Some(h) = w.0.nav.find_page("home") {
                w.0.nav.pop_to_page(&h);
            }
            let select = w.0.hooks.borrow().select_tab.clone();
            match p {
                Pending::Inbox => {
                    if let Some(s) = select {
                        s("inbox");
                    }
                }
                Pending::Open(a, f, uid) => crate::ui::message::open(&w, &a, &f, uid),
                Pending::Compose(req) => crate::ui::compose::open(&w, crate::ui::compose::Mode::Request(req)),
            }
        });
    }

    // ---------- Undo send ----------

    fn watch_undo(&self) {
        let w = self.clone();
        crate::events::listen(move |e| {
            if matches!(e, crate::events::Event::Undo) {
                w.update_undo();
            }
            if matches!(e, crate::events::Event::NotKept) {
                w.toast_long(t("This phone's keyring isn't answering, so nothing could be kept on this phone. MailCtrl keeps asking."));
            }
            if matches!(e, crate::events::Event::NotSaved) {
                w.toast_long(t("This couldn't be saved on this phone, so nothing changed. Is its storage full?"));
            }
            if matches!(e, crate::events::Event::Refused) {
                w.toast_long(t("Your mail server refused something you did without a connection. The list shows what is on the server."));
            }
            if matches!(e, crate::events::Event::NoTrash) {
                w.tell_no_trash();
            }
            if matches!(e, crate::events::Event::Offline) {
                w.toast(t("No connection. The server gets this as soon as there is one."));
            }
            true
        });
    }

    /// A message held for the Undo seconds: a bar over every screen offers Undo until its time.
    fn update_undo(&self) {
        let bar = &self.0.undo_bar;
        crate::ui::widgets::clear(bar);
        let Some(p) = crate::actions::pending_undo() else {
            bar.set_visible(false);
            return;
        };
        let text = gtk::Label::builder().xalign(0.0).hexpand(true).build();
        bar.append(&text);
        let id = p.id.clone();
        let w = self.clone();
        let undo = gtk::Button::builder().label(t("Undo")).css_classes(["flat", "accent-text"]).build();
        undo.connect_clicked(move |_| match crate::actions::take_back(&id) {
            Ok(d) => crate::ui::compose::open(&w, crate::ui::compose::Mode::Draft(d.id)),
            Err(why) => w.toast(why),
        });
        bar.append(&undo);
        bar.set_visible(true);
        let until = p.until;
        let pid = p.id.clone();
        let tick = {
            let text = text.clone();
            move || {
                let left = ((until - crate::mail::now_ms()) as f64 / 1000.0).ceil().max(0.0) as i64;
                text.set_label(&plural(left, "Sending in {n} second", "Sending in {n} seconds", &[]));
            }
        };
        tick();
        let bar2 = bar.clone();
        let mut asked = false;
        glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
            if crate::actions::pending_undo().is_none_or(|x| x.id != pid) || !bar2.is_visible() {
                return glib::ControlFlow::Break;
            }
            tick();
            // Its time has come: sent now, not at the next look at what waits.
            if crate::mail::now_ms() >= until && !std::mem::replace(&mut asked, true) {
                crate::bg::outbox_changed();
            }
            if crate::mail::now_ms() > until + 15_000 {
                crate::actions::set_pending_undo(None);
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
}

thread_local! {
    /// The floating Write button is on screen.
    static FAB_SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BAR_SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The floating Write button came on screen or left it (messages keep clear of it).
pub fn fab_shown(on: bool) {
    FAB_SHOWN.set(on);
    lift();
}

/// The same for the bar with what can be done with the selected messages.
pub fn bar_shown(on: bool) {
    BAR_SHOWN.set(on);
    lift();
}

/// Also for a message that shows already.
fn lift() {
    glib::idle_add_local_once(|| {
        if let Some(w) = Window::current() {
            w.lift_toasts();
        }
    });
}
