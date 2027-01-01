//! What agents can do with the tasks of a project. None of this finishes a task for
//! good or brings work into the project, which only the person does.

use anyhow::{Context as _, Result, bail, ensure};
use context_server::{
    listener::{Caller, McpServerTool, ToolResponse},
    types::ToolAnnotations,
};
use engineering_engine::EngineSession;
use gpui::{App, AsyncApp, Entity, WeakEntity};
use project_tasks::{
    AgentChoice, Run, RunState, Task, TaskAction, TaskAgents, TaskContext, TaskRuns, TaskStore,
    open_project, tasks_for_agent,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    AgentServer, Conversation,
    activity::{self, Event},
    command_tools::{annotations, json_response},
    tools::conversation,
};

const LONGEST_TITLE: usize = 120;

fn is_empty(list: &Vec<String>) -> bool {
    list.is_empty()
}

#[derive(Serialize)]
struct ListedTask {
    task: String,
    title: String,
    status: String,
    #[serde(skip_serializing_if = "is_empty")]
    owners: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    due: Option<String>,
    /// Tasks that have to be done first.
    #[serde(skip_serializing_if = "is_empty")]
    waits_for: Vec<String>,
    #[serde(skip_serializing_if = "is_empty")]
    files: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    part: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requirement: Option<String>,
    /// What an agent does about it now.
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    /// Nobody works on it before the person accepts it.
    #[serde(skip_serializing_if = "Option::is_none")]
    proposed_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

fn listed(store: &TaskStore, task: &Task, with_description: bool, cx: &App) -> ListedTask {
    let runs = TaskRuns::global(cx).read(cx);
    let run = runs.run(store.root(), &task.id);
    let context = &task.context;
    let requirement = context.requirement.as_ref().map(|name| {
        let system = context.system.as_deref().unwrap_or("the system");
        format!("{name} in {system}")
    });
    ListedTask {
        task: task.id.clone(),
        title: task.title.clone(),
        status: task.status.clone(),
        owners: task.assignees.clone(),
        due: task.due_date.clone(),
        waits_for: store
            .blockers(task)
            .iter()
            .map(|it| it.id.clone())
            .collect(),
        files: task.references.clone(),
        part: context.part.clone(),
        requirement,
        agent: run.map(|it| format!("{}: {}", it.agent.name, it.state.label())),
        proposed_by: context.proposed_by.clone(),
        description: with_description.then(|| task.description.clone()),
    }
}

async fn tasks_of(
    conversation: &Conversation,
    cx: &mut AsyncApp,
) -> Result<(Entity<TaskStore>, Option<Run>)> {
    let project = conversation.project()?;
    cx.update(|cx| tasks_for_agent(&project, cx))
}

fn record(
    conversation: &Conversation,
    store: &Entity<TaskStore>,
    (what, name, text): (&str, &str, &str),
    cx: &mut AsyncApp,
) -> Result<()> {
    let request = conversation.request(cx)?;
    let project = conversation.project()?;
    let event = Event::Task {
        name: name.into(),
        text: text.into(),
        what: what.into(),
    };
    cx.update(|cx| {
        // In the folder of a task, so that the timeline can tell which one it is.
        let own = project.read(cx).visible_worktrees(cx).next();
        let own = own.map(|it| it.read(cx).abs_path().to_path_buf());
        let place = own.unwrap_or_else(|| store.read(cx).root().to_path_buf());
        activity::record(&request, place, None, event, cx);
    });
    Ok(())
}

#[derive(Clone)]
pub(crate) struct ListTasks(pub WeakEntity<AgentServer>);

/// Lists the tasks of the project that are not done, and which one you work on.
/// Before you take, propose, or finish a task, read the skill "Tasks".
#[derive(Deserialize, JsonSchema)]
pub(crate) struct ListTasksInput {
    /// One task to read in full, such as "TASK-12".
    #[serde(default)]
    task: Option<String>,
    /// Whether to list tasks that are done too.
    #[serde(default)]
    include_done: bool,
}

impl McpServerTool for ListTasks {
    type Input = ListTasksInput;
    type Output = ();

    const NAME: &'static str = "list_tasks";

    fn annotations(&self) -> ToolAnnotations {
        annotations("List Tasks", true)
    }

