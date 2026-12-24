// SPDX-License-Identifier: GPL-3.0-only
//! The app lock screens (AppLock.kt): the lock screen with PIN pad and fingerprint, choosing,
//! changing and turning off the app PIN, "Forgot PIN?", and the "Confirm changes" prompt.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::data::lock::{self, PinResult, PIN_MAX, PIN_MIN};
use crate::i18n::{f, t};
use crate::rt;
use crate::ui::widgets::*;
use crate::ui::window::Window;

struct Pad {
    root: gtk::Box,
    message: gtk::Label,
    dots: gtk::Label,
    pin: RefCell<String>,
    ok: gtk::Button,
    finger: gtk::Button,
    keys: RefCell<Vec<gtk::Button>>,
    bottom: gtk::Box,
}

impl Pad {
    fn show_pin(&self) {
        let n = self.pin.borrow().len();
        self.dots.set_label(&if n == 0 { "·".repeat(PIN_MIN) } else { "●".repeat(n) });
        // More than nine dots are drawn smaller, so a PIN of the longest kind still fits a narrow phone.
        if n > 9 {
            self.dots.add_css_class("pin-dots-long");
        } else {
            self.dots.remove_css_class("pin-dots-long");
        }
        self.ok.set_visible(n >= PIN_MIN);
        self.finger.set_visible(n < PIN_MIN && self.finger.widget_name() == "on");
    }
    fn set_message(&self, text: &str, error: bool) {
        self.message.set_label(text);
        if error {
            self.message.add_css_class("error");
            self.message.remove_css_class("dim-label");
        } else {
            self.message.remove_css_class("error");
            self.message.add_css_class("dim-label");
        }
    }
    fn set_enabled(&self, on: bool) {
        for k in self.keys.borrow().iter() {
            k.set_sensitive(on);
        }
        self.ok.set_sensitive(on);
    }
    fn clear(&self) {
        self.pin.borrow_mut().clear();
        self.show_pin();
    }
}

/// The Ctrl lock layout: badge, "VKNXWORKS · CTRL", the title, PIN dots and a 3-column keypad.
fn pad(title: &str, on_submit: Rc<dyn Fn(String)>, fingerprint: Option<Rc<dyn Fn()>>) -> Rc<Pad> {
    let root = vbox(14);
    root.set_valign(gtk::Align::Center);
    root.set_halign(gtk::Align::Center);
    root.set_margin_top(24);
    root.set_margin_start(20);
    root.set_margin_end(20);
    root.set_margin_bottom(24);
    let badge = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    badge.add_css_class("lock-badge");
    badge.set_halign(gtk::Align::Center);
    let img = gtk::Image::from_icon_name("system-lock-screen-symbolic");
    img.set_pixel_size(32);
    img.set_hexpand(true);
    badge.append(&img);
    root.append(&badge);
    let brand = gtk::Label::builder().label("VKNXWORKS · CTRL").css_classes(["brand"]).build();
    root.append(&brand);
    let tl = gtk::Label::builder().label(title).css_classes(["title-2"]).wrap(true).justify(gtk::Justification::Center).build();
    root.append(&tl);
    let message = gtk::Label::builder().wrap(true).justify(gtk::Justification::Center).max_width_chars(32).css_classes(["dim-label"]).build();
    root.append(&message);
    let dots = gtk::Label::builder().css_classes(["pin-dots"]).build();
    root.append(&dots);
    let grid = gtk::Grid::builder().row_spacing(10).column_spacing(18).halign(gtk::Align::Center).build();
    let ok = gtk::Button::builder().label(t("OK")).css_classes(["pin-key", "suggested-action"]).build();
    let finger = gtk::Button::builder().icon_name("auth-fingerprint-symbolic").css_classes(["pin-key"]).tooltip_text(t("Use fingerprint")).build();
    finger.set_widget_name(if fingerprint.is_some() { "on" } else { "" });
    let p = Rc::new(Pad { root, message, dots, pin: RefCell::new(String::new()), ok: ok.clone(), finger: finger.clone(), keys: RefCell::new(vec![]), bottom: vbox(0) });
    for (i, d) in ["1", "2", "3", "4", "5", "6", "7", "8", "9", "", "0", "⌫"].iter().enumerate() {
        let (r, c) = ((i / 3) as i32, (i % 3) as i32);
        if d.is_empty() {
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            cell.append(&finger);
            cell.append(&ok);
            grid.attach(&cell, c, r, 1, 1);
            continue;
        }
        let b = gtk::Button::builder().label(*d).css_classes(["pin-key", "flat"]).build();
        if *d == "⌫" {
            b.set_tooltip_text(Some(t("Delete")));
        }
        let (p2, d2) = (p.clone(), d.to_string());
        b.connect_clicked(move |_| {
            if d2 == "⌫" {
                p2.pin.borrow_mut().pop();
            } else if p2.pin.borrow().len() < PIN_MAX {
                p2.pin.borrow_mut().push_str(&d2);
            }
            p2.set_message("", false);
            p2.show_pin();
        });
        p.keys.borrow_mut().push(b.clone());
        grid.attach(&b, c, r, 1, 1);
    }
    p.root.append(&grid);
    p.root.append(&p.bottom);
    {
        let (p2, s) = (p.clone(), on_submit.clone());
        ok.connect_clicked(move |_| {
            let pin = p2.pin.borrow().clone();
            if pin.len() >= PIN_MIN {
                s(pin);
            }
        });
    }
    if let Some(fp) = fingerprint {
        finger.connect_clicked(move |_| fp());
    }
    // A hardware keyboard works too.
    let keys = gtk::EventControllerKey::new();
    let (p2, s) = (p.clone(), on_submit);
    keys.connect_key_pressed(move |_, key, _, _| {
        if let Some(c) = key.to_unicode().filter(|c| c.is_ascii_digit()) {
            if p2.pin.borrow().len() < PIN_MAX {
                p2.pin.borrow_mut().push(c);
                p2.show_pin();
            }
        } else if key == gtk::gdk::Key::BackSpace {
            p2.pin.borrow_mut().pop();
            p2.show_pin();
        } else if key == gtk::gdk::Key::Return || key == gtk::gdk::Key::KP_Enter {
            let pin = p2.pin.borrow().clone();
            if pin.len() >= PIN_MIN {
                s(pin);
            }
        } else {
            return glib::Propagation::Proceed;
        }
        glib::Propagation::Stop
    });
    p.root.add_controller(keys);
    p.root.set_focusable(true);
    p.show_pin();
    p
}

