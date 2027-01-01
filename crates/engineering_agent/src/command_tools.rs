use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use context_server::listener::{Caller, McpServerTool, ToolResponse};
use context_server::types::{ToolAnnotations, ToolResponseContent};
use engineering_engine::{AgentRequest, Author, CommandDefinition, EngineSession};
use engineering_workbench::{AgentRules, TaskFolders, UndoLabel};
use futures::future::{Either, select};
use gpui::{App, AppContext as _, AsyncApp, Entity, WeakEntity};
use project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use settings::Settings as _;

use crate::{
    AgentServer, Conversation, Saves,
    activity::{self, Event, command_event},
    holds::HoldCheck,
    tool_folder::{Permission, ToolFolder},
    tools::{conversation, find_design, worktree_folder},
};

const FOUND_COMMANDS: usize = 10;
const SHORT_DESCRIPTION: usize = 400;
const LONGEST_REPLY: usize = 24_000;
const LONGEST_PATH: usize = 1024;
/// How often a long run looks whether it is still wanted.
const STOP_INTERVAL: Duration = Duration::from_millis(200);

pub(crate) fn text_response(text: String) -> ToolResponse<()> {
    ToolResponse {
        content: vec![ToolResponseContent::Text { text }],
        structured_content: (),
    }
}

pub(crate) fn json_response(value: &impl Serialize) -> Result<ToolResponse<()>> {
    Ok(text_response(serde_json::to_string(value)?))
}

pub(crate) fn annotations(title: &str, is_read_only: bool) -> ToolAnnotations {
    ToolAnnotations {
        title: Some(title.into()),
        read_only_hint: Some(is_read_only),
        destructive_hint: Some(false),
        idempotent_hint: Some(is_read_only),
        open_world_hint: Some(false),
    }
}

pub(crate) fn shorten(text: &str, length: usize) -> String {
    match text.char_indices().nth(length) {
        Some((end, _)) => format!("{}…", text.get(..end).unwrap_or(text)),
        None => text.to_owned(),
    }
}

/// How the tool of a session works with agents.
fn with_tool<T>(
    server: &WeakEntity<AgentServer>,
    session: &Entity<EngineSession>,
    cx: &mut AsyncApp,
    read: impl FnOnce(&ToolFolder, &EngineSession) -> T,
) -> Result<T> {
    let opened = &session.downgrade();
    server.read_with(cx, |server, cx| {
        let session = session.read(cx);
        let engine = session.engine_name();
        let mut own = server.own_designs.iter();
        let own = own.find(|own| own.session == *opened);
        let mut tools = server.tools.iter();
        let tool = own
            .map(|own| &own.description)
            .or_else(|| tools.find(|tool| tool.engine == *engine));
        let tool = tool.with_context(|| format!("Agents cannot work with {engine} yet."))?;
        Ok(read(tool, session))
    })?
}

#[derive(Clone)]
pub(crate) struct ReadSkill(pub WeakEntity<AgentServer>);

/// Reads how to work with a workbench: the order of work, units, traps, and
/// checks. Read it before the first change to a design of that workbench.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct ReadSkillInput {
    /// The workbench, as `overview` names it.
    workbench: String,
}

impl McpServerTool for ReadSkill {
    type Input = ReadSkillInput;
    type Output = ();

    const NAME: &'static str = "read_skill";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Read Skill", true)
    }

    async fn run(
        &self,
        ReadSkillInput { workbench }: ReadSkillInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let skill = |tool: &ToolFolder| {
            let is_named = tool.title.eq_ignore_ascii_case(&workbench);
            is_named.then(|| tool.skill.clone())
        };
        let built_in = self
            .0
            .read_with(cx, |server, _| server.tools.iter().find_map(skill))?;
        if let Some(built_in) = built_in {
            return Ok(text_response(built_in));
        }
        let conversation = conversation(&self.0, &caller, cx)?;
        let own = conversation.own_tools(&self.0, cx).await?.tools;
        let found = own.iter().find_map(|tool| skill(&tool.description));
        let found = found.with_context(|| format!("There is no skill for {workbench}."))?;
        Ok(text_response(found))
    }
}

