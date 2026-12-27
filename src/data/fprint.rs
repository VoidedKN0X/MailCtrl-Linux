// SPDX-License-Identifier: GPL-3.0-only
//! The fingerprint reader, through fprintd (net.reactivated.Fprint on the system bus). The same file in every Ctrl app.
//!
//! The phone has one reader and its own lock screen needs it too, so no question is left open: whichever way one ends
//! (an answer, 30 seconds, leaving, a dropped task, the app quitting) the reader is told to stop and is given back.
//! There is one question at a time; the next one waits until the reader is free again.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};

const NAME: &str = "net.reactivated.Fprint";
const DEVICE: &str = "net.reactivated.Fprint.Device";
/// How long one question lasts.
const ASK: Duration = Duration::from_secs(30);
/// How often a question looks whether it is still wanted.
const LOOK: Duration = Duration::from_millis(200);
/// Another program has the reader: once more after this.
const AGAIN: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    Match,
    /// Another finger, no answer in time, or no reader that works.
    No,
    /// Another program has the reader. That is no failed finger.
    Busy,
    /// The enrolled fingers are other ones than expected.
    Changed,
    /// Not wanted any more.
    Left,
}

type Channel = (async_channel::Sender<()>, async_channel::Receiver<()>);

thread_local! {
    /// Holds one () while the reader is free.
    static FREE: Channel = {
        let c = async_channel::bounded(1);
        let _ = c.0.try_send(());
        c
    };
    /// The reader that is claimed, or is being claimed.
    static CLAIMED: RefCell<Option<(gio::DBusConnection, String)>> = const { RefCell::new(None) };
    static QUIT_WATCHED: Cell<bool> = const { Cell::new(false) };
}

fn call(conn: &gio::DBusConnection, path: &str, iface: &str, method: &str, args: Option<&glib::Variant>) -> impl Future<Output = Result<glib::Variant, glib::Error>> + use<> {
    conn.call_future(Some(NAME), path, iface, method, args, None, gio::DBusCallFlags::NONE, 5000)
}

async fn device() -> Option<(gio::DBusConnection, String)> {
    let conn = gio::bus_get_future(gio::BusType::System).await.ok()?;
    let dev = call(&conn, "/net/reactivated/Fprint/Manager", "net.reactivated.Fprint.Manager", "GetDefaultDevice", None).await.ok()?;
    let (path,) = dev.get::<(glib::variant::ObjectPath,)>()?;
    Some((conn, path.as_str().to_string()))
}

fn remote(e: &glib::Error, name: &str) -> bool {
    gio::DBusError::remote_error(e).is_some_and(|n| n.rsplit('.').next() == Some(name))
}

fn user() -> glib::Variant {
    (glib::user_name().to_string_lossy().to_string(),).to_variant()
}

async fn enrolled(conn: &gio::DBusConnection, path: &str) -> Option<String> {
    let mut list = match call(conn, path, DEVICE, "ListEnrolledFingers", Some(&user())).await {
        Ok(v) => v.get::<(Vec<String>,)>()?.0,
        Err(e) if remote(&e, "NoEnrolledPrints") => vec![],
        Err(_) => return None,
    };
    list.sort();
    Some(list.join(","))
}

/// The fingers enrolled for this user (sorted, comma-separated); None without fprintd or a reader that answers.
pub async fn fingers() -> Option<String> {
    let (conn, path) = device().await?;
    enrolled(&conn, &path).await
}

/// Whether a fingerprint reader with an enrolled finger is there.
#[allow(dead_code)]
pub async fn available() -> bool {
    fingers().await.is_some_and(|f| !f.is_empty())
}

/// The only question there is.
struct Turn;

impl Drop for Turn {
    fn drop(&mut self) {
        FREE.with(|f| {
            let _ = f.0.try_send(());
        });
    }
}

