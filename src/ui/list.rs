// SPDX-License-Identifier: GPL-3.0-only
//! A list of messages (MessageList.kt): tap opens one, a long press starts selecting, swiping left or right
//! does what you chose in Settings, pulling down at the top refreshes and scrolling to the end loads older
//! mail. With Conversations on, a message and its answers are one row.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;

use crate::data::prefs::{self, SwipeAction};
use crate::data::{accounts, later};
use crate::i18n::{plural, t};
use crate::mail::{FolderInfo, MessageHeader, threads};
use crate::rt;
use crate::ui::fmt;
use crate::ui::widgets::*;
use crate::ui::window::Window;

/// Rows built at a time; more are added as you scroll down.
const STEP: usize = 150;
/// Rows built with the list itself: a screenful. The rest follow a few at a time, once it is drawn.
const FIRST: usize = 14;
const CHUNK: usize = 10;

/// Everything a row shows and does: a row whose content is the same is kept as it is.
#[derive(PartialEq)]
struct RowContent {
    thread: Vec<MessageHeader>,
    selected: bool,
    selecting: bool,
    account: Option<(String, usize)>,
    time: String,
    swipe: (SwipeAction, SwipeAction),
}

#[derive(Clone, Copy, Default)]
pub struct ListConfig {
    /// Every account's inbox together: each row shows its account's name and colour.
    pub account_names: bool,
    /// In Sent and Drafts the recipients are shown instead of the sender.
    pub show_recipients: bool,
    /// A message and its answers may show as one row (when Settings › Conversations is on).
    pub threaded: bool,
    /// Snoozed messages are left out until their time.
    pub hide_snoozed: bool,
}

#[allow(dead_code)]
pub struct MessageList {
    win: Window,
    cfg: ListConfig,
    /// Rows show their account (only "All inboxes" with several accounts).
    names: Cell<bool>,
    pub root: gtk::Overlay,
    scroller: gtk::ScrolledWindow,
    rows_box: gtk::ListBox,
    top: gtk::Box,
    spinner_top: adw::Spinner,
    spinner_bottom: adw::Spinner,
    empty_holder: gtk::Box,
    closed: Cell<bool>,
    sel_bar: gtk::Box,
    headers: RefCell<Vec<MessageHeader>>,
    rows: RefCell<Vec<Vec<MessageHeader>>>,
    /// The rows in the list box, in order.
    drawn: RefCell<Vec<(RowContent, gtk::ListBoxRow)>>,
    /// How many rows there should be (more as you scroll down).
    want: Cell<usize>,
    filling: Cell<bool>,
    /// Swiped away (archive, delete): hidden at once, done for real once the Undo bar is gone.
    pending: RefCell<HashSet<String>>,
    selection: RefCell<HashSet<String>>,
    pub has_more: Cell<bool>,
    loading_more: Cell<bool>,
    on_refresh: RefCell<Option<Rc<dyn Fn()>>>,
    on_load_more: RefCell<Option<Rc<dyn Fn()>>>,
    on_selection: RefCell<Option<Rc<dyn Fn(usize)>>>,
}