    async fn run(
        &self,
        input: ListTasksInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let conversation = conversation(&self.0, &caller, cx)?;
        let (store, run) = tasks_of(&conversation, cx).await?;
        let (tasks, problems) = store.read_with(cx, |store, cx| {
            if let Some(id) = &input.task {
                let task = store.task(id);
                let task = task.with_context(|| format!("There is no task {id}."))?;
                let task = listed(store, &task.task, true, cx);
                return anyhow::Ok((vec![task], Vec::new()));
            }
            let tasks = store.tasks().iter().map(|it| &it.task);
            let tasks = tasks.filter(|it| input.include_done || !store.is_done(it));
            let tasks = tasks.map(|it| listed(store, it, false, cx)).collect();
            Ok((tasks, store.problems().to_vec()))
        })?;
        json_response(&json!({
            "your_task": run.map(|it| it.task),
            "tasks": tasks,
            "problems": problems,
        }))
    }
}

#[derive(Clone)]
pub(crate) struct TakeTask(pub WeakEntity<AgentServer>);

/// Starts an agent on a task, in a new conversation and a folder of its own. Only
/// use it when the person asked for that, because it uses more of their plan.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct TakeTaskInput {
    /// Such as "TASK-12".
    task: String,
    /// The agent that works on it, such as "Codex". Leave it out for yourself.
    #[serde(default)]
    agent: Option<String>,
}

fn choose_agent(wanted: &str, is_exact: bool, agents: Vec<AgentChoice>) -> Result<AgentChoice> {
    let lower = wanted.to_lowercase();
    let found = agents.iter().find(|it| {
        let (id, name) = (it.id.to_lowercase(), it.name.to_lowercase());
        let is_it = id == lower || name == lower;
        // Agents outside Zee call themselves something like "claude-code".
        is_it || (!is_exact && name.split(' ').next().is_some_and(|it| lower.contains(it)))
    });
    if let Some(found) = found {
        return Ok(found.clone());
    }
    let names: Vec<_> = agents.iter().map(|it| it.name.as_str()).collect();
    bail!(
        "{wanted} is not set up in Zee. Choose one of: {}.",
        names.join(", ")
    )
}

impl McpServerTool for TakeTask {
    type Input = TakeTaskInput;
    type Output = ();

    const NAME: &'static str = "take_task";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Take Task", false)
    }

    async fn run(
        &self,
        input: TakeTaskInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let conversation = conversation(&self.0, &caller, cx)?;
        let (store, run) = tasks_of(&conversation, cx).await?;
        ensure!(
            run.is_none(),
            "You work on a task already. The person starts others from the board."
        );
        let project = conversation.project()?;
        let caller = conversation.request(cx)?.agent;
        let title = store.read_with(cx, |store, _| {
            let task = store.task(&input.task);
            let task = task.with_context(|| format!("There is no task {}.", input.task))?;
            anyhow::Ok(task.task.title.clone())
        })?;
        let (agents, agent, place) = cx.update(|cx| {
            let agents = TaskAgents::get(cx).context("Agents cannot take tasks here.")?;
            let choices = (agents.choices)(&project, cx);
            let wanted = input.agent.as_deref();
            let agent = choose_agent(wanted.unwrap_or(&caller), wanted.is_some(), choices)?;
            let root = store.read(cx).root().to_path_buf();
            let place = open_project(&root, cx).context("The project is not in a window.")?;
            anyhow::Ok((agents, agent, place))
        })?;
        let (window, workspace) = place;
        let name = agent.name.clone();
        let started = window.update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let give = TaskAction::Give(agent);
                (agents.act)(give, input.task.clone(), workspace, window, cx)
            })
        })?;
        started.await?;
        let has_started = cx.update(|cx| {
            let runs = TaskRuns::global(cx).read(cx);
            runs.run(store.read(cx).root(), &input.task).is_some()
        });
        ensure!(has_started, "The person did not want it to start now.");
        record(&conversation, &store, ("Started", &input.task, &title), cx)?;
        json_response(&json!({
            "started": input.task,
            "agent": name,
            "next": "It works in a conversation of its own. Do not do the task here too.",
        }))
    }
}

#[derive(Clone)]
pub(crate) struct ProposeTask(pub WeakEntity<AgentServer>);

/// Suggests a task for work that should be done and is not part of what you were
/// asked. It goes on the board, and the person accepts or rejects it.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct ProposeTaskInput {
    /// A few words that start with a verb, such as "Print the bracket".
    title: String,
    /// What is done when it is done, and why it matters.
    #[serde(default)]
    description: String,
    /// The files that it is about, from the folder of the project.
    #[serde(default)]
    files: Vec<String>,
    /// Tasks that have to be done first, such as "TASK-3".
    #[serde(default)]
    depends_on: Vec<String>,
}

impl McpServerTool for ProposeTask {
    type Input = ProposeTaskInput;
    type Output = ();

