// SPDX-License-Identifier: GPL-3.0-only
//! You (YouScreen in SettingsScreens.kt): your accounts, settings, notifications, what's scheduled and
//! snoozed, drafts, keys and certificates, and About.

use adw::prelude::*;

use crate::data::unopened::{self, Kind};
use crate::data::{accounts, drafts, later};
use crate::events::Event;
use crate::i18n::{f, plural, t};
use crate::ui::widgets::*;
use crate::ui::window::Window;

const SPONSOR_URL: &str = "https://github.com/sponsors/VoidedKN0X";
const REPO_URL: &str = "https://github.com/VoidedKN0X/MailCtrl-Linux";
const ISSUES_URL: &str = "https://github.com/VoidedKN0X/MailCtrl-Linux/issues";
const LICENCE_URL: &str = "https://www.gnu.org/licenses/gpl-3.0.html";

/// A pushed page with a header (ScreenTopBar: CtrlSubTopBar with the square back button).
pub fn sub_page(title: &str, child: &impl IsA<gtk::Widget>) -> adw::NavigationPage {
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&BackBar::new(title, None).hb);
    tv.set_content(Some(child));
    adw::NavigationPage::builder().title(title).child(&tv).build()
}

/// For checking screens on a device (MAILCTRL_PAGE).
pub fn open_named(w: &Window, name: &str) {
    match name {
        "toast" => w.toast_long("A message that is long enough to wrap over two lines"),
        "settings" => w.push(&crate::ui::settings::page(w)),
        "notifications" => w.push(&crate::ui::notifications::page(w)),
        "later" => w.push(&crate::ui::later::later_page(w)),
        "drafts" => w.push(&crate::ui::later::drafts_page(w)),
        "pgp" => w.push(&crate::ui::pgp::keys_page(w)),
        "pgpgen" => w.push(&crate::ui::pgp::generate_page(w, None)),
        "smime" => w.push(&crate::ui::smime::certs_page(w)),
        "add" => w.push(&crate::ui::setup::page(w, None, false)),
        "write" => crate::ui::compose::open(w, crate::ui::compose::Mode::New { account: None, to: None }),
        "lockon" => crate::ui::lock::enable(w),
        "lockoff" => crate::ui::lock::disable(w),
        "filters" => {
            if let Some(a) = accounts::all().first() {
                w.push(&crate::ui::filters::page(w, &a.id));
            }
        }
        n if n.starts_with("account") => {
            if let Some(a) = accounts::all().first() {
                w.push(&crate::ui::setup::page(w, Some(a.id.clone()), false));
            }
        }
        n if n.starts_with("msg:") => {
            // msg:<folder>:<uid> of the first account.
            let mut it = n[4..].rsplitn(2, ':');
            let uid = it.next().and_then(|u| u.parse().ok()).unwrap_or(1);
            let folder = it.next().unwrap_or("INBOX").to_string();
            if let Some(a) = accounts::all().first() {
                crate::ui::message::open(w, &a.id, &folder, uid);
            }
        }
        n if n.starts_with("snooze:") => {
            // snooze:<uid> of the first account's inbox, for one minute.
            if let (Some(a), Ok(uid)) = (accounts::all().first(), n[7..].parse::<u32>()) {
                if let Some(h) = crate::data::cache::header(&a.id, "INBOX", uid) {
                    let _ = crate::actions::snooze(&[h], crate::mail::now_ms() + 60_000);
                }
            }
        }
        n if n.starts_with("folder:") => {
            if let Some(a) = accounts::all().first() {
                w.push(&crate::ui::inbox::folder_page(w, &a.id, &n[7..]));
            }
        }
        _ => w.push(&page(w)),
    }
}

/// The line under "Drafts on this phone" and "Scheduled and snoozed", with a word about what can't be opened.
pub fn some_unopened(line: String, kind: Kind) -> String {
    let snoozes = kind == Kind::Messages && later::read_snoozed().is_err();
    if unopened::now(kind) > 0 || snoozes {
        format!("{line}\n{}", t("Some can't be opened right now"))
    } else if unopened::lost(kind) > 0 {
        format!("{line}\n{}", t("Some can't be opened any more"))
    } else {
        line
    }
}

