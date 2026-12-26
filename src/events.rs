// SPDX-License-Identifier: GPL-3.0-only
//! Changes the screens follow (Android's StateFlows): sent from any thread, delivered on the main loop
//! to whoever listens, until a listener says it's done (its screen is gone).

use std::cell::RefCell;
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A folder's message list changed.
    List { account: String, folder: String },
    /// An account's folders (or their counts) changed.
    Folders { account: String },
    /// Accounts were added, changed or removed.
    Accounts,
    /// Settings changed.
    Settings,
    /// Drafts, waiting or snoozed messages changed.
    Later,
    /// OpenPGP keys or S/MIME certificates changed.
    Keys,
    /// The open-connection (IDLE) or ntfy states changed.
    Push,
    /// Something you did to mail waits for a connection.
    Offline,
    /// The server refused something you did to mail without a connection.
    Refused,
    /// Something deleted without a connection is back in its list: there is no Trash ([crate::actions::take_no_trash]).
    /// Also when they are back as the server never answered completely.
    NoTrash,
    /// Something couldn't be kept, as the keyring hasn't given the key for it.
    NotKept,
    /// Something you changed couldn't be written on this phone, and is as it was.
    NotSaved,
    /// A message is held for the Undo seconds (or not any more).
    Undo,
}

static TX: OnceLock<async_channel::Sender<Event>> = OnceLock::new();

type Listener = Box<dyn Fn(&Event) -> bool>;

thread_local! {
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(vec![]) };
}

/// Call once on the main thread.
pub fn start() {
    let (tx, rx) = async_channel::unbounded::<Event>();
    let _ = TX.set(tx);
    gtk::glib::MainContext::default().spawn_local(async move {
        while let Ok(e) = rx.recv().await {
            // Bursts of the same change are delivered once.
            let mut batch = vec![e];
            while let Ok(more) = rx.try_recv() {
                if !batch.contains(&more) {
                    batch.push(more);
                }
            }
            for e in batch {
                let list = LISTENERS.with(|l| std::mem::take(&mut *l.borrow_mut()));
                let kept: Vec<Listener> = list.into_iter().filter(|f| f(&e)).collect();
                LISTENERS.with(|l| {
                    let mut cur = l.borrow_mut();
                    let added = std::mem::take(&mut *cur);
                    *cur = kept;
                    cur.extend(added);
                });
            }
        }
    });
}

pub fn emit(e: Event) {
    if let Some(tx) = TX.get() {
        let _ = tx.try_send(e);
    }
}

/// [f] runs on every change until it returns false.
pub fn listen(f: impl Fn(&Event) -> bool + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

/// Listens while [w]'s screen is open: [w] keeps [f] (release.rs ties it to the screen), the list
/// only weak references, so [f] may hold [w] and its screen without keeping them for ever.
pub fn listen_while<W: gtk::prelude::IsA<gtk::Widget>>(w: &W, f: impl Fn(&W, &Event) + 'static) {
    let weak = gtk::glib::object::ObjectExt::downgrade(w);
    let f: std::rc::Rc<dyn Fn(&W, &Event)> = std::rc::Rc::new(f);
    let f = crate::ui::release::tie(w, f);
    listen(move |e| match (weak.upgrade(), f.upgrade()) {
        (Some(w), Some(f)) => {
            f(&w, e);
            true
        }
        _ => false,
    });
}

/// [f] runs on every change while [owner]'s screen is open (see [listen_while]).
pub fn listen_tied(owner: &impl gtk::prelude::IsA<gtk::Widget>, f: impl Fn(&Event) + 'static) {
    listen_while(gtk::prelude::Cast::upcast_ref::<gtk::Widget>(owner.as_ref()), move |_, e| f(e));
}
