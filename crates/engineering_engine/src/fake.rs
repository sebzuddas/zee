use std::{path::Path, sync::Arc};

use anyhow::{Context as _, Result};
use futures::{
    AsyncBufReadExt as _, AsyncWriteExt as _, FutureExt as _, future::BoxFuture, io::BufReader,
    select_biased,
};
use gpui::{BackgroundExecutor, SharedString};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::{
    CommandDefinition, Connection, DesignDocument, DesignState, EngineAdapter, OpenedProject,
    Recovery, SaveMode, SaveOutcome,
};

/// An engine inside the test process. Its command `edit` raises the revision,
/// which starts at zero again when the project is reopened. `hold` does the same
/// once the test calls [`FakeEngine::release`].
#[derive(Clone, Default)]
pub struct FakeEngine {
    stop: Arc<Mutex<Option<async_channel::Sender<()>>>>,
    hold: Arc<Mutex<Option<async_channel::Sender<()>>>>,
}

impl FakeEngine {
    pub fn stop(&self) {
        self.stop.lock().take();
    }

    /// Lets the engine finish the command `hold`. Returns whether it was at one.
    pub fn release(&self) -> bool {
        self.hold.lock().take().is_some()
    }
}

impl EngineAdapter for FakeEngine {
    fn name(&self) -> SharedString {
        "Fake Engine".into()
    }

    fn connect(&self, executor: &BackgroundExecutor) -> Result<Connection> {
        let (input, requests) = async_pipe::pipe();
        let (mut replies, output) = async_pipe::pipe();
        let (stop, stopped) = async_channel::bounded::<()>(1);
        *self.stop.lock() = Some(stop);
        let hold = self.hold.clone();
        executor
            .spawn(async move {
                let mut requests = BufReader::new(requests);
                let mut revision = 0;
                loop {
                    let mut line = String::new();
                    select_biased! {
                        _ = stopped.recv().fuse() => break,
                        read = requests.read_line(&mut line).fuse() => if read? == 0 { break },
                    }
                    let request: Value = serde_json::from_str(&line)?;
                    let id = &request["id"];
                    let reply = match request["method"].as_str() {
                        Some("state") => json!({ "id": id, "result": { "revision": revision } }),
                        Some("edit") => {
                            revision += 1;
                            json!({ "id": id, "result": { "revision": revision } })
                        }
                        Some("hold") => {
                            let (release, released) = async_channel::bounded::<()>(1);
                            *hold.lock() = Some(release);
                            // Nothing is sent: it ends when the sender is gone.
                            released.recv().await.ok();
                            revision += 1;
                            json!({ "id": id, "result": { "revision": revision } })
                        }
                        Some("reopen") => {
                            revision = 0;
                            json!({ "id": id, "result": {} })
                        }
                        method => {
                            json!({ "id": id, "error": { "message": format!("unknown command {method:?}") } })
                        }
                    };
                    replies.write_all(format!("{reply}\n").as_bytes()).await?;
                }
                anyhow::Ok(())
            })
            .detach();
        Ok(Connection::new(input, output, executor))
    }

    fn open<'a>(
        &'a self,
        connection: &'a Connection,
        _: &'a Path,
    ) -> BoxFuture<'a, Result<OpenedProject>> {
        async move {
            Ok(OpenedProject {
                commands: vec![CommandDefinition {
                    name: "edit".into(),
                    title: "Edit".into(),
                    description: "Raises the revision.".into(),
                    group: SharedString::default(),
                    arguments: json!({ "type": "object" }),
                    read_only: false,
                }],
                state: self.state(connection).await?,
            })
        }
        .boxed()
    }

    fn state<'a>(&'a self, connection: &'a Connection) -> BoxFuture<'a, Result<DesignState>> {
        async move {
            let state = self.run(connection, "state", json!({})).await?;
            let revision = state["revision"].as_u64().context("no revision")?;
            Ok(DesignState {
                revision,
                documents: vec![DesignDocument {
                    path: "design.sc".into(),
                    kind: "design".into(),
                    item_count: 0,
                    is_modified: revision > 0,
                    pages: Vec::new(),
                }],
                ..DesignState::default()
            })
        }
        .boxed()
    }

    fn reopen<'a>(
        &'a self,
        connection: &'a Connection,
        _: &'a Path,
        _: bool,
    ) -> BoxFuture<'a, Result<()>> {
        async move {
            self.run(connection, "reopen", json!({})).await?;
            Ok(())
        }
        .boxed()
    }

    fn save<'a>(
        &'a self,
        connection: &'a Connection,
        _: SaveMode,
    ) -> BoxFuture<'a, Result<SaveOutcome>> {
        async move {
            self.run(connection, "reopen", json!({})).await?;
            Ok(SaveOutcome::default())
        }
        .boxed()
    }

    fn recover<'a>(&'a self, _: &'a Connection, _: Recovery) -> BoxFuture<'a, Result<()>> {
        futures::future::ready(Ok(())).boxed()
    }

    fn scene<'a>(&'a self, _: &'a Connection, _: Value) -> BoxFuture<'a, Result<Vec<u8>>> {
        futures::future::ready(Ok(Vec::new())).boxed()
    }

    fn run_raw(
        &self,
        connection: &Connection,
        command: &str,
        arguments: Value,
    ) -> BoxFuture<'static, Result<String>> {
        let reply = connection.request(command, arguments);
        async move { Ok(reply.await?.get().to_owned()) }.boxed()
    }
}
