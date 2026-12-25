// SPDX-License-Identifier: GPL-3.0-only
//! Drafts on this phone (DraftsScreen.kt) and "Scheduled and snoozed" (LaterScreen.kt).

use adw::prelude::*;
use gtk::glib;

use crate::data::unopened::{self, Kind};
use crate::data::{drafts, later};
use crate::events::Event;
use crate::i18n::{f, plural, t};
use crate::ui::fmt;
use crate::ui::widgets::*;
use crate::ui::window::Window;
use crate::ui::you::sub_page;

pub fn drafts_page(win: &Window) -> adw::NavigationPage {
    let col = column();
    let build = {
        let (w, col) = (win.clone(), col.clone());
        move || {
            clear(&col);
            let list = drafts::all();
            let said = say_unopened(&col, Kind::Drafts);
            if list.is_empty() && said {
                return;
            }
            if list.is_empty() {
                col.append(&empty("mailctrl-drafts-symbolic", t("No drafts"), t("Messages you start but don't send are kept here, with their attachments.")));
                return;
            }
            let g = group(None, None);
            for d in list {
                let to = d.to_text.clone().unwrap_or_else(|| d.to.iter().map(|a| a.display()).collect::<Vec<_>>().join(", "));
                let subject = if d.subject.trim().is_empty() { t("(no subject)").to_string() } else { d.subject.clone() };
                let r = adw::ActionRow::builder().title(glib::markup_escape_text(&subject)).subtitle(glib::markup_escape_text(&format!("{}\n{}", if to.trim().is_empty() { t("(no recipients)").to_string() } else { to }, fmt::short_time(d.updated)))).activatable(true).build();
                r.set_subtitle_lines(2);
                if drafts::is_unsaved(&d.id) {
                    r.set_subtitle(&format!("{}\n{}", r.subtitle().unwrap_or_default(), glib::markup_escape_text(t("This draft can't be saved right now. It's only there as long as MailCtrl stays open."))));
                    r.set_subtitle_lines(0);
                }
                let (w2, id) = (w.clone(), d.id.clone());
                r.connect_activated(move |_| crate::ui::compose::open(&w2, crate::ui::compose::Mode::Draft(id.clone())));
                let del = gtk::Button::builder().icon_name("user-trash-symbolic").tooltip_text(t("Delete")).css_classes(["flat"]).valign(gtk::Align::Center).build();
                let (w2, id) = (w.clone(), d.id.clone());
                del.connect_clicked(move |_| {
                    let id = id.clone();
                    confirm(w2.widget(), t("Discard this draft?"), t("What you wrote is deleted from the phone."), t("Discard"), true, move || {
                        drafts::delete(&id);
                        crate::data::draft_files::tidy();
                        crate::events::emit(Event::Later);
                    });
                });
                r.add_suffix(&del);
                g.add(&r);
            }
            col.append(&g);
        }
    };
    build();
    let page = sub_page(t("Drafts on this phone"), &scrolled(&col));
    crate::events::listen_while(&page, move |_, e| {
        if matches!(e, Event::Later) {
            build();
        }
    });
    page
}

/// How many can't be opened now, and how many never again. True when there are any.
fn say_unopened(col: &gtk::Box, kind: Kind) -> bool {
    let (now, lost) = (unopened::now(kind), unopened::lost(kind));
    if now > 0 {
        let text = match kind {
            Kind::Drafts => plural(now as i64, "{n} draft can't be opened on this phone right now. It is kept as it is, and MailCtrl tries again each time it starts.", "{n} drafts can't be opened on this phone right now. They are kept as they are, and MailCtrl tries again each time it starts.", &[]),
            Kind::Messages => plural(now as i64, "{n} message to send later can't be opened on this phone right now, so it isn't sent. It is kept as it is, and MailCtrl tries again each time it starts.", "{n} messages to send later can't be opened on this phone right now, so they aren't sent. They are kept as they are, and MailCtrl tries again each time it starts.", &[]),
        };
        col.append(&label(&text, &["banner-error"]));
    }
    if lost > 0 {
        let text = match kind {
            Kind::Drafts => plural(lost as i64, "{n} draft can't be opened any more: this phone's keyring lost the key for it. It's kept as it is.", "{n} drafts can't be opened any more: this phone's keyring lost the key for them. They're kept as they are.", &[]),
            Kind::Messages => crate::bg::lost_messages(lost),
        };
        let b = vbox(6);
        b.append(&label(&text, &["banner-error"]));
        let ok = gtk::Button::builder().label(t("Don't show this again")).css_classes(["flat"]).halign(gtk::Align::End).build();
        ok.connect_clicked(move |_| {
            unopened::seen(kind);
            crate::events::emit(Event::Later);
        });
        b.append(&ok);
        col.append(&b);
    }
    now + lost > 0
}