#[derive(Clone)]
pub(crate) struct FindCommands(pub WeakEntity<AgentServer>);

/// Finds commands for a design, with their arguments. Descriptions are cut
/// short unless `search` is the exact name of a command.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct FindCommandsInput {
    /// The design, as `overview` names it.
    design: String,
    /// A few words, such as "hole" or "move symbol", or the name of a command.
    search: String,
}

#[derive(Serialize)]
struct FoundCommand {
    command: String,
    title: String,
    description: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    arguments: Value,
    /// Whether Zee asks the person before it runs.
    asks: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable: Option<String>,
}

/// The commands that match best come first.
fn search_commands<'a>(
    commands: impl Iterator<Item = &'a CommandDefinition>,
    search: &str,
    is_available: impl Fn(&CommandDefinition) -> bool,
) -> Vec<&'a CommandDefinition> {
    let search = search.to_lowercase();
    let words: Vec<_> = search
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let mut found: Vec<_> = commands
        .filter_map(|command| {
            let name = command.name.to_lowercase();
            let title = command.title.to_lowercase();
            let description = command.description.to_lowercase();
            let mut score = match () {
                () if name == search => 1000,
                () if title == search => 15,
                () => 0,
            };
            for word in &words {
                score += match () {
                    () if name.split(['.', '_']).any(|part| part == *word) => 20,
                    () if name.contains(word) || title.contains(word) => 10,
                    () if description.contains(word) => 1,
                    () => 0,
                };
            }
            if score == 0 {
                return None;
            }
            if is_available(command) {
                score += 5;
            }
            Some((score, command))
        })
        .collect();
    found.sort_by_key(|(score, command)| (std::cmp::Reverse(*score), command.name.len()));
    found.into_iter().map(|(_, command)| command).collect()
}

impl McpServerTool for FindCommands {
    type Input = FindCommandsInput;
    type Output = ();

    const NAME: &'static str = "find_commands";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Find Commands", true)
    }

    async fn run(
        &self,
        FindCommandsInput { design, search }: FindCommandsInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let project = conversation(&self.0, &caller, cx)?.project()?;
        let session = cx.update(|cx| find_design(&project, &design, cx))?;
        let found = with_tool(&self.0, &session, cx, |tool, session| {
            let permission =
                |command: &CommandDefinition| tool.permission(&command.name, command.read_only);
            let commands = session.commands().iter();
            let commands =
                commands.filter(|command| permission(command) != Some(Permission::Refused));
            let unavailable = &session.state().unavailable;
            let found = search_commands(commands, &search, |command| {
                !unavailable.contains_key(&command.name)
            });
            let is_exact = |command: &CommandDefinition| *command.name == *search;
            let count = match found.first() {
                Some(first) if is_exact(first) => 1,
                _ => FOUND_COMMANDS,
            };
            let found = found.into_iter().take(count);
            found
                .map(|command| FoundCommand {
                    command: command.name.to_string(),
                    title: command.title.to_string(),
                    description: match is_exact(command) {
                        true => command.description.to_string(),
                        false => shorten(&command.description, SHORT_DESCRIPTION),
                    },
                    arguments: match is_exact(command) {
                        true => command.arguments.clone(),
                        false => argument_names(&command.arguments),
                    },
                    asks: !matches!(
                        permission(command),
                        Some(Permission::Read | Permission::Edit)
                    ),
                    unavailable: unavailable.get(&command.name).map(|reason| {
                        if reason.is_empty() {
                            "not now".into()
                        } else {
                            reason.to_string()
                        }
                    }),
                })
                .collect::<Vec<_>>()
        })?;
        ensure!(
            !found.is_empty(),
            "No command matches {search}. Try other words."
        );
        json_response(&json!({ "commands": found }))
    }
}

fn argument_names(schema: &Value) -> Value {
    match schema["properties"].as_object() {
        Some(properties) => properties.keys().cloned().collect(),
        None => Value::Null,
    }
}

#[derive(Clone)]
pub(crate) struct RunCommands(pub WeakEntity<AgentServer>);

