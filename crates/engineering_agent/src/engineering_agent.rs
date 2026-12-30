//! The MCP server through which agents work with the engineering tools of Zee.

mod bridge;
mod command_tools;
mod tool_folder;
mod tools;

use std::{path::PathBuf, sync::Arc};

use acp_thread::{AcpThread, AuthorizationKind, PermissionOptions, RequestPermissionOutcome};
use agent_client_protocol::v2::schema as acp;
use agent_servers::{CONVERSATION_SERVER_NAME, ConversationServer};
use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use context_server::{
    ContextServerCommand,
    listener::{Caller, McpServer},
    types::{
        Implementation, InitializeResponse, LATEST_PROTOCOL_VERSION, ProtocolVersion,
        ServerCapabilities, ToolsCapabilities, requests::Initialize,
    },
};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, Subscription, Task, WeakEntity,
};
use project::{
    Project,
    context_server_store::{
        ContextServerConfiguration,
        registry::{ContextServerDescriptor, ContextServerDescriptorRegistry},
    },
    worktree_store::WorktreeStore,
};
use util::ResultExt as _;
use uuid::Uuid;

use tool_folder::ToolFolder;

pub use bridge::run_bridge;

/// People take their time to answer a question.
const TIMEOUT_SECONDS: u64 = 60 * 60;

struct GlobalAgentServer(#[expect(dead_code)] Entity<AgentServer>);

impl Global for GlobalAgentServer {}

pub fn init(cx: &mut App) {
    let server = cx.new(AgentServer::new);
    let weak_server = server.downgrade();
    agent_servers::provide_conversation_server(
        move |project, cx| {
            weak_server
                .update(cx, |server, cx| server.connect(project, cx))
                .log_err()?
        },
        cx,
    );
    cx.set_global(GlobalAgentServer(server));
}

/// Starts the bridge for Zed's own agent, which takes its servers from here.
struct SharedConnection(ContextServerCommand);

impl ContextServerDescriptor for SharedConnection {
    fn command(
        &self,
        _: Entity<WorktreeStore>,
        _: &AsyncApp,
    ) -> Task<Result<ContextServerCommand>> {
        Task::ready(Ok(self.0.clone()))
    }

    fn configuration(
        &self,
        _: Entity<WorktreeStore>,
        _: &AsyncApp,
    ) -> Task<Result<Option<extension::ContextServerConfiguration>>> {
        Task::ready(Ok(None))
    }
}

struct AgentServer {
    server: Option<McpServer>,
    tools: Vec<ToolFolder>,
    /// By the token that a conversation gives with its connection.
    conversations: HashMap<String, Conversation>,
    /// The token of the connection that the conversations of Zed's own agent
    /// share. With it, a call names its conversation.
    shared_token: String,
    threads: HashMap<String, WeakEntity<AcpThread>>,
    _new_threads: Subscription,
    _start: Task<()>,
}

#[derive(Clone)]
struct Conversation {
    project: WeakEntity<Project>,
    thread: Option<WeakEntity<AcpThread>>,
}

impl AgentServer {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            server: None,
            tools: ToolFolder::built_in().log_err().unwrap_or_default(),
            conversations: HashMap::default(),
            shared_token: Uuid::new_v4().to_string(),
            threads: HashMap::default(),
            _new_threads: cx.observe_new::<AcpThread>({
                let this = cx.weak_entity();
                move |thread, _, cx| {
                    let id = thread.session_id().to_string();
                    let thread = cx.weak_entity();
                    this.update(cx, |this, _| {
                        this.threads.retain(|_, thread| thread.upgrade().is_some());
                        this.threads.insert(id, thread);
                    })
                    .log_err();
                }
            }),
            _start: cx.spawn(async move |this, cx| {
                let started = McpServer::new(cx).await;
                let Some(mut server) = started.log_err() else {
                    return;
                };
                server.handle_request::<Initialize>(|_, _| {
                    Task::ready(Ok(InitializeResponse {
                        protocol_version: ProtocolVersion(LATEST_PROTOCOL_VERSION.into()),
                        capabilities: ServerCapabilities {
                            tools: Some(ToolsCapabilities { list_changed: None }),
                            ..ServerCapabilities::default()
                        },
                        server_info: Implementation {
                            name: CONVERSATION_SERVER_NAME.into(),
                            title: Some("Zee".into()),
                            version: env!("CARGO_PKG_VERSION").into(),
                            description: None,
                        },
                        meta: None,
                    }))
                });
                server.add_tool(tools::Overview(this.clone()));
                server.add_tool(tools::Save(this.clone()));
                server.add_tool(command_tools::ReadSkill(this.clone()));
                server.add_tool(command_tools::FindCommands(this.clone()));
                server.add_tool(command_tools::RunCommands(this.clone()));
                server.add_tool(command_tools::Check(this.clone()));
                server.add_tool(command_tools::Undo(this.clone()));
                let started = this.update(cx, |this, cx| {
                    let socket = server.socket_path().to_owned();
                    this.server = Some(server);
                    this.share_connection(socket, cx).log_err();
                });
                if let Err(error) = started {
                    log::debug!("Zee closed before its agent server started: {error}");
                }
            }),
        }
    }

    fn share_connection(&self, socket: PathBuf, cx: &mut Context<Self>) -> Result<()> {
        let command = command(std::env::current_exe()?, socket, self.shared_token.clone());
        ContextServerDescriptorRegistry::default_global(cx).update(cx, |registry, cx| {
            registry.register_context_server_descriptor(
                CONVERSATION_SERVER_NAME.into(),
                Arc::new(SharedConnection(command)),
                cx,
            )
        });
        Ok(())
    }

    /// Makes the server ready for one more conversation about a project.
    fn connect(
        &mut self,
        project: &Entity<Project>,
        cx: &mut Context<Self>,
    ) -> Option<ConversationServer> {
        if !project.read(cx).is_local() {
            return None;
        }
        let socket = self.server.as_ref()?.socket_path().to_owned();
        let program = std::env::current_exe().log_err()?;
        self.conversations.retain(|_, conversation| {
            let thread = conversation.thread.as_ref();
            thread.is_none_or(|thread| thread.upgrade().is_some())
                && conversation.project.upgrade().is_some()
        });
        let token = Uuid::new_v4().to_string();
        self.conversations.insert(
            token.clone(),
            Conversation {
                project: project.downgrade(),
                thread: None,
            },
        );
        let this = cx.weak_entity();
        Some(ConversationServer {
            name: CONVERSATION_SERVER_NAME.into(),
            configuration: ContextServerConfiguration::Custom {
                command: command(program, socket, token.clone()),
                remote: false,
                launcher: None,
            },
            opened: Box::new(move |thread, cx| {
                let thread = thread.downgrade();
                this.update(cx, |this, _| {
                    if let Some(conversation) = this.conversations.get_mut(&token) {
                        conversation.thread = Some(thread);
                    }
                })
                .log_err();
            }),
        })
    }

    fn conversation(&self, caller: &Caller, cx: &App) -> Result<Conversation> {
        let token = caller.token.as_ref();
        let conversation = if token == Some(&self.shared_token) {
            let id = caller.conversation.as_ref();
            id.and_then(|id| self.threads.get(id)?.upgrade())
                .filter(|thread| thread.read(cx).project().read(cx).is_local())
                .map(|thread| Conversation {
                    project: thread.read(cx).project().downgrade(),
                    thread: Some(thread.downgrade()),
                })
        } else {
            token.and_then(|token| self.conversations.get(token).cloned())
        };
        conversation
            .context("Zee does not know this conversation. Start a new one in the Agent panel.")
    }
}