impl MessageList {
    pub fn new(win: &Window, cfg: ListConfig, header: Option<&gtk::Widget>, empty: &impl IsA<gtk::Widget>) -> Rc<Self> {
        let rows_box = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["background"]).build();
        rows_box.set_activate_on_single_click(true);
        let top = vbox(0);
        let spinner_top = adw::Spinner::builder().width_request(24).height_request(24).halign(gtk::Align::Center).margin_top(6).margin_bottom(6).visible(false).build();
        top.append(&spinner_top);
        if let Some(h) = header {
            top.append(h);
        }
        let empty_holder = vbox(0);
        empty_holder.append(empty);
        let closed = crate::ui::widgets::empty("system-lock-screen-symbolic", t("Your list can't be opened right now"), t("This phone's keyring isn't answering. Your mail is still there, and MailCtrl keeps trying."));
        closed.set_visible(false);
        empty_holder.append(&closed);
        // (As tall as their text, the list scrolls: by themselves they shrink to a piece of their icon in a low window.)
        for page in [empty.upcast_ref::<gtk::Widget>(), closed.upcast_ref()] {
            if let Some(inner) = page.first_child().and_downcast::<gtk::ScrolledWindow>() {
                inner.set_vscrollbar_policy(gtk::PolicyType::Never);
            }
        }
        empty_holder.set_visible(false);
        empty_holder.set_vexpand(true);
        let spinner_bottom = adw::Spinner::builder().width_request(22).height_request(22).halign(gtk::Align::Center).margin_top(16).margin_bottom(16).visible(false).build();
        let col = vbox(0);
        col.append(&top);
        col.append(&rows_box);
        col.append(&empty_holder);
        col.append(&spinner_bottom);
        // Room for the tab bar and the Write button above it (92 + 56 tall), so the last message
        // scrolls clear of both.
        let pad = gtk::Box::new(gtk::Orientation::Vertical, 0);
        pad.set_size_request(-1, 156);
        col.append(&pad);
        let clamp = adw::Clamp::builder().maximum_size(720).child(&col).build();
        let scroller = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).vexpand(true).child(&clamp).build();
        let root = gtk::Overlay::new();
        root.set_child(Some(&scroller));
        let sel_bar = hbox(0);
        sel_bar.add_css_class("selection-bar");
        sel_bar.set_valign(gtk::Align::End);
        sel_bar.set_homogeneous(true);
        sel_bar.set_visible(false);
        sel_bar.connect_map(|_| crate::ui::window::bar_shown(true));
        sel_bar.connect_unmap(|_| crate::ui::window::bar_shown(false));
        root.add_overlay(&sel_bar);
        let me = Rc::new(Self {
            win: win.clone(),
            cfg,
            names: Cell::new(cfg.account_names),
            root,
            scroller,
            rows_box,
            top,
            spinner_top,
            spinner_bottom,
            empty_holder,
            closed: Cell::new(false),
            sel_bar,
            headers: RefCell::new(vec![]),
            rows: RefCell::new(vec![]),
            drawn: RefCell::new(vec![]),
            want: Cell::new(STEP),
            filling: Cell::new(false),
            pending: RefCell::new(HashSet::new()),
            selection: RefCell::new(HashSet::new()),
            has_more: Cell::new(true),
            loading_more: Cell::new(false),
            on_refresh: RefCell::new(None),
            on_load_more: RefCell::new(None),
            on_selection: RefCell::new(None),
        });
        // The callbacks usually hold this list: let go of them when its screen closes (release.rs).
        {
            let weak = Rc::downgrade(&me);
            crate::ui::release::on_close(&me.root, move || {
                if let Some(m) = weak.upgrade() {
                    m.on_refresh.take();
                    m.on_load_more.take();
                    m.on_selection.take();
                }
            });
        }
        let weak = Rc::downgrade(&me);
        let again = move || {
            if let Some(m) = weak.upgrade() {
                m.refresh();
            }
        };
        crate::ui::pull::on_pull(&me.scroller, again.clone());
        crate::ui::widgets::on_keys(&me.scroller, "F5|<Control>r", again);
        let weak = Rc::downgrade(&me);
        me.scroller.vadjustment().connect_value_changed(move |adj| {
            if adj.value() + adj.page_size() >= adj.upper() - 600.0 {
                if let Some(m) = weak.upgrade() {
                    m.near_end();
                }
            }
        });
        // A tap (or Enter): the list box says so, not the row, whose own "activate" is the key only.
        let weak = Rc::downgrade(&me);
        me.rows_box.connect_row_activated(move |_, row| {
            let Some(m) = weak.upgrade() else { return };
            let thread = m.drawn.borrow().iter().find(|(_, r)| r == row).map(|(c, _)| c.thread.clone());
            let Some(thread) = thread else { return };
            if m.selection.borrow().is_empty() {
                m.open(&thread);
            } else {
                m.toggle(&thread[0].key());
            }
        });
        // Snoozed messages come and go; the list follows.
        let weak = Rc::downgrade(&me);
        crate::events::listen(move |e| {
            let Some(m) = weak.upgrade() else { return false };
            if matches!(e, crate::events::Event::Later | crate::events::Event::Settings) {
                m.rebuild();
            }
            true
        });
        me
    }

    pub fn widget(&self) -> gtk::Widget {
        self.root.clone().upcast()
    }

    pub fn on_refresh(&self, f: impl Fn() + 'static) {
        self.on_refresh.replace(Some(Rc::new(f)));
    }
    pub fn on_load_more(&self, f: impl Fn() + 'static) {
        self.on_load_more.replace(Some(Rc::new(f)));
    }
    pub fn on_selection(&self, f: impl Fn(usize) + 'static) {
        self.on_selection.replace(Some(Rc::new(f)));
    }

    pub fn set_account_names(&self, on: bool) {
        self.names.set(on);
    }

    /// As a pull does.
    pub fn refresh(&self) {
        let f_now = self.on_refresh.borrow().clone();
        if let Some(f) = f_now {
            f();
        }
    }

    pub fn set_refreshing(&self, on: bool) {
        self.spinner_top.set_visible(on && self.headers.borrow().is_empty());
    }

    /// Whether an empty list means that there's nothing: not when the server couldn't be asked.
    pub fn set_known(&self, on: bool) {
        if let Some(e) = self.empty_holder.first_child() {
            e.set_visible(on && !self.closed.get());
        }
    }

    /// An empty list says that it can't be opened, rather than that there's nothing.
    pub fn set_closed(&self, on: bool) {
        self.closed.set(on);
        if let Some(e) = self.empty_holder.last_child() {
            e.set_visible(on);
        }
        if on {
            self.set_known(false);
        }
    }

    pub fn set_loading_more(&self, on: bool) {
        self.loading_more.set(on);
        self.spinner_bottom.set_visible(on);
    }

    pub fn set_headers(self: &Rc<Self>, hs: Vec<MessageHeader>) {
        let keys: HashSet<String> = hs.iter().map(|h| h.key()).collect();
        self.selection.borrow_mut().retain(|k| keys.contains(k));
        self.headers.replace(hs);
        self.rebuild();
    }

    fn rebuild(self: &Rc<Self>) {
        let mut gone: HashSet<String> = self.pending.borrow().clone();
        if self.cfg.hide_snoozed {
            gone.extend(later::hidden());
        }
        let shown: Vec<MessageHeader> = self.headers.borrow().iter().filter(|h| !gone.contains(&h.key())).cloned().collect();
        let threaded = self.cfg.threaded && prefs::load().conversations;
        let rows = if threaded { threads::group(&shown) } else { shown.into_iter().map(|h| vec![h]).collect() };
        self.rows.replace(rows);
        let n = self.drawn.borrow().len().max(FIRST);
        self.draw(n);
        let empty = self.rows.borrow().is_empty();
        self.empty_holder.set_visible(empty && (self.closed.get() || !self.spinner_top.is_visible()));
        self.rows_box.set_visible(!empty);
        self.update_selection_bar();
    }

    fn content(&self, thread: &[MessageHeader]) -> RowContent {
        let p = prefs::load();
        let sel = self.selection.borrow();
        RowContent {
            selected: sel.contains(&thread[0].key()),
            selecting: !sel.is_empty(),
            account: self.names.get().then(|| accounts::get(&thread[0].account_id)).flatten().map(|a| (a.title().to_string(), accounts::color_index(&a))),
            time: fmt::short_time(thread[0].date),
            swipe: (p.swipe_left, p.swipe_right),
            thread: thread.to_vec(),
        }
    }

    /// Brings the first `n` rows in line with the messages. Only new and changed rows are built.
    fn draw(self: &Rc<Self>, n: usize) {
        let rows = self.rows.borrow().clone();
        let n = n.min(self.want.get()).min(rows.len());
        let mut old: HashMap<String, (RowContent, gtk::ListBoxRow)> = self.drawn.take().into_iter().map(|(c, r)| (c.thread[0].key(), (c, r))).collect();
        let kept: Vec<(RowContent, Option<gtk::ListBoxRow>)> = rows[..n]
            .iter()
            .map(|thread| {
                let c = self.content(thread);
                let key = thread[0].key();
                let same = old.get(&key).is_some_and(|(o, _)| *o == c);
                (c, if same { old.remove(&key).map(|(_, r)| r) } else { None })
            })
            .collect();
        // A row with the focus that is taken out gives it to none, not to the first mail. With a keyboard the new one gets it back.
        let held = RefCell::new(None);
        let take_out = |c: &RowContent, r: &gtk::ListBoxRow| {
            if r.has_focus() || r.focus_child().is_some() {
                held.replace(self.win.widget().gets_focus_visible().then(|| c.thread[0].key()));
                self.no_focus();
            }
            self.rows_box.remove(r);
        };
        for (c, r) in old.into_values() {
            take_out(&c, &r);
            crate::ui::release::removed(&r);
        }
        let drawn: Vec<(RowContent, gtk::ListBoxRow)> = kept
            .into_iter()
            .enumerate()
            .map(|(i, (c, r))| {
                let r = match r {
                    Some(r) => {
                        if r.index() != i as i32 {
                            take_out(&c, &r);
                            self.rows_box.insert(&r, i as i32);
                        }
                        r
                    }
                    None => {
                        let r = self.row(&c.thread);
                        self.rows_box.insert(&r, i as i32);
                        r
                    }
                };
                (c, r)
            })
            .collect();
        if let Some((_, r)) = held.take().and_then(|k| drawn.iter().find(|(c, _)| c.thread[0].key() == k)) {
            r.grab_focus();
        }
        self.drawn.replace(drawn);
        self.fill();
    }

    /// The rows still missing, a few at a time between frames.
    fn fill(self: &Rc<Self>) {
        if self.filling.get() || self.drawn.borrow().len() >= self.want.get().min(self.rows.borrow().len()) {
            return;
        }
        self.filling.set(true);
        let weak = Rc::downgrade(self);
        gtk::glib::timeout_add_local_full(std::time::Duration::from_millis(16), gtk::glib::Priority::LOW, move || {
            if let Some(m) = weak.upgrade() {
                m.filling.set(false);
                m.add(CHUNK);
            }
            gtk::glib::ControlFlow::Break
        });
    }

    /// Up to `n` more rows at the end.
    fn add(self: &Rc<Self>, n: usize) {
        let rows = self.rows.borrow().clone();
        let start = self.drawn.borrow().len();
        let end = (start + n).min(self.want.get()).min(rows.len());
        for thread in rows.get(start..end).unwrap_or_default() {
            let r = self.row(thread);
            self.rows_box.append(&r);
            let c = self.content(thread);
            self.drawn.borrow_mut().push((c, r));
        }
        self.fill();
    }

    fn near_end(self: &Rc<Self>) {
        let (drawn, all) = (self.drawn.borrow().len(), self.rows.borrow().len());
        if drawn < all {
            if drawn >= self.want.get() {
                self.want.set(drawn + STEP);
            }
            self.add(3 * CHUNK);
            return;
        }
        if self.has_more.get() && !self.loading_more.get() {
            let f_now = self.on_load_more.borrow().clone();
            if let Some(f) = f_now {
                f();
            }
        }
    }

    /// The selected rows, each standing for its whole conversation.
    pub fn chosen(&self) -> Vec<MessageHeader> {
        let sel = self.selection.borrow();
        self.rows.borrow().iter().filter(|t| sel.contains(&t[0].key())).flatten().cloned().collect()
    }

    pub fn clear_selection(self: &Rc<Self>) {
        // (The buttons of the selection go away. With the focus on one of them it went to the first mail, and the list with it.)
        // (With a keyboard the first one that was selected gets it.)
        let first = self.win.widget().gets_focus_visible().then(|| self.chosen().first().map(|h| h.key())).flatten();
        self.no_focus();
        self.selection.borrow_mut().clear();
        self.rebuild();
        let row = first.and_then(|k| self.drawn.borrow().iter().find(|(c, _)| c.thread[0].key() == k).map(|(_, r)| r.clone()));
        if let Some(r) = row {
            r.grab_focus();
        }
    }

    fn no_focus(&self) {
        gtk::prelude::GtkWindowExt::set_focus(self.win.widget(), gtk::Widget::NONE);
    }

    fn toggle(self: &Rc<Self>, key: &str) {
        {
            let mut s = self.selection.borrow_mut();
            if !s.remove(key) {
                s.insert(key.to_string());
            }
        }
        self.rebuild();
    }

    /// One row: a message, or a conversation shown as its newest message (unread while any of it is).
    fn row(self: &Rc<Self>, thread: &[MessageHeader]) -> gtk::ListBoxRow {
        let newest = &thread[0];
        let mut h = newest.clone();
        if thread.len() > 1 {
            h.seen = thread.iter().all(|x| x.seen);
            h.flagged = thread.iter().any(|x| x.flagged);
            h.has_attachments = thread.iter().any(|x| x.has_attachments);
        }
        let selected = self.selection.borrow().contains(&h.key());
        let unread = !h.seen;
        let (who, key) = if self.cfg.show_recipients {
            let w = h.to.iter().map(|a| a.display()).collect::<Vec<_>>().join(", ");
            (if w.is_empty() { t("(no recipients)").to_string() } else { w }, h.to.first().map(|a| a.email.clone()).unwrap_or_default())
        } else {
            (h.from.as_ref().map(|a| a.display()).unwrap_or_else(|| t("Unknown sender").into()), h.from.as_ref().map(|a| a.email.clone()).unwrap_or_default())
        };
        let line = hbox(14);
        line.add_css_class("msg-row");
        if unread {
            line.add_css_class("unread");
        }
        if selected {
            line.add_css_class("selected");
        }
        let av_box = gtk::Overlay::new();
        let av = fmt::avatar(&who, if key.is_empty() { &who } else { &key }, "msg");
        av_box.set_child(Some(&av));
        if selected {
            let check = gtk::Image::from_icon_name("object-select-symbolic");
            check.add_css_class("accent-text");
            check.set_halign(gtk::Align::End);
            check.set_valign(gtk::Align::End);
            av_box.add_overlay(&check);
        }
        av_box.set_valign(gtk::Align::Start);
        line.append(&av_box);
        let col = vbox(2);
        col.set_hexpand(true);
        let top = hbox(8);
        if unread {
            let dot = gtk::Box::builder().css_classes(["unread-dot"]).valign(gtk::Align::Center).build();
            top.append(&dot);
        }
        let wl = gtk::Label::builder().label(&who).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).hexpand(true).css_classes(["who"]).build();
        let who_box = hbox(8);
        who_box.set_hexpand(true);
        who_box.append(&wl);
        wl.set_hexpand(false);
        if thread.len() > 1 {
            let c = gtk::Label::builder().label(thread.len().to_string()).css_classes(["count"]).tooltip_text(plural(thread.len() as i64, "{n} message", "Conversation of {n} messages", &[])).build();
            who_box.append(&c);
        }
        top.append(&who_box);
        top.append(&gtk::Label::builder().label(fmt::short_time(h.date).to_uppercase()).css_classes(["time"]).build());
        col.append(&top);
        let second = hbox(6);
        if h.answered {
            let i = gtk::Image::from_icon_name("mail-reply-sender-symbolic");
            i.add_css_class("dim-label");
            i.set_tooltip_text(Some(t("Answered")));
            second.append(&i);
        }
        let subj = if h.subject.trim().is_empty() { t("(no subject)").to_string() } else { h.subject.clone() };
        second.append(&gtk::Label::builder().label(&subj).xalign(0.0).ellipsize(gtk::pango::EllipsizeMode::End).hexpand(true).css_classes(["subject"]).build());
        if h.has_attachments {
            let i = gtk::Image::from_icon_name("mail-attachment-symbolic");
            i.add_css_class("dim-label");
            i.set_tooltip_text(Some(t("Has attachments")));
            second.append(&i);
        }
        if h.flagged {
            let i = gtk::Image::from_icon_name("mailctrl-flag-filled-symbolic");
            i.add_css_class("accent-text");
            i.set_tooltip_text(Some(t("Flagged")));
            second.append(&i);
        }
        col.append(&second);
        if self.names.get() {
            if let Some(a) = accounts::get(&h.account_id) {
                let tag = hbox(6);
                tag.set_margin_top(4);
                let idx = accounts::color_index(&a);
                tag.append(&gtk::Box::builder().css_classes(["tag-dot", &format!("av{idx}")]).valign(gtk::Align::Center).build());
                tag.append(&gtk::Label::builder().label(a.title().to_uppercase()).css_classes(["status", &format!("ink{idx}")]).ellipsize(gtk::pango::EllipsizeMode::End).xalign(0.0).hexpand(true).build());
                col.append(&tag);
            }
        }
        line.append(&col);

        // Swipe backgrounds behind the row.
        let p = prefs::load();
        let bg_left = swipe_bg(p.swipe_right, &h, gtk::Align::Start);
        let bg_right = swipe_bg(p.swipe_left, &h, gtk::Align::End);
        let stack = gtk::Overlay::new();
        let back = gtk::Stack::new();
        back.add_named(&gtk::Box::new(gtk::Orientation::Horizontal, 0), Some("none"));
        back.add_named(&bg_left, Some("right"));
        back.add_named(&bg_right, Some("left"));
        stack.set_child(Some(&back));
        let front = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        front.add_css_class("background");
        front.append(&line);
        line.set_hexpand(true);
        stack.add_overlay(&front);
        stack.set_measure_overlay(&front, true);
        let row = gtk::ListBoxRow::builder().child(&stack).activatable(true).build();
        let thread_v: Vec<MessageHeader> = thread.to_vec();
        let lp = gtk::GestureLongPress::new();
        {
            let (me, key) = (self.clone(), h.key());
            lp.connect_pressed(move |g, _, _| {
                crate::haptic::haptic(crate::app_id(), crate::haptic::FIRM);
                g.set_state(gtk::EventSequenceState::Claimed);
                me.toggle(&key);
            });
        }
        row.add_controller(lp);
        if self.selection.borrow().is_empty() && (p.swipe_left != SwipeAction::None || p.swipe_right != SwipeAction::None) {
            self.add_swipe(&row, &front, &back, h.clone(), thread_v, p.swipe_right, p.swipe_left);
        }
        row
    }

    fn add_swipe(self: &Rc<Self>, row: &gtk::ListBoxRow, front: &gtk::Box, back: &gtk::Stack, h: MessageHeader, thread: Vec<MessageHeader>, right: SwipeAction, left: SwipeAction) {
        let drag = gtk::GestureDrag::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        let decided = Rc::new(Cell::new(0i8)); // 0 undecided, 1 horizontal, -1 vertical
        {
            let decided = decided.clone();
            let win = self.win.clone();
            drag.connect_drag_begin(move |g, x, _| {
                decided.set(0);
                // From the very edge of the screen a swipe stays "back", in a folder one can go back from.
                if x < 24.0 && win.nav().navigation_stack().n_items() > 1 {
                    g.set_state(gtk::EventSequenceState::Denied);
                }
            });
        }
        {
            let (front, back, decided) = (front.clone(), back.clone(), decided.clone());
            drag.connect_drag_update(move |g, dx, dy| {
                if decided.get() == 0 {
                    if dx.abs() > 14.0 && dx.abs() > dy.abs() * 1.5 {
                        decided.set(1);
                        g.set_state(gtk::EventSequenceState::Claimed);
                    } else if dy.abs() > 14.0 {
                        decided.set(-1);
                        g.set_state(gtk::EventSequenceState::Denied);
                        return;
                    } else {
                        return;
                    }
                }
                if decided.get() != 1 {
                    return;
                }
                let dx = if (dx > 0.0 && right == SwipeAction::None) || (dx < 0.0 && left == SwipeAction::None) { 0.0 } else { dx };
                back.set_visible_child_name(if dx > 0.0 { "right" } else if dx < 0.0 { "left" } else { "none" });
                // (Never further than the row's content can shrink, or the list would get wider than the window.)
                let least = front.measure(gtk::Orientation::Horizontal, -1).0 - front.margin_start() - front.margin_end();
                let room = (back.width() - least).max(0);
                front.set_margin_start((dx.max(0.0) as i32).min(room));
                front.set_margin_end(((-dx).max(0.0) as i32).min(room));
            });
        }
        {
            let (front, back, me, row) = (front.clone(), back.clone(), self.clone(), row.clone());
            drag.connect_drag_end(move |_, dx, _| {
                front.set_margin_start(0);
                front.set_margin_end(0);
                back.set_visible_child_name("none");
                if decided.get() != 1 {
                    return;
                }
                let width = row.width().max(1) as f64;
                if dx.abs() < width * 0.35 {
                    return;
                }
                let action = if dx > 0.0 { right } else { left };
                if action == SwipeAction::None {
                    return;
                }
                crate::haptic::haptic(crate::app_id(), crate::haptic::FIRM);
                me.on_swipe(&h, &thread, action);
            });
        }
        row.add_controller(drag);
    }

    fn on_swipe(self: &Rc<Self>, h: &MessageHeader, all: &[MessageHeader], action: SwipeAction) {
        let all = all.to_vec();
        match action {
            SwipeAction::None => {}
            SwipeAction::Read => {
                if !h.seen {
                    for x in &all {
                        crate::bg::withdraw_message(x);
                    }
                }
                self.run(crate::actions::set_seen(all, !h.seen));
            }
            SwipeAction::Flag => self.run(crate::actions::set_flagged(all, !h.flagged)),
            SwipeAction::Archive => {
                if crate::actions::can_archive(&h.account_id, &h.folder) {
                    self.archive_or_delete(all, true);
                } else {
                    self.win.toast(t("This account has no Archive folder"));
                }
            }
            SwipeAction::Delete => self.archive_or_delete(all, false),
        }
    }

    fn run(&self, fut: impl std::future::Future<Output = Result<(), crate::mail::MailError>> + Send + 'static) {
        let w = self.win.clone();
        rt::spawn_local(async move {
            if let Err(e) = rt::run(fut).await {
                w.toast(&e.message());
            }
        });
    }

    /// Hidden at once; done for real once the Undo bar is gone.
    fn archive_or_delete(self: &Rc<Self>, items: Vec<MessageHeader>, archive: bool) {
        if items.is_empty() {
            return;
        }
        let keys: Vec<String> = items.iter().map(|h| h.key()).collect();
        self.pending.borrow_mut().extend(keys.iter().cloned());
        for h in &items {
            crate::bg::withdraw_message(h);
        }
        self.rebuild();
        let n = items.len() as i64;
        let msg = if archive { plural(n, "Archived", "{n} archived", &[]) } else { plural(n, "Deleted", "{n} deleted", &[]) };
        let (me, me2, k2) = (self.clone(), self.clone(), keys.clone());
        self.win.toast_undo(
            &msg,
            move || {
                me.pending.borrow_mut().retain(|k| !k2.contains(k));
                me.rebuild();
            },
            move || {
                let (me, items, keys) = (me2.clone(), items.clone(), keys.clone());
                rt::spawn_local(async move {
                    let r = rt::run(async move { if archive { crate::actions::archive(items).await.map(|_| vec![]) } else { crate::actions::delete(items).await } }).await;
                    me.pending.borrow_mut().retain(|k| !keys.contains(k));
                    me.rebuild();
                    match r {
                        Ok(left) => crate::ui::widgets::ask_for_good(&me.win, left),
                        // Didn't work: they show again (the folder is read again too).
                        Err(e) => me.win.toast(&e.message()),
                    }
                });
            },
        );
    }

    fn open(&self, thread: &[MessageHeader]) {
        let h = &thread[0];
        if thread.len() > 1 {
            self.win.push(&crate::ui::inbox::conversation_page(&self.win, thread.to_vec()));
        } else {
            crate::ui::message::open(&self.win, &h.account_id, &h.folder, h.uid);
        }
    }

    fn update_selection_bar(self: &Rc<Self>) {
        let bar = &self.sel_bar;
        clear(bar);
        let chosen = self.chosen();
        let count = self.selection.borrow().len();
        let f_now = self.on_selection.borrow().clone();
        if let Some(f) = f_now {
            f(count);
        }
        if chosen.is_empty() {
            bar.set_visible(false);
            return;
        }
        bar.set_visible(true);
        let any_unread = chosen.iter().any(|h| !h.seen);
        let all_flagged = chosen.iter().all(|h| h.flagged);
        let can_archive = chosen.iter().all(|h| crate::actions::can_archive(&h.account_id, &h.folder));
        let one_account = chosen.iter().map(|h| h.account_id.as_str()).collect::<HashSet<_>>().len() == 1;
        let me = self.clone();
        bar.append(&bar_action(if any_unread { "mailctrl-mark-read-symbolic" } else { "mailctrl-mark-unread-symbolic" }, if any_unread { t("Read") } else { t("Unread") }, if any_unread { t("Mark as read") } else { t("Mark as unread") }, move || {
            let sel = me.chosen();
            me.clear_selection();
            if any_unread {
                for h in &sel {
                    crate::bg::withdraw_message(h);
                }
            }
            me.run(crate::actions::set_seen(sel, any_unread));
        }));
        let me = self.clone();
        bar.append(&bar_action("mailctrl-flag-symbolic", if all_flagged { t("Unflag") } else { t("Flag") }, if all_flagged { t("Unflag") } else { t("Flag") }, move || {
            let sel = me.chosen();
            me.clear_selection();
            me.run(crate::actions::set_flagged(sel, !all_flagged));
        }));
        if can_archive {
            let me = self.clone();
            bar.append(&bar_action("mailctrl-archive-symbolic", t("Archive"), t("Archive"), move || {
                let sel = me.chosen();
                me.clear_selection();
                me.archive_or_delete(sel, true);
            }));
        }
        let me = self.clone();
        bar.append(&bar_action("user-trash-symbolic", t("Delete"), t("Delete"), move || {
            let sel = me.chosen();
            me.clear_selection();
            me.archive_or_delete(sel, false);
        }));
        if one_account {
            let me = self.clone();
            bar.append(&bar_action("view-more-symbolic", t("More"), t("More"), move || me.more()));
        }
    }

    /// Move to…, Snooze and Move to Junk for the selected messages.
    fn more(self: &Rc<Self>) {
        let chosen = self.chosen();
        if chosen.is_empty() {
            return;
        }
        let junk = chosen.iter().all(|h| crate::actions::can_junk(&h.account_id, &h.folder));
        let mut acts: Vec<(&str, &str, Rc<dyn Fn()>)> = vec![];
        let me = self.clone();
        acts.push(("folder-symbolic", t("Move to…"), Rc::new(move || {
            let items = me.chosen();
            let me2 = me.clone();
            let (acc, ex): (String, HashSet<String>) = (items[0].account_id.clone(), items.iter().map(|h| h.folder.clone()).collect());
            folder_picker(&me.win, &acc, ex, move |target| {
                me2.clear_selection();
                me2.run(crate::actions::move_to(items.clone(), target.full_name));
            });
        })));
        if self.cfg.hide_snoozed {
            let me = self.clone();
            acts.push(("mailctrl-snooze-symbolic", t("Snooze"), Rc::new(move || {
                let items = me.chosen();
                let me2 = me.clone();
                crate::ui::when::pick(&me.win, t("Snooze"), move |until| {
                    me2.clear_selection();
                    if let Err(why) = crate::actions::snooze(&items, until) {
                        me2.win.toast_long(why);
                    }
                });
            })));
        }
        if junk {
            let me = self.clone();
            acts.push(("mail-mark-junk-symbolic", t("Move to Junk"), Rc::new(move || {
                let items = me.chosen();
                me.clear_selection();
                for h in &items {
                    crate::bg::withdraw_message(h);
                }
                me.run(crate::actions::junk(items));
            })));
        }
        action_sheet(&self.win, &plural(chosen.len() as i64, "{n} selected", "{n} selected", &[]), None, acts);
    }
}