pub fn page(win: &Window) -> adw::NavigationPage {
    let col = column();
    let build = {
        let (w, col) = (win.clone(), col.clone());
        move || {
            clear(&col);
            let all = accounts::all();
            // The app tile (68, corners 22, the accent) with the name and the number of accounts.
            let head = hbox(16);
            head.set_margin_start(8);
            head.set_margin_bottom(10);
            let tile = gtk::Image::builder().icon_name("mailctrl-mail-symbolic").pixel_size(32).css_classes(["app-tile"]).build();
            head.append(&tile);
            let names = vbox(4);
            names.set_valign(gtk::Align::Center);
            names.append(&label("MailCtrl", &["you-name"]));
            names.append(&label(&plural(all.len() as i64, "{n} account", "{n} accounts", &[]), &["data"]));
            head.append(&names);
            col.append(&head);
            let g = group(Some(t("Accounts")), None);
            for a in &all {
                let mut sub = vec![];
                if a.email != a.title() {
                    sub.push(a.email.clone());
                }
                if a.needs_password {
                    sub.push(t("Password needed").into());
                }
                if a.unencrypted() {
                    sub.push(t("Unencrypted").into());
                }
                let (w2, id) = (w.clone(), a.id.clone());
                let r = nav_row(&a.title(), Some(&sub.join(" · ")), None, move || w2.push(&crate::ui::setup::page(&w2, Some(id.clone()), false)));
                let tile = row_tile("avatar-default-symbolic");
                tile.add_css_class(&format!("ink{}", accounts::color_index(a)));
                r.add_prefix(&tile);
                g.add(&r);
            }
            let w2 = w.clone();
            g.add(&nav_row(t("Add account"), None, Some("list-add-symbolic"), move || w2.push(&crate::ui::setup::page(&w2, None, false))));
            col.append(&g);
            let g = group(None, None);
            let w2 = w.clone();
            g.add(&nav_row(t("Settings"), None, Some("emblem-system-symbolic"), move || w2.push(&crate::ui::settings::page(&w2))));
            let w2 = w.clone();
            g.add(&nav_row(t("Notifications"), Some(&crate::ui::notifications::summary()), Some("preferences-system-notifications-symbolic"), move || w2.push(&crate::ui::notifications::page(&w2))));
            let now = crate::mail::now_ms();
            let waiting = later::items().unwrap_or_default().iter().filter(|i| !i.undo || i.error.is_some() || i.send_at <= now || i.waits > 0).count();
            let w2 = w.clone();
            g.add(&nav_row(t("Scheduled and snoozed"), Some(&some_unopened(f("{scheduled} to send later, {snoozed} snoozed", &[("scheduled", &waiting), ("snoozed", &later::snoozed().len())]), Kind::Messages)), Some("mailctrl-schedule-symbolic"), move || w2.push(&crate::ui::later::later_page(&w2))));
            let w2 = w.clone();
            g.add(&nav_row(t("Drafts on this phone"), Some(&some_unopened(f("{n} kept, encrypted on the phone", &[("n", &drafts::count())]), Kind::Drafts)), Some("mailctrl-drafts-symbolic"), move || w2.push(&crate::ui::later::drafts_page(&w2))));
            let w2 = w.clone();
            g.add(&nav_row(t("OpenPGP keys"), Some(t("Your keys and your contacts' keys, to encrypt and sign mail")), Some("mailctrl-key-symbolic"), move || w2.push(&crate::ui::pgp::keys_page(&w2))));
            let w2 = w.clone();
            g.add(&nav_row(t("S/MIME certificates"), Some(t("Your certificate and your contacts' certificates")), Some("application-certificate-symbolic"), move || w2.push(&crate::ui::smime::certs_page(&w2))));
            col.append(&g);
            let g = group(Some(t("About")), None);
            for (title, sub, icon, url) in [
                (t("Report a bug"), t("Found a problem or have an idea? Open an issue on GitHub"), "dialog-warning-symbolic", ISSUES_URL),
                (t("Source code"), "github.com/VoidedKN0X/MailCtrl-Linux", "text-x-generic-symbolic", REPO_URL),
                (t("Licence"), t("GNU General Public License v3.0"), "x-office-document-symbolic", LICENCE_URL),
            ] {
                let w2 = w.clone();
                g.add(&nav_row(title, Some(sub), Some(icon), move || open_uri(w2.widget(), url)));
            }
            col.append(&g);
            let w2 = w.clone();
            let support = pill(t("Support MailCtrl"), true, move |_| open_uri(w2.widget(), SPONSOR_URL));
            support.set_margin_top(8);
            support.set_halign(gtk::Align::Center);
            col.append(&support);
            let s = label(t("MailCtrl is free and open source. Sponsor development on GitHub"), &["caption", "dim-label"]);
            s.set_justify(gtk::Justification::Center);
            s.set_halign(gtk::Align::Center);
            col.append(&s);
            let b = label(&t("Google-free · Telemetry-free · ARM64").to_uppercase(), &["footer-badges"]);
            b.set_halign(gtk::Align::Center);
            b.set_justify(gtk::Justification::Center);
            b.set_margin_top(16);
            col.append(&b);
            let v = label(&f("MailCtrl {version} · VKNXWorks", &[("version", &env!("CARGO_PKG_VERSION"))]).to_uppercase(), &["data"]);
            v.set_halign(gtk::Align::Center);
            v.set_justify(gtk::Justification::Center);
            col.append(&v);
        }
    };
    build();
    // A square close button with "YOU" centred as a section label.
    let hb = adw::HeaderBar::builder().show_back_button(false).show_start_title_buttons(false).show_end_title_buttons(false).css_classes(["ctrl-backbar"]).build();
    let close = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(t("Close")).css_classes(["square-button"]).valign(gtk::Align::Center).action_name("navigation.pop").build();
    hb.pack_start(&close);
    hb.set_title_widget(Some(&gtk::Label::builder().label(t("You").to_uppercase()).css_classes(["section-label"]).build()));
    hb.pack_end(&gtk::Box::builder().width_request(44).build());
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&hb);
    tv.set_content(Some(&scrolled(&col)));
    let page = adw::NavigationPage::builder().title(t("You")).child(&tv).build();
    crate::events::listen_while(&page, move |_, e| {
        if matches!(e, Event::Accounts | Event::Later | Event::Settings | Event::Push) {
            build();
        }
    });
    page
}
