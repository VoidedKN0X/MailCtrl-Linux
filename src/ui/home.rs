// SPDX-License-Identifier: GPL-3.0-only
//! The three tabs on the floating pill tab bar (AppRoot.kt): Inbox, Folders and Search. The profile
//! button at the top right of every tab opens You.

use std::rc::Rc;

use adw::prelude::*;

use crate::i18n::t;
use crate::ui::window::Window;

/// The top of a main tab (TabTitle): the top bar with the "MailCtrl" wordmark, the tab's actions and
/// the profile button, then the tab's big title under it.
pub struct TabHead {
    pub hb: adw::HeaderBar,
    pub title_row: gtk::Box,
}

/// The profile button at the end of the main top bar (CtrlProfileButton): a square button that opens You,
/// with a small accent square while instant notifications through ntfy are on.
pub fn profile_button(win: &Window) -> gtk::Widget {
    let b = gtk::Button::builder().icon_name("avatar-default-symbolic").css_classes(["square-button"]).tooltip_text(t("You")).valign(gtk::Align::Center).build();
    let w = win.clone();
    b.connect_clicked(move |_| w.push(&crate::ui::you::page(&w)));
    let o = gtk::Overlay::new();
    o.set_child(Some(&b));
    o.set_valign(gtk::Align::Center);
    let badge = gtk::Box::builder().css_classes(["profile-badge"]).halign(gtk::Align::End).valign(gtk::Align::End).can_target(false).build();
    let p = crate::data::prefs::load();
    badge.set_visible(p.notify_enabled && p.push_enabled && !p.ntfy_topic.is_empty());
    o.add_overlay(&badge);
    o.upcast()
}