fn clear_list(l: &gtk::ListBox) {
    while let Some(c) = l.first_child() {
        l.remove(&c);
        crate::ui::release::removed(&c);
    }
}

fn swipe_bg(action: SwipeAction, h: &MessageHeader, align: gtk::Align) -> gtk::Box {
    let b = hbox(10);
    b.add_css_class("swipe-bg");
    let (icon, label, destructive) = match action {
        SwipeAction::None => ("", "", false),
        SwipeAction::Read => {
            if h.seen {
                ("mailctrl-mark-unread-symbolic", t("Mark as unread"), false)
            } else {
                ("mailctrl-mark-read-symbolic", t("Mark as read"), false)
            }
        }
        SwipeAction::Flag => ("mailctrl-flag-symbolic", if h.flagged { t("Unflag") } else { t("Flag") }, false),
        SwipeAction::Archive => ("mailctrl-archive-symbolic", t("Archive"), false),
        SwipeAction::Delete => ("user-trash-symbolic", t("Delete"), true),
    };
    if destructive {
        b.add_css_class("destructive");
    }
    let inner = hbox(10);
    inner.set_halign(align);
    inner.set_hexpand(true);
    inner.set_margin_start(20);
    inner.set_margin_end(20);
    if !icon.is_empty() {
        inner.append(&gtk::Image::from_icon_name(icon));
        inner.append(&gtk::Label::builder().label(label.to_uppercase()).css_classes(["status"]).build());
    }
    b.append(&inner);
    b
}

