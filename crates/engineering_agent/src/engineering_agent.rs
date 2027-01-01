//! The MCP server through which agents work with the engineering tools of Zee.

mod activity;
mod bridge;
mod command_tools;
mod holds;
mod job_tools;
mod notes;
mod outside;
mod own_tools;
mod task_tools;
mod timeline;
mod tool_folder;
mod tools;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use acp_thread::{AcpThread, AuthorizationKind, PermissionOptions, RequestPermissionOutcome};
use agent_client_protocol::v2::schema as acp;
use agent_servers::{CONVERSATION_SERVER_NAME, ConversationServer};
use anyhow::{Context as _, Result, bail, ensure};
use collections::HashMap;
use context_server::{
    ContextServerCommand,
    listener::{Caller, Cancellation, McpServer},
    types::{
        Implementation, InitializeResponse, LATEST_PROTOCOL_VERSION, ProtocolVersion,
        ServerCapabilities, ToolsCapabilities, requests::Initialize,
    },
};
use engineering_engine::EngineSession;
use engineering_workbench::{AgentRules, TaskFolders, allow_saves, has_workbench};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, Subscription, Task, WeakEntity,
};
use project::{
    Project,
    context_server_store::{
        ContextServerConfiguration,
        registry::{ContextServerDescriptor, ContextServerDescriptorRegistry},
    },
    trusted_worktrees::TrustedWorktrees,
    worktree_store::WorktreeStore,
};
use settings::Settings as _;
use util::ResultExt as _;
use uuid::Uuid;

use activity::Event;
use outside::{Address, Outside};
use own_tools::{OwnTool, OwnTools};
use tool_folder::ToolFolder;

pub use activity::{TaskCommand, commands_of_task};
pub use bridge::run_bridge;

const ALWAYS_THESE_TYPES: &str = "always_these_types";
const ALWAYS: &str = "always";
const NOT_ALLOWED: &str = "The person did not allow this. Do not try it another way.";

const INSTRUCTIONS: &str = "\
Zee has engineering workbenches for parts, boards, and simulations. Use these tools for their \
files instead of editing the files as text. Start with `overview`, choose the workbench by its \
purpose, and read its skill with `read_skill` before the first change. Before you design, read the \
requirements that matter for the task with `read_notes`, and record what you decide and why with \
`write_note`. If a task would break a decision that the person holds, stop and ask them. Zee asks \
the person before anything is saved, exported, or run outside the design. If they refuse, do not \
look for another way.";

/// People take their time to answer a question.
const TIMEOUT_SECONDS: u64 = 60 * 60;

struct GlobalAgentServer(#[expect(dead_code)] Entity<AgentServer>);

impl Global for GlobalAgentServer {}

pub fn init(cx: &mut App) {
    let folder: Arc<Path> = paths::data_dir().as_path().into();
    activity::init(folder.clone(), cx);
    timeline::init(cx);
    let server = cx.new(|cx| AgentServer::new(Some(folder), cx));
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
    /// The token of agents outside Zee, which can read it from a private file.
    outside_token: String,
    /// The designs that are open in tools of projects, each with the tool as it
    /// was when the person allowed it.
    own_designs: Vec<OwnDesign>,
    _new_threads: Subscription,
    _start: Task<()>,
}

struct OwnDesign {
    session: WeakEntity<EngineSession>,
    description: ToolFolder,
    fingerprint: String,
}

/// Files that agents can write without asking, if the person says so.
struct Saves {
    /// The folder of the project that they are in.
    project: Arc<Path>,
    file_types: BTreeSet<String>,
}

#[derive(Clone)]
struct Conversation {
    project: WeakEntity<Project>,
    thread: Option<WeakEntity<AcpThread>>,
    /// Set for an agent that is not in the Agent panel.
    outside: Option<Outside>,
    cancellation: Cancellation,
}

impl AgentServer {
    /// Agents outside Zee find the server through a file in the folder.
    fn new(folder: Option<Arc<Path>>, cx: &mut Context<Self>) -> Self {
        Self {
            server: None,
            tools: ToolFolder::built_in().log_err().unwrap_or_default(),
            conversations: HashMap::default(),
            shared_token: Uuid::new_v4().to_string(),
            threads: HashMap::default(),
            outside_token: Uuid::new_v4().to_string(),
            own_designs: Vec::new(),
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
                        instructions: Some(INSTRUCTIONS.into()),
                        meta: None,
                    }))
                });
                server.add_tool(tools::Overview(this.clone()));
                server.add_tool(tools::OpenDesign(this.clone()));
                server.add_tool(tools::CreateDesign(this.clone()));
                server.add_tool(tools::Save(this.clone()));
                server.add_tool(command_tools::ReadSkill(this.clone()));
                server.add_tool(command_tools::FindCommands(this.clone()));
                server.add_tool(command_tools::RunCommands(this.clone()));
                server.add_tool(command_tools::Check(this.clone()));
                server.add_tool(command_tools::Undo(this.clone()));
                server.add_tool(command_tools::TakePicture(this.clone()));
                server.add_tool(job_tools::StartJob(this.clone()));
                server.add_tool(job_tools::ReadJob(this.clone()));
                server.add_tool(notes::ReadNotes(this.clone()));
                server.add_tool(notes::WriteNote(this.clone()));
                server.add_tool(task_tools::ListTasks(this.clone()));
                server.add_tool(task_tools::TakeTask(this.clone()));
                server.add_tool(task_tools::ProposeTask(this.clone()));
                server.add_tool(task_tools::FinishTask(this.clone()));
                let started = this.update(cx, |this, cx| {
                    let socket = server.socket_path().to_owned();
                    this.server = Some(server);
                    if let Some(folder) = folder {
                        let address = Address {
                            socket: socket.clone(),
                            token: this.outside_token.clone(),
                        };
                        cx.background_spawn(async move { address.write(&folder).log_err() })
                            .detach();
                    }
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
                outside: None,
                cancellation: Cancellation::default(),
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
        if token == Some(&self.outside_token) {
            let folder = caller.folder.as_deref();
            let folder = folder.context("Say which folder you work in.")?;
            return Ok(Conversation {
                project: outside::project_of(folder, cx)?.downgrade(),
                thread: None,
                outside: Some(Outside {
                    client: caller.client.as_deref().unwrap_or("An agent").into(),
                    connection: caller.connection,
                }),
                cancellation: caller.cancellation.clone(),
            });
        }
        let conversation = if token == Some(&self.shared_token) {
            let id = caller.conversation.as_ref();
            id.and_then(|id| self.threads.get(id)?.upgrade())
                .filter(|thread| thread.read(cx).project().read(cx).is_local())
                .map(|thread| Conversation {
                    project: thread.read(cx).project().downgrade(),
                    thread: Some(thread.downgrade()),
                    outside: None,
                    cancellation: Cancellation::default(),
                })
        } else {
            token.and_then(|token| self.conversations.get(token).cloned())
        };
        let conversation = conversation
            .context("Zee does not know this conversation. Start a new one in the Agent panel.")?;
        Ok(Conversation {
            cancellation: caller.cancellation.clone(),
            ..conversation
        })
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

    /// The tools that a trusted project brings. The text of others would reach
    /// the agent like an instruction.
    async fn own_tools(
        &self,
        server: &WeakEntity<AgentServer>,
        cx: &mut AsyncApp,
    ) -> Result<OwnTools> {
        let project = self.project()?;
        let folders: Vec<PathBuf> = cx.update(|cx| {
            let Some(trust) = TrustedWorktrees::try_get_global(cx) else {
                return Vec::new();
            };
            let store = project.read(cx).worktree_store();
            let worktrees: Vec<_> = project.read(cx).visible_worktrees(cx).collect();
            let worktrees = worktrees.into_iter().filter(|worktree| {
                let id = worktree.read(cx).id();
                trust.update(cx, |trust, cx| trust.can_trust(&store, id, cx))
            });
            let worktrees: Vec<_> = worktrees.collect();
            let folders = worktrees.iter().map(|it| it.read(cx).abs_path());
            folders.map(|folder| folder.to_path_buf()).collect()
        });
        let built_in = server.read_with(cx, |server, _| server.tools.clone())?;
        let mut found = cx
            .background_spawn(async move { own_tools::read(&folders, &built_in, |_| false) })
            .await;
        cx.update(|cx| {
            let mut problems = Vec::new();
            found.tools.retain(|OwnTool { description, .. }| {
                let mut extensions = description.extensions.iter();
                let taken = extensions.find(|extension| has_workbench(extension, cx));
                if let Some(taken) = taken {
                    let title = &description.title;
                    problems.push(format!(
                        "{title} cannot be used: a workbench opens .{taken}"
                    ));
                }
                taken.is_none()
            });
            found.problems.extend(problems);
        });
        Ok(found)
    }

    /// An error if the agent does not wait for the answer any more, so that
    /// nothing else happens.
    fn ensure_wanted(&self) -> Result<()> {
        ensure!(!self.cancellation.is_cancelled(), "The call was cancelled.");
        Ok(())
    }

    /// Asks the person in the conversation. Harnesses differ in what they ask
    /// about, so Zee does not rely on them. The question is about a design or a
    /// folder.
    async fn ask(
        &self,
        question: String,
        place: &Path,
        details: Option<serde_json::Value>,
        saves: Option<Saves>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let is_allowed = cx.update(|cx| {
            let rules = AgentRules::get_global(cx);
            let mut saves = saves.iter();
            saves.any(|saves| {
                TaskFolders::contain(&saves.project, cx)
                    || rules.allows_saves(&saves.project, &saves.file_types)
            })
        });
        if is_allowed {
            return Ok(());
        }
        let request = self.request(cx)?;
        let answered = self.answer_to(question.clone(), details, saves, cx).await;
        let answer = match &answered {
            Ok(answer) => answer.clone(),
            Err(error) => format!("{error:#}"),
        };
        let event = Event::Answer { question, answer };
        cx.update(|cx| activity::record(&request, place.to_path_buf(), None, event, cx));
        answered?;
        self.ensure_wanted()
    }

    /// The name of the answer with which the person allowed something.
    async fn answer_to(
        &self,
        question: String,
        details: Option<serde_json::Value>,
        saves: Option<Saves>,
        cx: &mut AsyncApp,
    ) -> Result<String> {
        let id = acp::ToolCallId::new(format!("zee-{}", Uuid::new_v4()));
        let mut options = vec![(
            "allow",
            "Allow".into(),
            acp::PermissionOptionKind::AllowOnce,
        )];
        if let Some(saves) = &saves {
            let file_types = saves.file_types.iter().map(|it| format!(".{it}"));
            let file_types = file_types.collect::<Vec<_>>().join(" and ");
            let always = acp::PermissionOptionKind::AllowAlways;
            options.push((
                ALWAYS_THESE_TYPES,
                format!("Always Allow {file_types}"),
                always.clone(),
            ));
            options.push((ALWAYS, "Always Allow All Files".into(), always));
        }
        options.push((
            "reject",
            "Reject".into(),
            acp::PermissionOptionKind::RejectOnce,
        ));
        let options = options.into_iter().map(|(id, label, kind)| {
            acp::PermissionOption::new(acp::PermissionOptionId::new(id), label, kind)
        });
        let options = PermissionOptions::Flat(options.collect());
        if let Some(outside) = &self.outside {
            let project = self.project()?;
            let client = &outside.client;
            let cancellation = &self.cancellation;
            let answer = outside::ask(
                client,
                &project,
                question,
                details,
                options,
                cancellation,
                cx,
            );
            let answer = answer.await?;
            return self.accept(answer.name, &answer.option_id, answer.kind, saves, cx);
        }
        let thread = self.thread.as_ref().and_then(|thread| thread.upgrade());
        let thread = thread.context("The conversation is closed, so nobody can allow this.")?;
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
            RequestPermissionOutcome::Selected(answer) => {
                let (option, kind) = (answer.option_id, answer.option_kind);
                let accepted = self.accept(option.0.to_string(), &option, kind, saves, cx)?;
                thread.update(cx, |thread, cx| {
                    thread.upsert_local_tool_call(
                        acp::ToolCallUpdate::new(id).status(acp::ToolCallStatus::Completed),
                        cx,
                    )
                })?;
                Ok(accepted)
            }
            RequestPermissionOutcome::Cancelled
            | RequestPermissionOutcome::InterruptedByFollowUp => {
                bail!("The person did not answer, so nothing was done.")
            }
        }
    }

    fn accept(
        &self,
        name: String,
        option: &acp::PermissionOptionId,
        kind: acp::PermissionOptionKind,
        saves: Option<Saves>,
        cx: &mut AsyncApp,
    ) -> Result<String> {
        let is_always = kind == acp::PermissionOptionKind::AllowAlways;
        ensure!(
            is_always || kind == acp::PermissionOptionKind::AllowOnce,
            "{NOT_ALLOWED}"
        );
        if is_always && let Some(saves) = saves {
            let is_every_type = option.0.as_ref() == ALWAYS;
            let file_types = (!is_every_type).then_some(saves.file_types);
            let project = self.project()?;
            cx.update(|cx| {
                let fs = project.read(cx).fs().clone();
                allow_saves(&saves.project, file_types, fs, cx);
            });
        }
        Ok(name)
    }
}