/// Runs commands on an open design, one after the other. The first one that
/// fails stops the rest, and what ran before it stays. Changes appear in Zee at
/// once and are not saved. Zee asks the person before commands that write files,
/// run programs, or go online.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct RunCommandsInput {
    /// The design, as `overview` names it.
    design: String,
    commands: Vec<CommandInput>,
}

#[derive(Deserialize, JsonSchema)]
pub(crate) struct CommandInput {
    /// The name, as `find_commands` gives it.
    pub command: String,
    #[serde(default)]
    pub arguments: Map<String, Value>,
}

#[derive(Serialize)]
pub(crate) struct CommandReply {
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Whether a text in the arguments names a file that is not in the project.
fn leaves_project(value: &Value, folders: &[Arc<Path>]) -> bool {
    any_text(value, &|text| is_outside(text, folders))
}

/// Like [`leaves_project`], for commands that hardly ever take a file. Nets of
/// KiCad have names such as `/GND`, which is no file as long as there is no such
/// folder at the top of the disk.
fn uses_outside_file(value: &Value, folders: &[Arc<Path>]) -> bool {
    any_text(value, &|text| {
        let path = Path::new(text);
        let mut parts = path.components();
        let is_name = path.is_absolute()
            && !parts.any(|part| part == Component::ParentDir)
            && match path.ancestors().filter(|it| it.parent().is_some()).last() {
                Some(top) => !top.exists(),
                None => true,
            };
        !is_name && is_outside(text, folders)
    })
}

fn any_text(value: &Value, is_wanted: &impl Fn(&str) -> bool) -> bool {
    match value {
        Value::String(text) => is_wanted(text),
        Value::Array(values) => values.iter().any(|value| any_text(value, is_wanted)),
        Value::Object(values) => values.values().any(|value| any_text(value, is_wanted)),
        _ => false,
    }
}

fn is_outside(text: &str, folders: &[Arc<Path>]) -> bool {
    let path = Path::new(text);
    let climbs = path
        .components()
        .any(|component| component == Component::ParentDir);
    let is_elsewhere = path.is_absolute() && !folders.iter().any(|folder| path.starts_with(folder));
    climbs || is_elsewhere || text.starts_with("~/") || text.contains("://")
}

struct Question {
    text: String,
    /// The type of the file that is written, if the person can allow it for good.
    file_type: Option<String>,
}

/// The type of the one file that an export writes, if its place is an ordinary
/// one in the project.
fn exported_type(arguments: &Value, folders: &[Arc<Path>]) -> Option<String> {
    let path = Path::new(arguments["path"].as_str()?);
    let is_hidden = path.components().any(|component| {
        matches!(component, Component::Normal(name) if name.to_string_lossy().starts_with('.'))
    });
    if is_hidden || leaves_project(arguments, folders) {
        return None;
    }
    Some(path.extension()?.to_string_lossy().to_lowercase())
}

/// What the person has to allow, or why agents cannot do this at all.
fn questions(
    commands: &[CommandInput],
    tool: &ToolFolder,
    session: &EngineSession,
    folders: &[Arc<Path>],
) -> Result<Vec<Question>> {
    let mut questions = Vec::new();
    for CommandInput { command, arguments } in commands {
        let mut definitions = session.commands().iter();
        let definition = definitions.find(|definition| *definition.name == **command);
        if definition.is_none() && !tool.names(command) {
            bail!("There is no command {command}. Look for it with `find_commands`.");
        }
        let is_read_only = definition.is_some_and(|definition| definition.read_only);
        let arguments = Value::Object(arguments.clone());
        let mut file_type = None;
        let reason = match tool.permission(command, is_read_only) {
            Some(Permission::Refused) => bail!(
                "Agents cannot run {command}. Use the tools of Zee to save, to undo, and to run \
                 several commands."
            ),
            Some(Permission::Read | Permission::Edit) if uses_outside_file(&arguments, folders) => {
                "uses a file outside the project"
            }
            Some(Permission::Read | Permission::Edit) => continue,
            Some(Permission::Export) if leaves_project(&arguments, folders) => {
                "writes a file outside the project"
            }
            Some(Permission::Export) => {
                file_type = exported_type(&arguments, folders);
                "writes a file"
            }
            Some(Permission::Write) => "writes files",
            Some(Permission::Outside) => "can go online or run a program",
            None => "is not known to be safe",
        };
        questions.push(Question {
            text: format!("{command} ({reason})"),
            file_type,
        });
    }
    Ok(questions)
}

/// An error unless a command does nothing but read from the design.
pub(crate) fn require_only_reads(
    server: &WeakEntity<AgentServer>,
    session: &Entity<EngineSession>,
    command: &str,
    arguments: &Value,
    cx: &mut AsyncApp,
) -> Result<()> {
    let only_reads = with_tool(server, session, cx, |tool, session| {
        let mut definitions = session.commands().iter();
        let definition = definitions.find(|definition| *definition.name == *command);
        let is_known = definition.is_some() || tool.names(command);
        let is_read_only = definition.is_some_and(|definition| definition.read_only);
        is_known && tool.permission(command, is_read_only) == Some(Permission::Read)
    })?;
    ensure!(
        only_reads && !uses_outside_file(arguments, &[]),
        "{command} does more than read from the design. Choose another command."
    );
    Ok(())
}

/// Text with unsaved changes would be lost, and a person has to decide about
/// recovered work.
fn require_editable(session: &EngineSession, project: &Project, cx: &App) -> Result<()> {
    ensure!(
        session.state().recoverable.is_empty(),
        "The design has recovered work. The person has to restore or discard it first."
    );
    if !session.has_unsaved_changes()
        && let Some(path) = project.project_path_for_absolute_path(session.project(), cx)
    {
        // The view of the design keeps its own reservation from the change on.
        drop(project.reserve_local_edit(&path, cx)?);
    }
    Ok(())
}

impl McpServerTool for RunCommands {
    type Input = RunCommandsInput;
    type Output = ();

