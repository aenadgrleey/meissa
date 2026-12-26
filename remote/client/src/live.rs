use crate::worker::{Handle, State, Window};
use anyhow::Result;
use dialog_events::DialogId;
use tokio::sync::watch;

type Read<T> = Box<dyn Fn(&State) -> Result<T> + Send + Sync>;

/// A question to the storage that keeps answering. A slow reader gets the
/// latest value and skips the ones in between.
pub struct Live<T> {
    handle: Handle,
    changes: watch::Receiver<()>,
    read: Read<T>,
    last: Option<T>,
    /// The part of a dialog this value shows, and what `last` was read from.
    window: Option<(Window, Option<u64>)>,
}

impl<T: Clone + PartialEq> Live<T> {
    pub(crate) fn new(
        handle: &Handle,
        read: impl Fn(&State) -> Result<T> + Send + Sync + 'static,
    ) -> Self {
        let mut changes = handle.changes();
        // The first value does not wait for a change.
        changes.mark_changed();
        Self {
            handle: handle.clone(),
            changes,
            read: Box::new(read),
            last: None,
            window: None,
        }
    }

    /// The rows stay loaded, also after a break in the connection, until this
    /// value is dropped.
    pub(crate) fn window(mut self, dialog: DialogId, rows: u32) -> Self {
        self.window = Some((self.handle.window(dialog, rows), None));
        self
    }

    /// The first call returns the current value, later ones wait for a
    /// different one. Dropping the wait loses nothing.
    pub async fn next(&mut self) -> Result<T> {
        loop {
            self.changes.changed().await?;
            let state = self.handle.state();
            if let Some((window, seen)) = &mut self.window {
                // Every change wakes every value, and long dialogs are not
                // free to read.
                let now = Some(state.revision(window.dialog));
                if std::mem::replace(seen, now) == now {
                    continue;
                }
            }
            let value = (self.read)(&state)?;
            if self.last.as_ref() != Some(&value) {
                self.last = Some(value.clone());
                return Ok(value);
            }
        }
    }

    /// Ask Machine for everything it has by now, then answer once. Without a
    /// connection this is what is here. `next` is not affected.
    pub async fn get(&self) -> Result<T> {
        let dialog = self.window.as_ref().map(|(window, _)| window.dialog);
        self.handle.load(dialog).await?;
        (self.read)(&self.handle.state())
    }
}
