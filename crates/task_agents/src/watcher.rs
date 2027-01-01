//! Follows the conversations of agents that work on tasks, commits what they did at the
//! end of each turn, and keeps the cards up to date.

use acp_thread::{AcpThread, AcpThreadEvent, ThreadStatus};
use agent_client_protocol::v2::schema as acp;
use agent_ui::{AgentPanel, ConversationView, ThreadId};
use anyhow::{Context as _, Result};
use collections::HashMap;
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Context, Entity, Global, Subscription,
    Task as Job, WeakEntity, Window,
};
use project_tasks::{Run, RunState, TaskRuns};
use util::ResultExt as _;

use crate::{TaskKey, accept, git_work::Git, store_of, text_block};

#[derive(Default)]
pub(crate) struct Watchers(HashMap<TaskKey, Entity<Watcher>>);

impl Global for Watchers {}

impl Watchers {
    pub fn init(cx: &mut App) {
        cx.set_global(Self::default());
    }

    /// Follows a conversation from now on. `message` is sent as soon as it is ready.
    pub fn watch(
        run: &Run,
        panel: &Entity<AgentPanel>,
        thread: ThreadId,
        message: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<()> {
        let view = panel.read(cx).conversation_view_for_id(&thread, cx);
        let view = view.context("The conversation did not open.")?.clone();
        let key = (run.root.clone(), run.task.clone());
        let window = window.window_handle();
        let watcher = cx.new(|cx| Watcher {
            key: key.clone(),
            window,
            message,
            thread: None,
            _commit: Job::ready(()),
            _view_changes: cx.observe(&view, |this: &mut Watcher, view, cx| this.look(&view, cx)),
            _view: view.downgrade(),
        });
        watcher.update(cx, |watcher, cx| watcher.look(&view, cx));
        cx.global_mut::<Self>().0.insert(key, watcher);
        Ok(())
    }

    pub fn forget(run: &Run, cx: &mut App) {
        let key = (run.root.clone(), run.task.clone());
        cx.global_mut::<Self>().0.remove(&key);
    }
}

struct Watcher {
    key: TaskKey,
    window: AnyWindowHandle,
    /// Waits for the conversation to open.
    message: Option<String>,
    thread: Option<(WeakEntity<AcpThread>, [Subscription; 2])>,
    _commit: Job<()>,
    _view_changes: Subscription,
    _view: WeakEntity<ConversationView>,
}

impl Watcher {
    fn set(&self, change: impl FnOnce(&mut Run), cx: &mut Context<Self>) {
        let (root, task) = self.key.clone();
        TaskRuns::global(cx).update(cx, |runs, cx| runs.change(&root, &task, change, cx));
    }

    fn look(&mut self, view: &Entity<ConversationView>, cx: &mut Context<Self>) {
        let problem = view.read(cx).connection_problem();
        if let Some(problem) = problem {
            self.set(
                |it| {
                    it.state = RunState::Stopped;
                    it.problem = Some(problem.clone().into());
                    it.is_in_turn = false;
                },
                cx,
            );
            let (root, task) = &self.key;
            TaskRuns::global(cx).update(cx, |runs, cx| {
                runs.pause(root, format!("{task} stopped: {problem}"), cx);
            });
            return;
        }
        let Some(thread_view) = view.read(cx).root_thread_view() else {
            return;
        };
        let thread = thread_view.read(cx).thread.clone();
        let is_known = self
            .thread
            .as_ref()
            .is_some_and(|(known, _)| *known == thread);
        if !is_known {
            let changes = cx.observe(&thread, {
                let view = view.downgrade();
                move |this, _, cx| {
                    if let Some(view) = view.upgrade() {
                        this.look(&view, cx);
                    }
                }
            });
            let events = cx.subscribe(&thread, {
                let view = view.downgrade();
                move |this, _, event, cx| {
                    this.hear(event, cx);
                    // What waits for an answer is known only after all heard of it.
                    let (this, view) = (cx.weak_entity(), view.clone());
                    cx.defer(move |cx| {
                        if let (Some(this), Some(view)) = (this.upgrade(), view.upgrade()) {
                            this.update(cx, |this, cx| this.look(&view, cx));
                        }
                    });
                }
            });
            self.thread = Some((thread.downgrade(), [changes, events]));
        }
        if let Some(message) = self.message.take() {
            let window = self.window;
            cx.defer(move |cx| {
                let sent = window.update(cx, |_, window, cx| {
                    thread_view.update(cx, |view, cx| {
                        let content = (vec![text_block(message)], Vec::new());
                        view.send_content(Job::ready(Ok(Some(content))), false, window, cx);
                    });
                });
                sent.log_err();
            });
            return;
        }
        if thread.read(cx).status() == ThreadStatus::Generating {
            let is_waiting = view.read(cx).root_thread_is_waiting_for_input(cx);
            self.set(
                |it| {
                    it.problem = None;
                    it.is_in_turn = true;
                    it.state = match is_waiting {
                        true => RunState::Waiting,
                        false => RunState::Working,
                    };
                },
                cx,
            );
        }
    }