    const NAME: &'static str = "run_commands";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Run Commands", false)
    }

    async fn run(
        &self,
        RunCommandsInput { design, commands }: RunCommandsInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let approved = approve(&self.0, &design, commands, &caller, cx).await?;
        let holds = HoldCheck::new(&approved.project, &approved.session, cx).await;
        let mut replies = Vec::new();
        for command in approved.commands {
            if approved.conversation.ensure_wanted().is_err() {
                break;
            }
            let conversation = &approved.conversation;
            let is_stopped = |_: &AsyncApp| conversation.ensure_wanted().is_err();
            let ran =
                run_command(&approved.session, &approved.author, command, is_stopped, cx).await;
            let has_failed = ran.error.is_some();
            replies.push(ran);
            if has_failed {
                break;
            }
        }
        if let Author::Agent(request) = &approved.author {
            let (conversation, session) = (&approved.conversation, &approved.session);
            holds.finish(conversation, session, request, cx).await?;
        }
        json_response(&outcome(&replies, &approved.session, cx))
    }
}

/// Commands that the person does not have to be asked about any more.
pub(crate) struct Approved {
    pub commands: Vec<CommandInput>,
    pub project: Entity<Project>,
    pub session: Entity<EngineSession>,
    pub author: Author,
    pub conversation: Conversation,
}