/// `name` under the icon (short), `what` in full for the tooltip and the screen reader.
fn bar_action(icon: &str, name: &str, what: &str, on: impl Fn() + 'static) -> gtk::Button {
    let c = vbox(2);
    c.append(&gtk::Image::from_icon_name(icon));
    c.append(&gtk::Label::builder().label(name.to_uppercase()).css_classes(["status"]).ellipsize(gtk::pango::EllipsizeMode::End).build());
    let b = gtk::Button::builder().child(&c).css_classes(["flat"]).tooltip_text(what).build();
    b.update_property(&[gtk::accessible::Property::Label(what)]);
    b.connect_clicked(move |_| on());
    b
}

/// A sheet of actions (ActionSheet in Ui.kt): a title, an optional subtitle, and rows to tap.
pub fn action_sheet(win: &Window, title: &str, subtitle: Option<&str>, acts: Vec<(&str, &str, Rc<dyn Fn()>)>) {
    let b = vbox(4);
    b.set_margin_start(12);
    b.set_margin_end(12);
    b.set_margin_bottom(16);
    if let Some(s) = subtitle {
        b.append(&label(s, &["dim-label"]));
    }
    let g = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    b.append(&g);
    let d = sheet(win.widget(), title, &b);
    for (icon, text, f) in acts {
        let d2 = d.clone();
        let r = action_row(text, None, Some(icon), move || {
            d2.close();
            f();
        });
        g.append(&r);
    }
}