fn lockout_ticker(p: &Rc<Pad>) {
    let p2 = p.clone();
    glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
        let left = lock::lockout_remaining();
        if left > 0 {
            p2.set_message(&f("Too many tries. Try again in {seconds} s", &[("seconds", &left)]), true);
            p2.set_enabled(false);
            glib::ControlFlow::Continue
        } else {
            p2.set_enabled(true);
            p2.set_message("", false);
            glib::ControlFlow::Break
        }
    });
}

/// Removes [page] from the navigation (a visible page can't simply be removed: it's popped).
fn close_page(nav: &adw::NavigationView, page: &adw::NavigationPage) {
    if nav.visible_page().as_ref() == Some(page) {
        nav.pop();
    } else {
        nav.remove(page);
    }
}

/// Why the PIN didn't open the lock.
fn refused(r: PinResult) -> &'static str {
    match r {
        PinResult::NoKeyring => t("This phone's keyring didn't answer, so the PIN couldn't be checked. Try again."),
        PinResult::KeyGone => t("What this phone kept to check your PIN with is gone, so no PIN can be checked. Your PIN isn't wrong. \"Forgot PIN?\" starts over."),
        _ => t("Wrong PIN"),
    }
}

/// The lock screen over the whole window, until the PIN or a fingerprint unlocks it.
pub fn lock_screen(win: &Window) {
    let page_cell: Rc<RefCell<Option<adw::NavigationPage>>> = Rc::new(RefCell::new(None));
    let done = {
        let (w, pc) = (win.clone(), page_cell.clone());
        Rc::new(move || {
            lock::unlocked();
            let p_now = pc.borrow().clone();
            if let Some(p) = p_now.as_ref() {
                close_page(w.nav(), p);
            }
            w.unlocked();
        })
    };
    let pad_cell: Rc<RefCell<Option<Rc<Pad>>>> = Rc::new(RefCell::new(None));
    let submit: Rc<dyn Fn(String)> = {
        let (pc, done) = (pad_cell.clone(), done.clone());
        Rc::new(move |pin: String| {
            let Some(p) = pc.borrow().clone() else { return };
            p.set_enabled(false);
            p.set_message(t("Checking…"), false);
            let (p2, done) = (p.clone(), done.clone());
            rt::spawn_local(async move {
                match rt::run(lock::unlock_with_pin(pin)).await {
                    PinResult::Ok => done(),
                    r => {
                        p2.clear();
                        p2.set_enabled(true);
                        p2.set_message(refused(r), true);
                        if lock::lockout_remaining() > 0 {
                            lockout_ticker(&p2);
                        }
                    }
                }
            });
        })
    };
    let use_fp = lock::enabled() && crate::data::prefs::load().app_lock_fingerprint && !lock::pin_required();
    let fingerprint: Option<Rc<dyn Fn()>> = use_fp.then(|| {
        let (pc, done) = (pad_cell.clone(), done.clone());
        Rc::new(move || {
            let (pc, done) = (pc.clone(), done.clone());
            rt::spawn_local(async move {
                let p_now = pc.borrow().clone();
                if let Some(p) = p_now {
                    p.set_message(t("Use fingerprint"), false);
                }
                let ok = lock::verify_fingerprint().await && rt::run(lock::unlock_with_fingerprint()).await;
                if ok {
                    done();
                } else if let Some(p) = pc.borrow().clone() {
                    p.set_message(t("Couldn't unlock with your fingerprint. Use your PIN."), true);
                }
            });
        }) as Rc<dyn Fn()>
    });
    let p = pad(t("Unlock MailCtrl"), submit, fingerprint.clone());
    pad_cell.replace(Some(p.clone()));
    p.set_message(if crate::data::prefs::load().app_lock_fingerprint && lock::pin_required() { t("Enter your PIN. It's needed after a restart and every 72 hours.") } else { t("Enter your PIN") }, false);
    if crate::data::reset::failed() {
        p.set_message(t("Not everything could be deleted, so the app lock stays on. Try again."), true);
    }
    let (w, p2) = (win.clone(), Rc::downgrade(&p));
    p.bottom.append(&flat(t("Forgot PIN?"), move |_| {
        if let Some(p) = p2.upgrade() {
            forgot(&w, &p)
        }
    }));
    if lock::lockout_remaining() > 0 {
        lockout_ticker(&p);
    }
    let page = adw::NavigationPage::builder().title(t("Locked")).tag("lock").child(&scrolled(&p.root)).can_pop(false).build();
    page_cell.replace(Some(page.clone()));
    win.nav().push(&page);
    p.root.grab_focus();
    if let Some(fp) = fingerprint {
        glib::idle_add_local_once(move || fp());
    }
}