pub(crate) async fn approve(
    server: &WeakEntity<AgentServer>,
    design: &str,
    commands: Vec<CommandInput>,
    caller: &Caller,
    cx: &mut AsyncApp,
) -> Result<Approved> {
    ensure!(!commands.is_empty(), "There are no commands to run.");
    let conversation = conversation(server, caller, cx)?;
    let project = conversation.project()?;
    let session = cx.update(|cx| find_editable(&project, design, cx))?;
    let folders: Vec<_> = project.read_with(cx, |project, cx| {
        let worktrees = project.visible_worktrees(cx);
        worktrees
            .map(|worktree| worktree.read(cx).abs_path())
            .collect()
    });
    let questions = with_tool(server, &session, cx, |tool, session| {
        questions(&commands, tool, session, &folders)
    })??;
    if !questions.is_empty() {
        let details = commands.iter().map(|CommandInput { command, arguments }| {
            json!({ "command": command, "arguments": arguments })
        });
        let texts: Vec<_> = questions.iter().map(|it| it.text.as_str()).collect();
        let question = format!("Run {} on {design}", texts.join(", "));
        let file_types = questions.iter().map(|question| question.file_type.clone());
        let file_types: Option<BTreeSet<_>> = file_types.collect();
        let place = session.read_with(cx, |session, _| session.project().clone());
        let folder = cx.update(|cx| worktree_folder(&project, &place, cx));
        let saves = folder.zip(file_types).map(|(project, file_types)| Saves {
            project,
            file_types,
        });
        conversation
            .ask(question, &place, Some(details.collect()), saves, cx)
            .await?;
    }
    Ok(Approved {
        commands,
        project,
        session,
        author: Author::Agent(conversation.request(cx)?),
        conversation,
    })
}

pub(crate) fn find_editable(
    project: &Entity<Project>,
    design: &str,
    cx: &mut App,
) -> Result<Entity<EngineSession>> {
    let session = find_design(project, design, cx)?;
    require_editable(session.read(cx), project.read(cx), cx)?;
    Ok(session)
}

pub(crate) async fn run_command(
    session: &Entity<EngineSession>,
    author: &Author,
    CommandInput { command, arguments }: CommandInput,
    is_stopped: impl Fn(&AsyncApp) -> bool,
    cx: &mut AsyncApp,
) -> CommandReply {
    let arguments = Value::Object(arguments);
    let started = SystemTime::now();
    let runs_beside = session.read_with(cx, |session, _| session.runs_beside_changes(&command));
    let mut ran = session.update(cx, |session, cx| match runs_beside {
        true => session.query(&command, arguments.clone(), cx),
        false => session.run_as(author.clone(), &command, arguments.clone(), cx),
    });
    // A change has to end, but what runs beside changes can stop at any time.
    let ran = loop {
        if !runs_beside {
            break ran.await;
        }
        let pause = cx.background_executor().timer(STOP_INTERVAL);
        match select(ran, pause).await {
            Either::Left((ran, _)) => break ran,
            Either::Right(_) if is_stopped(cx) => break Err(anyhow!("It was stopped.")),
            Either::Right((_, running)) => ran = running,
        }
    };
    let files = match (&ran, author) {
        (Ok(reply), Author::Agent(_)) => {
            let design = session.read_with(cx, |session, _| session.project().clone());
            let (arguments, reply) = (arguments.clone(), reply.clone());
            cx.background_spawn(async move { written_files(&arguments, &reply, &design, started) })
                .await
        }
        _ => Vec::new(),
    };
    let (reply, error) = match ran {
        Ok(reply) => (Some(limit_reply(reply)), None),
        Err(error) => (None, Some(format!("{error:#}"))),
    };
    if let Author::Agent(request) = author {
        let event = command_event(command.clone(), &arguments, error.clone(), files);
        record_on(session, request, event, cx);
    }
    CommandReply {
        command,
        reply,
        error,
    }
}

/// The files and folders that a command names and that changed while it ran. Engines
/// do not say in one way what they write.
fn written_files(
    arguments: &Value,
    reply: &Value,
    design: &Path,
    started: SystemTime,
) -> Vec<PathBuf> {
    let folder = design.parent().unwrap_or(design);
    let mut files = BTreeSet::new();
    let mut add = |text: &str| {
        let path = folder.join(text);
        let is_new = |metadata: std::fs::Metadata| {
            let changed = metadata.modified();
            changed.is_ok_and(|changed| changed >= started)
        };
        if text.len() < LONGEST_PATH
            && !design.starts_with(&path)
            && std::fs::metadata(&path).is_ok_and(is_new)
        {
            files.insert(path);
        }
    };
    each_text(arguments, &mut add);
    each_text(reply, &mut |text| {
        if Path::new(text).is_absolute() {
            add(text)
        }
    });
    files.into_iter().collect()
}