fn command(program: PathBuf, socket: PathBuf, token: String) -> ContextServerCommand {
    ContextServerCommand {
        path: program,
        args: vec!["--agent-server".into(), socket.to_string_lossy().into()],
        env: Some(HashMap::from_iter([(bridge::TOKEN_VARIABLE.into(), token)])),
        timeout: Some(TIMEOUT_SECONDS),
    }
}

impl Conversation {
    fn project(&self) -> Result<Entity<Project>> {
        self.project.upgrade().context("The project is closed.")
    }

    /// Asks the person in the conversation. Harnesses differ in what they ask
    /// about, so Zee does not rely on them.
    async fn ask(
        &self,
        question: String,
        details: Option<serde_json::Value>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let thread = self.thread.as_ref().and_then(|thread| thread.upgrade());
        let thread = thread.context("The conversation is closed, so nobody can allow this.")?;
        let id = acp::ToolCallId::new(format!("zee-{}", Uuid::new_v4()));
        let options = PermissionOptions::Flat(vec![
            acp::PermissionOption::new(
                acp::PermissionOptionId::new("allow"),
                "Allow",
                acp::PermissionOptionKind::AllowOnce,
            ),
            acp::PermissionOption::new(
                acp::PermissionOptionId::new("reject"),
                "Reject",
                acp::PermissionOptionKind::RejectOnce,
            ),
        ]);
        let answer = thread.update(cx, |thread, cx| {
            thread.request_tool_call_update_authorization(
                acp::ToolCallUpdate::new(id.clone())
                    .title(question)
                    .raw_input(details),
                options,
                AuthorizationKind::PermissionGrant,
                cx,
            )
        })?;
        match answer.await {
            RequestPermissionOutcome::Selected(answer)
                if answer.option_kind == acp::PermissionOptionKind::AllowOnce =>
            {
                thread.update(cx, |thread, cx| {
                    thread.upsert_local_tool_call(
                        acp::ToolCallUpdate::new(id).status(acp::ToolCallStatus::Completed),
                        cx,
                    )
                })
            }
            RequestPermissionOutcome::Selected(_) => {
                bail!("The person did not allow this. Do not try it another way.")
            }
            RequestPermissionOutcome::Cancelled
            | RequestPermissionOutcome::InterruptedByFollowUp => {
                bail!("The person did not answer, so nothing was done.")
            }
        }
    }
}