/// Picks a folder of one account (Move to…).
pub fn folder_picker(win: &Window, account: &str, exclude: HashSet<String>, on_pick: impl Fn(FolderInfo) + 'static) {
    let b = vbox(8);
    b.set_margin_start(12);
    b.set_margin_end(12);
    b.set_margin_bottom(16);
    let g = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    b.append(&g);
    let d = sheet(win.widget(), t("Move to…"), &b);
    let on_pick = Rc::new(on_pick);
    let fill = {
        let (g, d, on_pick, exclude, b) = (g.clone(), d.clone(), on_pick.clone(), exclude.clone(), b.clone());
        move |list: Vec<FolderInfo>| {
            clear_list(&g);
            let list: Vec<FolderInfo> = list.into_iter().filter(|f| f.selectable && !exclude.contains(&f.full_name)).collect();
            if list.is_empty() {
                b.append(&label(t("No folders yet. Pull down to refresh."), &["dim-label"]));
            }
            for f in list {
                let (d, on_pick, f2) = (d.clone(), on_pick.clone(), f.clone());
                g.append(&action_row(&folder_name(&f), None, Some(folder_icon(f.role)), move || {
                    d.close();
                    on_pick(f2.clone());
                }));
            }
        }
    };
    let cached = crate::data::cache::folders(account);
    if !cached.is_empty() {
        fill(cached);
    } else {
        let sp = spinner();
        b.append(&sp);
        let a = account.to_string();
        rt::spawn_local(async move {
            let r = rt::run(async move { crate::actions::refresh_folders(&a).await }).await;
            sp.set_visible(false);
            fill(r.unwrap_or_default());
        });
    }
}