fn each_text(value: &Value, handle: &mut impl FnMut(&str)) {
    match value {
        Value::String(text) => handle(text),
        Value::Array(values) => values.iter().for_each(|value| each_text(value, handle)),
        Value::Object(values) => values.values().for_each(|value| each_text(value, handle)),
        _ => {}
    }
}

pub(crate) fn outcome(
    replies: &[CommandReply],
    session: &Entity<EngineSession>,
    cx: &AsyncApp,
) -> Value {
    session.read_with(cx, |session, _| {
        json!({
            "replies": replies,
            "version": session.design_version(),
            "has_unsaved_changes": session.has_unsaved_changes(),
            "failing_steps": failing_steps(session),
        })
    })
}

/// Records what an agent did in a design.
pub(crate) fn record_on(
    session: &Entity<EngineSession>,
    request: &AgentRequest,
    event: Event,
    cx: &mut AsyncApp,
) {
    cx.update(|cx| {
        let session = session.read(cx);
        let place = session.project().to_path_buf();
        let version = session.design_version();
        activity::record(request, place, Some(version), event, cx);
    });
}

fn limit_reply(reply: Value) -> Value {
    let text = reply.to_string();
    if text.len() <= LONGEST_REPLY {
        return reply;
    }
    json!({
        "cut_short": shorten(&text, LONGEST_REPLY),
        "hint": "Ask for less, for example with a limit or a filter.",
    })
}

fn failing_steps(session: &EngineSession) -> Vec<String> {
    let history = session.state().history.iter();
    let steps = history.flat_map(|history| &history.steps);
    steps
        .filter_map(|step| Some(format!("{}: {}", step.name, step.problem.as_ref()?)))
        .collect()
}

#[derive(Clone)]
pub(crate) struct Check(pub WeakEntity<AgentServer>);

/// Looks for mistakes in an open design: steps of the history that fail, and
/// the rule checks of the engine if it has some.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct CheckInput {
    /// The design, as `overview` names it.
    design: String,
}

impl McpServerTool for Check {
    type Input = CheckInput;
    type Output = ();

    const NAME: &'static str = "check";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Check", true)
    }

    async fn run(
        &self,
        CheckInput { design }: CheckInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let conversation = conversation(&self.0, &caller, cx)?;
        let project = conversation.project()?;
        let session = cx.update(|cx| find_design(&project, &design, cx))?;
        let (documents, failing_steps, version) = session.read_with(cx, |session, _| {
            let documents = session.state().documents.iter();
            let documents: Vec<_> = documents
                .filter(|_| session.can_check())
                .map(|document| document.path.clone())
                .collect();
            (documents, failing_steps(session), session.design_version())
        });
        let has_rule_checks = !documents.is_empty();
        let mut problems = Vec::new();
        for document in documents {
            let found = session.update(cx, |session, cx| session.check(document.clone(), cx));
            for problem in found.await? {
                let items = problem.items.iter();
                let found = json!({
                    "document": problem.document.as_ref().unwrap_or(&document).as_ref(),
                    "is_error": problem.is_error,
                    "problem": problem.text.as_ref(),
                    "items": items
                        .map(|item| json!({ "id": item.id.as_ref(), "text": item.text.as_ref() }))
                        .collect::<Vec<_>>(),
                });
                // Every file can report what belongs to all of them.
                if !problems.contains(&found) {
                    problems.push(found);
                }
            }
        }
        let event = Event::Check {
            failing_steps: failing_steps.len(),
            problems: problems.len(),
        };
        record_on(&session, &conversation.request(cx)?, event, cx);
        json_response(&json!({
            "version": version,
            "failing_steps": failing_steps,
            "has_rule_checks": has_rule_checks,
            "problems": limit_reply(problems.into()),
        }))
    }
}

#[derive(Clone)]
pub(crate) struct TakePicture(pub WeakEntity<AgentServer>);

/// Shows what an open design looks like, with unsaved changes. Use it to
/// find things and to notice what looks wrong, not to measure: `check` and the
/// commands of the engine give exact values.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct PictureInput {
    /// The design, as `overview` names it.
    design: String,
    /// What to show, as the skill of the workbench names it. Without it, the
    /// most useful views.
    #[serde(default)]
    view: Option<String>,
    /// Only this part of a sheet or board: left, top, right, and bottom in mm.
    #[serde(default)]
    region: Option<[f64; 4]>,
}

