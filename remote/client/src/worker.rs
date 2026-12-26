//! One task owns the connection. It keeps the rows current and loads what the
//! open windows need. Nobody outside sees a version, a stretch or a hole.
use crate::{Channel, Connection};
use anyhow::{Context, Result, bail};
use dialog_events::{
    DialogId, EventId,
    rows::{Body, Draft, Key, MessageRow, Status, WAITING},
};
use meissa_core::{Directory, Interaction, MachineClient, Reply, Update};
use meissa_remote_store::Store;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, watch};

const PAGE: u32 = 200;
const RETRY: Duration = Duration::from_millis(200);
const RETRY_MAX: Duration = Duration::from_secs(5);

pub(crate) enum Request {
    Call(Interaction, oneshot::Sender<Result<Reply>>),
    /// Bring a dialog up to date and fill its windows. None means the lists.
    Load(Option<DialogId>, Option<oneshot::Sender<Result<()>>>),
    /// The last window of a dialog may have closed.
    Close(DialogId),
}

/// What the rest of the client reads. It never waits for the network.
pub(crate) struct State {
    pub store: Store,
    pub directory: Option<Directory>,
    pub connection: Connection,
    drafts: HashMap<DialogId, (EventId, String)>,
    /// How many rows each open window shows, by dialog.
    windows: HashMap<DialogId, Vec<u32>>,
    /// Moves when the rows or the draft of a dialog change.
    revisions: HashMap<DialogId, u64>,
}

pub(crate) struct Shared {
    state: Mutex<State>,
    pub changes: watch::Sender<()>,
}

impl Shared {
    pub fn new(store: Store) -> Self {
        Self {
            state: Mutex::new(State {
                store,
                directory: None,
                connection: Connection::Offline("Not connected yet".into()),
                drafts: HashMap::new(),
                windows: HashMap::new(),
                revisions: HashMap::new(),
            }),
            changes: watch::channel(()).0,
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("client state poisoned")
    }

    pub fn offline(&self, reason: &anyhow::Error) {
        self.state().connection = Connection::Offline(reason.to_string());
        self.changes.send_replace(());
    }
}

/// The rest of the client reaches the task and its data through this. The task
/// ends with the last one.
#[derive(Clone)]
pub(crate) struct Handle(Arc<Inner>);

struct Inner {
    shared: Arc<Shared>,
    requests: mpsc::UnboundedSender<Request>,
}

impl Handle {
    pub async fn open(channel: Channel) -> Result<Self> {
        let shared = Arc::new(Shared::new(Store::memory()?));
        let (requests, received) = mpsc::unbounded_channel();
        let mut worker = Worker::new(shared.clone(), channel, received);
        let link = worker.connect().await?;
        tokio::spawn(worker.run(Some(link)));
        Ok(Self(Arc::new(Inner { shared, requests })))
    }

    pub async fn call(&self, interaction: Interaction) -> Result<Reply> {
        let (reply, answer) = oneshot::channel();
        self.send(Request::Call(interaction, reply));
        answer.await.context("Meissa client stopped")?
    }

    /// Call for the effect. Some replies bring the settings along.
    pub async fn run(&self, interaction: Interaction) -> Result<()> {
        if let Reply::Directory(directory) = self.call(interaction).await? {
            self.state().directory = Some(directory);
            self.0.shared.changes.send_replace(());
        }
        Ok(())
    }

    /// Bring a dialog or the lists up to date. Offline nothing happens.
    pub async fn load(&self, dialog: Option<DialogId>) -> Result<()> {
        let (done, answer) = oneshot::channel();
        self.send(Request::Load(dialog, Some(done)));
        answer.await.context("Meissa client stopped")?
    }