    const NAME: &'static str = "propose_task";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Propose Task", false)
    }

    async fn run(
        &self,
        input: ProposeTaskInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let conversation = conversation(&self.0, &caller, cx)?;
        let (store, _) = tasks_of(&conversation, cx).await?;
        let title = input.title.split_whitespace().collect::<Vec<_>>().join(" ");
        ensure!(!title.is_empty(), "Give the task a title.");
        ensure!(
            title.chars().count() <= LONGEST_TITLE,
            "The title is too long. Put the rest into the description."
        );
        let agent = conversation.request(cx)?.agent;
        let added = store.update(cx, |store, cx| {
            let is_same = |it: &&project_tasks::StoredTask| {
                it.task.title.eq_ignore_ascii_case(&title) && !store.is_done(&it.task)
            };
            if let Some(same) = store.tasks().iter().find(is_same) {
                bail!("{} says the same already.", same.task.id);
            }
            for id in &input.depends_on {
                ensure!(store.task(id).is_some(), "There is no task {id}.");
            }
            let statuses = store.statuses();
            let status = store.status_like("To Do").or(statuses.first().cloned());
            let task = Task {
                title: title.clone(),
                status: status.context("The tasks of this project have no columns.")?,
                description: input.description.trim().into(),
                references: input.files,
                dependencies: input.depends_on,
                context: TaskContext {
                    proposed_by: Some(agent.to_string()),
                    ..TaskContext::default()
                },
                ..Task::default()
            };
            Ok(store.add(task, cx))
        })?;
        let id = added.await?;
        record(&conversation, &store, ("Proposed", &id, &title), cx)?;
        json_response(&json!({
            "proposed": id,
            "next": "The person decides about it. Go on with what you were asked.",
        }))
    }
}

#[derive(Clone)]
pub(crate) struct FinishTask(pub WeakEntity<AgentServer>);

/// Says that the task you work on is done, so that the person can review it. Save
/// the designs first. Then end your turn.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct FinishTaskInput {
    /// What you did and how you checked it, in two or three sentences, and what is
    /// still open.
    summary: String,
}

impl McpServerTool for FinishTask {
    type Input = FinishTaskInput;
    type Output = ();

    const NAME: &'static str = "finish_task";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Finish Task", false)
    }

    async fn run(
        &self,
        input: FinishTaskInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let conversation = conversation(&self.0, &caller, cx)?;
        let (store, run) = tasks_of(&conversation, cx).await?;
        let run = run.context(
            "You are not in the folder of a task. The person moves other tasks on the board.",
        )?;
        let summary = input.summary.trim();
        ensure!(!summary.is_empty(), "Say what you did.");
        let unsaved: Vec<_> = cx.update(|cx| {
            let sessions = EngineSession::all_open(cx).into_iter();
            let sessions = sessions.filter_map(|session| {
                let session = session.read(cx);
                let file = session.project().strip_prefix(&run.folder).ok()?;
                let file = file.to_string_lossy().into_owned();
                session.has_unsaved_changes().then_some(file)
            });
            sessions.collect()
        });
        ensure!(
            unsaved.is_empty(),
            "Save {} first. What is not saved is not part of your work.",
            unsaved.join(" and ")
        );
        cx.update(|cx| {
            TaskRuns::global(cx).update(cx, |runs, cx| {
                let finish = |it: &mut Run| {
                    it.summary = Some(summary.to_owned());
                    it.state = RunState::Working;
                };
                runs.change(&run.root, &run.task, finish, cx);
            });
        });
        record(&conversation, &store, ("Finished", &run.task, summary), cx)?;
        json_response(&json!({
            "finished": run.task,
            "next": "End your turn now. Zee keeps your work and shows it to the person.",
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_finds_the_agent_that_is_meant() {
        let agents = || {
            ["Claude Agent", "Codex", "Zed Agent"].map(|name| AgentChoice {
                id: name.to_lowercase().replace(' ', "-"),
                name: name.into(),
            })
        };
        let choose = |wanted: &str, is_exact| {
            let chosen = choose_agent(wanted, is_exact, agents().into());
            chosen.map(|it| it.name)
        };
        assert_eq!(choose("codex", true).unwrap(), "Codex");
        assert_eq!(choose("claude-code", false).unwrap(), "Claude Agent");
        assert_eq!(choose("codex-mcp-client", false).unwrap(), "Codex");
        let error = choose("gemini", true).unwrap_err().to_string();
        assert!(
            error.ends_with("Claude Agent, Codex, Zed Agent."),
            "{error}"
        );
    }
}