/// The path as people see it in the project, or the whole path outside of it.
fn path_in_project(path: &std::path::Path, project: &Project, cx: &App) -> Arc<str> {
    let relative = project.visible_worktrees(cx).find_map(|worktree| {
        let folder = worktree.read(cx).abs_path();
        path.strip_prefix(&folder).ok()
    });
    relative.unwrap_or(path).to_string_lossy().into()
}

#[cfg(test)]
mod tests {
    use std::{path::Path, rc::Rc, time::Duration};

    use acp_thread::{AgentConnection as _, SelectedPermissionOutcome, StubAgentConnection};
    use engineering_engine::{
        EngineAdapter, EngineSession, EngineStatus, fake::FakeEngine, kelvin::Kelvin,
        solidcraft::SolidCraft,
    };
    use gpui::TestAppContext;
    use net::async_net::UnixStream;
    use project::FakeFs;
    use serde_json::{Value, json};
    use settings::SettingsStore;
    use smol::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use util::path_list::PathList;

    use super::*;

    /// Speaks to the server as an agent does, without a model behind it.
    struct Client(BufReader<UnixStream>);

    impl Client {
        async fn new(socket: &Path, token: &str) -> Self {
            let mut client = Self(BufReader::new(UnixStream::connect(socket).await.unwrap()));
            let introduction = json!({
                "jsonrpc": "2.0",
                "method": context_server::listener::INTRODUCTION,
                "params": { "token": token },
            });
            client.send(introduction).await;
            client
        }

        async fn send(&mut self, message: Value) {
            let line = format!("{message}\n");
            self.0.get_mut().write_all(line.as_bytes()).await.unwrap();
        }