/// The floating tab bar (CtrlBottomBar): a pill only as wide as its tabs, centred, in the see-through
/// bar tone with a thin edge and a soft shadow. The selected tab is a soft pill of a deeper accent tone
/// with its icon and name; the others show just their icon.
fn tab_bar(stack: &adw::ViewStack, tabs: &[(&'static str, &'static str, &'static str)]) -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    bar.add_css_class("ctrl-tabbar");
    bar.set_halign(gtk::Align::Center);
    bar.set_valign(gtk::Align::End);
    let mut parts: Vec<(&'static str, gtk::Button, gtk::Label)> = vec![];
    for (name, title, icon_name) in tabs {
        let img = gtk::Image::from_icon_name(icon_name);
        img.set_pixel_size(20);
        let label = gtk::Label::builder().label(*title).css_classes(["ctrl-tab-label"]).ellipsize(gtk::pango::EllipsizeMode::End).build();
        let inner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        inner.set_halign(gtk::Align::Center);
        inner.append(&img);
        inner.append(&label);
        let b = gtk::Button::builder().child(&inner).css_classes(["ctrl-tab"]).tooltip_text(*title).build();
        b.update_property(&[gtk::accessible::Property::Label(title)]);
        let (st, n) = (stack.clone(), *name);
        b.connect_clicked(move |_| {
            if st.visible_child_name().as_deref() != Some(n) {
                crate::haptic::haptic(crate::app_id(), crate::haptic::TOUCH);
            } else if let Some(page) = st.visible_child() {
                // The tab you are on: back to the top of its list.
                to_top(&page);
            }
            st.set_visible_child_name(n);
        });
        bar.append(&b);
        super::widgets::tab_fits(&bar, &label);
        parts.push((name, b, label));
    }
    let update = move |st: &adw::ViewStack| {
        let cur = st.visible_child_name();
        for (name, b, label) in &parts {
            let sel = cur.as_deref() == Some(*name);
            if sel {
                b.add_css_class("selected");
            } else {
                b.remove_css_class("selected");
            }
            label.set_visible(sel);
            b.set_has_tooltip(!sel);
        }
    };
    update(stack);
    stack.connect_visible_child_name_notify(update);
    bar
}

pub fn page(win: &Window) -> adw::NavigationPage {
    let stack = adw::ViewStack::new();
    // (Each tab as high as it needs to be, not as the highest of them.)
    stack.set_vhomogeneous(false);
    let tabs: [(&'static str, &'static str, &'static str); 3] = [
        ("inbox", t("Inbox"), "mailctrl-inbox-symbolic"),
        ("folders", t("Folders"), "mailctrl-folders-symbolic"),
        ("search", t("Search"), "mailctrl-search-symbolic"),
    ];
    let mut headers = vec![];
    for (name, title, icon) in tabs {
        let hb = adw::HeaderBar::builder().css_classes(["ctrl-topbar"]).build();
        // CtrlWordmark: "MailCtrl", titleSmall in the muted tone.
        hb.pack_start(&gtk::Label::builder().label("MailCtrl").css_classes(["wordmark"]).build());
        hb.pack_end(&profile_button(win));
        let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        title_row.add_css_class("tab-head");
        crate::ui::room::only_with(win.widget(), &title_row);
        let head = TabHead { hb: hb.clone(), title_row: title_row.clone() };
        let content: gtk::Widget = match name {
            "inbox" => crate::ui::inbox::tab(win, &head),
            "folders" => crate::ui::folders::tab(win, &head),
            _ => crate::ui::search::tab(win, &head),
        };
        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&hb);
        tv.add_top_bar(&title_row);
        tv.set_content(Some(&content));
        stack.add_titled_with_icon(&tv, Some(name), title, icon);
        headers.push(hb);
    }
    // With a keyboard: write and search.
    let w = win.clone();
    crate::ui::widgets::on_keys(&stack, "<Control>n", move || crate::ui::compose::open(&w, crate::ui::compose::Mode::New { account: None, to: None }));
    let st = stack.clone();
    crate::ui::widgets::on_keys(&stack, "<Control>f", move || st.set_visible_child_name("search"));
    let bar = tab_bar(&stack, &tabs);
    // The bar floats over the page with the mail blurred behind it (blurbar.rs).
    // What the bar blurs gets the page colour, so nothing sharp shows through the blur.
    stack.add_css_class("ctrl-blur-source");
    let bar = crate::ui::blurbar::BlurBar::new(&bar, &stack, 999.0, false);
    // The open tab's list scrolls under the bar: the bar follows it with the blur it has and blurs
    // again when it stops (blurbar v5 tracker), instead of a GPU round trip every frame.
    track_tab_list(&bar, &stack);
    bar.set_halign(gtk::Align::Center);
    bar.set_valign(gtk::Align::End);
    // (Room around the bar, here and not in the CSS: a CSS margin lies inside the BlurBar, which would take the taps there.)
    bar.set_margin_start(20);
    bar.set_margin_end(20);
    bar.set_margin_bottom(12);
    let holder = crate::ui::through::vertical(0);
    holder.set_halign(gtk::Align::Center);
    holder.set_valign(gtk::Align::End);
    holder.append(&bar);
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&stack));
    overlay.add_overlay(&holder);
    crate::ui::room::bar(win.widget(), &holder);
    win.hooks().selecting = Some(Rc::new(move |on| holder.set_visible(!on)));
    // MAILCTRL_TEST_FRAMES=12 (test instances): after 12 s, scrolls the visible tab for 4 s and prints
    // the frame times (with or without blur: CTRL_BLUR=0).
    #[cfg(feature = "testhooks")]
    crate::ui::frametest::schedule(&stack, "MAILCTRL_TEST_FRAMES");
    // Tablets and landscape: the tabs move to the header.
    let wide = adw::Breakpoint::new(adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MinWidth, 700.0, adw::LengthUnit::Sp));
    wide.add_setter(&bar, "visible", Some(&false.to_value()));
    for h in &headers {
        let top = adw::ViewSwitcher::builder().stack(&stack).policy(adw::ViewSwitcherPolicy::Wide).visible(false).build();
        h.set_title_widget(Some(&top));
        wide.add_setter(&top, "visible", Some(&true.to_value()));
    }
    win.widget().add_breakpoint(wide);
    {
        let s = stack.clone();
        win.hooks().select_tab = Some(Rc::new(move |name: &str| s.set_visible_child_name(name)));
    }
    // For checking screens on a device: MAILCTRL_TAB=folders, MAILCTRL_PAGE=you|settings|…
    if let Ok(tab) = crate::hook!("MAILCTRL_TAB") {
        stack.set_visible_child_name(&tab);
    }
    if let Ok(p) = crate::hook!("MAILCTRL_PAGE") {
        crate::unhook!("MAILCTRL_PAGE");
        let w = win.clone();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(600), move || {
            // Never past the lock screen.
            if !crate::data::lock::is_locked() {
                crate::ui::you::open_named(&w, &p);
            }
        });
    }
    // MAILCTRL_TEST_SOAK=<secs> (test builds): every few seconds the next tab or screen, for long runs.
    #[cfg(feature = "testhooks")]
    {
        use crate::ui::soak::Step;
        let mut steps: Vec<Step> = vec![];
        for tab in ["inbox", "folders", "search"] {
            let s = stack.clone();
            steps.push((tab, Rc::new(move || s.set_visible_child_name(tab))));
        }
        for p in ["msg:INBOX:2", "settings", "folder:INBOX", "notifications", "msg:INBOX:5", "you", "later", "drafts", "write", "add", "account", "pgp", "pgpgen", "smime", "filters"] {
            let (w, s) = (win.clone(), stack.clone());
            steps.push((p, Rc::new(move || {
                s.set_visible_child_name("inbox");
                if !crate::data::lock::is_locked() {
                    crate::ui::you::open_named(&w, p);
                }
            })));
        }
        crate::ui::soak::start(win.widget(), "MAILCTRL_TEST_SOAK", "MAILCTRL_TEST_FONT", steps);
    }
    adw::NavigationPage::builder().title("MailCtrl").tag("home").child(&overlay).build()
}

