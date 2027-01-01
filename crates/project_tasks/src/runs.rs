//! Which agents work on which tasks. What they do is up to whoever registers as
//! [`TaskAgents`], so that tasks also work without agents.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use collections::HashSet;
use db::kvp::KeyValueStore;
use engineering_workbench::TaskFolders;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, Global, SharedString, Task as Job,
    Window,
};
use project::Project;
use serde::{Deserialize, Serialize};
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};

use crate::task_store::TaskStore;

const SAVED: &str = "task_runs";
const WAS_CLOSED: &str = "Zee was closed.";

/// An agent that a person can give a task to.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct AgentChoice {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum RunState {
    Working,
    /// The agent asked something, or ended its turn without finishing the task.
    Waiting,
    Stopped,
    /// The agent says that it is done.
    Ready,
}

impl RunState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Working => "Working",
            Self::Waiting => "Waiting for You",
            Self::Stopped => "Stopped",
            Self::Ready => "Ready for Review",
        }
    }
}

/// The work of an agent on a task, in a folder of its own.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Run {
    /// The main folder of the project.
    pub root: PathBuf,
    pub task: String,
    pub agent: AgentChoice,
    pub branch: String,
    /// What the work goes back into.
    pub base_branch: Option<String>,
    /// The commit that it started from.
    pub base: String,
    /// The top folder of its working copy.
    pub checkout: PathBuf,
    /// The project in it.
    pub folder: PathBuf,
    pub thread: Option<String>,
    pub state: RunState,
    pub problem: Option<String>,
    /// What the agent said when it finished.
    pub summary: Option<String>,
    /// Whether the agent is in the middle of its work, even if it waits for an answer.
    #[serde(skip)]
    pub is_in_turn: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Queued {
    pub task: String,
    pub agent: AgentChoice,
}

/// The tasks of a project that agents take one after another.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Queue {
    pub tasks: Vec<Queued>,
    /// Why nothing starts at the moment.
    pub paused: Option<String>,
    /// The uncommitted work that the person wants to leave out.
    #[serde(default)]
    pub left_out: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct Saved {
    runs: Vec<Run>,
    queues: BTreeMap<PathBuf, Queue>,
    /// Projects that take in finished work without a review.
    #[serde(default)]
    auto_accept: BTreeSet<PathBuf>,
}

/// The work of agents in all projects. The folders are on this computer, so this is
/// not in the files of the tasks.
pub struct TaskRuns {
    saved: Saved,
    /// Tasks whose folder is being made.
    starting: HashSet<(PathBuf, String)>,
    _save: Job<()>,
}

struct GlobalTaskRuns(Entity<TaskRuns>);

impl Global for GlobalTaskRuns {}

impl TaskRuns {
    pub(crate) fn init(cx: &mut App) {
        let saved = KeyValueStore::global(cx).read_kvp(SAVED);
        let saved = saved.log_err().flatten();
        let saved = saved.and_then(|it| serde_json::from_str::<Saved>(&it).log_err());
        let mut saved = saved.unwrap_or_default();
        for run in &mut saved.runs {
            if matches!(run.state, RunState::Working | RunState::Waiting) {
                run.state = RunState::Stopped;
                run.problem = Some(WAS_CLOSED.into());
            }
        }
        for queue in saved.queues.values_mut() {
            if !queue.tasks.is_empty() {
                queue.paused.get_or_insert_with(|| WAS_CLOSED.into());
            }
        }
        let runs = cx.new(|_| Self {
            saved,
            starting: HashSet::default(),
            _save: Job::ready(()),
        });
        runs.update(cx, |runs, cx| runs.tell_folders(cx));
        cx.set_global(GlobalTaskRuns(runs));
    }