        async fn ask(&mut self, method: &str, params: Value) {
            self.send(json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }))
                .await;
        }

        async fn call(&mut self, tool: &str, arguments: Value) {
            self.ask(
                "tools/call",
                json!({ "name": tool, "arguments": arguments }),
            )
            .await;
        }

        async fn reply(&mut self) -> Value {
            let mut line = String::new();
            self.0.read_line(&mut line).await.unwrap();
            serde_json::from_str::<Value>(&line).unwrap()["result"].take()
        }
    }

    async fn answer(thread: &Entity<AcpThread>, is_allowed: bool, cx: &mut TestAppContext) {
        for _ in 0..200 {
            cx.run_until_parked();
            let question = thread.read_with(cx, |thread, _| {
                thread.pending_permission_requests().next().map(|it| it.id)
            });
            if let Some(question) = question {
                let (option, kind) = match is_allowed {
                    true => ("allow", acp::PermissionOptionKind::AllowOnce),
                    false => ("reject", acp::PermissionOptionKind::RejectOnce),
                };
                let option = acp::PermissionOptionId::new(option);
                let outcome = SelectedPermissionOutcome::new(option, kind);
                thread.update(cx, |thread, cx| {
                    thread.authorize_permission_request(question, outcome, cx)
                });
                return;
            }
            // The request comes over a real socket, so the test clock cannot
            // stand in.
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("nobody was asked");
    }

    struct Setup {
        server: Entity<AgentServer>,
        thread: Entity<AcpThread>,
        socket: PathBuf,
        token: String,
    }

    impl Setup {
        async fn new(folder: &Path, cx: &mut TestAppContext) -> Self {
            cx.executor().allow_parking();
            cx.update(|cx| {
                let settings = SettingsStore::test(cx);
                cx.set_global(settings);
            });
            let files = FakeFs::new(cx.executor());
            files.insert_tree(folder, json!({ "plate.sc": "" })).await;
            let project = Project::test(files, [folder], cx).await;
            let server = cx.new(AgentServer::new);
            for _ in 0..200 {
                cx.run_until_parked();
                if server.read_with(cx, |server, _| server.server.is_some()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let own = server.update(cx, |server, cx| server.connect(&project, cx).unwrap());
            let command = own.configuration.command().unwrap().clone();
            let stub = Rc::new(StubAgentConnection::new());
            let thread =
                cx.update(|cx| stub.new_session(project.clone(), PathList::new(&[folder]), cx));
            let thread = thread.await.unwrap();
            cx.update(|cx| (own.opened)(&thread, cx));
            Self {
                server,
                thread,
                socket: PathBuf::from(&command.args[1]),
                token: command.env.unwrap()[bridge::TOKEN_VARIABLE].clone(),
            }
        }
    }

    #[gpui::test]
    async fn test_an_agent_sees_designs_and_asks_before_it_saves(cx: &mut TestAppContext) {
        let Setup {
            server,
            thread,
            socket,
            token,
        } = Setup::new(Path::new("/project"), cx).await;
        let open = |file: &str, cx: &mut App| {
            EngineSession::for_project(Arc::new(FakeEngine::default()), Path::new(file).into(), cx)
        };
        let (plate, _elsewhere) =
            cx.update(|cx| (open("/project/plate.sc", cx), open("/other/secret.sc", cx)));

        let mut client = Client::new(&socket, &token).await;
        let hello = json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" },
        });
        client.ask("initialize", hello).await;
        assert_eq!(client.reply().await["serverInfo"]["name"], "zee");
        client.ask("tools/list", json!({})).await;
        assert_eq!(client.reply().await["tools"].as_array().unwrap().len(), 7);

        client.call("overview", json!({})).await;
        let overview = client.reply().await["structuredContent"].take();
        assert_eq!(overview["designs"].as_array().unwrap().len(), 1);
        assert_eq!(overview["designs"][0]["design"], "plate.sc");

        for is_allowed in [false, true] {
            client.call("save", json!({ "design": "plate.sc" })).await;
            answer(&thread, is_allowed, cx).await;
            assert_eq!(client.reply().await["isError"], !is_allowed);
        }
        client.call("save", json!({ "design": "secret.sc" })).await;
        assert_eq!(client.reply().await["isError"], true);

        let shared = server.read_with(cx, |server, _| server.shared_token.clone());
        let mut native = Client::new(&socket, &shared).await;
        native.call("overview", json!({})).await;
        assert_eq!(native.reply().await["isError"], true);
        let id = thread.read_with(cx, |thread, _| thread.session_id().to_string());
        let call = json!({
            "name": "save",
            "arguments": { "design": "plate.sc" },
            "_meta": { context_server::listener::CONVERSATION: id },
        });
        native.ask("tools/call", call).await;
        answer(&thread, true, cx).await;
        assert_eq!(native.reply().await["isError"], false);

        let mut stranger = Client::new(&socket, "guessed").await;
        stranger.call("overview", json!({})).await;
        assert_eq!(stranger.reply().await["isError"], true);
        drop(plate);
    }

    /// `script/zee test` passes the paths of the engines. Without them, tests
    /// with real engines are skipped.
    fn executable(variable: &str) -> Option<PathBuf> {
        let executable = std::env::var_os(variable).map(PathBuf::from);
        if executable.is_none() {
            eprintln!("skipped: {variable} is not set");
        }
        executable
    }

    async fn wait_until_ready(session: &Entity<EngineSession>, cx: &mut TestAppContext) {
        for _ in 0..1000 {
            cx.run_until_parked();
            match session.read_with(cx, |session, _| session.status().clone()) {
                EngineStatus::Ready => return,
                EngineStatus::Failed(problem) => panic!("{problem}"),
                EngineStatus::Starting => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        panic!("the engine did not start");
    }

    fn text(reply: &Value) -> &str {
        reply["content"][0]["text"].as_str().unwrap()
    }

    fn read(reply: &Value) -> Value {
        assert_eq!(reply["isError"], false, "{reply}");
        serde_json::from_str(text(reply)).unwrap()
    }

    #[gpui::test]
    async fn test_an_agent_changes_a_part(cx: &mut TestAppContext) {
        let Some(executable) = executable("ZEE_SOLIDCRAFT") else {
            return;
        };
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let file = folder.join("plate.sc");
        let setup = Setup::new(&folder, cx).await;
        let engine = SolidCraft::new(executable, file.clone());
        engine
            .create_design(&cx.background_executor.clone())
            .await
            .unwrap();
        let session =
            cx.update(|cx| EngineSession::for_project(Arc::new(engine), file.clone().into(), cx));
        wait_until_ready(&session, cx).await;
        let mut agent = Client::new(&setup.socket, &setup.token).await;
        let run = |commands: Value| json!({ "design": "plate.sc", "commands": commands });

        let search = json!({ "design": "plate.sc", "search": "extrude" });
        agent.call("find_commands", search).await;
        let found = read(&agent.reply().await);
        assert_eq!(found["commands"][0]["command"], "solid.extrude");
        assert_eq!(found["commands"][0]["asks"], false);

        let height = async |agent: &mut Client| {
            let commands = json!([{ "command": "inspect_design" }]);
            agent.call("run_commands", run(commands)).await;
            let reply = read(&agent.reply().await);
            let bodies = &reply["replies"][0]["reply"];
            let bodies = bodies.get("result").unwrap_or(bodies);
            bodies["bodies"].to_string()
        };
        let build = json!([
            { "command": "solid.box", "arguments": { "length": 60, "width": 40, "height": 8 } },
            { "command": "timeline.edit", "arguments": { "feature": "Box1", "set": { "height": "12" } } },
        ]);
        agent.call("run_commands", run(build)).await;
        let reply = read(&agent.reply().await);
        assert_eq!(reply["has_unsaved_changes"], true, "{reply}");
        assert_eq!(reply["replies"][1]["error"], Value::Null, "{reply}");
        let bodies = height(&mut agent).await;
        assert!(bodies.contains("12.0"), "{bodies}");

        let refused = json!([{ "command": "batch" }]);
        agent.call("run_commands", run(refused)).await;
        assert_eq!(agent.reply().await["isError"], true);

        let exported = folder.join("plate.step");
        let export = json!([{ "command": "file.export", "arguments": { "path": exported } }]);
        for is_allowed in [false, true] {
            agent.call("run_commands", run(export.clone())).await;
            answer(&setup.thread, is_allowed, cx).await;
            assert_eq!(agent.reply().await["isError"], !is_allowed);
            assert_eq!(exported.exists(), is_allowed);
        }

        agent.call("check", json!({ "design": "plate.sc" })).await;
        assert_eq!(read(&agent.reply().await)["failing_steps"], json!([]));

        // A later change of the person is not undone without asking.
        let arguments = json!({ "length": 5, "width": 5, "height": 5, "corner": [100, 0, 0] });
        let changed = session.update(cx, |session, cx| session.run("solid.box", arguments, cx));
        changed.await.unwrap();
        agent.call("undo", json!({ "design": "plate.sc" })).await;
        answer(&setup.thread, false, cx).await;
        assert_eq!(agent.reply().await["isError"], true);
        let steps = |cx: &mut TestAppContext| {
            session.read_with(cx, |session, _| {
                session.state().history.as_ref().unwrap().steps.len()
            })
        };
        assert_eq!(steps(cx), 2);
        agent.call("undo", json!({ "design": "plate.sc" })).await;
        answer(&setup.thread, true, cx).await;
        assert_eq!(text(&agent.reply().await), "Undid 3 steps in plate.sc.");
        assert_eq!(steps(cx), 0);
    }

    /// A new version of an engine can bring commands that Zee does not know.
    #[gpui::test]
    async fn test_every_command_has_a_permission(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (Some(solidcraft), Some(kelvin)) =
            (executable("ZEE_SOLIDCRAFT"), executable("ZEE_KELVIN"))
        else {
            return;
        };
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let part = folder.join("a.sc");
        let solidcraft = SolidCraft::new(solidcraft, part.clone());
        let executor = cx.background_executor.clone();
        solidcraft.create_design(&executor).await.unwrap();
        let board = folder.join("b.kicad_pro");
        let kelvin = Kelvin::new(kelvin);
        let board = kelvin.create_project(&board, &executor).await.unwrap();
        let tools = ToolFolder::built_in().unwrap();
        let engines: [(Arc<dyn EngineAdapter>, _); 2] =
            [(Arc::new(solidcraft), part), (Arc::new(kelvin), board)];
        for (engine, file) in engines {
            let name = engine.name();
            let session = cx.new(|cx| EngineSession::new(engine, file.into(), cx));
            wait_until_ready(&session, cx).await;
            let tool = tools.iter().find(|tool| tool.engine == *name).unwrap();
            let commands = session.read_with(cx, |session, _| session.commands().clone());
            assert!(commands.len() > 100, "{name}");
            let unknown: Vec<_> = commands
                .iter()
                .filter(|command| tool.permission(&command.name, command.read_only).is_none())
                .map(|command| command.name.as_ref())
                .collect();
            assert!(unknown.is_empty(), "{name}: {unknown:?}");
        }
    }
}
