// SPDX-License-Identifier: GPL-3.0-only
//! Two small encrypted lists (LocalLists.kt): the senders whose pictures always load, and the addresses
//! you've mailed (for recipient suggestions; those from the address book are in [super::addressbook]).

use serde::{Deserialize, Serialize};

use super::secret::SealedJson;
use crate::mail::{Address, has_control_chars};

fn pictures() -> SealedJson {
    SealedJson::new("picture_senders")
}

/// The addresses, lower case, in the order they were added.
pub fn picture_senders() -> Vec<String> {
    pictures().read().unwrap_or_default()
}

pub fn pictures_allowed(email: Option<&str>) -> bool {
    let Some(e) = email.map(|e| e.trim().to_lowercase()).filter(|e| !e.is_empty()) else { return false };
    picture_senders().contains(&e)
}

pub fn set_picture_sender(email: &str, always: bool) {
    let e = email.trim().to_lowercase();
    if e.is_empty() {
        return;
    }
    let mut v = picture_senders();
    v.retain(|x| *x != e);
    if always {
        v.push(e);
    }
    let n = v.len();
    if n > 2000 {
        v.drain(..n - 2000);
    }
    pictures().write(&v);
}

/// Someone you have sent mail to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MailedAddress {
    pub email: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "one")]
    pub count: u32,
    #[serde(default)]
    pub last: i64,
}

fn one() -> u32 {
    1
}

fn mailed_file() -> SealedJson {
    SealedJson::new("mailed_addresses")
}

pub fn mailed() -> Vec<MailedAddress> {
    mailed_file().read().unwrap_or_default()
}

/// What is being typed in an address field: the text after the last comma or semicolon.
pub fn token(field: &str) -> &str {
    let cut = field.rfind([',', ';']).map(|i| i + 1).unwrap_or(0);
    field[cut..].trim()
}

/// [field] with what's being typed replaced by [pick], ready for the next address.
pub fn complete(field: &str, pick: &MailedAddress) -> String {
    let cut = field.rfind([',', ';']).map(|i| i + 1).unwrap_or(0);
    let before = field[..cut].trim_end();
    let shown = if pick.name.trim().is_empty() { pick.email.clone() } else { format!("{} <{}>", pick.name.replace('"', ""), pick.email) };
    format!("{}{}, ", if before.is_empty() { String::new() } else { format!("{before} ") }, shown)
}

/// Up to [limit] of [known] that match what is typed: a name or address that starts with it (or has a word
/// starting with it), the ones mailed most often first. Addresses already in the field are left out.
pub fn suggest(known: &[MailedAddress], field: &str, limit: usize) -> Vec<MailedAddress> {
    let typed = token(field).to_lowercase();
    if typed.is_empty() || typed.contains('<') || typed.contains('>') {
        return vec![];
    }
    let already = field.to_lowercase();
    let mut v: Vec<MailedAddress> = known
        .iter()
        .filter(|a| {
            let email = a.email.to_lowercase();
            if email == typed || already.contains(&email) {
                return false;
            }
            email.starts_with(&typed)
                || email.split_once('@').is_some_and(|(_, d)| d.starts_with(&typed))
                || a.name.to_lowercase().split([' ', '.', '-', '_']).any(|w| w.starts_with(&typed))
        })
        .cloned()
        .collect();
    v.sort_by(|a, b| b.count.cmp(&a.count).then(b.last.cmp(&a.last)));
    v.truncate(limit);
    v
}

/// The people you mailed, then those of [contacts] you haven't mailed yet.
pub fn with_contacts(mut mailed: Vec<MailedAddress>, contacts: Vec<MailedAddress>) -> Vec<MailedAddress> {
    let have: std::collections::HashSet<String> = mailed.iter().map(|m| m.email.to_lowercase()).collect();
    mailed.extend(contacts.into_iter().filter(|c| !have.contains(&c.email.to_lowercase())));
    mailed
}

/// [known] with [sent] added: counted once more, with the newest name, and at most [max] kept.
pub fn record_into(known: Vec<MailedAddress>, sent: &[Address], now: i64, max: usize) -> Vec<MailedAddress> {
    let mut list = known;
    for a in sent {
        let email = a.email.trim();
        if email.is_empty() || has_control_chars(email) || has_control_chars(&a.name) {
            continue;
        }
        match list.iter_mut().find(|x| x.email.eq_ignore_ascii_case(email)) {
            Some(x) => {
                x.count += 1;
                x.last = now;
                if !a.name.trim().is_empty() {
                    x.name = a.name.trim().to_string();
                }
                x.email = email.to_string();
            }
            None => list.push(MailedAddress { email: email.to_string(), name: a.name.trim().to_string(), count: 1, last: now }),
        }
    }
    if list.len() > max {
        list.sort_by(|a, b| b.last.cmp(&a.last).then(b.count.cmp(&a.count)));
        list.truncate(max);
    }
    list
}

pub fn record(sent: &[Address]) {
    let v = record_into(mailed(), sent, crate::mail::now_ms(), 500);
    mailed_file().write(&v);
}

pub fn forget(email: &str) {
    let mut v = mailed();
    v.retain(|a| !a.email.eq_ignore_ascii_case(email));
    mailed_file().write(&v);
}

pub fn clear_mailed() {
    mailed_file().write(&Vec::<MailedAddress>::new());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suggestions() {
        let k = vec![
            MailedAddress { email: "ann@example.org".into(), name: "Ann Smith".into(), count: 3, last: 1 },
            MailedAddress { email: "bob@example.org".into(), name: "".into(), count: 1, last: 2 },
        ];
        assert_eq!(suggest(&k, "smi", 4).len(), 1);
        // The address book adds only who isn't there yet, after the people you mailed.
        let c = |email: &str| MailedAddress { email: email.into(), name: "Smithers".into(), count: 0, last: 0 };
        let all = with_contacts(k.clone(), vec![c(&k[0].email.to_uppercase()), c("new@example.net")]);
        assert_eq!(all.len(), k.len() + 1);
        assert_eq!(suggest(&all, "smi", 4).last().unwrap().email, "new@example.net");
        assert_eq!(suggest(&k, "ann@example.org, b", 4)[0].email, "bob@example.org");
        assert_eq!(complete("x@y.z, an", &k[0]), "x@y.z, Ann Smith <ann@example.org>, ");
    }
}