/// Quitting ends no question by itself, and there is no time to wait for answers then.
fn watch_quit() {
    if let Some(app) = gio::Application::default().filter(|_| !QUIT_WATCHED.with(|w| w.replace(true))) {
        app.connect_shutdown(|_| {
            if let Some((conn, path)) = CLAIMED.with(|c| c.take()) {
                for method in ["VerifyStop", "Release"] {
                    conn.call(Some(NAME), &path, DEVICE, method, None, None, gio::DBusCallFlags::NONE, 5000, gio::Cancellable::NONE, |_| {});
                }
                let _ = conn.flush_sync(gio::Cancellable::NONE);
            }
        });
    }
}

async fn turn(still: &impl Fn() -> bool) -> Option<Turn> {
    let free = FREE.with(|f| f.1.clone());
    while still() {
        if let Ok(Ok(())) = glib::future_with_timeout(LOOK, free.recv()).await {
            return Some(Turn);
        }
    }
    None
}

/// One question to the reader, for as long as `still` says yes: a match that comes later is none. With `expected` only
/// when exactly these fingers are enrolled ([`fingers`]). Dropping it ends the question.
pub async fn ask(expected: Option<&str>, still: impl Fn() -> bool) -> Answer {
    let Some(turn) = turn(&still).await else { return Answer::Left };
    // (Closed when this is over or dropped.)
    let (_wanted, gone) = async_channel::bounded::<()>(1);
    let (tx, rx) = async_channel::bounded(1);
    let expected = expected.map(str::to_string);
    // The talk with the reader is a task of its own that always comes to its end, one call after the other: fprintd
    // refuses to be stopped or given back while it is still starting.
    glib::spawn_future_local(async move {
        let _turn = turn;
        question(expected, &gone, &tx).await;
    });
    loop {
        let r = glib::future_with_timeout(LOOK, rx.recv()).await;
        if !still() {
            return Answer::Left;
        }
        if let Ok(r) = r {
            return r.unwrap_or(Answer::No);
        }
    }
}

async fn question(expected: Option<String>, gone: &async_channel::Receiver<()>, say: &async_channel::Sender<Answer>) {
    let tell = |a| {
        let _ = say.try_send(a);
    };
    let Some((conn, path)) = device().await else { return tell(Answer::No) };
    if let Some(expected) = expected {
        match enrolled(&conn, &path).await {
            None => return tell(Answer::No),
            Some(f) if f != expected => return tell(Answer::Changed),
            _ => {}
        }
    }
    watch_quit();
    for again in [true, false] {
        if gone.is_closed() {
            return;
        }
        CLAIMED.with(|c| c.replace(Some((conn.clone(), path.clone()))));
        let Err(e) = call(&conn, &path, DEVICE, "Claim", Some(&user())).await else { break };
        CLAIMED.with(|c| c.take());
        if !remote(&e, "AlreadyInUse") {
            // (No answer in time: it may be claimed after all.)
            let _ = call(&conn, &path, DEVICE, "Release", None).await;
            return tell(Answer::No);
        }
        if !again {
            return tell(Answer::Busy);
        }
        let _ = glib::future_with_timeout(AGAIN, gone.recv()).await;
    }
    if !gone.is_closed() {
        let (tx, rx) = async_channel::bounded::<bool>(1);
        #[allow(deprecated)]
        let signal = conn.signal_subscribe(Some(NAME), Some(DEVICE), Some("VerifyStatus"), Some(&path), None, gio::DBusSignalFlags::NONE, move |_, _, _, _, _, params| {
            if let Some((result, done)) = params.get::<(String, bool)>()
                && (done || result == "verify-match") {
                    let _ = tx.try_send(result == "verify-match");
                }
        });
        if call(&conn, &path, DEVICE, "VerifyStart", Some(&("any",).to_variant())).await.is_ok() {
            let answer = futures_util::future::select(Box::pin(rx.recv()), Box::pin(gone.recv()));
            tell(match glib::future_with_timeout(ASK, answer).await {
                Ok(futures_util::future::Either::Left((Ok(true), _))) => Answer::Match,
                _ => Answer::No,
            });
        } else {
            tell(Answer::No);
        }
        #[allow(deprecated)]
        conn.signal_unsubscribe(signal);
        let _ = call(&conn, &path, DEVICE, "VerifyStop", None).await;
    }
    let _ = call(&conn, &path, DEVICE, "Release", None).await;
    CLAIMED.with(|c| c.take());
}