    pub fn window(&self, dialog: DialogId, rows: u32) -> Window {
        self.state().windows.entry(dialog).or_default().push(rows);
        self.send(Request::Load(Some(dialog), None));
        Window {
            handle: self.clone(),
            dialog,
            rows,
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.0.shared.state()
    }

    pub fn changes(&self) -> watch::Receiver<()> {
        self.0.shared.changes.subscribe()
    }

    fn send(&self, request: Request) {
        // A stopped worker drops the reply channel, and the caller sees that.
        let _ = self.0.requests.send(request);
    }
}

/// Keeps the newest rows of a dialog loaded until it is dropped.
pub(crate) struct Window {
    handle: Handle,
    pub dialog: DialogId,
    rows: u32,
}

impl Drop for Window {
    fn drop(&mut self) {
        let mut state = self.handle.state();
        if let Some(open) = state.windows.get_mut(&self.dialog) {
            if let Some(at) = open.iter().position(|rows| *rows == self.rows) {
                open.swap_remove(at);
            }
            if open.is_empty() {
                state.windows.remove(&self.dialog);
            }
        }
        drop(state);
        self.handle.send(Request::Close(self.dialog));
    }
}

impl State {
    pub fn revision(&self, dialog: DialogId) -> u64 {
        self.revisions.get(&dialog).copied().unwrap_or(0)
    }

    /// The answer being written, as the row it will become. It stands after
    /// everything finished and before what waits.
    pub fn draft(&self, dialog: DialogId) -> Option<MessageRow> {
        let (attempt, text) = self.drafts.get(&dialog)?;
        Some(MessageRow {
            key: Key {
                place: WAITING - 1,
                seq: 0,
            },
            id: *attempt,
            status: Status::Working,
            body: Body::Answer(text.clone()),
        })
    }

    fn receive(&mut self, update: Update) -> Result<()> {
        match update {
            Update::Rows(batch) => {
                self.store.apply(&batch)?;
                let changed = batch.feeds.iter().map(|f| f.dialog);
                for dialog in changed.chain(batch.dialogs.iter().map(|d| d.id)) {
                    *self.revisions.entry(dialog).or_default() += 1;
                }
                if batch.reset {
                    self.revisions.values_mut().for_each(|r| *r += 1);
                }
                let drafts = std::mem::take(&mut self.drafts);
                for (dialog, draft) in drafts {
                    if self.writing(dialog, draft.0)? {
                        self.drafts.insert(dialog, draft);
                    }
                }
            }
            Update::Draft(draft) => self.extend(draft)?,
            Update::Directory(directory) => self.directory = Some(directory),
            // Sent before this connection asked for rows. The rows include it.
            Update::Event(_) => {}
            Update::Approval(_) => bail!("Unexpected approval request"),
        }
        Ok(())
    }

    /// A late piece must never attach itself to another answer.
    fn extend(&mut self, draft: Draft) -> Result<()> {
        let Draft {
            dialog,
            attempt,
            at,
            text,
        } = draft;
        if !self.writing(dialog, attempt)? {
            return Ok(());
        }
        let saved = self
            .drafts
            .entry(dialog)
            .or_insert_with(|| (attempt, String::new()));
        if saved.0 != attempt || at == 0 {
            *saved = (attempt, String::new());
        }
        // Never show text with a gap. The finished answer comes as a row anyway.
        if saved.1.len() == at {
            saved.1.push_str(&text);
            *self.revisions.entry(dialog).or_default() += 1;
        }
        Ok(())
    }

    fn writing(&self, dialog: DialogId, attempt: EventId) -> Result<bool> {
        let row = self.store.dialog(dialog)?;
        Ok(row.is_some_and(|row| row.attempt == Some(attempt) && !row.blocked))
    }

