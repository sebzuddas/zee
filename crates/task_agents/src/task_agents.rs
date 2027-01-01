//! Lets agents work on tasks, each on a branch and in a folder of its own. Nothing
//! reaches the files of the person before they reviewed it.

mod accept;
mod git_work;
mod queue;
mod review;
#[cfg(test)]
mod tests;
mod watcher;

use std::path::{Path, PathBuf};

use agent_client_protocol::v2::schema as acp;
use agent_ui::{
    Agent, AgentInitialContent, AgentPanel, AgentThreadSource, CreateThreadOptions, ThreadId,
};
use anyhow::{Context as _, Result, bail, ensure};
use collections::HashSet;
use gpui::{App, AsyncWindowContext, Context, Entity, PromptLevel, Task as Job, Window};
use project::{
    Project,
    git_store::worktrees_directory_for_repo,
    project_settings::ProjectSettings,
    trusted_worktrees::{PathTrust, TrustedWorktrees},
};
use project_tasks::{
    AgentChoice, Run, RunState, Task, TaskAction, TaskAgents, TaskRuns, TaskStore, open_project,
};
use settings::Settings as _;
use util::{ResultExt as _, path_list::PathList, paths::PathStyle};
use workspace::{MultiWorkspace, OpenMode, RemovalIntent, Workspace};

use crate::{
    git_work::{Checkout, Git, branch_name},
    watcher::Watchers,
};

/// How many files a question lists.
const LISTED_FILES: usize = 12;

pub fn init(cx: &mut App) {
    Watchers::init(cx);
    accept::init(cx);
    queue::init(cx);
    TaskAgents { choices, act }.register(cx);
}

/// The agents that are set up, and the one that is built in.
fn choices(project: &Entity<Project>, cx: &App) -> Vec<AgentChoice> {
    let store = project.read(cx).agent_server_store().read(cx);
    let agents = store.external_agents().map(|id| AgentChoice {
        id: id.0.to_string(),
        name: store
            .agent_display_name(id)
            .map_or(id.0.to_string(), |it| it.to_string()),
    });
    let mut agents: Vec<_> = agents.collect();
    agents.sort_by_key(|it| it.name.to_lowercase());
    let native = Agent::NativeAgent;
    agents.push(AgentChoice {
        id: native.id().0.to_string(),
        name: native.label().to_string(),
    });
    agents
}

