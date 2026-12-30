use std::{path::Path, sync::Arc};

use anyhow::{Context as _, Result, anyhow, ensure};
use collections::HashMap;
use futures::{FutureExt as _, channel::oneshot, future::BoxFuture};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, Global, SharedString, Task,
    WeakEntity,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::{
    AgentRequest, Author, CommandDefinition, Connection, DesignState, EngineAdapter, Picture,
    Problem, Recovery, RequestUndo, SaveMode, SaveOutcome,
    authors::{Authors, Change},
};

/// One engine process with one open project. Every view of the project, and
/// every agent that works on it, shares this session.
pub struct EngineSession {
    adapter: Arc<dyn EngineAdapter>,
    project: Arc<Path>,
    status: EngineStatus,
    connection: Option<Arc<Connection>>,
    commands: Arc<[CommandDefinition]>,
    state: DesignState,
    design_version: u64,
    authors: Authors,
    /// Ends when the change that was asked for last is done.
    last_change: Option<oneshot::Receiver<()>>,
    _lifecycle: Task<()>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EngineStatus {
    Starting,
    Ready,
    Failed(SharedString),
}

#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    StatusChanged,
    /// The content of the design is another one.
    DesignChanged,
    /// Only something about the design changed, such as whether it is saved.
    StateChanged,
}

impl EventEmitter<SessionEvent> for EngineSession {}

#[derive(Default)]
struct OpenSessions(HashMap<Arc<Path>, WeakEntity<EngineSession>>);

impl Global for OpenSessions {}

impl EngineSession {
    /// Returns the session that already has this project open, or starts one.
    pub fn for_project(
        adapter: Arc<dyn EngineAdapter>,
        project: Arc<Path>,
        cx: &mut App,
    ) -> Entity<Self> {
        let open = cx
            .default_global::<OpenSessions>()
            .0
            .get(&project)
            .and_then(|session| session.upgrade());
        if let Some(session) = open {
            return session;
        }
        let session = cx.new(|cx| Self::new(adapter, project.clone(), cx));
        let sessions = &mut cx.default_global::<OpenSessions>().0;
        sessions.retain(|_, session| session.upgrade().is_some());
        sessions.insert(project, session.downgrade());
        session
    }

    /// The sessions of all projects that are open, in the order of their paths.
    pub fn all_open(cx: &App) -> Vec<Entity<Self>> {
        let sessions = cx.try_global::<OpenSessions>();
        let sessions = sessions.into_iter().flat_map(|sessions| &sessions.0);
        let mut sessions: Vec<_> = sessions
            .filter_map(|(path, session)| Some((path, session.upgrade()?)))
            .collect();
        sessions.sort_by_key(|(path, _)| *path);
        sessions.into_iter().map(|(_, session)| session).collect()
    }