impl McpServerTool for TakePicture {
    type Input = PictureInput;
    type Output = ();

    const NAME: &'static str = "picture";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Picture", true)
    }

    async fn run(
        &self,
        PictureInput {
            design,
            view,
            region,
        }: PictureInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let project = conversation(&self.0, &caller, cx)?.project()?;
        let session = cx.update(|cx| find_design(&project, &design, cx))?;
        let version = session.read_with(cx, |session, _| session.design_version());
        let pictures = session.update(cx, |session, cx| session.pictures(view, region, cx));
        let pictures = pictures.await?;
        ensure!(
            !pictures.is_empty(),
            "There is nothing to show in {design}."
        );
        let mut content = vec![ToolResponseContent::Text {
            text: format!("{design}, version {version}"),
        }];
        for picture in pictures {
            if !picture.label.is_empty() {
                content.push(ToolResponseContent::Text {
                    text: picture.label,
                });
            }
            content.push(ToolResponseContent::Image {
                data: picture.data,
                mime_type: picture.mime_type,
            });
        }
        Ok(ToolResponse {
            content,
            structured_content: (),
        })
    }
}

#[derive(Clone)]
pub(crate) struct Undo(pub WeakEntity<AgentServer>);

/// Undoes everything that you did in a design for one message of the person,
/// starting with the last one. If that would also undo later changes of others,
/// Zee asks the person first.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct UndoInput {
    /// The design, as `overview` names it.
    design: String,
}

