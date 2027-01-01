//! Starts the next task of a queue when there is room for it.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use collections::{HashMap, HashSet};
use engineering_workbench::AgentRules;
use gpui::{App, AsyncApp, AsyncWindowContext, Entity, Global, Subscription};
use project_tasks::{AgentChoice, Queued, TaskRuns, TaskStore, open_project};
use settings::{Settings as _, SettingsStore};
use workspace::{MultiWorkspace, Workspace};

use crate::{Uncommitted, give, repository, require_trust, store_of, take_uncommitted};

#[derive(Default)]
struct Queues {
    /// Projects whose queue is looked at, because a question can take long.
    busy: HashSet<PathBuf>,
    /// A task that gets done can make room for one that waited for it.
    task_changes: HashMap<PathBuf, Subscription>,
}

impl Global for Queues {}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(Queues::default());
    cx.observe(&TaskRuns::global(cx), |_, cx| start_next(cx))
        .detach();
    cx.observe_global::<SettingsStore>(start_next).detach();
}

fn start_next(cx: &mut App) {
    let runs = TaskRuns::global(cx).read(cx);
    let waiting = runs.queues().filter(|(_, queue)| queue.paused.is_none());
    let waiting: Vec<_> = waiting.map(|(root, _)| root.clone()).collect();
    let queues = cx.global_mut::<Queues>();
    queues.task_changes.retain(|root, _| waiting.contains(root));
    for root in waiting {
        if !cx.global_mut::<Queues>().busy.insert(root.clone()) {
            continue;
        }
        // The window of the project can be in use now.
        cx.spawn(async move |cx| {
            let worked = work_through(&root, cx).await;
            cx.update(|cx| {
                cx.global_mut::<Queues>().busy.remove(&root);
                if let Err(error) = worked {
                    TaskRuns::global(cx).update(cx, |runs, cx| {
                        runs.pause(&root, format!("{error:#}"), cx);
                    });
                }
            });
        })
        .detach();
    }
}

/// The first task in the queue that can start now.
fn next(root: &Path, store: &Entity<TaskStore>, cx: &App) -> Option<Queued> {
    let runs = TaskRuns::global(cx).read(cx);
    let queue = runs.queue(root).filter(|it| it.paused.is_none())?;
    if runs.working() >= AgentRules::get_global(cx).parallel_tasks() {
        return None;
    }
    let store = store.read(cx);
    let mut tasks = queue.tasks.iter();
    let next = tasks.find(|queued| {
        let task = store.task(&queued.task).map(|it| &it.task);
        task.is_some_and(|it| store.blockers(it).is_empty())
            && runs.run(root, &queued.task).is_none()
            && !runs.is_starting(root, &queued.task)
    });
    next.cloned()
}

async fn work_through(root: &Path, cx: &mut AsyncApp) -> Result<()> {
    loop {
        // A project that is closed goes on when it is opened again.
        let Some(store) = cx.update(|cx| store_of(root, cx)) else {
            return Ok(());
        };
        cx.update(|cx| {
            if !cx.global::<Queues>().task_changes.contains_key(root) {
                let changes = cx.observe(&store, |_, cx| start_next(cx));
                let queues = cx.global_mut::<Queues>();
                queues.task_changes.insert(root.to_path_buf(), changes);
            }
        });
        let Some(queued) = cx.update(|cx| next(root, &store, cx)) else {
            return Ok(());
        };
        let place = cx.update(|cx| open_project(root, cx));
        let (window, workspace) = place.context("The project was closed.")?;
        let Queued { task, agent } = queued;
        let started = window.update(cx, |_, window, cx| {
            let windows = window.root::<MultiWorkspace>().flatten();
            let task = task.clone();
            window.spawn(cx, async move |cx| {
                let windows = windows.context("This window has no workspaces.")?;
                give(&workspace, &windows, &store, &task, agent, cx).await
            })
        })?;
        started
            .await
            .with_context(|| format!("{task} did not start"))?;
        let has_started = cx.update(|cx| {
            let runs = TaskRuns::global(cx).read(cx);
            runs.run(root, &task).is_some()
        });
        if !has_started {
            bail!("You did not want {task} to start.");
        }
    }
}

/// Puts a task at the end of the queue. What only the person can answer is asked now,
/// while they are there.
pub(crate) async fn add(
    source: &Entity<Workspace>,
    store: &Entity<TaskStore>,
    id: String,
    agent: AgentChoice,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let (root, tasks_folder) = store.read_with(cx, |store, _| {
        let task = &store.task(&id).context("This task is gone.")?.task;
        ensure!(
            task.context.proposed_by.is_none(),
            "Accept the task before an agent works on it."
        );
        anyhow::Ok((store.root().to_path_buf(), store.tasks_folder()))
    })?;
    require_trust(source, cx)?;
    let Some(git) = repository(&root, cx).await? else {
        return Ok(());
    };
    let left_out = match take_uncommitted(&git, &id, &tasks_folder, &root, cx).await? {
        Uncommitted::None => None,
        Uncommitted::LeftOut(state) => Some(state),
        Uncommitted::Cancelled => return Ok(()),
    };
    cx.update(|_, cx| {
        TaskRuns::global(cx).update(cx, |runs, cx| {
            runs.change_queue(
                &root,
                |queue| {
                    queue.left_out = left_out;
                    queue.tasks.retain(|it| it.task != id);
                    queue.tasks.push(Queued { task: id, agent });
                },
                cx,
            );
        });
    })
}