    pub fn new(
        adapter: Arc<dyn EngineAdapter>,
        project: Arc<Path>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            adapter,
            project,
            status: EngineStatus::Starting,
            connection: None,
            commands: Arc::default(),
            state: DesignState::default(),
            design_version: 0,
            authors: Authors::default(),
            last_change: None,
            _lifecycle: Task::ready(()),
        };
        this.start(cx);
        this
    }

    pub fn engine_name(&self) -> SharedString {
        self.adapter.name()
    }

    pub fn project(&self) -> &Arc<Path> {
        &self.project
    }

    pub fn status(&self) -> &EngineStatus {
        &self.status
    }

    pub fn commands(&self) -> &Arc<[CommandDefinition]> {
        &self.commands
    }

    pub fn state(&self) -> &DesignState {
        &self.state
    }

    /// Differs for every content that the design has had in this session. The
    /// revision does not: engines count it from zero after they read the files
    /// again.
    pub fn design_version(&self) -> u64 {
        self.design_version
    }

    pub fn has_unsaved_changes(&self) -> bool {
        self.state
            .documents
            .iter()
            .any(|document| document.is_modified)
    }

    pub fn process_id(&self) -> Option<u32> {
        self.connection.as_ref()?.process_id()
    }

    /// Starts a new engine process and opens the project from disk again.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        self.start(cx);
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.connection = None;
        self.last_change = None;
        self.set_status(EngineStatus::Starting, cx);
        let adapter = self.adapter.clone();
        let project = self.project.clone();
        self._lifecycle = cx.spawn(async move |this, cx| {
            if let Err(error) = Self::run_engine(&this, adapter, project, cx).await {
                log::error!("engine failed: {error:#}");
                if let Err(error) = this.update(cx, |this, cx| {
                    this.connection = None;
                    this.set_status(EngineStatus::Failed(format!("{error:#}").into()), cx);
                }) {
                    log::debug!("the session closed before its engine failed: {error}");
                }
            }
        });
    }

    async fn run_engine(
        this: &WeakEntity<Self>,
        adapter: Arc<dyn EngineAdapter>,
        project: Arc<Path>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let executor = cx.background_executor().clone();
        let (connection, opened) = cx
            .background_spawn(async move {
                let connection = Arc::new(adapter.connect(&executor)?);
                let opened = adapter.open(&connection, &project).await?;
                anyhow::Ok((connection, opened))
            })
            .await?;
        let stopped = connection.stopped();
        this.update(cx, |this, cx| {
            this.connection = Some(connection);
            this.commands = opened.commands.into();
            this.state = opened.state;
            this.authors.reset(this.state.undo_depth);
            this.design_version += 1;
            this.set_status(EngineStatus::Ready, cx);
            cx.emit(SessionEvent::DesignChanged);
        })?;
        match stopped {
            Some(stopped) => Err(anyhow!(
                stopped
                    .await
                    .unwrap_or_else(|_| "the engine stopped".to_owned())
            )),
            None => Ok(()),
        }
    }

    fn set_status(&mut self, status: EngineStatus, cx: &mut Context<Self>) {
        self.status = status;
        cx.emit(SessionEvent::StatusChanged);
        cx.notify();
    }

    fn connection(&self) -> Result<Arc<Connection>> {
        self.connection
            .clone()
            .ok_or_else(|| anyhow!("{} is not running", self.adapter.name()))
    }

    /// Reads from the design without changing it.
    pub fn query(
        &self,
        command: &str,
        arguments: Value,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value>> {
        match self.connection() {
            Ok(connection) => {
                cx.background_spawn(self.adapter.run(&connection, command, arguments))
            }
            Err(error) => Task::ready(Err(error)),
        }
    }

    /// Like [`Self::query`], for replies that are too large to go through
    /// [`Value`].
    pub fn query_as<T: DeserializeOwned + Send + 'static>(
        &self,
        command: &str,
        arguments: Value,
        cx: &mut Context<Self>,
    ) -> Task<Result<T>> {
        match self.connection() {
            Ok(connection) => {
                let reply = self.adapter.run_raw(&connection, command, arguments);
                cx.background_spawn(async move { Ok(serde_json::from_str(&reply.await?)?) })
            }
            Err(error) => Task::ready(Err(error)),
        }
    }

    /// Runs a command that can change the design, then refreshes the state.
    pub fn run(
        &mut self,
        command: &str,
        arguments: Value,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value>> {
        self.run_as(Author::Person, command, arguments, cx)
    }

    /// Like [`Self::run`], for a change that is not made by a person.
    pub fn run_as(
        &mut self,
        author: Author,
        command: &str,
        arguments: Value,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value>> {
        let command = command.to_owned();
        let effect = match command.as_str() {
            "redo" => Effect::Redoes,
            _ => Effect::Changes,
        };
        self.change(effect, author, cx, move |adapter, connection, _| {
            adapter.run(connection, &command, arguments)
        })
    }

    /// Undoes what an agent just did for a request, back to an earlier undo
    /// depth. It fails if someone else changed the design since.
    pub fn undo_since(
        &mut self,
        request: AgentRequest,
        undo_depth: usize,
        cx: &mut Context<Self>,
    ) -> Task<Result<usize>> {
        self.change_when_due(
            Effect::Changes,
            Author::Agent(request.clone()),
            cx,
            move |this| {
                let steps = this.authors.steps_since(&request, undo_depth);
                steps.context("The change cannot be undone alone.")
            },
            move |adapter, connection, _, steps| {
                async move {
                    for _ in 0..steps {
                        adapter.run(connection, "undo", json!({})).await?;
                    }
                    Ok(steps)
                }
                .boxed()
            },
        )
    }

    pub fn last_request_of(&self, conversation: &str) -> Option<&AgentRequest> {
        self.authors.last_request_of(conversation)
    }

    /// Undoes everything that an agent did for a request. Steps of others that
    /// came later go with it, so without `allowed` for exactly those steps this
    /// changes nothing and returns them.
    pub fn undo_request(
        &mut self,
        request: AgentRequest,
        allowed: Vec<Author>,
        cx: &mut Context<Self>,
    ) -> Task<Result<RequestUndo>> {
        let author = Author::Agent(request.clone());
        self.change_when_due(
            Effect::Changes,
            author,
            cx,
            move |this| {
                let undo = this.authors.undo_of(&request);
                ensure!(undo.steps > 0, "This request has nothing left to undo.");
                Ok(undo)
            },
            move |adapter, connection, _, undo| {
                async move {
                    if undo.others == allowed {
                        for _ in 0..undo.steps {
                            adapter.run(connection, "undo", json!({})).await?;
                        }
                    }
                    Ok(undo)
                }
                .boxed()
            },
        )
    }

    /// Reads what a canvas draws.
    pub fn scene<T: Send + 'static>(
        &self,
        arguments: Value,
        read: impl FnOnce(&[u8]) -> Result<T> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<T>> {
        let (adapter, connection) = (self.adapter.clone(), self.connection());
        cx.background_spawn(async move { read(&adapter.scene(&*connection?, arguments).await?) })
    }

    /// Reads what a canvas would draw after a command, without keeping it.
    pub fn preview<T: Send + 'static>(
        &self,
        command: &str,
        arguments: Value,
        read: impl FnOnce(&[u8]) -> Result<T> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<T>> {
        let command = command.to_owned();
        let (adapter, connection) = (self.adapter.clone(), self.connection());
        Self::finish_always(
            async move {
                let connection = connection?;
                read(&adapter.preview(&connection, &command, arguments).await?)
            },
            cx,
        )
    }

    /// See [`EngineAdapter::runs_beside_changes`].
    pub fn runs_beside_changes(&self, command: &str) -> bool {
        self.adapter.runs_beside_changes(command)
    }

    pub fn can_check(&self) -> bool {
        self.adapter.can_check()
    }

    /// Looks for mistakes in a file of the design.
    pub fn check(
        &self,
        document: SharedString,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<Problem>>> {
        let (adapter, connection) = (self.adapter.clone(), self.connection());
        cx.background_spawn(async move { adapter.check(&*connection?, &document).await })
    }

    pub fn pictures(
        &self,
        view: Option<String>,
        region: Option<[f64; 4]>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<Picture>>> {
        let (adapter, connection) = (self.adapter.clone(), self.connection());
        cx.background_spawn(async move {
            adapter
                .pictures(&*connection?, view.as_deref(), region)
                .await
        })
    }

    /// Reads what a canvas draws after each step of the history.
    pub fn history_scenes<T: Send + 'static>(
        &self,
        read: impl Fn(&[u8]) -> Result<T> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<T>>> {
        let (adapter, connection) = (self.adapter.clone(), self.connection());
        Self::finish_always(
            async move {
                let scenes = adapter.history_scenes(&*connection?).await?;
                scenes.iter().map(|scene| read(scene)).collect()
            },
            cx,
        )
    }

    /// Runs to the end even when the caller loses interest: an engine that
    /// tries a change out has to take it back.
    fn finish_always<T: Send + 'static>(
        work: impl Future<Output = Result<T>> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<T>> {
        let (sender, receiver) = oneshot::channel();
        cx.background_spawn(async move {
            if sender.send(work.await).is_err() {
                log::trace!("nobody waits for this preview any more");
            }
        })
        .detach();
        cx.background_spawn(async move { receiver.await? })
    }

    pub fn roll_history(&mut self, position: usize, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.change(
            Effect::Changes,
            Author::Person,
            cx,
            move |adapter, connection, _| adapter.roll_history(connection, position),
        )
    }

    pub fn save(&mut self, mode: SaveMode, cx: &mut Context<Self>) -> Task<Result<SaveOutcome>> {
        self.change(
            Effect::Nothing,
            Author::Person,
            cx,
            move |adapter, connection, _| adapter.save(connection, mode),
        )
    }

    pub fn recover(&mut self, recovery: Recovery, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.change(
            Effect::ReadsAgain,
            Author::Person,
            cx,
            move |adapter, connection, _| adapter.recover(connection, recovery),
        )
    }

    /// Reads the project from disk again and gives up all unsaved changes.
    pub fn discard_changes(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.change(
            Effect::ReadsAgain,
            Author::Person,
            cx,
            |adapter, connection, project| adapter.reopen(connection, project, true),
        )
    }

    /// Looks for files that something else changed, and reads them again
    /// unless that would lose unsaved changes.
    pub fn check_disk(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let checked = self.change(Effect::Nothing, Author::Person, cx, |_, _, _| {
            futures::future::ready(Ok(())).boxed()
        });
        cx.spawn(async move |this, cx| {
            checked.await?;
            let reread = this.update(cx, |this, cx| {
                let is_needed =
                    !this.state.changed_on_disk.is_empty() && !this.has_unsaved_changes();
                is_needed.then(|| {
                    this.change(
                        Effect::ReadsAgain,
                        Author::Person,
                        cx,
                        |adapter, connection, project| adapter.reopen(connection, project, false),
                    )
                })
            })?;
            match reread {
                Some(reread) => reread.await,
                None => Ok(()),
            }
        })
    }

    /// Changes wait for each other. A save could otherwise overtake the edit
    /// before it, and an old state could replace a newer one.
    fn change<T: Send + 'static>(
        &mut self,
        effect: Effect,
        author: Author,
        cx: &mut Context<Self>,
        change: impl for<'a> FnOnce(
            &'a dyn EngineAdapter,
            &'a Connection,
            &'a Path,
        ) -> BoxFuture<'a, Result<T>>
        + Send
        + 'static,
    ) -> Task<Result<T>> {
        self.change_when_due(
            effect,
            author,
            cx,
            |_| Ok(()),
            move |adapter, connection, project, ()| change(adapter, connection, project),
        )
    }

    /// Prepares the change when those before it are done, and nothing can come
    /// between the two.
    fn change_when_due<P: Send + 'static, T: Send + 'static>(
        &mut self,
        effect: Effect,
        author: Author,
        cx: &mut Context<Self>,
        prepare: impl FnOnce(&mut Self) -> Result<P> + 'static,
        change: impl for<'a> FnOnce(
            &'a dyn EngineAdapter,
            &'a Connection,
            &'a Path,
            P,
        ) -> BoxFuture<'a, Result<T>>
        + Send
        + 'static,
    ) -> Task<Result<T>> {
        let connection = match self.connection() {
            Ok(connection) => connection,
            Err(error) => return Task::ready(Err(error)),
        };
        let adapter = self.adapter.clone();
        let project = self.project.clone();
        let (done, is_done) = oneshot::channel::<()>();
        let previous = self.last_change.replace(is_done);
        cx.spawn(async move |this, cx| {
            // Dropping this lets the next change start, also after a failure.
            let _done = done;
            if let Some(previous) = previous {
                previous.await.ok();
            }
            let prepared = this.update(cx, |this, _| prepare(this))??;
            let (reply, state) = cx
                .background_spawn({
                    let connection = connection.clone();
                    async move {
                        let reply = change(&*adapter, &connection, &project, prepared).await;
                        (reply, adapter.state(&connection).await)
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                let is_current = this
                    .connection
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &connection));
                if !is_current {
                    return;
                }
                match state {
                    Ok(state) => {
                        let was_reread = effect == Effect::ReadsAgain && reply.is_ok();
                        let is_changed = was_reread || state.revision != this.state.revision;
                        let is_other_state = state != this.state;
                        if was_reread {
                            this.authors.reset(state.undo_depth);
                        } else {
                            let change = match effect {
                                Effect::Nothing => Change::None,
                                _ if !is_changed => Change::None,
                                Effect::Redoes => Change::Redone,
                                _ => Change::Made,
                            };
                            this.authors.record(&author, change, state.undo_depth);
                        }
                        this.state = state;
                        if is_changed {
                            this.design_version += 1;
                            cx.emit(SessionEvent::DesignChanged);
                        } else if is_other_state {
                            cx.emit(SessionEvent::StateChanged);
                        }
                        cx.notify();
                    }
                    Err(error) => log::error!("could not read the design state: {error:#}"),
                }
            })?;
            reply
        })
    }
}