pub fn later_page(win: &Window) -> adw::NavigationPage {
    let col = column();
    let build = {
        let (w, col) = (win.clone(), col.clone());
        move || {
            clear(&col);
            let items = later::items();
            let snoozed = later::snoozed();
            let mut said = say_unopened(&col, Kind::Messages);
            if later::read_snoozed().is_err() {
                col.append(&label(t("The list of snoozed messages can't be opened on this phone right now. They show in their folders."), &["banner-error"]));
                said = true;
            }
            if said && items.as_ref().is_ok_and(|v| v.is_empty()) && snoozed.is_empty() {
                return;
            }
            if items.as_ref().is_ok_and(|v| v.is_empty()) && snoozed.is_empty() {
                col.append(&empty("mailctrl-schedule-symbolic", t("Nothing scheduled or snoozed"), t("Messages you send later and messages you snooze show here.")));
                return;
            }
            match &items {
                // (Said above.)
                Err(()) => {}
                Ok(v) if !v.is_empty() => {
                    let g = group(Some(t("Sent later")), Some(t("Kept on this phone exactly as they will be sent, encrypted with a key from your keyring (not with the app PIN, so they can go out while MailCtrl is locked). MailCtrl sends them while it runs, also with its window closed; one may go out a little late while the phone sleeps.")));
                    let now = crate::mail::now_ms();
                    for item in v {
                        let subject = if item.draft.subject.trim().is_empty() { t("(no subject)").to_string() } else { item.draft.subject.clone() };
                        let to = item.draft.to.iter().chain(&item.draft.cc).chain(&item.draft.bcc).map(|a| a.display()).collect::<Vec<_>>().join(", ");
                        let when = item.error.clone().unwrap_or_else(|| if item.send_at <= now || item.waits > 0 { t("Waiting for a connection; it goes out as soon as the phone is online").into() } else { f("Sends {when}", &[("when", &fmt::short_when(item.send_at))]) });
                        let r = adw::ActionRow::builder().title(glib::markup_escape_text(&subject)).subtitle(glib::markup_escape_text(&format!("{}\n{when}", f("to {list}", &[("list", &if to.is_empty() { "—".into() } else { to })])))).build();
                        r.set_subtitle_lines(0);
                        let i = gtk::Image::from_icon_name("mailctrl-schedule-symbolic");
                        if item.error.is_some() {
                            i.add_css_class("error");
                        }
                        r.add_prefix(&i);
                        let send = gtk::Button::builder().icon_name("mail-send-symbolic").tooltip_text(t("Send now")).css_classes(["flat"]).valign(gtk::Align::Center).build();
                        let id = item.id.clone();
                        send.connect_clicked(move |_| crate::actions::send_now(&id));
                        r.add_suffix(&send);
                        let cancel = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(t("Cancel sending")).css_classes(["flat"]).valign(gtk::Align::Center).build();
                        let (w2, id, kept) = (w.clone(), item.id.clone(), item.draft.files_kept);
                        cancel.connect_clicked(move |_| {
                            let (w3, id) = (w2.clone(), id.clone());
                            confirm(w2.widget(), t("Cancel sending this message?"), if kept { t("It becomes a draft again, with its attachments.") } else { t("It becomes a draft again. If it had attachments, add them again before you send it: an earlier version of MailCtrl didn't keep them with it.") }, t("Cancel sending"), true, move || match crate::actions::take_back(&id) {
                                Ok(d) => crate::ui::compose::open(&w3, crate::ui::compose::Mode::Draft(d.id)),
                                Err(why) => w3.toast(why),
                            });
                        });
                        r.add_suffix(&cancel);
                        g.add(&r);
                    }
                    col.append(&g);
                }
                _ => {}
            }
            if !snoozed.is_empty() {
                let g = group(Some(t("Snoozed")), Some(t("Hidden from the lists on this phone until then. Nothing changes on the mail server, so other mail apps keep showing them.")));
                for z in snoozed {
                    let subject = if z.subject.trim().is_empty() { t("(no subject)").to_string() } else { z.subject.clone() };
                    let from = if z.from.trim().is_empty() { t("Unknown sender").to_string() } else { z.from.clone() };
                    let r = adw::ActionRow::builder().title(glib::markup_escape_text(&subject)).subtitle(glib::markup_escape_text(&format!("{from}\n{}", f("Until {when}", &[("when", &fmt::short_when(z.until))])))).activatable(true).build();
                    r.set_subtitle_lines(3);
                    r.add_prefix(&gtk::Image::from_icon_name("mailctrl-snooze-symbolic"));
                    let (w2, z2) = (w.clone(), z.clone());
                    r.connect_activated(move |_| crate::ui::message::open(&w2, &z2.account_id, &z2.folder, z2.uid));
                    let wake = gtk::Button::builder().icon_name("window-close-symbolic").tooltip_text(t("Show again now")).css_classes(["flat"]).valign(gtk::Align::Center).build();
                    let key = z.key();
                    let (a, fo) = (z.account_id.clone(), z.folder.clone());
                    wake.connect_clicked(move |_| {
                        later::wake(std::slice::from_ref(&key));
                        crate::events::emit(Event::Later);
                        crate::events::emit(Event::List { account: a.clone(), folder: fo.clone() });
                    });
                    r.add_suffix(&wake);
                    g.add(&r);
                }
                col.append(&g);
            }
        }
    };
    build();
    let page = sub_page(t("Scheduled and snoozed"), &scrolled(&col));
    crate::events::listen_while(&page, move |_, e| {
        if matches!(e, Event::Later) {
            build();
        }
    });
    page
}
