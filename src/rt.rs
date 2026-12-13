// SPDX-License-Identifier: GPL-3.0-only
//! The bridge between GTK's main loop and the Tokio runtime the Matrix SDK needs.
//!
//! GTK widgets live on the main thread; the SDK's futures need a Tokio context
//! (timers, sockets). Work goes to Tokio with [`run`], and the main loop awaits
//! the result. Long-lived SDK streams are read on Tokio and forwarded to the
//! main loop over a channel with [`forward`].

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::Runtime;

static RT: OnceLock<Runtime> = OnceLock::new();

pub fn rt() -> &'static Runtime {
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("chatctrl-rt")
            .enable_all()
            .build()
            .expect("could not start the Tokio runtime")
    })
}

/// Runs `fut` on Tokio and returns its output to whoever awaits this (usually the GTK main loop).
pub async fn run<F, T>(fut: F) -> T
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    match rt().spawn(fut).await {
        Ok(v) => v,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// Spawns a future on the GTK main loop (for code that touches widgets).
pub fn spawn_local<F: Future<Output = ()> + 'static>(fut: F) {
    gtk::glib::MainContext::default().spawn_local(fut);
}

/// Aborts the Tokio task it owns when dropped.
pub struct TaskGuard(Option<tokio::task::JoinHandle<()>>);

impl TaskGuard {
    pub fn from_handle(h: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(h))
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            h.abort();
        }
    }
}