fn names_of(others: &[Author]) -> String {
    let mut names: Vec<String> = Vec::new();
    for author in others {
        let name = match author {
            Author::Person => "you".to_owned(),
            Author::Agent(request) => format!("{} for another message", request.agent),
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(" and ")
}

impl McpServerTool for Undo {
    type Input = UndoInput;
    type Output = ();

    const NAME: &'static str = "undo";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Undo", false)
    }

    async fn run(
        &self,
        UndoInput { design }: UndoInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let conversation = conversation(&self.0, &caller, cx)?;
        let project = conversation.project()?;
        let session = cx.update(|cx| find_design(&project, &design, cx))?;
        let label = session.read_with(cx, |session, cx| {
            let folder = session.project().parent().unwrap_or(session.project());
            let documents = session.state().documents.iter();
            let files = documents.map(|document| folder.join(document.path.as_ref()));
            let rules = AgentRules::get_global(cx);
            files
                .chain([session.project().to_path_buf()])
                .filter_map(|file| rules.undo_label(&TaskFolders::original(&file, cx)))
                .max()
        });
        if label == Some(UndoLabel::NeverUndo) {
            bail!(
                "The person labelled this file Never Undo, so only they can undo. Tell them what \
                 to undo, or make a new change that puts it right."
            );
        }
        let current = conversation.request(cx)?;
        let place = session.read_with(cx, |session, _| session.project().clone());
        let request = session.read_with(cx, |session, _| {
            session.last_request_of(&current.conversation).cloned()
        });
        let request = request.context("You have changed nothing here that can be undone.")?;
        if label == Some(UndoLabel::AskBeforeUndoing) {
            let question = format!("Undo what the agent did in {design}");
            conversation.ask(question, &place, None, None, cx).await?;
        }
        let holds = HoldCheck::new(&project, &session, cx).await;
        let mut allowed = Vec::new();
        loop {
            conversation.ensure_wanted()?;
            let undone = session.update(cx, |session, cx| {
                session.undo_request(request.clone(), allowed.clone(), cx)
            });
            let undone = undone.await?;
            if undone.others == allowed {
                let steps = undone.steps;
                record_on(&session, &current, Event::Undo { steps }, cx);
                let broken = holds.newly_broken(&session, cx).await;
                let warning = match broken {
                    Some(broken) => format!(
                        " This broke what the person holds: {broken}. Stop here and tell them."
                    ),
                    None => String::new(),
                };
                let undid = format!("Undid {steps} steps in {design}.{warning}");
                return Ok(text_response(undid));
            }
            // Someone can make another change while the person decides, so what
            // was allowed is compared again.
            let question = format!(
                "Undo {} steps in {design}, with later changes by {}",
                undone.steps,
                names_of(&undone.others)
            );
            conversation.ask(question, &place, None, None, cx).await?;
            allowed = undone.others;
        }
    }
}

impl Conversation {
    /// What the agent does now belongs to the last message of the person. Zee
    /// does not see the messages of an agent outside, so each call is its own.
    pub(crate) fn request(&self, cx: &mut AsyncApp) -> Result<AgentRequest> {
        static NEXT_CALL: AtomicU64 = AtomicU64::new(1);
        if let Some(outside) = &self.outside {
            return Ok(AgentRequest {
                agent: outside.client.clone().into(),
                conversation: format!("outside-{}", outside.connection).into(),
                number: NEXT_CALL.fetch_add(1, Ordering::Relaxed),
            });
        }
        let thread = self.thread.as_ref().and_then(|thread| thread.upgrade());
        let thread = thread.context("The conversation is closed.")?;
        Ok(thread.read_with(cx, |thread, _| {
            let messages = thread
                .entries()
                .iter()
                .filter(|entry| matches!(entry, acp_thread::AgentThreadEntry::UserMessage(_)));
            AgentRequest {
                agent: thread.connection().agent_id().0,
                conversation: thread.session_id().to_string().into(),
                number: messages.count() as u64,
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_notices_files_outside_the_project() {
        let folders = [Arc::from(Path::new("/project"))];
        let leaves = |value: Value| leaves_project(&value, &folders);
        assert!(!leaves(json!({ "path": "/project/a.step", "at": [1, 2] })));
        assert!(!leaves(json!({ "text": "1/2 in" })));
        assert!(leaves(json!({ "path": "/etc/hosts" })));
        assert!(leaves(json!({ "files": ["/project/../secret"] })));
        assert!(leaves(json!({ "url": "https://example.com" })));

        let uses = |value: Value| uses_outside_file(&value, &folders);
        assert!(!uses(json!({ "net": "/GND", "filter": "/" })));
        assert!(!uses(json!({ "net": "/power/VIN" })));
        assert!(uses(json!({ "path": "/etc/hosts" })));
        assert!(uses(json!({ "path": "/none/../etc/hosts" })));
        assert!(uses(json!({ "path": "~/notes.txt" })));
    }

    #[test]
    fn test_finds_what_a_command_wrote() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        std::fs::write(path("plate.sc"), "").unwrap();
        std::fs::write(path("old.step"), "").unwrap();
        // The clock of the file system can be behind by a little.
        std::thread::sleep(Duration::from_millis(20));
        let started = SystemTime::now();
        std::thread::sleep(Duration::from_millis(20));
        for name in ["plate.sc", "plate.step", "plate.png", "unnamed.txt"] {
            std::fs::write(path(name), "").unwrap();
        }
        let arguments = json!({ "path": "plate.step", "from": "old.step", "in": "", "at": 2 });
        let reply = json!({ "wrote": [path("plate.png")], "note": "unnamed.txt" });
        let files = written_files(&arguments, &reply, &path("plate.sc"), started);
        assert_eq!(files, [path("plate.png"), path("plate.step")]);
    }

    #[test]
    fn test_finds_commands_by_name_first() {
        let command = |name: &str, description: &str| CommandDefinition {
            name: name.to_owned().into(),
            title: "".into(),
            description: description.to_owned().into(),
            group: "".into(),
            arguments: Value::Null,
            read_only: false,
        };
        let commands = [
            command("solid.extrude", "makes a hole or a boss"),
            command("solid.hole", ""),
            command("sketch.line", ""),
        ];
        let found = search_commands(commands.iter(), "hole", |_| true);
        let names: Vec<_> = found.iter().map(|command| command.name.as_ref()).collect();
        assert_eq!(names, ["solid.hole", "solid.extrude"]);
    }
}