/// What a page that a finger opens (the lock page) does with the reader.
pub struct Page {
    /// The fingers it was turned on with; None: no finger now (after too many wrong PINs).
    pub fingers: Box<dyn Fn() -> Option<String>>,
    /// A question begins (true) or is over (false).
    pub asking: Box<dyn Fn(bool)>,
    /// Never [`Answer::Left`].
    pub answer: Box<dyn Fn(Answer)>,
}

struct Offer {
    page: glib::WeakRef<gtk::Widget>,
    of: Page,
    task: RefCell<Option<glib::JoinHandle<()>>>,
    /// Asked and answered: from now on only the button asks.
    answered: Cell<bool>,
    window: RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
}

impl Offer {
    fn in_front(&self) -> bool {
        self.page.upgrade().is_some_and(|p| p.is_mapped() && p.root().and_downcast::<gtk::Window>().is_some_and(|w| w.is_active()))
    }

    fn start(self: &Rc<Self>, tapped: bool) {
        if tapped {
            self.answered.set(false);
        }
        if self.answered.get() || self.task.borrow().is_some() || !self.in_front() {
            return;
        }
        let me = self.clone();
        let task = glib::spawn_future_local(async move {
            // (By itself only for a page that stays: the right PIN may be in at once.)
            if !tapped {
                glib::timeout_future(Duration::from_millis(400)).await;
            }
            let fingers = (me.of.fingers)();
            let r = match fingers {
                Some(f) => {
                    (me.of.asking)(true);
                    let r = ask(Some(&f), || me.in_front()).await;
                    (me.of.asking)(false);
                    r
                }
                None => Answer::Left,
            };
            me.task.take();
            if r != Answer::Left {
                me.answered.set(true);
                (me.of.answer)(r);
            }
        });
        self.task.replace(Some(task));
    }

    fn stop(&self) {
        let task = self.task.take();
        if let Some(t) = task {
            t.abort();
            (self.of.asking)(false);
        }
    }

    fn shown(self: &Rc<Self>) {
        let Some(win) = self.page.upgrade().and_then(|p| p.root()).and_downcast::<gtk::Window>() else { return };
        let me: Weak<Self> = Rc::downgrade(self);
        let id = win.connect_is_active_notify(move |w| {
            if let Some(me) = me.upgrade() {
                if w.is_active() { me.start(false) } else { me.stop() }
            }
        });
        if let Some((w, old)) = self.window.replace(Some((win.downgrade(), id)))
            && let Some(w) = w.upgrade() {
                w.disconnect(old);
            }
        self.start(false);
    }

    fn hidden(&self) {
        self.stop();
        if let Some((w, id)) = self.window.take()
            && let Some(w) = w.upgrade() {
                w.disconnect(id);
            }
    }
}

/// Asks for a finger while `page` shows in the window in front, and at no other time: by itself when it comes to the
/// front, until there was an answer; after that with the function this gives back (for the button).
pub fn offer(page: &impl IsA<gtk::Widget>, of: Page) -> Rc<dyn Fn()> {
    let page = page.upcast_ref::<gtk::Widget>();
    let me = Rc::new(Offer { page: page.downgrade(), of, task: RefCell::default(), answered: Cell::new(false), window: RefCell::default() });
    let o = me.clone();
    page.connect_map(move |_| o.shown());
    let o = me.clone();
    page.connect_unmap(move |_| o.hidden());
    if page.is_mapped() {
        me.shown();
    }
    Rc::new(move || me.start(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_question_at_a_time() {
        let c = glib::MainContext::new();
        c.block_on(async {
            let first = turn(&|| true).await.unwrap();
            // The second waits, and gives up when it isn't wanted any more.
            let looks = Cell::new(0);
            assert!(turn(&|| looks.replace(looks.get() + 1) < 2).await.is_none());
            drop(first);
            let second = turn(&|| true).await;
            assert!(second.is_some());
            drop(second);
            assert!(turn(&|| false).await.is_none());
        });
    }
}