    /// The next page the windows of this dialog need: where it starts and its size.
    fn missing(&self, dialog: DialogId) -> Result<Option<(Key, u32)>> {
        let windows = self.windows.get(&dialog);
        let Some(want) = windows.and_then(|w| w.iter().max().copied()) else {
            return Ok(None);
        };
        let newest = self.store.newest(dialog, want)?;
        Ok(match newest.hole {
            Some(below) if newest.rows.len() < want as usize => {
                Some((below, (want - newest.rows.len() as u32).min(PAGE)))
            }
            _ => None,
        })
    }
}

pub(crate) struct Worker {
    shared: Arc<Shared>,
    channel: Option<Channel>,
    requests: mpsc::UnboundedReceiver<Request>,
}

impl Worker {
    pub fn new(
        shared: Arc<Shared>,
        channel: Channel,
        requests: mpsc::UnboundedReceiver<Request>,
    ) -> Self {
        Self {
            shared,
            channel: Some(channel),
            requests,
        }
    }

    /// Name the version we have, then continue every open dialog from it.
    pub async fn connect(&mut self) -> Result<MachineClient> {
        let mut link = match self.channel.take().context("Machine has stopped")? {
            Channel::Embedded(link) => link,
            Channel::Socket(path) => {
                let link = MachineClient::connect(&path).await;
                self.channel = Some(Channel::Socket(path));
                link?
            }
        };
        let known = self.shared.state().store.known()?;
        link.rows().sync(known).await?;
        let directory = link.directory().subscribe_with_snapshot().await?;
        {
            // From here on missing rows are loading, not out of reach.
            let mut state = self.shared.state();
            state.directory = Some(directory);
            state.connection = Connection::Online;
        }
        self.absorb(&mut link)?;
        let open: Vec<_> = self.shared.state().windows.keys().copied().collect();
        for dialog in open {
            // A refused dialog must not keep the others offline.
            if let Err(error) = self.load(&mut link, dialog).await
                && !link.is_open()
            {
                return Err(error);
            }
        }
        Ok(link)
    }

    pub async fn run(mut self, mut link: Option<MachineClient>) {
        let mut pause = RETRY;
        loop {
            let ended = match &mut link {
                Some(open) => {
                    pause = RETRY;
                    self.online(open).await
                }
                None => match self.offline(pause).await {
                    Some(()) => self.connect().await.map(|open| {
                        link = Some(open);
                        true
                    }),
                    None => return,
                },
            };
            match ended {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    self.shared.offline(&error);
                    if link.take().is_none() {
                        pause = (pause * 2).min(RETRY_MAX);
                    }
                }
            }
        }
    }

    /// Work until the connection breaks. False means nobody needs the client.
    async fn online(&mut self, link: &mut MachineClient) -> Result<bool> {
        loop {
            tokio::select! {
                request = self.requests.recv() => match request {
                    Some(request) => self.handle(link, request).await?,
                    None => return Ok(false),
                },
                update = link.next_update() => {
                    self.shared.state().receive(update?)?;
                    self.shared.changes.send_replace(());
                }
            }
        }
    }

    /// Refuse requests until it is time to try again. None means nobody needs
    /// the client.
    async fn offline(&mut self, pause: Duration) -> Option<()> {
        let retry = tokio::time::sleep(pause);
        tokio::pin!(retry);
        loop {
            tokio::select! {
                () = &mut retry, if self.channel.is_some() => return Some(()),
                request = self.requests.recv() => match request? {
                    Request::Call(_, reply) => {
                        let error = anyhow::anyhow!("Machine is not running. Nothing was sent");
                        let _ = reply.send(Err(error));
                    }
                    Request::Load(_, done) => {
                        if let Some(done) = done {
                            let _ = done.send(Ok(()));
                        }
                    }
                    Request::Close(_) => {}
                }
            }
        }
    }

