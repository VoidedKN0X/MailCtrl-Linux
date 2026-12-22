// SPDX-License-Identifier: GPL-3.0-only
//! Names and e-mail addresses from the phone's address book, for recipient suggestions. Only when
//! that is switched on (Settings > Writing): off, MailCtrl doesn't touch it. evolution-data-server
//! holds the address books (GNOME Contacts, CardDAV accounts); MailCtrl asks it over the session bus,
//! only reads, and keeps the answer in memory alone.

use std::cell::RefCell;
use std::collections::HashMap;

use gtk::gio;
use gtk::glib::{self, variant::ToVariant};

use super::lists::MailedAddress;
use super::prefs;

const SOURCES: &str = "org.gnome.evolution.dataserver.Sources5";
const BOOKS: &str = "org.gnome.evolution.dataserver.AddressBook10";
/// More than this isn't read: the list is searched at every key press.
const MAX: usize = 20_000;

thread_local! {
    static PEOPLE: RefCell<Vec<MailedAddress>> = const { RefCell::new(Vec::new()) };
}

/// The addresses read last (none when switched off).
pub fn people() -> Vec<MailedAddress> {
    if prefs::load().suggest_contacts { PEOPLE.with(|p| p.borrow().clone()) } else { vec![] }
}

/// Reads the address books again, in the background; for when a message is being written.
pub fn refresh() {
    if !prefs::load().suggest_contacts {
        PEOPLE.with(|p| p.borrow_mut().clear());
        return;
    }
    glib::spawn_future_local(async {
        match read().await {
            Ok(l) => PEOPLE.with(|p| {
                p.replace(l);
            }),
            // Without an address book there is nothing to suggest from it; what was read before stays.
            Err(e) => eprintln!("mailctrl: the address book can't be read: {e}"),
        }
    });
}

async fn call(c: &gio::DBusConnection, dest: &str, path: &str, iface: &str, method: &str, args: Option<glib::Variant>) -> Result<glib::Variant, glib::Error> {
    c.call_future(Some(dest), path, iface, method, args.as_ref(), None, gio::DBusCallFlags::NONE, 20_000).await
}

async fn read() -> Result<Vec<MailedAddress>, glib::Error> {
    let c = gio::bus_get_future(gio::BusType::Session).await?;
    let objects = call(&c, SOURCES, "/org/gnome/evolution/dataserver/SourceManager", "org.freedesktop.DBus.ObjectManager", "GetManagedObjects", None).await?;
    type Objects = HashMap<glib::variant::ObjectPath, HashMap<String, HashMap<String, glib::Variant>>>;
    let objects: Objects = objects.child_value(0).get().unwrap_or_default();
    let text = |m: &HashMap<String, glib::Variant>, k: &str| m.get(k).and_then(|v| v.get::<String>()).unwrap_or_default();
    let books = objects
        .values()
        .filter_map(|o| o.get("org.gnome.evolution.dataserver.Source"))
        .filter(|s| is_address_book(&text(s, "Data")))
        .map(|s| text(s, "UID"));
    let mut out: Vec<MailedAddress> = vec![];
    let mut failed = None;
    for uid in books {
        // One book that doesn't open (an account that's gone) doesn't hide the others.
        match read_book(&c, &uid).await {
            Ok(cards) => {
                for card in cards {
                    for a in addresses(&card) {
                        if out.len() < MAX && !out.iter().any(|x| x.email.eq_ignore_ascii_case(&a.email)) {
                            out.push(a);
                        }
                    }
                }
            }
            Err(e) => failed = Some(e),
        }
    }
    match failed {
        Some(e) if out.is_empty() => Err(e),
        _ => Ok(out),
    }
}

async fn read_book(c: &gio::DBusConnection, uid: &str) -> Result<Vec<String>, glib::Error> {
    let r = call(c, BOOKS, "/org/gnome/evolution/dataserver/AddressBookFactory", "org.gnome.evolution.dataserver.AddressBookFactory", "OpenAddressBook", Some((uid,).to_variant())).await?;
    let (path, bus) = r.get::<(String, String)>().unwrap_or_default();
    let iface = "org.gnome.evolution.dataserver.AddressBook";
    call(c, &bus, &path, iface, "Open", None).await?;
    let r = call(c, &bus, &path, iface, "GetContactList", Some(("(exists \"email\")",).to_variant())).await;
    let _ = call(c, &bus, &path, iface, "Close", None).await;
    Ok(r?.child_value(0).get().unwrap_or_default())
}

/// `data`: a source's key file. An enabled address book has the group [Address Book].
fn is_address_book(data: &str) -> bool {
    let k = glib::KeyFile::new();
    k.load_from_data(data, glib::KeyFileFlags::NONE).is_ok() && k.has_group("Address Book") && k.boolean("Data Source", "Enabled").unwrap_or(true)
}

/// Every address on a vCard, with the card's name.
fn addresses(vcard: &str) -> Vec<MailedAddress> {
    let text = vcard.replace("\r\n", "\n").replace("\n ", "").replace("\n\t", "");
    let (mut name, mut emails) = (String::new(), vec![]);
    for l in text.lines() {
        let Some((key, value)) = l.split_once(':') else { continue };
        // "item1.EMAIL;TYPE=home"
        let key = key.split(';').next().unwrap_or("");
        let key = key.rsplit('.').next().unwrap_or("");
        if key.eq_ignore_ascii_case("FN") && name.is_empty() {
            name = plain(value);
        } else if key.eq_ignore_ascii_case("EMAIL") {
            emails.push(plain(value));
        }
    }
    let ok = |e: &String| e.contains('@') && !e.contains([' ', ',', ';', '<', '>']) && !crate::mail::has_control_chars(e);
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    emails.into_iter().filter(ok).map(|email| MailedAddress { email, name: name.trim().to_string(), count: 0, last: 0 }).collect()
}

/// A vCard value without its escapes.
fn plain(v: &str) -> String {
    let (mut out, mut it) = (String::new(), v.trim().chars());
    while let Some(c) = it.next() {
        match c {
            '\\' => match it.next() {
                Some('n' | 'N') => out.push(' '),
                Some(x) => out.push(x),
                None => {}
            },
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vcards() {
        let v = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Smith\\, Ann\r\nitem1.EMAIL;TYPE=home:ann@exam\r\n ple.org\r\nEMAIL;TYPE=work:ann.smith@example.com\r\nEMAIL:not an address\r\nTEL:+1 555 0100\r\nEND:VCARD";
        let a = addresses(v);
        assert_eq!(a.iter().map(|x| x.email.as_str()).collect::<Vec<_>>(), ["ann@example.org", "ann.smith@example.com"]);
        assert!(a.iter().all(|x| x.name == "Smith, Ann" && x.count == 0));
        assert!(addresses("BEGIN:VCARD\nFN:Bob\nEND:VCARD").is_empty());
    }

    #[test]
    fn sources() {
        assert!(is_address_book("[Data Source]\nDisplayName=Personal\nEnabled=true\nParent=local-stub\n\n[Address Book]\nBackendName=local\n"));
        assert!(!is_address_book("[Data Source]\nDisplayName=Old\nEnabled=false\n\n[Address Book]\nBackendName=local\n"));
        assert!(!is_address_book("[Data Source]\nDisplayName=Birthdays\nEnabled=true\n\n[Calendar]\nBackendName=contacts\n"));
    }
}