fn act(
    action: TaskAction,
    id: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Job<Result<()>> {
    let project = workspace.project().clone();
    let store = TaskStore::for_project(&project, cx);
    let root = store.read(cx).root().to_path_buf();
    let runs = TaskRuns::global(cx);
    if runs.read(cx).run_in(&root).is_some() {
        return Job::ready(Err(anyhow::anyhow!(
            "This is the folder of an agent. Go to the tasks of the project itself."
        )));
    }
    let Some(windows) = window.root::<MultiWorkspace>().flatten() else {
        return Job::ready(Err(anyhow::anyhow!("This window has no workspaces.")));
    };
    let run = runs.read(cx).run(&root, &id).cloned();
    let source = cx.entity();
    cx.spawn_in(window, async move |_, cx| match (action, run) {
        (TaskAction::Give(agent), None) => give(&source, &windows, &store, &id, agent, cx)
            .await
            .map(|_| ()),
        (TaskAction::Queue(agent), None) => queue::add(&source, &store, id, agent, cx).await,
        (TaskAction::Give(_) | TaskAction::Queue(_), Some(_)) => {
            bail!("An agent has this task already.")
        }
        (TaskAction::Show, Some(run)) => show(&source, &windows, &run, cx).await,
        (TaskAction::Stop, Some(run)) => stop(&windows, &run, cx),
        (TaskAction::Continue, Some(run)) => {
            let message = "Go on with the task.".into();
            go_on(&source, &windows, &store, &run, message, cx).await
        }
        (TaskAction::Review, Some(run)) => review::show(&source, run, cx),
        (TaskAction::Accept, Some(run)) => {
            accept::accept(&source, &windows, &store, &run, false, cx).await
        }
        (TaskAction::SendBack(comment), Some(run)) => {
            let message = format!("The person reviewed your work on {id}:\n\n{comment}");
            go_on(&source, &windows, &store, &run, message, cx).await
        }
        (TaskAction::Discard, Some(run)) => discard(&windows, &store, &run, cx).await,
        (_, None) => bail!("No agent works on this task."),
    })
}

/// Makes the branch and the folder for a task, and starts the agent there.
async fn give(
    source: &Entity<Workspace>,
    windows: &Entity<MultiWorkspace>,
    store: &Entity<TaskStore>,
    id: &str,
    agent: AgentChoice,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let (task, root, tasks_folder) = store.read_with(cx, |store, _| {
        let task = store.task(id).context("This task is gone.")?.task.clone();
        ensure!(
            task.context.proposed_by.is_none(),
            "Accept the task before an agent works on it."
        );
        let blockers: Vec<_> = store
            .blockers(&task)
            .iter()
            .map(|it| it.id.clone())
            .collect();
        ensure!(
            blockers.is_empty(),
            "{} has to be done first.",
            blockers.join(" and ")
        );
        anyhow::Ok((task, store.root().to_path_buf(), store.tasks_folder()))
    })?;
    require_trust(source, cx)?;
    let Some(git) = repository(&root, cx).await? else {
        return Ok(());
    };
    if let Uncommitted::Cancelled = take_uncommitted(&git, id, &tasks_folder, &root, cx).await? {
        return Ok(());
    }

    let runs = cx.update(|_, cx| TaskRuns::global(cx))?;
    let is_taken = runs.update(cx, |runs, cx| {
        let is_taken = runs.is_starting(&root, id) || runs.run(&root, id).is_some();
        if !is_taken {
            runs.set_starting(&root, id, true, cx);
        }
        is_taken
    });
    ensure!(!is_taken, "An agent has this task already.");
    let started = start(source, windows, store, &git, &root, &task, agent, cx).await;
    runs.update(cx, |runs, cx| {
        runs.set_starting(&root, id, false, cx);
        if started.is_ok() && runs.is_queued(&root, id) {
            runs.change_queue(&root, |it| it.tasks.retain(|it| it.task != id), cx);
        }
    });
    started
}

fn require_trust(source: &Entity<Workspace>, cx: &mut AsyncWindowContext) -> Result<()> {
    let is_restricted = cx.update(|_, cx| {
        let worktrees = source.read(cx).project().read(cx).worktree_store();
        TrustedWorktrees::has_restricted_worktrees(&worktrees, cx)
    })?;
    ensure!(
        !is_restricted,
        "Trust this project before an agent works in it."
    );
    Ok(())
}

async fn start(
    source: &Entity<Workspace>,
    windows: &Entity<MultiWorkspace>,
    store: &Entity<TaskStore>,
    git: &Git,
    root: &Path,
    task: &Task,
    agent: AgentChoice,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let setting = cx.update(|_, cx| {
        let settings = ProjectSettings::get_global(cx);
        settings.git.worktree_directory.clone()
    })?;
    let folders = worktrees_directory_for_repo(&git.top, &setting, PathStyle::local())?;
    let name = branch_name(&task.id, &task.title);
    let checkout = git.check_out(&name, &folders).await?;
    let started = start_in(source, windows, store, root, task, &agent, &checkout, cx).await;
    if let Err(error) = started {
        // Nobody worked there yet.
        git.remove(&checkout.top, &checkout.branch).await.log_err();
        return Err(error);
    }
    Ok(())
}

async fn start_in(
    source: &Entity<Workspace>,
    windows: &Entity<MultiWorkspace>,
    store: &Entity<TaskStore>,
    root: &Path,
    task: &Task,
    agent: &AgentChoice,
    checkout: &Checkout,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let workspace = open_folder(source, windows, &checkout.folder, cx).await?;
    let run = Run {
        root: root.to_path_buf(),
        task: task.id.clone(),
        agent: agent.clone(),
        branch: checkout.branch.clone(),
        base_branch: checkout.base_branch.clone(),
        base: checkout.base.clone(),
        checkout: checkout.top.clone(),
        folder: checkout.folder.clone(),
        thread: None,
        state: RunState::Working,
        problem: None,
        summary: None,
        is_in_turn: true,
    };
    // The agent can save without asking only after Zee knows its folder.
    let runs = cx.update(|_, cx| TaskRuns::global(cx))?;
    runs.update(cx, |runs, cx| runs.add(run.clone(), cx));
    let prompt = prompt(
        task,
        &run,
        store.read_with(cx, |store, _| store.tasks_folder()),
    );
    if let Err(error) = start_conversation(&workspace, &run, task, prompt, cx) {
        runs.update(cx, |runs, cx| runs.remove(root, &task.id, cx));
        return Err(error);
    }
    let changed = store.update(cx, |store, cx| {
        let status = store.status_like("In Progress");
        store.change(
            &task.id,
            |it| {
                it.status = status.unwrap_or_else(|| it.status.clone());
                it.assignees = vec![agent.name.clone()];
                it.context.branch = Some(checkout.branch.clone());
            },
            cx,
        )
    });
    changed
        .await
        .context("The agent started, but the task did not change.")
}

/// The repository of the project. Offers to make one, and is None if the person does
/// not want that.
async fn repository(root: &Path, cx: &mut AsyncWindowContext) -> Result<Option<Git>> {
    let git = Git::of(root).await?;
    if let Some(git) = &git
        && git.head().await?.is_some()
    {
        return Ok(Some(git.clone()));
    }
    let answer = cx.update(|window, cx| {
        window.prompt(
            PromptLevel::Info,
            "This project is not under version control yet.",
            Some(
                "An agent works on a copy that git makes, so that you can review its work \
                 first. Zee can set up git here and commit all files of this folder. They stay \
                 on this computer.",
            ),
            &["Set Up Git", "Cancel"],
            cx,
        )
    })?;
    match answer.await {
        Ok(0) => Git::create(root).await.map(Some),
        _ => Ok(None),
    }
}

/// Files for a question, one on each line.
fn listed(files: &[String]) -> String {
    let mut listed = files.iter().take(LISTED_FILES).cloned().collect::<Vec<_>>();
    if files.len() > LISTED_FILES {
        listed.push(format!("and {} more", files.len() - LISTED_FILES));
    }
    listed.join("\n")
}

/// What a person decided about work that is not committed.
enum Uncommitted {
    None,
    /// With the state of the files, so that only newer work asks again.
    LeftOut(String),
    Cancelled,
}

/// Asks what should happen to work that is not committed, because the agent would not
/// have it.
async fn take_uncommitted(
    git: &Git,
    id: &str,
    tasks_folder: &str,
    root: &Path,
    cx: &mut AsyncWindowContext,
) -> Result<Uncommitted> {
    let files = git.uncommitted(tasks_folder).await?;
    if files.is_empty() {
        return Ok(Uncommitted::None);
    }
    let state = git.state_of(&files).await;
    let runs = cx.update(|_, cx| TaskRuns::global(cx))?;
    let is_known = runs.read_with(cx, |runs, _| {
        let left_out = runs.queue(root).and_then(|it| it.left_out.as_ref());
        left_out == Some(&state)
    });
    if is_known {
        return Ok(Uncommitted::LeftOut(state));
    }
    let detail = format!(
        "The agent gets a copy of what is committed, so it would not have your latest changes \
         in:\n\n{}",
        listed(&files)
    );
    let question = match files.len() {
        1 => "One file has changes that are not committed.".into(),
        count => format!("{count} files have changes that are not committed."),
    };
    let answers = ["Commit Them First", "Start Without Them", "Cancel"];
    let answer = cx.update(|window, cx| {
        window.prompt(PromptLevel::Info, &question, Some(&detail), &answers, cx)
    })?;
    match answer.await {
        Ok(0) => {
            git.commit(&format!("Work before {id}"), tasks_folder)
                .await?;
            Ok(Uncommitted::None)
        }
        Ok(1) => Ok(Uncommitted::LeftOut(state)),
        _ => Ok(Uncommitted::Cancelled),
    }
}

/// Opens a folder in the same window, behind what the person sees.
async fn open_folder(
    source: &Entity<Workspace>,
    windows: &Entity<MultiWorkspace>,
    folder: &Path,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<Workspace>> {
    let paths = PathList::new(&[folder]);
    let opened = windows.update_in(cx, |windows, window, cx| {
        let source = Some(source.downgrade());
        windows.find_or_create_local_workspace(paths, None, None, OpenMode::Add, source, window, cx)
    })?;
    let workspace = opened.await?;
    let panels = workspace.update(cx, |workspace, _| workspace.take_panels_task());
    if let Some(panels) = panels {
        panels.await?;
    }
    let scanned = workspace.update(cx, |workspace, cx| {
        workspace.project().read(cx).wait_for_initial_scan(cx)
    });
    scanned.await;
    cx.update(|window, cx| {
        let store = workspace.read(cx).project().read(cx).worktree_store();
        let trusted: HashSet<_> = store
            .read(cx)
            .visible_worktrees(cx)
            .map(|it| PathTrust::Worktree(it.read(cx).id()))
            .collect();
        // The person trusts the project that this is a copy of.
        if let Some(trust) = TrustedWorktrees::try_get_global(cx) {
            trust.update(cx, |trust, cx| trust.trust(&store, trusted, cx));
        }
        workspace.update(cx, |workspace, cx| {
            workspace.show_worktree_trust_security_modal(false, window, cx);
        });
    })?;
    Ok(workspace)
}

fn text_block(text: String) -> acp::ContentBlock {
    acp::ContentBlock::Text(acp::TextContent::new(text))
}

fn start_conversation(
    workspace: &Entity<Workspace>,
    run: &Run,
    task: &Task,
    prompt: String,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    cx.update(|window, cx| {
        let panel = workspace.read(cx).panel::<AgentPanel>(cx);
        let panel = panel.context("The Agent panel is not available.")?;
        let options = CreateThreadOptions {
            title: Some(format!("{} {}", task.id, task.title).into()),
            initial_content: Some(AgentInitialContent::ContentBlock {
                blocks: vec![text_block(prompt)],
                auto_submit: true,
            }),
            agent: Some(agent_of(run)),
            model: None,
            work_dirs: None,
        };
        let thread = panel.update(cx, |panel, cx| {
            panel.create_thread_with_options(options, AgentThreadSource::AgentPanel, window, cx)
        });
        TaskRuns::global(cx).update(cx, |runs, cx| {
            let thread = thread.to_key_string();
            runs.change(
                &run.root,
                &run.task,
                |it| {
                    it.thread = Some(thread);
                    it.state = RunState::Working;
                    it.problem = None;
                },
                cx,
            );
        });
        Watchers::watch(run, &panel, thread, None, window, cx)
    })?
}

fn agent_of(run: &Run) -> Agent {
    Agent::from(project::AgentId(run.agent.id.clone().into()))
}

fn thread_of(run: &Run) -> Option<ThreadId> {
    let thread = run.thread.clone()?;
    serde_json::from_value(serde_json::Value::String(thread)).log_err()
}

/// What the agent is told. It is short because the skills say the rest.
fn prompt(task: &Task, run: &Run, tasks_folder: String) -> String {
    let mut text = format!(
        "You work on the task {} of this project: {}\n",
        task.id, task.title
    );
    if !task.description.is_empty() {
        text += &format!("\n{}\n", task.description);
    }
    text += "\n";
    let context = &task.context;
    if !task.references.is_empty() {
        text += &format!("Files: {}\n", task.references.join(", "));
    }
    if let (Some(part), Some(design)) = (&context.part, &context.design) {
        text += &format!("Part: {part} in {design}\n");
    }
    if let (Some(requirement), Some(system)) = (&context.requirement, &context.system) {
        text += &format!("Requirement: {requirement} in {system}. Read it before you start.\n");
    }
    text += &format!(
        "\nHow to work:\n\
         - You have a folder of your own on the git branch {}. The person reviews your work \
         before any of it reaches their files, so save without asking.\n\
         - Use the tools of `zee` for designs and simulations. Begin with `overview`.\n\
         - Stay in this folder. Do not use git to change anything: Zee commits your work.\n\
         - Leave `{tasks_folder}` alone. It is an old copy of the tasks.\n\
         - When the task is done, call `finish_task` with a short summary. If you need the \
         person to decide something, ask and end your turn.\n",
        run.branch
    );
    text
}

fn workspace_of(
    windows: &Entity<MultiWorkspace>,
    folder: &Path,
    cx: &App,
) -> Option<Entity<Workspace>> {
    let paths = PathList::new(&[folder]);
    windows.read(cx).workspace_for_paths(&paths, None, cx)
}

/// The folder of a run in this window, opened again if it was closed.
async fn reopen(
    source: &Entity<Workspace>,
    windows: &Entity<MultiWorkspace>,
    run: &Run,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<Workspace>> {
    if let Some(workspace) = cx.update(|_, cx| workspace_of(windows, &run.folder, cx))? {
        return Ok(workspace);
    }
    ensure!(
        smol::fs::metadata(&run.folder).await.is_ok(),
        "The folder of this task is gone: {}",
        run.folder.display()
    );
    open_folder(source, windows, &run.folder, cx).await
}

/// Shows the conversation about a task, in the folder where the agent works.
async fn show(
    source: &Entity<Workspace>,
    windows: &Entity<MultiWorkspace>,
    run: &Run,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let workspace = reopen(source, windows, run, cx).await?;
    windows.update_in(cx, |windows, window, cx| {
        windows.activate(workspace.clone(), None, window, cx);
        workspace.update(cx, |workspace, cx| {
            let panel = workspace.focus_panel::<AgentPanel>(window, cx);
            if let (Some(panel), Some(thread)) = (panel, thread_of(run)) {
                load(&panel, run, thread, true, window, cx);
            }
        });
    })
}

fn load(
    panel: &Entity<AgentPanel>,
    run: &Run,
    thread: ThreadId,
    focus: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let source = AgentThreadSource::AgentPanel;
    panel.update(cx, |panel, cx| {
        panel.load_agent_thread(agent_of(run), thread, None, None, focus, source, window, cx);
    });
}

fn stop(windows: &Entity<MultiWorkspace>, run: &Run, cx: &mut AsyncWindowContext) -> Result<()> {
    cx.update(|_, cx| {
        let workspace = workspace_of(windows, &run.folder, cx);
        let panel = workspace.and_then(|it| it.read(cx).panel::<AgentPanel>(cx));
        let stopped = panel.zip(thread_of(run)).is_some_and(|(panel, thread)| {
            panel.update(cx, |panel, cx| panel.cancel_thread(&thread, cx))
        });
        // The end of the turn says the rest, if there is a turn.
        if !stopped {
            TaskRuns::global(cx).update(cx, |runs, cx| {
                let stop = |it: &mut Run| {
                    it.state = RunState::Stopped;
                    it.is_in_turn = false;
                };
                runs.change(&run.root, &run.task, stop, cx);
            });
        }
    })
}

/// Sends the agent back to work, in the same conversation if it still exists.
async fn go_on(
    source: &Entity<Workspace>,
    windows: &Entity<MultiWorkspace>,
    store: &Entity<TaskStore>,
    run: &Run,
    message: String,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let workspace = reopen(source, windows, run, cx).await?;
    let changed = store.update(cx, |store, cx| {
        let status = store.status_like("In Progress");
        let status = |it: &mut Task| it.status = status.unwrap_or_else(|| it.status.clone());
        store.change(&run.task, status, cx)
    });
    changed.await?;
    cx.update(|_, cx| {
        TaskRuns::global(cx).update(cx, |runs, cx| {
            // What the agent said before is not about what it does now.
            runs.change(&run.root, &run.task, |it| it.summary = None, cx);
        });
    })?;
    let thread = thread_of(run).filter(|thread| {
        let known = cx.update(|_, cx| {
            let store = agent_ui::thread_metadata_store::ThreadMetadataStore::try_global(cx);
            store.is_some_and(|it| it.read(cx).entry(*thread).is_some())
        });
        known.unwrap_or(false)
    });
    let Some(thread) = thread else {
        let (task, tasks_folder) = store.read_with(cx, |store, _| {
            let task = store.task(&run.task).context("This task is gone.")?;
            anyhow::Ok((task.task.clone(), store.tasks_folder()))
        })?;
        let mut prompt = prompt(&task, run, tasks_folder);
        prompt += "\nSomeone worked on this before you. Look at what is there first.\n";
        prompt += &format!("\n{message}\n");
        return start_conversation(&workspace, run, &task, prompt, cx);
    };
    let is_asking = cx.update(|window, cx| {
        let panel = workspace.read(cx).panel::<AgentPanel>(cx);
        let panel = panel.context("The Agent panel is not available.")?;
        let view = panel
            .read(cx)
            .conversation_view_for_id(&thread, cx)
            .cloned();
        if view.is_some_and(|it| it.read(cx).root_thread_is_waiting_for_input(cx)) {
            return Ok(true);
        }
        load(&panel, run, thread, false, window, cx);
        Watchers::watch(run, &panel, thread, Some(message), window, cx)?;
        anyhow::Ok(false)
    })??;
    if is_asking {
        // A message would take the question back.
        return show(source, windows, run, cx).await;
    }
    Ok(())
}

/// Throws the work on a task away, after saying what that is.
async fn discard(
    windows: &Entity<MultiWorkspace>,
    store: &Entity<TaskStore>,
    run: &Run,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let tasks_folder = store.read_with(cx, |store, _| store.tasks_folder());
    let files = match Git::of(&run.folder).await {
        Ok(Some(git)) => git.changed_since(&run.base, &tasks_folder).await?,
        // Someone removed the folder already.
        Ok(None) | Err(_) => Vec::new(),
    };
    if !files.is_empty() {
        let question = format!("Discard the work on {}?", run.task);
        let detail = format!(
            "The branch {} and its folder will be deleted. This cannot be undone. Changed or \
             new files:\n\n{}",
            run.branch,
            listed(&files)
        );
        let answers = ["Discard Work", "Cancel"];
        let answer = cx.update(|window, cx| {
            window.prompt(PromptLevel::Warning, &question, Some(&detail), &answers, cx)
        })?;
        if answer.await != Ok(0) {
            return Ok(());
        }
    }
    let git = Git::of(&run.root).await?;
    let git = git.context("The project is not under version control any more.")?;
    if !close(windows, run, cx).await? {
        return Ok(());
    }
    git.remove(&run.checkout, &run.branch).await?;
    forget(run, cx)?;
    let changed = store.update(cx, |store, cx| {
        let status = store.status_like("To Do");
        store.change(
            &run.task,
            |it| {
                it.status = status.unwrap_or_else(|| it.status.clone());
                it.assignees.retain(|it| *it != run.agent.name);
                it.context.branch = None;
            },
            cx,
        )
    });
    changed.await
}

/// Ends the conversation and closes the folder. False if the person kept it open.
async fn close(
    windows: &Entity<MultiWorkspace>,
    run: &Run,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    stop(windows, run, cx)?;
    cx.update(|_, cx| Watchers::forget(run, cx))?;
    let Some(workspace) = cx.update(|_, cx| workspace_of(windows, &run.folder, cx))? else {
        return Ok(true);
    };
    let closed = windows.update_in(cx, |windows, window, cx| {
        windows.remove([workspace], RemovalIntent::KeepProject, window, cx)
    })?;
    closed.await
}

fn forget(run: &Run, cx: &mut AsyncWindowContext) -> Result<()> {
    cx.update(|_, cx| {
        TaskRuns::global(cx).update(cx, |runs, cx| runs.remove(&run.root, &run.task, cx));
    })
}

/// The tasks of a project that is open in some window.
fn store_of(root: &Path, cx: &mut App) -> Option<Entity<TaskStore>> {
    let (_, workspace) = open_project(root, cx)?;
    let project = workspace.read(cx).project().clone();
    Some(TaskStore::for_project(&project, cx))
}

type TaskKey = (PathBuf, String);