    async fn handle(&mut self, link: &mut MachineClient, request: Request) -> Result<()> {
        match request {
            Request::Call(interaction, reply) => {
                let result = link.dispatch(interaction).await;
                self.absorb(link)?;
                let result = result.map_err(|error| match link.is_open() {
                    true => error,
                    false => error.context(
                        "Lost the connection before the reply. Check the result before repeating",
                    ),
                });
                let _ = reply.send(result);
            }
            Request::Load(dialog, done) => {
                let result = match dialog {
                    Some(dialog) => self.load(link, dialog).await,
                    None => self.lists(link).await,
                };
                if let Some(done) = done {
                    // Losing the connection only means that rows stay missing.
                    let _ = done.send(if link.is_open() { result } else { Ok(()) });
                }
            }
            Request::Close(dialog) => {
                let unused = {
                    let state = self.shared.state();
                    !state.windows.contains_key(&dialog) && state.store.is_live(dialog)
                };
                if unused {
                    link.rows().leave(dialog).await?;
                    self.absorb(link)?;
                    self.shared.state().store.leave(dialog);
                }
            }
        }
        if !link.is_open() {
            bail!("Machine disconnected");
        }
        Ok(())
    }

    /// The new dialogs come as rows, before the reply.
    async fn lists(&self, link: &mut MachineClient) -> Result<()> {
        let reply = link.dispatch(Interaction::List).await;
        self.absorb(link)?;
        if let Reply::Directory(directory) = reply? {
            self.shared.state().directory = Some(directory);
            self.shared.changes.send_replace(());
        }
        Ok(())
    }

    /// Following again is a cheap way to get everything Machine has by now.
    async fn load(&self, link: &mut MachineClient, dialog: DialogId) -> Result<()> {
        let held = self.shared.state().store.held(dialog)?;
        link.rows().follow(dialog, held).await?;
        self.absorb(link)?;
        loop {
            let Some((below, rows)) = self.shared.state().missing(dialog)? else {
                return Ok(());
            };
            link.rows().older(dialog, below, rows).await?;
            self.absorb(link)?;
        }
    }

    /// Replies come after the rows, so these updates belong before the reply.
    fn absorb(&self, link: &mut MachineClient) -> Result<()> {
        let mut state = self.shared.state();
        while let Some(update) = link.buffered() {
            state.receive(update)?;
        }
        drop(state);
        self.shared.changes.send_replace(());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dialog_events::{
        Segment,
        rows::{Batch, DialogRow},
    };

    #[test]
    fn unfinished_text_belongs_to_one_answer_and_has_no_gaps() -> Result<()> {
        let [dialog, a, b] = [1, 2, 3].map(DialogId::from_u128);
        let shared = Shared::new(Store::memory()?);
        let mut state = shared.state();
        let batch = |version, attempt, blocked| {
            Update::Rows(Batch {
                epoch: (version == 1).then(|| "a".into()),
                version,
                dialogs: vec![DialogRow {
                    id: dialog,
                    created: 1,
                    segment: Segment {
                        id: DialogId::nil(),
                        agent: "writer".into(),
                    },
                    attempt,
                    blocked,
                }],
                ..Default::default()
            })
        };
        let piece = |attempt, at, text: &str| {
            Update::Draft(Draft {
                dialog,
                attempt,
                at,
                text: text.into(),
            })
        };
        let text = |state: &State| match state.draft(dialog)?.body {
            Body::Answer(text) => Some(text),
            _ => None,
        };
        state.receive(batch(1, None, false))?;
        state.receive(piece(a, 0, "early"))?;
        assert_eq!(text(&state), None);
        state.receive(batch(2, Some(a), false))?;
        state.receive(piece(a, 0, "one"))?;
        state.receive(piece(a, 9, "gap"))?;
        assert_eq!(text(&state).as_deref(), Some("one"));
        // A new connection starts the text over.
        state.receive(piece(a, 0, "one two"))?;
        state.receive(piece(a, 7, " three"))?;
        assert_eq!(text(&state).as_deref(), Some("one two three"));
        state.receive(batch(3, Some(b), false))?;
        assert_eq!(text(&state), None);
        state.receive(piece(a, 13, "late"))?;
        assert_eq!(text(&state), None);
        state.receive(piece(b, 0, "next"))?;
        // The provider went quiet. This is no longer an answer being written.
        state.receive(batch(4, Some(b), true))?;
        assert_eq!(text(&state), None);
        Ok(())
    }
}