/// What a change does to the design besides raising its revision.
#[derive(Clone, Copy, PartialEq)]
enum Effect {
    /// It stays the same, as when it is saved.
    Nothing,
    Changes,
    /// Steps that were undone come back.
    Redoes,
    /// The engine reads the files again, and then counts its revisions from
    /// zero, so that they do not tell whether the design differs.
    ReadsAgain,
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, TestAppContext};
    use serde_json::json;

    use super::*;
    use crate::fake::FakeEngine;

    fn session(engine: &FakeEngine, cx: &mut TestAppContext) -> Entity<EngineSession> {
        let adapter = Arc::new(engine.clone());
        cx.new(|cx| EngineSession::new(adapter, Path::new("/project/a.kicad_pro").into(), cx))
    }

    #[gpui::test]
    async fn test_runs_commands_and_tracks_state(cx: &mut TestAppContext) {
        let engine = FakeEngine::default();
        let session = session(&engine, cx);
        session.read_with(cx, |session, _| {
            assert_eq!(session.status(), &EngineStatus::Starting)
        });
        cx.run_until_parked();
        session.read_with(cx, |session, _| {
            assert_eq!(session.status(), &EngineStatus::Ready);
            assert_eq!(session.state().revision, 0);
            assert_eq!(session.commands().len(), 1);
        });

        let edit = session.update(cx, |session, cx| session.run("edit", json!({}), cx));
        assert_eq!(edit.await.unwrap(), json!({ "revision": 1 }));
        session.read_with(cx, |session, _| assert_eq!(session.state().revision, 1));

        let refused = session.update(cx, |session, cx| session.run("unknown", json!({}), cx));
        assert!(refused.await.unwrap_err().to_string().contains("unknown"));
    }

    #[gpui::test(iterations = 20)]
    async fn test_changes_happen_in_the_order_they_were_asked_for(cx: &mut TestAppContext) {
        let session = session(&FakeEngine::default(), cx);
        cx.run_until_parked();
        let edits = session.update(cx, |session, cx| {
            [(); 3].map(|()| session.run("edit", json!({}), cx))
        });
        let mut revisions = Vec::new();
        for edit in edits {
            revisions.push(edit.await.unwrap()["revision"].clone());
        }
        assert_eq!(revisions, [1, 2, 3]);
        session.read_with(cx, |session, _| assert_eq!(session.state().revision, 3));
    }

    #[gpui::test]
    async fn test_views_of_one_project_share_a_session(cx: &mut TestAppContext) {
        let engine = FakeEngine::default();
        let open = |project: &str, cx: &mut App| {
            EngineSession::for_project(Arc::new(engine.clone()), Path::new(project).into(), cx)
        };
        let (first, second, other) =
            cx.update(|cx| (open("/a", cx), open("/a", cx), open("/b", cx)));
        assert_eq!(first, second);
        assert_ne!(first, other);

        let closed = first.entity_id();
        drop((first, second));
        cx.run_until_parked();
        let reopened = cx.update(|cx| open("/a", cx));
        assert_ne!(reopened.entity_id(), closed);
    }

    #[gpui::test]
    async fn test_reports_a_stopped_engine_and_restarts(cx: &mut TestAppContext) {
        let engine = FakeEngine::default();
        let session = session(&engine, cx);
        cx.run_until_parked();

        engine.stop();
        cx.run_until_parked();
        session.read_with(cx, |session, _| {
            assert!(matches!(session.status(), EngineStatus::Failed(_)))
        });
        let refused = session.update(cx, |session, cx| session.run("edit", json!({}), cx));
        assert!(refused.await.is_err());

        session.update(cx, |session, cx| session.restart(cx));
        cx.run_until_parked();
        session.read_with(cx, |session, _| {
            assert_eq!(session.status(), &EngineStatus::Ready)
        });
        let edit = session.update(cx, |session, cx| session.run("edit", json!({}), cx));
        assert!(edit.await.is_ok());
    }
}