/// The path as people see it in the project, or the whole path outside of it.
fn path_in_project(path: &Path, project: &Project, cx: &App) -> Arc<str> {
    let relative = project.visible_worktrees(cx).find_map(|worktree| {
        let folder = worktree.read(cx).abs_path();
        path.strip_prefix(&folder).ok()
    });
    relative.unwrap_or(path).to_string_lossy().into()
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc, time::Duration};

    use acp_thread::{AgentConnection as _, SelectedPermissionOutcome, StubAgentConnection};
    use engineering_engine::{
        EngineAdapter, EngineSession, EngineStatus,
        fake::FakeEngine,
        kelvin::Kelvin,
        simulator::{
            CIRCUITS, CONTROLLERS, HEAT_ESTIMATES, MECHANISMS, PROPELLERS, Program, SYSTEMS,
            Simulator, WINGS,
        },
        solidcraft::SolidCraft,
    };
    use engineering_workbench::{
        BackgroundButton, BackgroundDesigns, Discipline, JobStatus, Jobs, UndoLabel,
        register_discipline, set_undo_label,
    };
    use fs::{FakeFs, Fs as _};
    use gpui::TestAppContext;
    use net::async_net::UnixStream;
    use project::trusted_worktrees::{self, PathTrust, TrustedWorktrees};
    use project_tasks::{AgentChoice, Run, RunState, TaskAction, TaskAgents, TaskRuns, TaskStore};
    use serde_json::{Value, json};
    use settings::SettingsStore;
    use smol::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use util::path_list::PathList;
    use workspace::{CloseIntent, MultiWorkspace, WorkbenchKind};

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
        let (option, kind) = match is_allowed {
            true => ("allow", acp::PermissionOptionKind::AllowOnce),
            false => ("reject", acp::PermissionOptionKind::RejectOnce),
        };
        choose(thread, option, kind, cx);
    }

    fn choose(
        thread: &Entity<AcpThread>,
        option: &'static str,
        kind: acp::PermissionOptionKind,
        cx: &mut TestAppContext,
    ) {
        for _ in 0..200 {
            cx.run_until_parked();
            let question = thread.read_with(cx, |thread, _| {
                thread.pending_permission_requests().next().map(|it| it.id)
            });
            if let Some(question) = question {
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
            Self::for_project(project, folder, cx).await
        }

        async fn for_project(
            project: Entity<Project>,
            folder: &Path,
            cx: &mut TestAppContext,
        ) -> Self {
            let server = cx.new(|cx| AgentServer::new(None, cx));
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
        assert_eq!(client.reply().await["tools"].as_array().unwrap().len(), 18);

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

    fn trust(project: &Entity<Project>, cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = project.read(cx).worktree_store();
            let worktrees = project.read(cx).visible_worktrees(cx);
            let worktrees = worktrees.map(|it| PathTrust::Worktree(it.read(cx).id()));
            let worktrees = worktrees.collect();
            let trust = TrustedWorktrees::try_get_global(cx).unwrap();
            trust.update(cx, |trust, cx| trust.trust(&store, worktrees, cx));
        });
    }

    /// Applies the settings file as Zee does when it changes.
    async fn load_settings(files: &Arc<FakeFs>, cx: &mut TestAppContext) {
        cx.run_until_parked();
        let text = files.load(paths::settings_file()).await.unwrap();
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.set_user_settings(&text, cx).unwrap();
        });
    }

    #[gpui::test]
    async fn test_an_agent_works_without_a_tab(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            trusted_worktrees::init(HashMap::default(), cx);
            register_discipline(
                Discipline {
                    kind: WorkbenchKind::MechanicalCad,
                    engine_for: |file, _| Ok((Arc::new(FakeEngine::default()), file.into())),
                    reads_extension: |extension| extension == "sc",
                },
                None,
                cx,
            );
        });
        let files = FakeFs::new(cx.executor());
        files
            .insert_tree(
                "/project",
                json!({ "parts": { "plate.sc": "", "a.txt": "" } }),
            )
            .await;
        files
            .insert_tree(paths::config_dir(), json!({ "settings.json": "{}" }))
            .await;
        let folder = Path::new("/project");
        let project = Project::test_with_worktree_trust(files.clone(), [folder], cx).await;
        let setup = Setup::for_project(project.clone(), folder, cx).await;
        let thread = setup.thread;
        setup.server.update(cx, |server, _| {
            let tool = "title = 'Test'\nengine = 'Fake Engine'\nextensions = ['sc']\npurpose = ''\n\
                        [commands]\nedit = ['edit']\nexport = ['export']";
            server.tools.push(toml::from_str(tool).unwrap());
        });
        let mut client = Client::new(&setup.socket, &setup.token).await;
        let plate = json!({ "file": "parts/plate.sc" });

        client.call("open_design", plate.clone()).await;
        let refused = client.reply().await;
        assert!(text(&refused).contains("restricted"), "{refused}");
        trust(&project, cx);
        for wrong in ["parts/a.txt", "parts/none.sc", "parts", "../secret.sc"] {
            client.call("open_design", json!({ "file": wrong })).await;
            assert_eq!(client.reply().await["isError"], true, "{wrong}");
        }
        client.call("open_design", plate.clone()).await;
        let opened = client.reply().await["structuredContent"].take();
        assert_eq!(opened["design"], "parts/plate.sc");
        assert_eq!(opened["has_tab"], false);

        let design = json!({ "design": "parts/plate.sc" });
        let export = |path: &str| {
            let command = json!({ "command": "export", "arguments": { "path": path } });
            json!({ "design": "parts/plate.sc", "commands": [command] })
        };
        let always = acp::PermissionOptionKind::AllowAlways;
        client.call("save", design.clone()).await;
        choose(&thread, ALWAYS_THESE_TYPES, always.clone(), cx);
        assert_eq!(client.reply().await["isError"], false);
        load_settings(&files, cx).await;
        client.call("save", design.clone()).await;
        assert_eq!(client.reply().await["isError"], false);
        // Another type still asks, and so does a place that is not an ordinary
        // one in the project.
        client.call("run_commands", export("plate.step")).await;
        choose(&thread, ALWAYS, always, cx);
        client.reply().await;
        load_settings(&files, cx).await;
        client.call("run_commands", export("plate.stl")).await;
        assert!(text(&client.reply().await).contains("unknown command"));
        for place in ["/elsewhere/plate.stl", ".git/plate.stl"] {
            client.call("run_commands", export(place)).await;
            answer(&thread, false, cx).await;
            assert_eq!(client.reply().await["isError"], true);
        }

        let edit = json!({ "design": "parts/plate.sc", "commands": [{ "command": "edit" }] });
        client.call("run_commands", edit).await;
        assert_eq!(client.reply().await["isError"], false);
        let file = Path::new("/project/parts/plate.sc");
        let label = Some(UndoLabel::NeverUndo);
        cx.update(|cx| set_undo_label(file, label, files.clone(), cx));
        load_settings(&files, cx).await;
        client.call("undo", design.clone()).await;
        let refused = client.reply().await;
        assert!(text(&refused).contains("Never Undo"), "{refused}");

        // The design has changes, so it stays open.
        cx.executor().advance_clock(Duration::from_secs(3600));
        client.call("overview", json!({})).await;
        let overview = client.reply().await["structuredContent"].take();
        assert_eq!(overview["designs"][0]["has_unsaved_changes"], true);
        client.call("save", design).await;
        assert_eq!(client.reply().await["isError"], false);
        cx.executor().advance_clock(Duration::from_secs(3600));
        client.call("overview", json!({})).await;
        let overview = client.reply().await["structuredContent"].take();
        assert!(
            overview["designs"].as_array().unwrap().is_empty(),
            "{overview}"
        );
    }

    thread_local! {
        static ENGINES: std::cell::RefCell<Vec<FakeEngine>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn release_engine(index: usize, cx: &mut TestAppContext) {
        cx.run_until_parked();
        let is_released = ENGINES.with_borrow(|engines| engines[index].release());
        assert!(is_released, "engine {index} is not at work");
    }

    /// Opens three designs without a tab, each in a fake engine of its own.
    async fn open_three(cx: &mut TestAppContext) -> (Entity<Project>, Setup, Client) {
        cx.executor().allow_parking();
        ENGINES.with_borrow_mut(Vec::clear);
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            trusted_worktrees::init(HashMap::default(), cx);
            register_discipline(
                Discipline {
                    kind: WorkbenchKind::MechanicalCad,
                    engine_for: |file, _| {
                        let engine = FakeEngine::default();
                        ENGINES.with_borrow_mut(|engines| engines.push(engine.clone()));
                        Ok((Arc::new(engine), file.into()))
                    },
                    reads_extension: |extension| extension == "sc",
                },
                None,
                cx,
            );
        });
        let files = FakeFs::new(cx.executor());
        let folder = Path::new("/project");
        files
            .insert_tree(folder, json!({ "a.sc": "", "b.sc": "", "c.sc": "" }))
            .await;
        let project = Project::test_with_worktree_trust(files, [folder], cx).await;
        trust(&project, cx);
        let setup = Setup::for_project(project.clone(), folder, cx).await;
        setup.server.update(cx, |server, _| {
            let tool = "title = 'Test'\nengine = 'Fake Engine'\nextensions = ['sc']\npurpose = ''\n\
                        [commands]\nedit = ['edit', 'hold', 'wrong']";
            server.tools.push(toml::from_str(tool).unwrap());
        });
        let mut agent = Client::new(&setup.socket, &setup.token).await;
        for name in ["a.sc", "b.sc", "c.sc", "a.sc"] {
            agent.call("open_design", json!({ "file": name })).await;
            let opened = agent.reply().await;
            assert_eq!(opened["isError"], false, "{opened}");
        }
        (project, setup, agent)
    }

    fn copy_counter(folder: &Path) -> PathBuf {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/counter");
        let tool = folder.join("zee-tools/counter");
        std::fs::create_dir_all(&tool).unwrap();
        for file in ["tool.toml", "SKILL.md", "counter.py"] {
            std::fs::copy(source.join(file), tool.join(file)).unwrap();
        }
        tool
    }

    /// The tool is only a folder in the project: nothing in Zee names it.
    #[gpui::test]
    async fn test_a_project_adds_its_own_tool(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            trusted_worktrees::init(HashMap::default(), cx);
        });
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let record = tempfile::tempdir().unwrap();
        cx.update(|cx| activity::init(record.path().into(), cx));
        let tool = copy_counter(&folder);
        let file = folder.join("screws.count");
        std::fs::write(&file, "40").unwrap();
        let files = FakeFs::new(cx.executor());
        files
            .insert_tree(&folder, json!({ "screws.count": "40" }))
            .await;
        files
            .insert_tree(paths::config_dir(), json!({ "settings.json": "{}" }))
            .await;
        let project = Project::test_with_worktree_trust(files.clone(), [&*folder], cx).await;
        let setup = Setup::for_project(project.clone(), &folder, cx).await;
        let thread = setup.thread;
        let mut agent = Client::new(&setup.socket, &setup.token).await;
        let has_tool = |overview: &Value| {
            let workbenches = overview["structuredContent"]["workbenches"].as_array();
            let mut workbenches = workbenches.unwrap().iter();
            workbenches.any(|it| it["workbench"] == "Counter" && it["is_from_project"] == true)
        };

        agent.call("overview", json!({})).await;
        assert!(!has_tool(&agent.reply().await), "the project is restricted");
        trust(&project, cx);
        agent.call("overview", json!({})).await;
        let overview = agent.reply().await;
        assert!(has_tool(&overview), "{overview}");
        let skill = json!({ "workbench": "counter" });
        agent.call("read_skill", skill).await;
        assert!(text(&agent.reply().await).starts_with("# Counter"));

        let open = json!({ "file": "screws.count" });
        let run = |command: &str, arguments: Value| {
            let command = json!({ "command": command, "arguments": arguments });
            json!({ "design": "screws.count", "commands": [command] })
        };
        agent.call("open_design", open.clone()).await;
        answer(&thread, false, cx).await;
        assert_eq!(agent.reply().await["isError"], true);
        agent.call("open_design", open.clone()).await;
        answer(&thread, true, cx).await;
        let opened = agent.reply().await;
        assert_eq!(opened["isError"], false, "{opened}");
        load_settings(&files, cx).await;

        agent
            .call("run_commands", run("add", json!({ "by": 5 })))
            .await;
        let added = read(&agent.reply().await);
        assert_eq!(added["replies"][0]["reply"]["count"], 45, "{added}");
        assert_eq!(added["has_unsaved_changes"], true);
        let design = json!({ "design": "screws.count" });
        agent.call("undo", design.clone()).await;
        assert_eq!(text(&agent.reply().await), "Undid 1 steps in screws.count.");
        agent
            .call("run_commands", run("add", json!({ "by": 2 })))
            .await;
        agent.reply().await;
        // The program has this tool, but it is not a way around the question.
        agent.call("run_commands", run("save", json!({}))).await;
        assert_eq!(agent.reply().await["isError"], true);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "40");
        agent.call("save", design).await;
        answer(&thread, true, cx).await;
        assert_eq!(agent.reply().await["isError"], false);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "42\n");

        // Another version asks again, and then the new one runs.
        agent.call("open_design", open.clone()).await;
        assert_eq!(agent.reply().await["isError"], false);
        let program = tool.join("counter.py");
        let source = std::fs::read_to_string(&program).unwrap();
        let twice = source.replace("int(arguments[\"by\"])", "2 * int(arguments[\"by\"])");
        assert_ne!(source, twice);
        std::fs::write(&program, twice).unwrap();
        agent.call("open_design", open).await;
        answer(&thread, true, cx).await;
        let opened = agent.reply().await;
        assert_eq!(opened["isError"], false, "{opened}");
        agent
            .call("run_commands", run("add", json!({ "by": 4 })))
            .await;
        let added = read(&agent.reply().await);
        assert_eq!(added["replies"][0]["reply"]["count"], 50, "{added}");

        // No workbench can show it, so its unsaved change is asked about when
        // the window closes.
        cx.update(|cx| {
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            engineering_workbench::init(cx);
        });
        {
            let (windows, cx) = cx.add_window_view(|window, cx| {
                MultiWorkspace::test_new(project.clone(), window, cx)
            });
            let workspace = windows.read_with(cx, |windows, _| windows.workspace().clone());
            for (answer, may_close) in [("Cancel", false), ("Save", true)] {
                let closing = workspace.update_in(cx, |workspace, window, cx| {
                    workspace.prepare_to_close(CloseIntent::CloseWindow, window, cx)
                });
                cx.run_until_parked();
                assert!(cx.has_pending_prompt());
                cx.simulate_prompt_answer(answer);
                assert_eq!(closing.await.is_ok_and(|closes| closes), may_close);
                let content = std::fs::read_to_string(&file).unwrap();
                assert_eq!(content == "50\n", may_close);
            }
        }

        cx.run_until_parked();
        let entries = activity::read(record.path(), &[folder.as_path().into()]).unwrap();
        let count = |is_kind: fn(&Event) -> bool| {
            entries.iter().filter(|entry| is_kind(&entry.event)).count()
        };
        assert_eq!(count(|it| matches!(it, Event::Command { .. })), 3);
        assert_eq!(count(|it| matches!(it, Event::Answer { .. })), 4);
        assert_eq!(count(|it| matches!(it, Event::Undo { steps: 1 })), 1);
        assert_eq!(count(|it| matches!(it, Event::Save { problem: None })), 1);
    }

    #[gpui::test]
    async fn test_an_agent_outside_zee_works_on_the_project_it_is_in(cx: &mut TestAppContext) {
        let (project, setup, _agent) = open_three(cx).await;
        cx.update(|cx| theme_settings::init(theme::LoadThemes::JustBase, cx));
        let token = setup
            .server
            .read_with(cx, |server, _| server.outside_token.clone());
        let mut outside = Client(BufReader::new(
            UnixStream::connect(&setup.socket).await.unwrap(),
        ));
        let introduce = |folder: &str| {
            json!({
                "jsonrpc": "2.0",
                "method": context_server::listener::INTRODUCTION,
                "params": { "token": token, "folder": folder },
            })
        };
        let hello = json!({ "clientInfo": { "name": "Claude Code" } });
        outside.send(introduce("/project/parts")).await;
        outside.ask("initialize", hello).await;
        outside.reply().await;
        outside.call("overview", json!({})).await;
        let refused = outside.reply().await;
        assert!(text(&refused).contains("No project"), "{refused}");

        let (_windows, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        outside.call("overview", json!({})).await;
        let overview = outside.reply().await["structuredContent"].take();
        assert_eq!(overview["designs"].as_array().unwrap().len(), 3);
        outside.send(introduce("/elsewhere")).await;
        outside.call("overview", json!({})).await;
        assert_eq!(outside.reply().await["isError"], true);
        outside.send(introduce("/project")).await;

        // Each call is a request of its own.
        for _ in 0..2 {
            outside
                .call("run_commands", start("a.sc", &["edit", "edit"]))
                .await;
            assert_eq!(outside.reply().await["isError"], false);
        }

        let click = async |answer: &'static str, cx: &mut gpui::VisualTestContext| {
            for _ in 0..200 {
                cx.run_until_parked();
                if let Some(bounds) = cx.debug_bounds(answer) {
                    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
                    cx.run_until_parked();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("nobody was asked");
        };
        let save = json!({ "design": "a.sc" });
        // Allow, two kinds of Always, and Reject.
        for (answer, is_refused) in [("answer-3", true), ("answer-0", false)] {
            outside.call("save", save.clone()).await;
            click(answer, cx).await;
            assert_eq!(outside.reply().await["isError"], is_refused);
        }

        // Nobody waits for this answer, so the question goes away, and there is
        // no reply to it.
        outside.call("save", save).await;
        for _ in 0..200 {
            cx.run_until_parked();
            if cx.debug_bounds("answer-0").is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let cancelled = json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 1 },
        });
        outside.send(cancelled).await;
        for _ in 0..200 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
            if cx.debug_bounds("answer-0").is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(cx.debug_bounds("answer-0").is_none());
        outside.call("overview", json!({})).await;
        let next = outside.reply().await;
        assert!(next["structuredContent"]["designs"].is_array(), "{next}");
    }

    /// Calls a tool and gives its answer, or what went wrong.
    async fn called(client: &mut Client, tool: &str, arguments: Value) -> (bool, String) {
        client.call(tool, arguments).await;
        let reply = client.reply().await;
        (reply["isError"] == false, text(&reply).to_owned())
    }

    fn task_run(root: &Path, folder: &Path) -> Run {
        Run {
            root: root.to_path_buf(),
            task: "TASK-1".into(),
            agent: AgentChoice {
                id: "stub".into(),
                name: "Stub".into(),
            },
            branch: "task-1".into(),
            base_branch: None,
            base: String::new(),
            checkout: folder.to_path_buf(),
            folder: folder.to_path_buf(),
            thread: None,
            state: RunState::Working,
            problem: None,
            summary: None,
            is_in_turn: true,
        }
    }

    #[gpui::test]
    async fn test_agents_take_propose_and_finish_tasks(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let base = tempfile::tempdir().unwrap();
        let base = base.path().canonicalize().unwrap();
        let (root, folder) = (base.join("main"), base.join("task-1"));
        for place in [&root, &folder] {
            std::fs::create_dir_all(place.join("backlog/tasks")).unwrap();
        }
        for (id, title, status) in [
            ("TASK-1", "Print it", "To Do"),
            ("TASK-2", "Paint it", "To Do"),
            ("TASK-3", "Draw it", "Done"),
        ] {
            let text = format!(
                "---\nid: {id}\ntitle: {title}\nstatus: {status}\ndependencies: [{}]\n---\n",
                if id == "TASK-2" { "TASK-1" } else { "" }
            );
            let file = root.join(format!("backlog/tasks/{id} - t.md"));
            std::fs::write(file, text).unwrap();
        }
        let records = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            project_tasks::init(cx);
            activity::init(records.path().into(), cx);
            TaskAgents {
                choices: |_, _| {
                    vec![AgentChoice {
                        id: "stub".into(),
                        name: "Stub".into(),
                    }]
                },
                act: |action, id, workspace, _, cx| {
                    assert!(matches!(action, TaskAction::Give(_)) && id == "TASK-1");
                    let project = workspace.project().read(cx);
                    let root = project.visible_worktrees(cx).next().unwrap();
                    let root = root.read(cx).abs_path();
                    let folder = root.parent().unwrap().join("task-1");
                    TaskRuns::global(cx).update(cx, |runs, cx| {
                        runs.add(task_run(&root, &folder), cx);
                    });
                    Task::ready(Ok(()))
                },
            }
            .register(cx);
        });
        let files = fs::RealFs::new(None, cx.executor());
        let project = Project::test(files.clone(), [root.as_path()], cx).await;
        let setup = Setup::for_project(project.clone(), &root, cx).await;
        let (_windows, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let store = cx.update(|_, cx| TaskStore::for_project(&project, cx));
        for _ in 0..400 {
            cx.run_until_parked();
            if store.read_with(cx, |store, _| store.tasks().len() == 3) {
                break;
            }
            cx.executor().advance_clock(Duration::from_millis(100));
            std::thread::sleep(Duration::from_millis(10));
        }

        let mut agent = Client::new(&setup.socket, &setup.token).await;
        let (_, listed) = called(&mut agent, "list_tasks", json!({})).await;
        let listed: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(listed["your_task"], Value::Null);
        assert_eq!(listed["tasks"].as_array().unwrap().len(), 2, "{listed}");
        assert_eq!(listed["tasks"][1]["waits_for"], json!(["TASK-1"]));

        let proposal = json!({
            "title": "Order  PLA",
            "description": "One roll.",
            "depends_on": ["TASK-1"],
        });
        let (is_done, text) = called(&mut agent, "propose_task", proposal.clone()).await;
        assert!(is_done && text.contains("TASK-4"), "{text}");
        store.read_with(cx, |store, _| {
            let task = &store.task("TASK-4").unwrap().task;
            assert_eq!(task.title, "Order PLA");
            assert_eq!(task.status, "To Do");
            assert_eq!(task.context.proposed_by.as_deref(), Some("stub"));
        });
        let (is_done, text) = called(&mut agent, "propose_task", proposal).await;
        assert!(!is_done && text.contains("TASK-4 says the same"), "{text}");

        let summary = json!({ "summary": "Printed in PLA." });
        let (is_done, text) = called(&mut agent, "finish_task", summary.clone()).await;
        assert!(
            !is_done && text.contains("not in the folder of a task"),
            "{text}"
        );
        let (is_done, text) = called(&mut agent, "take_task", json!({ "task": "TASK-1" })).await;
        assert!(is_done && text.contains("Stub"), "{text}");

        // The agent in the folder of the task sees the tasks of the project.
        let own = Project::test(files, [folder.as_path()], cx).await;
        let own = Setup::for_project(own, &folder, cx).await;
        let mut worker = Client::new(&own.socket, &own.token).await;
        let (_, listed) = called(&mut worker, "list_tasks", json!({ "task": "TASK-1" })).await;
        let listed: Value = serde_json::from_str(&listed).unwrap();
        assert_eq!(listed["your_task"], "TASK-1");
        assert_eq!(listed["tasks"][0]["agent"], "Stub: Working");
        let (is_done, text) = called(&mut worker, "take_task", json!({ "task": "TASK-2" })).await;
        assert!(
            !is_done && text.contains("You work on a task already"),
            "{text}"
        );
        let (is_done, text) = called(&mut worker, "finish_task", summary).await;
        assert!(is_done, "{text}");
        let run = cx.update(|_, cx| {
            let runs = TaskRuns::global(cx).read(cx);
            runs.run(&root, "TASK-1").cloned().unwrap()
        });
        assert_eq!(run.summary.as_deref(), Some("Printed in PLA."));

        // The record of the project has what was done in the folder of the task.
        let places = [Arc::from(root.as_path())];
        let mut entries = Vec::new();
        for _ in 0..200 {
            cx.run_until_parked();
            entries = activity::read(records.path(), &places).unwrap();
            if entries.len() == 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let finished = entries.last().unwrap();
        assert!(matches!(&finished.event, Event::Task { what, .. } if what == "Finished"));
        assert_eq!(finished.task.as_ref().unwrap().id, "TASK-1");
    }

    fn start(design: &str, commands: &[&str]) -> Value {
        let commands = commands.iter().map(|command| json!({ "command": command }));
        json!({ "design": design, "commands": commands.collect::<Vec<_>>() })
    }

    #[gpui::test]
    async fn test_the_person_stops_jobs_in_the_list(cx: &mut TestAppContext) {
        let (project, _setup, mut agent) = open_three(cx).await;
        // Opening a design twice does not list it twice.
        let count = cx.update(|cx| {
            let designs = BackgroundDesigns::global(cx).read(cx);
            designs.of_project(&project, cx).len()
        });
        assert_eq!(count, 3);
        cx.update(|cx| theme_settings::init(theme::LoadThemes::JustBase, cx));
        let (windows, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = windows.read_with(cx, |windows, _| windows.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            let button = cx.new(|cx| BackgroundButton::new(workspace, cx));
            workspace.status_bar().update(cx, |status_bar, cx| {
                status_bar.add_right_item(button, window, cx);
            });
        });
        for design in ["a.sc", "a.sc"] {
            agent
                .call("start_job", start(design, &["hold", "edit"]))
                .await;
            agent.reply().await;
        }
        let click = |element: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(element).unwrap();
            cx.simulate_click(bounds.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        click("background-button", cx);
        let state = |id: u64, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| Jobs::global(cx).read(cx).job(id).unwrap().status.clone())
        };
        click("stop-job-2", cx);
        assert_eq!(state(2, cx), JobStatus::Stopped);
        click("stop-job-1", cx);
        assert_eq!(state(1, cx), JobStatus::Stopping);
        assert!(cx.debug_bounds("stop-job-1").is_none());
        release_engine(0, cx);
        agent.call("job", json!({ "job": 1, "wait": 50 })).await;
        assert_eq!(read(&agent.reply().await)["status"], "stopped");
    }

    #[gpui::test]
    async fn test_jobs_wait_in_one_queue(cx: &mut TestAppContext) {
        let (project, setup, mut agent) = open_three(cx).await;
        let long = ["hold", "edit"];
        let mut states = Vec::new();
        for name in ["a.sc", "a.sc", "b.sc", "c.sc"] {
            agent.call("start_job", start(name, &long)).await;
            states.push(read(&agent.reply().await)["status"].take());
        }
        // The second one would only wait for the first, which has the design.
        assert_eq!(states, ["running", "waiting", "running", "waiting"]);
        let mut other = Client::new(&setup.socket, "guessed").await;
        other.call("job", json!({ "job": 1, "stop": true })).await;
        assert_eq!(other.reply().await["isError"], true);

        release_engine(0, cx);
        agent.call("job", json!({ "job": 1, "wait": 50 })).await;
        let done = read(&agent.reply().await);
        assert_eq!(done["status"], "done", "{done}");
        assert_eq!(done["result"]["replies"][1]["reply"]["revision"], 2);
        agent.call("overview", json!({})).await;
        let overview = agent.reply().await["structuredContent"].take();
        let unfinished: Vec<_> = overview["jobs"].as_array().unwrap().iter().collect();
        assert_eq!(unfinished.len(), 3, "{overview}");
        assert_eq!(unfinished[0]["status"], "running");
        assert_eq!(unfinished[2]["status"], "waiting");

        // A person who allows more gets the next one at once.
        let set_limit = |limit: u32, cx: &mut TestAppContext| {
            let settings = json!({ "engineering_agents": { "parallel_jobs": limit } });
            cx.update_global(|store: &mut SettingsStore, cx| {
                store.set_user_settings(&settings.to_string(), cx).unwrap();
            });
        };
        set_limit(3, cx);
        agent.call("job", json!({ "job": 4 })).await;
        assert_eq!(read(&agent.reply().await)["status"], "running");

        // What runs is finished, and nothing after it starts.
        agent.call("job", json!({ "job": 4, "stop": true })).await;
        assert_eq!(read(&agent.reply().await)["status"], "stopping");
        release_engine(2, cx);
        agent.call("job", json!({ "job": 4, "wait": 50 })).await;
        let stopped = read(&agent.reply().await);
        assert_eq!(stopped["status"], "stopped");
        assert_eq!(stopped["commands_done"], 1);

        set_limit(1, cx);
        agent.call("start_job", start("c.sc", &["edit"])).await;
        assert_eq!(read(&agent.reply().await)["status"], "waiting");
        agent.call("job", json!({ "job": 5, "stop": true })).await;
        assert_eq!(read(&agent.reply().await)["status"], "stopped");

        set_limit(4, cx);
        agent
            .call("start_job", start("c.sc", &["wrong", "edit"]))
            .await;
        agent.reply().await;
        agent.call("job", json!({ "job": 6, "wait": 50 })).await;
        let failed = read(&agent.reply().await);
        assert_eq!(failed["status"], "failed");
        assert!(failed["problem"].as_str().unwrap().contains("unknown"));

        // The time that a job waited does not count, and a design stays open
        // for its job.
        let mut limited = start("b.sc", &long);
        limited["time_limit"] = json!(60);
        agent.call("start_job", limited).await;
        assert_eq!(read(&agent.reply().await)["status"], "waiting");
        cx.executor().advance_clock(Duration::from_secs(3600));
        release_engine(1, cx);
        agent.call("job", json!({ "job": 3, "wait": 50 })).await;
        let over = read(&agent.reply().await);
        assert_eq!(over["status"], "failed", "{over}");
        assert!(over["problem"].as_str().unwrap().contains("time limit"));
        release_engine(1, cx);
        agent.call("job", json!({ "job": 7, "wait": 50 })).await;
        assert_eq!(read(&agent.reply().await)["status"], "done");
        release_engine(0, cx);
        drop(project);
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

        agent.call("picture", json!({ "design": "plate.sc" })).await;
        let shown = agent.reply().await;
        let content = shown["content"].as_array().unwrap();
        assert!(text(&shown).starts_with("plate.sc, version"), "{shown}");
        let pictures = content.iter().filter(|it| it["type"] == "image");
        assert_eq!(pictures.count(), 4);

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

        // With a label, it also asks about its own work.
        let file = session.read_with(cx, |session, _| session.project().to_path_buf());
        let labels = json!({ file.to_string_lossy(): "ask_before_undoing" });
        let labels = json!({ "engineering_agents": { "undo_labels": labels } }).to_string();
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.set_user_settings(&labels, cx).unwrap();
        });
        let arguments = json!({ "length": 5, "width": 5, "height": 5 });
        let command = json!({ "command": "solid.box", "arguments": arguments });
        let change = json!({ "design": "plate.sc", "commands": [command] });
        agent.call("run_commands", change).await;
        agent.reply().await;
        for (is_allowed, steps_left) in [(false, 1), (true, 0)] {
            agent.call("undo", json!({ "design": "plate.sc" })).await;
            answer(&setup.thread, is_allowed, cx).await;
            assert_eq!(agent.reply().await["isError"], !is_allowed);
            assert_eq!(steps(cx), steps_left);
        }

        // A board of the project comes in without a question.
        let board = folder.join("board.kicad_pcb");
        let outline = r#"(kicad_pcb (version 20240108) (generator "pcbnew")
            (general (thickness 1.6)) (paper "A4")
            (layers (0 "F.Cu" signal) (31 "B.Cu" signal) (44 "Edge.Cuts" user))
            (gr_rect (start 100 100) (end 140 130) (stroke (width 0.1) (type solid)) (fill none)
                (layer "Edge.Cuts") (uuid "00000000-0000-4000-8000-000000000001")))"#;
        std::fs::write(&board, outline).unwrap();
        let arguments = json!({ "set": board, "component_bodies": "solid" });
        let insert = json!([{ "command": "file.insert_gerber", "arguments": arguments }]);
        agent.call("run_commands", run(insert)).await;
        let reply = agent.reply().await;
        assert_eq!(reply["isError"], false, "{reply}");
        let bodies = height(&mut agent).await;
        assert!(bodies.contains("40.0,30.0,1.6"), "{bodies}");
    }

    #[gpui::test]
    async fn test_the_timeline_opens_along_the_bottom(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let files = FakeFs::new(cx.executor());
        let notes = "# Notes\n\n### G-1: Hold a lamp\n\n### R-2: It carries 50 N\n";
        let tree = json!({ "zee-notes.md": notes, "plate.txt": "" });
        files.insert_tree(util::path!("/project"), tree).await;
        let records = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            <dyn fs::Fs>::set_global(files.clone(), cx);
            activity::init(records.path().into(), cx);
            editor::init(cx);
            timeline::init(cx);
        });
        let project = Project::test(files, [util::path!("/project").as_ref()], cx).await;
        let (windows, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(800.)));
        let workspace = windows.read_with(cx, |windows, _| windows.workspace().clone());
        let added = Rc::new(RefCell::new(Vec::new()));
        workspace.update_in(cx, |workspace, _, _| {
            let added = added.clone();
            workspace.register_action(move |_, items: &workspace::AddDesignItemsToAgent, _, _| {
                added.borrow_mut().extend(items.0.clone())
            });
        });
        let click = |element: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(element).expect(element);
            cx.simulate_click(bounds.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        let bounds = |element: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.debug_bounds(element)
        };

        for kind in [WorkbenchKind::MechanicalCad, WorkbenchKind::ElectricalCad] {
            workspace.update_in(cx, |workspace, window, cx| {
                let pane = workspace.active_pane().clone();
                workspace.open_workbench_tab(&pane, window, cx);
                let pane = workspace.active_pane().clone();
                workspace.choose_workbench(&pane, kind, window, cx);
            });
            assert!(bounds("agent-timeline", cx).is_none());
            let strip = bounds("timeline-strip", cx).unwrap();
            let middle = strip.center().x - gpui::px(500.);
            assert!(middle.abs() < gpui::px(2.), "{strip:?}");
            assert!(strip.size.width > gpui::px(350.), "{strip:?}");
            click("widen-timeline", cx);
            let timeline = bounds("agent-timeline", cx).unwrap();
            assert!(timeline.bottom() <= strip.top());
            assert_eq!(timeline.size.width, gpui::px(1000.));
            assert!(timeline.top() > gpui::px(500.), "{timeline:?}");
            click("widen-timeline", cx);
            assert!(bounds("agent-timeline", cx).is_none());
        }
        // The menu opens it, and does not close it.
        for _ in 0..2 {
            cx.dispatch_action(engineering_workbench::OpenAgentTimeline);
            assert!(bounds("agent-timeline", cx).is_some());
        }

        let record = |request: u64, name: &str, cx: &mut gpui::VisualTestContext| {
            let decision = activity::Decision {
                name: name.into(),
                text: format!("Use {name}"),
                why: Some("It bends less".into()),
                ..Default::default()
            };
            let request = engineering_engine::AgentRequest {
                agent: "Codex".into(),
                conversation: "one".into(),
                number: request,
            };
            let place = Path::new(util::path!("/project/plate.sc")).into();
            let event = activity::Event::Decision(decision);
            cx.update(|_, cx| activity::record(&request, place, None, event, cx));
            cx.run_until_parked();
        };
        record(1, "D-1", cx);

        // The popup is right above what was clicked.
        click("timeline-D-1", cx);
        let element = bounds("timeline-D-1", cx).unwrap();
        let popup = bounds("timeline-details", cx).unwrap();
        assert!(popup.bottom() <= element.top() + gpui::px(1.));
        assert!(element.top() - popup.bottom() < gpui::px(12.), "{popup:?}");
        assert!((popup.left() - element.left()).abs() < gpui::px(12.));
        click("add-element", cx);
        assert!(bounds("timeline-details", cx).is_none());
        let item = added.borrow_mut().pop().unwrap();
        assert_eq!(item.name.as_ref(), "D-1: Use D-1");
        assert!(item.details.contains("- Why: It bends less"));
        click("add-timeline", cx);
        let all = added.borrow_mut().pop().unwrap();
        assert!(all.details.contains("Decision D-1: Use D-1"));

        // What a message names is found again, also far from the newest end.
        for request in 2..30 {
            record(request, "D-2", cx);
        }
        let element = bounds("timeline-D-1", cx).unwrap();
        assert!(element.right() < gpui::px(0.), "{element:?}");

        // An open popup stays where it is while agents work, and then the strip goes on.
        record(30, "D-3", cx);
        click("timeline-D-3", cx);
        let popup = bounds("timeline-details", cx).unwrap();
        for request in 31..34 {
            record(request, "D-4", cx);
        }
        assert_eq!(bounds("timeline-details", cx).unwrap(), popup);
        let outside = gpui::point(gpui::px(500.), gpui::px(100.));
        cx.simulate_click(outside, gpui::Modifiers::none());
        assert!(bounds("timeline-details", cx).is_none());
        record(34, "D-5", cx);
        let element = bounds("timeline-D-5", cx).unwrap();
        assert!(element.right() < gpui::px(1000.), "{element:?}");
        assert!(element.right() > gpui::px(900.), "{element:?}");
        let show = |item: &workspace::item::DesignItem, cx: &mut gpui::VisualTestContext| {
            workspace.update_in(cx, |workspace, window, cx| {
                let reference = item.reference.clone();
                let name = item.name.to_string();
                workspace.show_design_item(item.abs_path.clone(), name, reference, window, cx)
            });
            cx.run_until_parked();
        };
        click("widen-timeline", cx);
        assert!(bounds("agent-timeline", cx).is_none());

        // The small timeline follows as well, and has the same popups.
        let strip = bounds("timeline-strip", cx).unwrap();
        let element = bounds("strip-D-5", cx).unwrap();
        assert!(element.right() <= strip.right(), "{element:?}");
        assert!(bounds("strip-D-1", cx).unwrap().right() < strip.left());
        click("strip-D-5", cx);
        let popup = bounds("timeline-details", cx).unwrap();
        assert!(popup.bottom() <= element.top() + gpui::px(1.));
        cx.simulate_click(outside, gpui::Modifiers::none());
        let scroll = gpui::ScrollEvent {
            position: strip.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(5000.), gpui::px(0.))),
            ..Default::default()
        };
        cx.simulate_event(scroll);
        assert!(bounds("strip-D-1", cx).unwrap().left() >= strip.left());

        // A new file can be clicked. This one is gone again.
        let created = activity::Event::Create {
            files: vec![Path::new(util::path!("/project/new.sc")).into()],
        };
        let request = engineering_engine::AgentRequest {
            agent: "Codex".into(),
            conversation: "one".into(),
            number: 35,
        };
        let place = Path::new(util::path!("/project/new.sc")).into();
        cx.update(|_, cx| activity::record(&request, place, None, created, cx));
        click("strip-new.sc", cx);
        assert!(bounds("timeline-details", cx).is_none());
        // So can what a command wrote, also in the popup.
        let request = engineering_engine::AgentRequest {
            number: 36,
            ..request
        };
        let export = activity::command_event(
            "export".into(),
            &json!({}),
            None,
            vec![Path::new(util::path!("/project/new.step")).into()],
        );
        let place = Path::new(util::path!("/project/new.sc")).into();
        cx.update(|_, cx| activity::record(&request, place, None, export, cx));
        assert!(bounds("strip-new.step", cx).is_some());

        // A decision leads to its design and its requirement.
        let decision = activity::Decision {
            name: "D-6".into(),
            text: "Use a rib".into(),
            requirement: Some("R-2, and R-9".into()),
            design: Some("plate.txt".into()),
            ..Default::default()
        };
        let request = engineering_engine::AgentRequest {
            agent: "Codex".into(),
            conversation: "one".into(),
            number: 37,
        };
        let place = Path::new(util::path!("/project/zee-notes.md")).into();
        let decision = activity::Event::Decision(decision);
        cx.update(|_, cx| activity::record(&request, place, None, decision, cx));
        cx.run_until_parked();
        cx.simulate_event(gpui::ScrollEvent {
            position: strip.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(-5000.), gpui::px(0.))),
            ..Default::default()
        });
        for (link, file, line) in [
            ("go-to-design", "plate.txt", 0),
            ("go-to-note", "zee-notes.md", 4),
            ("link-plate.txt", "plate.txt", 0),
            ("link-R-2", "zee-notes.md", 4),
        ] {
            click("strip-D-6", cx);
            click(link, cx);
            assert!(bounds("timeline-details", cx).is_none(), "{link}");
            let shown = workspace.update(cx, |workspace, cx| {
                let item = workspace.active_item(cx).unwrap();
                let file = item.project_path(cx).unwrap().path;
                let editor = item.downcast::<editor::Editor>().unwrap();
                editor.update(cx, |editor, cx| {
                    let snapshot = editor.display_snapshot(cx);
                    let cursor = editor
                        .selections
                        .newest::<language::Point>(&snapshot)
                        .head();
                    (file.as_unix_str().to_owned(), cursor.row)
                })
            });
            assert_eq!(shown, (file.to_owned(), line), "{link}");
        }
        show(&item, cx);
        let element = bounds("timeline-D-1", cx).unwrap();
        assert!(element.left() >= gpui::px(0.), "{element:?}");
        let popup = bounds("timeline-details", cx).expect("the popup of the element");
        assert!((popup.left() - element.left()).abs() < gpui::px(12.));
    }

    const HEIGHT: &str = "/bodies/0/bbox/max/2";

    /// What a person says in the timeline and in the questions, with a real
    /// engine: an agent cannot make a held wall thinner on its own.
    #[gpui::test]
    async fn test_a_held_decision_stops_agents(cx: &mut TestAppContext) {
        let Some(executable) = executable("ZEE_SOLIDCRAFT") else {
            return;
        };
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            trusted_worktrees::init(HashMap::default(), cx);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let file = folder.join("plate.sc");
        let files = FakeFs::new(cx.executor());
        files.insert_tree(&folder, json!({ "plate.sc": "" })).await;
        files
            .insert_tree(paths::config_dir(), json!({ "settings.json": "{}" }))
            .await;
        let records = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            <dyn fs::Fs>::set_global(files.clone(), cx);
            activity::init(records.path().into(), cx);
            timeline::init(cx);
        });
        let project =
            Project::test_with_worktree_trust(files.clone(), [folder.as_path()], cx).await;
        trust(&project, cx);
        let setup = Setup::for_project(project.clone(), &folder, cx).await;
        let engine = SolidCraft::new(executable, file.clone());
        engine
            .create_design(&cx.background_executor.clone())
            .await
            .unwrap();
        let session = cx.update(|cx| EngineSession::for_project(Arc::new(engine), file.into(), cx));
        wait_until_ready(&session, cx).await;
        let (windows, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        cx.simulate_resize(gpui::size(gpui::px(1000.), gpui::px(800.)));
        let workspace = windows.read_with(cx, |windows, _| windows.workspace().clone());
        workspace.update_in(cx, |_, window, cx| {
            window.dispatch_action(Box::new(engineering_workbench::OpenAgentTimeline), cx)
        });

        let mut agent = Client::new(&setup.socket, &setup.token).await;
        let set_height = |height: f64| {
            let set = json!({ "feature": "Box1", "set": { "height": height } });
            let command = json!({ "command": "timeline.edit", "arguments": set });
            json!({ "design": "plate.sc", "commands": [command] })
        };
        let size = json!({ "length": 60, "width": 40, "height": 8 });
        let command = json!({ "command": "solid.box", "arguments": size });
        let build = json!({ "design": "plate.sc", "commands": [command] });
        agent.call("run_commands", build).await;
        assert_eq!(agent.reply().await["isError"], false);

        // Requirements ask, and decisions do not.
        let requirement =
            json!({ "kind": "requirement", "text": "It carries 50 N", "design": "plate.sc" });
        for is_allowed in [false, true] {
            agent.call("write_note", requirement.clone()).await;
            answer(&setup.thread, is_allowed, cx).await;
            assert_eq!(agent.reply().await["isError"], !is_allowed);
        }
        let decision = |at_least: f64, command: &str| {
            json!({
                "kind": "decision",
                "text": "The wall is at least 3 mm",
                "why": "It bends less",
                "requirement": "R-1",
                "design": "plate.sc",
                "measure": { "command": command, "value": HEIGHT, "at_least": at_least },
            })
        };
        for wrong in [decision(9.0, "inspect_design"), decision(3.0, "solid.box")] {
            agent.call("write_note", wrong).await;
            assert_eq!(agent.reply().await["isError"], true);
        }
        agent
            .call("write_note", decision(3.0, "inspect_design"))
            .await;
        assert_eq!(read(&agent.reply().await)["name"], "D-1");
        let notes = files.load(&folder.join("zee-notes.md")).await.unwrap();
        assert!(
            notes.contains("### R-1: It carries 50 N\n- Design: plate.sc"),
            "{notes}"
        );
        assert!(notes.contains("- Why: It bends less\n"), "{notes}");

        // Without a hold, the agent is free.
        agent.call("run_commands", set_height(2.0)).await;
        assert_eq!(agent.reply().await["isError"], false);
        agent.call("run_commands", set_height(8.0)).await;
        assert_eq!(agent.reply().await["isError"], false);

        let click = |element: &'static str, cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(element).unwrap();
            cx.simulate_click(bounds.center(), gpui::Modifiers::none());
            cx.run_until_parked();
        };
        click("only-decisions", cx);
        click("timeline-D-1", cx);
        click("hold-D-1", cx);
        load_settings(&files, cx).await;
        cx.run_until_parked();
        assert!(cx.debug_bounds("release-D-1").is_some());

        // Another conversation is told and stopped as well.
        let later = setup.server.update(cx, |server, cx| {
            let own = server.connect(&project, cx).unwrap();
            let token = own.configuration.command().unwrap().env.clone().unwrap();
            let token = token[bridge::TOKEN_VARIABLE].clone();
            (own.opened, token)
        });
        cx.update(|_, cx| (later.0)(&setup.thread, cx));
        let mut later = Client::new(&setup.socket, &later.1).await;
        for (is_later, is_allowed) in [(false, false), (true, false), (true, true)] {
            let agent = if is_later { &mut later } else { &mut agent };
            agent.call("overview", json!({})).await;
            let overview = agent.reply().await["structuredContent"].take();
            assert_eq!(
                overview["held_decisions"],
                json!(["D-1: The wall is at least 3 mm (plate.sc)"])
            );
            agent.call("run_commands", set_height(2.0)).await;
            answer(&setup.thread, is_allowed, cx).await;
            let reply = agent.reply().await;
            assert_eq!(reply["isError"], !is_allowed, "{reply}");
            if !is_allowed {
                assert!(text(&reply).contains("it is 2, not at least 3"), "{reply}");
            }
            let inspect = session.update(cx, |session, cx| {
                session.query("inspect_design", json!({}), cx)
            });
            let height = inspect.await.unwrap().pointer(HEIGHT).unwrap().as_f64();
            assert_eq!(height, Some(if is_allowed { 2.0 } else { 8.0 }));
        }
        // What the person kept is not asked about again.
        let rename =
            json!({ "command": "parameters.add", "arguments": { "name": "a", "value": 5 } });
        let other = json!({ "design": "plate.sc", "commands": [rename] });
        later.call("run_commands", other).await;
        assert_eq!(later.reply().await["isError"], false);
        // A job in the background is stopped as well.
        later.call("run_commands", set_height(8.0)).await;
        assert_eq!(later.reply().await["isError"], false);
        later.call("start_job", set_height(2.0)).await;
        let job = read(&later.reply().await)["job"].take();
        answer(&setup.thread, false, cx).await;
        later.call("job", json!({ "job": job, "wait": 50 })).await;
        let job = read(&later.reply().await);
        assert_eq!(job["status"], "failed", "{job}");
        assert!(job["problem"].to_string().contains("D-1"), "{job}");
        let change = json!({ "kind": "decision", "name": "D-1", "text": "Any wall will do" });
        later.call("write_note", change.clone()).await;
        assert_eq!(later.reply().await["isError"], true);

        click("release-D-1", cx);
        load_settings(&files, cx).await;
        cx.run_until_parked();
        assert!(cx.debug_bounds("release-D-1").is_none());
        later.call("write_note", change).await;
        assert_eq!(later.reply().await["isError"], false);
    }

    const SIMULATORS: [(&Program, &str, &str); 7] = [
        (&CIRCUITS, "ZEE_CIRCUITJS", "circuit"),
        (&MECHANISMS, "ZEE_MECHANISM", "mechanism"),
        (&CONTROLLERS, "ZEE_STUDIES", "control"),
        (&WINGS, "ZEE_STUDIES", "wing"),
        (&PROPELLERS, "ZEE_STUDIES", "propeller"),
        (&HEAT_ESTIMATES, "ZEE_STUDIES", "heat"),
        (&SYSTEMS, "ZEE_SYSTEMS", "sysml"),
    ];

    fn simulator(
        program: &'static Program,
        variable: &str,
        file: &Path,
    ) -> Result<(Arc<dyn EngineAdapter>, PathBuf)> {
        let executable = executable(variable).context("the simulator is not built")?;
        let recovery = file.with_extension("recovery");
        let engine = Simulator::new(program, executable, file.into(), recovery);
        Ok((Arc::new(engine), file.into()))
    }

    /// The example in a skill, which has to work as it is.
    fn example(server: &Entity<AgentServer>, workbench: &str, cx: &TestAppContext) -> Value {
        let skill = server.read_with(cx, |server, _| {
            let mut tools = server.tools.iter();
            let tool = tools.find(|tool| tool.title == workbench).unwrap();
            tool.skill.clone()
        });
        let (_, example) = skill.split_once("```json").unwrap();
        serde_json::from_str(example.split_once("```").unwrap().0).unwrap()
    }

    #[gpui::test]
    async fn test_an_agent_builds_and_runs_simulations_from_nothing(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        if executable("ZEE_CIRCUITJS").is_none() || executable("ZEE_MECHANISM").is_none() {
            return;
        }
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            trusted_worktrees::init(HashMap::default(), cx);
            register_discipline(
                Discipline {
                    kind: WorkbenchKind::ElectronicsSimulation,
                    engine_for: |file, _| simulator(&CIRCUITS, "ZEE_CIRCUITJS", file),
                    reads_extension: |extension| extension == "circuit",
                },
                Some(|chosen, _| {
                    let file = chosen.with_extension("circuit");
                    Box::pin(async move { CIRCUITS.create_design(&file).map(|()| vec![file]) })
                }),
                cx,
            );
            register_discipline(
                Discipline {
                    kind: WorkbenchKind::MechanismSimulation,
                    engine_for: |file, _| simulator(&MECHANISMS, "ZEE_MECHANISM", file),
                    reads_extension: |extension| extension == "mechanism",
                },
                Some(|chosen, _| {
                    let file = chosen.with_extension("mechanism");
                    Box::pin(async move { MECHANISMS.create_design(&file).map(|()| vec![file]) })
                }),
                cx,
            );
        });
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let record = tempfile::tempdir().unwrap();
        cx.update(|cx| activity::init(record.path().into(), cx));
        let files = fs::RealFs::new(None, cx.executor());
        let project = Project::test_with_worktree_trust(files, [folder.as_path()], cx).await;
        let setup = Setup::for_project(project.clone(), &folder, cx).await;
        let mut agent = Client::new(&setup.socket, &setup.token).await;
        let circuit = json!({ "workbench": "Electronics Simulation", "name": "sims/filter" });
        agent.call("create_design", circuit.clone()).await;
        let refused = agent.reply().await;
        assert!(text(&refused).contains("restricted"), "{refused}");
        trust(&project, cx);
        for wrong in ["../filter", "/filter", ".git/filter", "filter.circuit", ""] {
            let wrong = json!({ "workbench": "Electronics Simulation", "name": wrong });
            agent.call("create_design", wrong).await;
            assert_eq!(agent.reply().await["isError"], true);
        }
        for is_allowed in [false, true] {
            agent.call("create_design", circuit.clone()).await;
            answer(&setup.thread, is_allowed, cx).await;
            let created = agent.reply().await;
            assert_eq!(created["isError"], !is_allowed, "{created}");
            assert_eq!(folder.join("sims/filter.circuit").exists(), is_allowed);
        }
        agent.call("create_design", circuit).await;
        let again = agent.reply().await;
        assert!(text(&again).contains("already exists"), "{again}");
        let mechanism = json!({ "workbench": "Mechanism Simulation", "name": "four-bar" });
        agent.call("create_design", mechanism).await;
        answer(&setup.thread, true, cx).await;
        assert_eq!(read(&agent.reply().await)["design"], "four-bar.mechanism");
        cx.run_until_parked();
        let entries = activity::read(record.path(), &[folder.as_path().into()]).unwrap();
        let created = entries.into_iter().filter_map(|entry| match entry.event {
            Event::Create { files } => Some(files),
            _ => None,
        });
        assert_eq!(
            created.flatten().collect::<Vec<_>>(),
            [
                folder.join("sims/filter.circuit"),
                folder.join("four-bar.mechanism")
            ]
        );

        // 5 V at 1 kHz through 1 kΩ and 1 µF.
        let filter = json!({ "command": "add_parts", "arguments": { "parts": [
            { "kind": "AC Voltage Source", "from": [0, 128], "to": [0, 0],
              "values": { "Max Voltage": 5, "Frequency (Hz)": 1000 } },
            { "kind": "Resistor", "from": [0, 0], "to": [128, 0], "values": { "Resistance": "1k" } },
            { "kind": "Capacitor", "from": [128, 0], "to": [128, 128], "values": { "Capacitance": "1u" } },
            { "kind": "Wire", "from": [128, 128], "to": [0, 128] },
            { "kind": "Ground", "from": [0, 128] },
        ] } });
        let step = json!({ "command": "set_time_step", "arguments": { "seconds": 1e-5 } });
        let watch = json!([{ "part": 2, "quantity": "voltage" }]);
        let run = json!({ "command": "advance", "arguments": { "watch": watch } });
        let linkage = example(&setup.server, "Mechanism Simulation", cx);
        let watch = json!([{ "item": "Crank", "quantity": "angular_speed" }]);
        let turn = json!({ "command": "advance", "arguments": { "watch": watch } });
        let circuit = json!({ "design": "sims/filter.circuit", "commands": [filter, step, run] });
        let mechanism = json!({ "design": "four-bar.mechanism", "commands": [linkage, turn] });
        let mut jobs = Vec::new();
        for job in [circuit, mechanism] {
            agent.call("start_job", job).await;
            jobs.push(read(&agent.reply().await)["job"].clone());
        }
        let mut results = Vec::new();
        for job in jobs {
            let result = loop {
                agent.call("job", json!({ "job": job })).await;
                let reply = read(&agent.reply().await);
                if ["done", "failed"].contains(&reply["status"].as_str().unwrap()) {
                    break reply;
                }
                // The simulators are real processes, so the test clock cannot stand in.
                std::thread::sleep(Duration::from_millis(50));
            };
            assert_eq!(result["status"], "done", "{result}");
            let replies = result["result"]["replies"].as_array().unwrap();
            let run = replies.last().unwrap()["reply"].clone();
            assert_eq!(run["is_complete"], true, "{run}");
            assert_eq!(run["to_time"], 5., "{run}");
            results.push(run["watched"][0].clone());
        }
        let expected = 5. / (1. + (std::f64::consts::TAU).powi(2)).sqrt() / 2f64.sqrt();
        let voltage = results[0]["rms"].as_f64().unwrap();
        assert!((voltage - expected).abs() < expected * 0.01, "{results:?}");
        let speed = results[1]["average"].as_f64().unwrap();
        assert!((speed - 360.).abs() < 0.5, "{results:?}");

        for design in ["sims/filter.circuit", "four-bar.mechanism"] {
            agent.call("check", json!({ "design": design })).await;
            assert_eq!(read(&agent.reply().await)["problems"], json!([]));
            agent.call("undo", json!({ "design": design })).await;
            assert_eq!(agent.reply().await["isError"], false);
        }
        let divider = example(&setup.server, "Electronics Simulation", cx);
        let watch = json!([{ "part": 3, "quantity": "voltage" }]);
        let arguments = json!({ "seconds": 0.001, "watch": watch });
        let run = json!({ "command": "advance", "arguments": arguments });
        let build = json!({ "design": "sims/filter.circuit", "commands": [divider, run] });
        agent.call("run_commands", build).await;
        let reply = read(&agent.reply().await);
        let watched = &reply["replies"][1]["reply"]["watched"][0];
        assert_eq!(watched["last"], 6., "{reply}");
    }

    #[gpui::test]
    async fn test_an_agent_starts_a_system_and_leaves_the_decisions(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        if executable("ZEE_SYSTEMS").is_none() {
            return;
        }
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            trusted_worktrees::init(HashMap::default(), cx);
            register_discipline(
                Discipline {
                    kind: WorkbenchKind::SystemsEngineering,
                    engine_for: |file, _| simulator(&SYSTEMS, "ZEE_SYSTEMS", file),
                    reads_extension: |extension| extension == "sysml",
                },
                Some(|chosen, _| {
                    let file = chosen.with_extension("sysml");
                    Box::pin(async move { SYSTEMS.create_design(&file).map(|()| vec![file]) })
                }),
                cx,
            );
            engineering_workbench::RequirementKeeper {
                files: |project, cx| {
                    let worktree = project.visible_worktrees(cx).next().unwrap().read(cx);
                    let files = worktree.files(false, 0);
                    let files = files.filter(|it| it.path.extension() == Some("sysml"));
                    let path = |it: &project::Entry| project::ProjectPath {
                        worktree_id: worktree.id(),
                        path: it.path.clone(),
                    };
                    files.map(path).collect()
                },
                link: |_, _, _, _| {},
                show: |_, _, _, _| Task::ready(Ok(false)),
                check: |_, _, _, _| Task::ready(Ok(None)),
            }
            .register(cx);
        });
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let files = fs::RealFs::new(None, cx.executor());
        let project = Project::test_with_worktree_trust(files, [folder.as_path()], cx).await;
        trust(&project, cx);
        let setup = Setup::for_project(project.clone(), &folder, cx).await;
        let mut agent = Client::new(&setup.socket, &setup.token).await;
        let create = json!({ "workbench": "Systems Engineering", "name": "case" });
        agent.call("create_design", create).await;
        answer(&setup.thread, true, cx).await;
        assert_eq!(read(&agent.reply().await)["design"], "case.sysml");

        let stage = "concept_of_operations";
        let example = example(&setup.server, "Systems Engineering", cx);
        let commands = json!([
            { "command": "create_document", "arguments": { "stage": stage } },
            { "command": "write_block", "arguments": { "stage": stage, "text": "On a desk." } },
            example,
            { "command": "read_model" },
        ]);
        let build = json!({ "design": "case.sysml", "commands": commands });
        agent.call("run_commands", build).await;
        let reply = read(&agent.reply().await);
        assert_eq!(
            reply["replies"][2]["reply"]["names"],
            json!(["N-1"]),
            "{reply}"
        );
        let model = &reply["replies"][3]["reply"];
        assert_eq!(model["items"], json!([]), "{reply}");
        assert_eq!(model["proposals"].as_array().unwrap().len(), 1, "{reply}");

        let by = json!({ "stage": stage, "by": "Codex", "at": "now" });
        for (command, arguments) in [
            ("accept", json!({ "ids": [1] })),
            (
                "add_item",
                json!({ "kind": "need", "statement": "It is mine." }),
            ),
            ("validate", by),
            (
                "record_result",
                json!({ "item": "R-1", "passed": true, "by": "", "at": "" }),
            ),
        ] {
            let command = json!({ "command": command, "arguments": arguments });
            let refused = json!({ "design": "case.sysml", "commands": [command] });
            agent.call("run_commands", refused).await;
            let reply = agent.reply().await;
            assert!(text(&reply).contains("There is no command"), "{reply}");
        }

        // The notes lead to the system, and requirements go there.
        cx.run_until_parked();
        agent.call("read_notes", json!({})).await;
        let notes = read(&agent.reply().await);
        assert_eq!(notes["requirements_are_in"], json!(["case.sysml"]));
        let requirement = json!({ "kind": "requirement", "text": "It is light" });
        agent.call("write_note", requirement).await;
        let refused = agent.reply().await;
        assert!(text(&refused).contains("case.sysml"), "{refused}");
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
        let mut engines: Vec<(Arc<dyn EngineAdapter>, _)> =
            vec![(Arc::new(solidcraft), part), (Arc::new(kelvin), board)];
        for (program, variable, extension) in SIMULATORS {
            let Some(executable) = executable(variable) else {
                return;
            };
            let file = folder.join("c").with_extension(extension);
            program.create_design(&file).unwrap();
            let recovery = folder.join("recovery");
            let simulator = Simulator::new(program, executable, file.clone(), recovery);
            engines.push((Arc::new(simulator), file));
        }
        for (engine, file) in engines {
            let name = engine.name();
            let session = cx.new(|cx| EngineSession::new(engine, file.into(), cx));
            wait_until_ready(&session, cx).await;
            let tool = tools.iter().find(|tool| tool.engine == *name).unwrap();
            let commands = session.read_with(cx, |session, _| session.commands().clone());
            assert!(!commands.is_empty(), "{name}");
            let unknown: Vec<_> = commands
                .iter()
                .filter(|command| tool.permission(&command.name, command.read_only).is_none())
                .map(|command| command.name.as_ref())
                .collect();
            assert!(unknown.is_empty(), "{name}: {unknown:?}");
        }
    }
}