/// "Forgot PIN?": the PIN can't be recovered, so everything MailCtrl keeps on the phone is deleted before
/// the lock goes off ([crate::data::reset]). Asked twice, and confirmed with your fingerprint when the
/// phone has one set up.
fn forgot(win: &Window, pad: &Rc<Pad>) {
    let (w, pad) = (win.clone(), pad.clone());
    rt::spawn_local(async move {
        let has_finger = lock::fingerprint_available().await;
        let body = format!("{}{}", t("The PIN can't be recovered. MailCtrl will delete everything it keeps on this phone: your accounts and their passwords, copies of messages, drafts, messages waiting to be sent, OpenPGP and S/MIME keys, and its settings. Then the app lock goes off. Mail on your servers isn't touched."), if has_finger { format!("\n\n{}", t("Your fingerprint is asked for first, so only you can reset it.")) } else { String::new() });
        let w2 = w.clone();
        confirm(w.widget(), t("Forgot your PIN?"), &body, t("Continue"), true, move || {
            let (w3, pad) = (w2.clone(), pad.clone());
            confirm(w2.widget(), t("Delete everything in MailCtrl?"), t("Messages waiting to be sent won't be sent. Without a copy of your OpenPGP and S/MIME keys, mail encrypted to them can't be read any more."), t("Delete everything"), true, move || {
                let (w4, pad) = (w3.clone(), pad.clone());
                rt::spawn_local(async move {
                    if has_finger {
                        // The keys stay usable: the right PIN is still the better way out.
                        pad.set_message(t("Touch the fingerprint sensor"), false);
                        if !lock::verify_fingerprint().await {
                            pad.set_message(t("No matching fingerprint. Nothing was deleted."), true);
                            return;
                        }
                    }
                    crate::data::reset::start();
                    w4.toast(t("Something went wrong"));
                });
            });
        });
    });
}