    pub fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalTaskRuns>().map(|it| it.0.clone())
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalTaskRuns>().0.clone()
    }

    /// Lets the rules for agents know which folders belong to tasks.
    fn tell_folders(&self, cx: &mut Context<Self>) {
        let folders = self.saved.runs.iter();
        let folders = folders.map(|it| (it.folder.clone(), it.root.clone()));
        cx.set_global(TaskFolders(folders.collect()));
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.tell_folders(cx);
        cx.notify();
        let Some(text) = serde_json::to_string(&self.saved).log_err() else {
            return;
        };
        let store = KeyValueStore::global(cx);
        let before = std::mem::replace(&mut self._save, Job::ready(()));
        self._save = cx.background_spawn(async move {
            before.await;
            store.write_kvp(SAVED.into(), text).await.log_err();
        });
    }

    pub fn runs(&self) -> &[Run] {
        &self.saved.runs
    }

    pub fn run(&self, root: &Path, task: &str) -> Option<&Run> {
        let mut runs = self.saved.runs.iter();
        runs.find(|it| it.root == root && it.task == task)
    }

    /// The task that a folder was made for.
    pub fn run_in(&self, folder: &Path) -> Option<&Run> {
        let mut runs = self.saved.runs.iter();
        runs.find(|it| folder.starts_with(&it.checkout))
    }

    pub fn add(&mut self, run: Run, cx: &mut Context<Self>) {
        self.saved.runs.push(run);
        self.changed(cx);
    }

    pub fn change(
        &mut self,
        root: &Path,
        task: &str,
        change: impl FnOnce(&mut Run),
        cx: &mut Context<Self>,
    ) {
        let mut runs = self.saved.runs.iter_mut();
        let Some(run) = runs.find(|it| it.root == root && it.task == task) else {
            return;
        };
        let before = run.clone();
        change(run);
        if *run != before {
            self.changed(cx);
        }
    }

    pub fn remove(&mut self, root: &Path, task: &str, cx: &mut Context<Self>) {
        let runs = &mut self.saved.runs;
        runs.retain(|it| !(it.root == root && it.task == task));
        self.changed(cx);
    }

    pub fn is_starting(&self, root: &Path, task: &str) -> bool {
        let mut starting = self.starting.iter();
        starting.any(|(other, id)| other == root && id == task)
    }

    pub fn set_starting(
        &mut self,
        root: &Path,
        task: &str,
        is_starting: bool,
        cx: &mut Context<Self>,
    ) {
        let key = (root.to_path_buf(), task.to_owned());
        match is_starting {
            true => self.starting.insert(key),
            false => self.starting.remove(&key),
        };
        cx.notify();
    }

    /// The projects with tasks in their queue.
    pub fn queues(&self) -> impl Iterator<Item = (&PathBuf, &Queue)> {
        self.saved.queues.iter()
    }

    pub fn is_queued(&self, root: &Path, task: &str) -> bool {
        let queue = self.saved.queues.get(root);
        queue.is_some_and(|it| it.tasks.iter().any(|it| it.task == task))
    }

    /// Starts nothing more until the person wants it.
    pub fn pause(&mut self, root: &Path, reason: String, cx: &mut Context<Self>) {
        if self.saved.queues.contains_key(root) {
            self.change_queue(root, |queue| queue.paused = Some(reason), cx);
        }
    }

    pub fn queue(&self, root: &Path) -> Option<&Queue> {
        self.saved.queues.get(root)
    }

    pub fn change_queue(
        &mut self,
        root: &Path,
        change: impl FnOnce(&mut Queue),
        cx: &mut Context<Self>,
    ) {
        let queue = self.saved.queues.entry(root.to_path_buf()).or_default();
        change(queue);
        if queue.tasks.is_empty() {
            self.saved.queues.remove(root);
        }
        self.changed(cx);
    }

    /// Whether finished work goes into the project without a review.
    pub fn accepts_by_itself(&self, root: &Path) -> bool {
        self.saved.auto_accept.contains(root)
    }

    pub fn set_accepts_by_itself(&mut self, root: &Path, accepts: bool, cx: &mut Context<Self>) {
        match accepts {
            true => self.saved.auto_accept.insert(root.to_path_buf()),
            false => self.saved.auto_accept.remove(root),
        };
        self.changed(cx);
    }

    /// How many tasks agents work on now.
    pub fn working(&self) -> usize {
        let runs = self.saved.runs.iter();
        let working = runs.filter(|it| it.is_in_turn);
        working.count() + self.starting.len()
    }
}

/// What a person can do about the work of an agent.
#[derive(Clone, Debug, PartialEq)]
pub enum TaskAction {
    Give(AgentChoice),
    Queue(AgentChoice),
    /// Goes to the conversation.
    Show,
    Stop,
    Continue,
    Discard,
    /// Shows what the agent changed.
    Review,
    /// Takes the work into the files of the person.
    Accept,
    /// Lets the agent go on, with what the person wants changed.
    SendBack(String),
}

/// Brings agents to the tasks.
#[derive(Clone, Copy)]
pub struct TaskAgents {
    pub choices: fn(&Entity<Project>, &App) -> Vec<AgentChoice>,
    pub act: fn(
        TaskAction,
        String,
        &mut Workspace,
        &mut Window,
        &mut Context<Workspace>,
    ) -> Job<Result<()>>,
}

impl Global for TaskAgents {}

impl TaskAgents {
    pub fn register(self, cx: &mut App) {
        cx.set_global(self);
    }

    pub fn get(cx: &App) -> Option<Self> {
        cx.try_global::<Self>().copied()
    }
}

/// A project that is open in some window.
pub fn open_project(root: &Path, cx: &App) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
    cx.windows().into_iter().find_map(|window| {
        let windows = window.downcast::<MultiWorkspace>()?.read(cx).ok()?;
        let workspace = windows.workspaces().find(|workspace| {
            let project = workspace.read(cx).project().read(cx);
            let mut folders = project.visible_worktrees(cx);
            let first = folders.next();
            first.is_some_and(|it| it.read(cx).abs_path().as_ref() == root)
        })?;
        Some((window, workspace.clone()))
    })
}

/// The tasks that an agent in a project should see, and the one it works on. Its own
/// folder has only an old copy of them.
pub fn tasks_for_agent(
    project: &Entity<Project>,
    cx: &mut App,
) -> Result<(Entity<TaskStore>, Option<Run>)> {
    let store = TaskStore::for_project(project, cx);
    let runs = TaskRuns::global(cx).read(cx);
    let Some(run) = runs.run_in(store.read(cx).root()).cloned() else {
        return Ok((store, None));
    };
    let (_, workspace) = open_project(&run.root, cx)
        .with_context(|| format!("The project {} is closed.", run.root.display()))?;
    let project = workspace.read(cx).project().clone();
    Ok((TaskStore::for_project(&project, cx), Some(run)))
}

/// What a card says about the agent of a task.
pub(crate) fn state_label(root: &Path, task: &str, cx: &App) -> Option<(SharedString, RunState)> {
    let runs = TaskRuns::global(cx).read(cx);
    if runs.is_starting(root, task) {
        return Some(("Starting…".into(), RunState::Working));
    }
    let run = runs.run(root, task)?;
    let label = format!("{}: {}", run.agent.name, run.state.label());
    Some((label.into(), run.state))
}