    fn hear(&mut self, event: &AcpThreadEvent, cx: &mut Context<Self>) {
        let problem = match event {
            AcpThreadEvent::Stopped { stop_reason, .. } => match stop_reason {
                None | Some(acp::StopReason::EndTurn) => None,
                Some(acp::StopReason::Cancelled) => Some(String::new()),
                Some(acp::StopReason::MaxTokens) => Some("The answer got too long.".into()),
                Some(acp::StopReason::Refusal) => Some("The agent refused.".into()),
                Some(_) => Some("The agent stopped before it was done.".into()),
            },
            AcpThreadEvent::Refusal => Some("The agent refused.".into()),
            AcpThreadEvent::Error => {
                Some("The agent had a problem. Its conversation says more.".into())
            }
            AcpThreadEvent::ConnectionLost => Some("The agent is gone.".into()),
            AcpThreadEvent::LoadError(error) => Some(error.to_string()),
            _ => return,
        };
        let key = self.key.clone();
        self._commit = cx.spawn(async move |_, cx| {
            end_turn(key, problem, cx).await.log_err();
        });
    }
}

/// Keeps what an agent did, and says how the task is now. `problem` is empty if the
/// person stopped the agent.
async fn end_turn(
    (root, task): TaskKey,
    mut problem: Option<String>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let (run, store) = cx.update(|cx| {
        let run = TaskRuns::global(cx).read(cx).run(&root, &task).cloned();
        (run, store_of(&root, cx))
    });
    let Some(run) = run else {
        return Ok(());
    };
    let (tasks_folder, title) = match &store {
        Some(store) => store.read_with(cx, |store, _| {
            let title = store.task(&task).map(|it| it.task.title.clone());
            (store.tasks_folder(), title.unwrap_or_default())
        }),
        None => ("backlog".into(), String::new()),
    };
    let message = format!("{task}: {title}");
    let committed = async {
        let git = Git::of(&run.folder).await?;
        let git = git.context("The folder of this task is gone.")?;
        git.commit_for_agent(&message, &tasks_folder).await
    };
    if let Err(error) = committed.await {
        problem = Some(format!("The work is not committed. {error:#}"));
    }
    let is_ready = problem.is_none() && run.summary.is_some();
    cx.update(|cx| {
        TaskRuns::global(cx).update(cx, |runs, cx| {
            runs.change(
                &root,
                &task,
                |it| {
                    it.state = match &problem {
                        Some(_) => RunState::Stopped,
                        None if is_ready => RunState::Ready,
                        None => RunState::Waiting,
                    };
                    it.problem = problem.clone().filter(|it| !it.is_empty());
                    it.is_in_turn = false;
                },
                cx,
            );
            // The next task could fail in the same way, such as at the limit of a plan.
            if let Some(problem) = problem.filter(|it| !it.is_empty()) {
                runs.pause(&root, format!("{task} stopped: {problem}"), cx);
            }
        });
    });
    if let Some(store) = store.filter(|_| is_ready) {
        let changed = store.update(cx, |store, cx| {
            let status = store.status_like("In Review");
            store.change(
                &task,
                |it| it.status = status.unwrap_or_else(|| it.status.clone()),
                cx,
            )
        });
        changed.await?;
        cx.update(|cx| accept::by_itself(&root, &task, cx));
    }
    Ok(())
}