pub fn folder_icon(role: crate::mail::FolderRole) -> &'static str {
    use crate::mail::FolderRole::*;
    match role {
        Inbox => "mailctrl-inbox-symbolic",
        Sent => "mail-send-symbolic",
        Drafts => "mailctrl-drafts-symbolic",
        Trash => "user-trash-symbolic",
        Junk => "mail-mark-junk-symbolic",
        Archive | All => "mailctrl-archive-symbolic",
        Flagged => "mailctrl-flag-symbolic",
        Other => "folder-symbolic",
    }
}

/// The folder's name, with the special folders in your language.
pub fn folder_name(f: &FolderInfo) -> String {
    use crate::mail::FolderRole::*;
    match f.role {
        Inbox => t("Inbox").into(),
        Sent => t("Sent").into(),
        Drafts => t("Drafts").into(),
        Trash => t("Trash").into(),
        Junk => t("Junk").into(),
        _ => f.name.clone(),
    }
}

/// A selection header: the count and a close button, in place of the tab's title.
pub fn selection_title(count: usize, on_close: impl Fn() + 'static) -> gtk::Box {
    // SelectionTitle: a square close button, then the count in the title style.
    let b = hbox(14);
    let x = gtk::Button::builder().icon_name("window-close-symbolic").css_classes(["square-button"]).valign(gtk::Align::Center).tooltip_text(t("Close")).build();
    x.connect_clicked(move |_| on_close());
    b.append(&x);
    b.append(&gtk::Label::builder().label(plural(count as i64, "{n} selected", "{n} selected", &[])).css_classes(["back-title"]).build());
    b
}