/// The bar's blur follows the list of the open tab while it scrolls (blurbar v5 tracker).
fn track_tab_list(bar: &crate::ui::blurbar::BlurBar, stack: &adw::ViewStack) {
    let st = stack.downgrade();
    let cache: std::cell::RefCell<Option<(String, gtk::glib::WeakRef<gtk::ScrolledWindow>)>> = Default::default();
    bar.set_tracker(move || {
        let st = st.upgrade()?;
        let name = st.visible_child_name()?.to_string();
        let known = cache.borrow().as_ref().filter(|(n, _)| *n == name).and_then(|(_, w)| w.upgrade()).filter(|sw| sw.is_mapped());
        let sw = match known {
            Some(sw) => sw,
            None => {
                let sw = vertical_scroller(&st.visible_child()?)?;
                cache.replace(Some((name.clone(), sw.downgrade())));
                sw
            }
        };
        let key = name.bytes().fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b as u64));
        Some((0.0, -sw.vadjustment().value(), key))
    });
}

/// The first list on screen that scrolls up and down in `w`.
fn vertical_scroller(w: &gtk::Widget) -> Option<gtk::ScrolledWindow> {
    if let Some(sw) = w.downcast_ref::<gtk::ScrolledWindow>() {
        if sw.is_mapped() && sw.vscrollbar_policy() != gtk::PolicyType::Never {
            return Some(sw.clone());
        }
    }
    let mut c = w.first_child();
    while let Some(ch) = c {
        if ch.is_mapped() {
            if let Some(sw) = vertical_scroller(&ch) {
                return Some(sw);
            }
        }
        c = ch.next_sibling();
    }
    None
}

/// Scrolls the tab's main list back to its top (a tap on the tab that is already open): the first
/// scrolled list on screen under `page` that isn't at its top. Animated over a quarter of a second;
/// at once when animations are off or the way is long. At the top already: nothing happens.
fn to_top(page: &gtk::Widget) {
    use adw::prelude::*;
    let mut queue = std::collections::VecDeque::from([page.clone()]);
    while let Some(w) = queue.pop_front() {
        if !w.is_mapped() {
            continue;
        }
        if let Some(sc) = w.downcast_ref::<gtk::ScrolledWindow>() {
            let adj = sc.vadjustment();
            let from = adj.value();
            if from > adj.lower() {
                let animate = gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations()) && from - adj.lower() < 20.0 * adj.page_size().max(1.0);
                if animate {
                    let (a2, to) = (adj.clone(), adj.lower());
                    let target = adw::CallbackAnimationTarget::new(move |v| a2.set_value(v));
                    adw::TimedAnimation::builder().widget(sc).value_from(from).value_to(to).duration(250).easing(adw::Easing::EaseOutCubic).target(&target).build().play();
                } else {
                    adj.set_value(adj.lower());
                }
                return;
            }
        }
        let mut c = w.first_child();
        while let Some(x) = c {
            c = x.next_sibling();
            queue.push_back(x);
        }
    }
}