/// A PIN flow page: [steps] decides what happens with each PIN entered.
fn flow_page(win: &Window, title: &str, intro: String, verify_current: bool, verify_only: bool, finish: Rc<dyn Fn(String) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool>>>>) {
    // 0 = current PIN, 1 = new PIN, 2 = repeat
    let step = Rc::new(Cell::new(if verify_current { 0 } else { 1 }));
    let first = Rc::new(RefCell::new(String::new()));
    let pad_cell: Rc<RefCell<Option<Rc<Pad>>>> = Rc::new(RefCell::new(None));
    let page_cell: Rc<RefCell<Option<adw::NavigationPage>>> = Rc::new(RefCell::new(None));
    let intro2 = intro.clone();
    let submit: Rc<dyn Fn(String)> = {
        let (step, first, pc, pgc, w, finish) = (step.clone(), first.clone(), pad_cell.clone(), page_cell.clone(), win.clone(), finish.clone());
        Rc::new(move |pin: String| {
            let Some(p) = pc.borrow().clone() else { return };
            let close = {
                let (pgc, w) = (pgc.clone(), w.clone());
                move || {
                    let pg_now = pgc.borrow().clone();
                    if let Some(pg) = pg_now.as_ref() {
                        close_page(w.nav(), pg);
                    }
                }
            };
            let do_finish = {
                let (p, finish) = (p.clone(), finish.clone());
                move |pin: String| {
                    p.set_enabled(false);
                    let (p2, finish, close) = (p.clone(), finish.clone(), close.clone());
                    rt::spawn_local(async move {
                        if finish(pin).await {
                            close();
                        } else {
                            p2.set_enabled(true);
                            p2.clear();
                            p2.set_message(if verify_only { t("This phone's keyring didn't answer, so the lock is still on. Try again.") } else { t("Couldn't save the PIN. Try again.") }, true);
                        }
                    });
                }
            };
            match step.get() {
                0 => {
                    p.set_enabled(false);
                    let (p2, step, intro, do_finish) = (p.clone(), step.clone(), intro2.clone(), do_finish.clone());
                    rt::spawn_local(async move {
                        let r = rt::run(lock::unlock_with_pin(pin.clone())).await;
                        p2.set_enabled(true);
                        p2.clear();
                        if r == PinResult::Ok {
                            if verify_only {
                                do_finish(pin);
                            } else {
                                step.set(1);
                                p2.set_message(&intro, false);
                            }
                        } else {
                            p2.set_message(refused(r), true);
                            if lock::lockout_remaining() > 0 {
                                lockout_ticker(&p2);
                            }
                        }
                    });
                }
                1 => {
                    p.clear();
                    if lock::too_easy(&pin) {
                        p.set_message(t("Too easy to guess. Try a less obvious PIN."), true);
                        return;
                    }
                    first.replace(pin);
                    step.set(2);
                    p.set_message(t("Enter the same PIN again"), false);
                }
                _ => {
                    p.clear();
                    if pin != *first.borrow() {
                        first.borrow_mut().clear();
                        step.set(1);
                        p.set_message(t("The PINs didn't match. Start again."), true);
                        return;
                    }
                    do_finish(pin);
                }
            }
        })
    };
    let p = pad(title, submit, None);
    p.set_message(if verify_current { t("Enter your current PIN") } else { &intro }, false);
    pad_cell.replace(Some(p.clone()));
    let page = adw::NavigationPage::builder().title(title).child(&{
        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&crate::ui::widgets::BackBar::new(title, None).hb);
        tv.set_content(Some(&scrolled(&p.root)));
        tv
    }).build();
    page_cell.replace(Some(page.clone()));
    win.push(&page);
    p.root.grab_focus();
}

pub fn enable(win: &Window) {
    flow_page(win, t("Choose an app PIN"), f("At least {n} digits, different from your phone's PIN.", &[("n", &PIN_MIN)]), false, false, Rc::new(|pin| Box::pin(async move { let ok = rt::run(lock::set_up(pin)).await; lock::unlocked(); ok })));
}

pub fn change(win: &Window) {
    flow_page(win, t("Change app PIN"), f("At least {n} digits, different from your phone's PIN.", &[("n", &PIN_MIN)]), true, false, Rc::new(|pin| Box::pin(async move { rt::run(lock::change_pin(pin)).await })));
}

pub fn disable(win: &Window) {
    flow_page(win, t("Turn off app lock"), t("Enter your app PIN to turn the lock off.").into(), true, true, Rc::new(|_pin| Box::pin(async move {
        rt::run(lock::disable()).await
    })));
}
