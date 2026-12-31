//! The one video being started. Starting another, or cancelling, stops the work
//! behind it, and whatever that work still hands back is dropped unseen.

use rune::Tx;
use tokio::task::AbortHandle;

use crate::app::App;

pub struct Start {
    id: u64,
    /// The title, video, file or stream that was pressed.
    key: String,
    /// What's looking for P2P peers, named for the user.
    pub(crate) connecting: Option<String>,
    work: Option<AbortHandle>,
}

impl Drop for Start {
    fn drop(&mut self) {
        if let Some(work) = &self.work {
            work.abort();
        }
    }
}

impl App {
    /// Whether `key` is starting, for spinners on what was pressed.
    pub fn is_starting(&self, key: &str) -> bool {
        self.starting.as_ref().is_some_and(|start| start.key == key)
    }

    /// Makes `key` what's starting, in place of anything that was. `false` when
    /// it already is, so a second press doesn't start it over.
    pub(super) fn begin_start(&mut self, key: &str) -> bool {
        if self.is_starting(key) {
            return false;
        }
        self.starting = Some(Start {
            id: self.next_id(),
            key: key.to_string(),
            connecting: None,
            work: None,
        });
        true
    }

    pub(crate) fn cancel_start(&mut self) {
        self.starting = None;
    }

    pub(super) fn start_failed(&mut self, err: anyhow::Error) {
        self.starting = None;
        self.toast_error(format!("Couldn't play: {err:#}"));
    }

    /// The next step of what's starting. `done` runs only if it still is.
    pub(super) fn run_start<T: Send + 'static>(
        &mut self,
        work: impl Future<Output = T> + Send + 'static,
        done: impl FnOnce(&mut App, T, &mut Tx) + Send + 'static,
    ) {
        let Some(start) = &mut self.starting else {
            return;
        };
        let id = start.id;
        start.work = self.bg.run_abortable(work, move |s, out, tx| {
            if s.starting.as_ref().is_some_and(|start| start.id == id) {
                done(s, out, tx);
            }
        });
    }
}
