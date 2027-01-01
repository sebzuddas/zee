use std::{path::PathBuf, process::Command, time::Duration};

use acp_thread::StubAgentConnection;
use agent_client_protocol::v1::schema as acp_v1;
use agent_ui::{
    AgentPanel,
    test_support::{init_test, set_stub_agent_connection},
};
use collections::HashSet;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, px};
use project::{
    Project,
    trusted_worktrees::{self, PathTrust, TrustedWorktrees},
};
use project_tasks::{AgentChoice, Run, RunState, TaskAction, TaskAgents, TaskRuns, TaskStore};
use workspace::{MultiWorkspace, Workspace};

const ID: &str = "task-1";

struct TestAgents<'a> {
    _folder: tempfile::TempDir,
    root: PathBuf,
    windows: Entity<MultiWorkspace>,
    workspace: Entity<Workspace>,
    store: Entity<TaskStore>,
    connection: StubAgentConnection,
    cx: &'a mut VisualTestContext,
}

#[allow(clippy::disallowed_methods, reason = "tests may block")]
fn git(folder: &std::path::Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(arguments)
        .output()
        .unwrap();
    assert!(output.status.success(), "{arguments:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

async fn open(with_git: bool, cx: &mut TestAppContext) -> TestAgents<'_> {
    cx.executor().allow_parking();
    init_test(cx);
    let folder = tempfile::tempdir().unwrap();
    let base = folder.path().canonicalize().unwrap();
    let root = base.join("bracket");
    cx.update(|cx| {
        agent::ThreadStore::init_global(cx);
        agent_ui::thread_metadata_store::ThreadMetadataStore::init_global(cx);
        language_model::LanguageModelRegistry::test(cx);
        trusted_worktrees::init(Default::default(), cx);
        project_tasks::init(cx);
        crate::init(cx);
        cx.observe_new(|workspace: &mut Workspace, window, cx| {
            if let Some(window) = window {
                let panel = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
                workspace.add_panel(panel, window, cx);
            }
        })
        .detach();
    });
    std::fs::create_dir_all(root.join("backlog/tasks")).unwrap();
    std::fs::write(root.join("a.txt"), "one\n").unwrap();
    let task = |id: &str, title: &str, more: &str| {
        let description =
            "<!-- SECTION:DESCRIPTION:BEGIN -->\nIn PLA.\n<!-- SECTION:DESCRIPTION:END -->";
        let text = format!(
            "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\n{more}---\n\n## \
             Description\n\n{description}\n"
        );
        std::fs::write(root.join(format!("backlog/tasks/{id} - t.md")), text).unwrap();
    };
    task("task-1", "Print the bracket", "");
    task("task-2", "Paint it", "dependencies:\n  - task-1\n");
    if with_git {
        git(&root, &["init", "--quiet", "-b", "main"]);
        git(&root, &["config", "user.name", "Test"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["add", "--all"]);
        git(&root, &["commit", "--quiet", "-m", "Start"]);
    }
    let connection =
        set_stub_agent_connection(StubAgentConnection::new().with_supports_load_session(true));
    let file_system = fs::RealFs::new(None, cx.executor());
    cx.update(|cx| <dyn fs::Fs>::set_global(file_system.clone(), cx));
    let project = Project::test_with_worktree_trust(file_system, [root.as_path()], cx).await;
    let (windows, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    cx.simulate_resize(gpui::size(px(1400.), px(1000.)));
    let workspace = windows.read_with(cx, |windows, _| windows.workspace().clone());
    let store = cx.update(|_, cx| TaskStore::for_project(&project, cx));
    let mut test = TestAgents {
        _folder: folder,
        root,
        windows,
        workspace,
        store,
        connection,
        cx,
    };
    test.wait_until("the tasks are read", |test| {
        test.store
            .read_with(test.cx, |store, _| store.tasks().len() == 2)
    });
    test
}

impl TestAgents<'_> {
    fn trust(&mut self) {
        self.cx.update(|_, cx| {
            let project = self.workspace.read(cx).project().clone();
            let store = project.read(cx).worktree_store();
            let worktree = project.read(cx).visible_worktrees(cx).next().unwrap();
            let worktree = PathTrust::Worktree(worktree.read(cx).id());
            let trust = TrustedWorktrees::try_get_global(cx).unwrap();
            trust.update(cx, |trust, cx| {
                trust.trust(&store, HashSet::from_iter([worktree]), cx);
            });
        });
    }

    fn wait_until(&mut self, what: &str, is_reached: impl Fn(&mut Self) -> bool) {
        for _ in 0..400 {
            self.cx.run_until_parked();
            if is_reached(self) {
                return;
            }
            // Files and git are real, so the test clock cannot stand in.
            self.cx.executor().advance_clock(Duration::from_millis(100));
            std::thread::sleep(Duration::from_millis(20));
        }
        let run = self.run();
        let prompt = self.cx.pending_prompt();
        panic!("waited in vain until {what}: {run:#?} {prompt:?}");
    }

    fn act(&mut self, action: TaskAction, id: &str) -> gpui::Task<anyhow::Result<()>> {
        let id = id.to_owned();
        self.workspace.update_in(self.cx, |workspace, window, cx| {
            let agents = TaskAgents::get(cx).unwrap();
            (agents.act)(action, id, workspace, window, cx)
        })
    }

    fn give(&mut self, id: &str) -> gpui::Task<anyhow::Result<()>> {
        let agent = AgentChoice {
            id: "stub".into(),
            name: "Stub".into(),
        };
        self.act(TaskAction::Give(agent), id)
    }

    fn run(&mut self) -> Option<Run> {
        let root = self.root.clone();
        self.cx
            .update(|_, cx| TaskRuns::global(cx).read(cx).run(&root, ID).cloned())
    }

    fn wait_for_state(&mut self, state: RunState) -> Run {
        self.wait_until(&format!("the agent is {state:?}"), |test| {
            test.run().is_some_and(|it| it.state == state)
        });
        self.run().unwrap()
    }

    fn wait_for_prompt(&mut self, start: &str) -> String {
        self.wait_until(&format!("Zee asks {start}"), |test| {
            test.cx.has_pending_prompt()
        });
        let (question, detail) = self.cx.pending_prompt().unwrap();
        assert!(question.starts_with(start), "{question}");
        detail
    }

    fn status(&mut self) -> (String, Vec<String>, Option<String>) {
        self.store.read_with(self.cx, |store, _| {
            let task = &store.task(ID).unwrap().task;
            (
                task.status.clone(),
                task.assignees.clone(),
                task.context.branch.clone(),
            )
        })
    }

    /// The conversation, once its agent has started.
    fn thread(&mut self, run: &Run) -> Option<Entity<acp_thread::AcpThread>> {
        let thread = crate::thread_of(run).unwrap();
        self.cx.update(|_, cx| {
            let workspace = crate::workspace_of(&self.windows, &run.folder, cx).unwrap();
            let panel = workspace.read(cx).panel::<AgentPanel>(cx).unwrap();
            let view = panel
                .read(cx)
                .conversation_view_for_id(&thread, cx)
                .unwrap();
            let view = view.read(cx).root_thread_view()?;
            Some(view.read(cx).thread.clone())
        })
    }

    fn end_turn(&mut self, run: &Run, reason: acp_v1::StopReason) {
        let thread = self.thread(run).unwrap();
        let session = thread.read_with(self.cx, |thread, _| thread.session_id().clone());
        self.connection.end_turn(session, reason);
    }
}

#[gpui::test]
async fn test_an_agent_works_on_a_task_in_a_folder_of_its_own(cx: &mut TestAppContext) {
    let mut test = open(true, cx).await;
    test.trust();
    std::fs::write(test.root.join("a.txt"), "two\n").unwrap();

    let given = test.give(ID);
    let detail = test.wait_for_prompt("One file has changes");
    assert!(detail.ends_with("\n\na.txt"), "{detail}");
    test.cx.simulate_prompt_answer("Start Without Them");
    let run = test.wait_for_state(RunState::Working);
    given.await.unwrap();
    assert_eq!(run.branch, "task-1-print-the-bracket");
    assert_eq!(run.base_branch.as_deref(), Some("main"));
    let text = std::fs::read_to_string(run.folder.join("a.txt")).unwrap();
    assert_eq!(text, "one\n");
    let branch = Some(run.branch.clone());
    let expected = ("In Progress".to_owned(), vec!["Stub".to_owned()], branch);
    assert_eq!(test.status(), expected);
    // The person still sees their own folder.
    let shown = test
        .windows
        .read_with(test.cx, |it, _| it.workspace().clone());
    assert_eq!(shown, test.workspace);
    test.wait_until("the agent has the task", |test| {
        let Some(thread) = test.thread(&run) else {
            return false;
        };
        thread.read_with(test.cx, |thread, cx| {
            let text = thread.to_markdown(cx);
            text.contains("Print the bracket") && text.contains("In PLA.")
        })
    });

    // In the agent's folder, the tasks lead back to the project.
    let copy = test
        .cx
        .update(|_, cx| crate::workspace_of(&test.windows, &run.folder, cx))
        .unwrap();
    test.windows.update_in(test.cx, |windows, window, cx| {
        windows.activate(copy.clone(), None, window, cx);
    });
    copy.update_in(test.cx, |copy, window, cx| {
        project_tasks::TasksView::show(copy, window, cx);
    });
    test.cx.run_until_parked();
    assert!(test.cx.debug_bounds("tasks-copy-notice").is_some());
    let button = test.cx.debug_bounds("tasks-of-project").unwrap();
    test.cx
        .simulate_click(button.center(), gpui::Modifiers::default());
    test.wait_until("the project is shown again", |test| {
        let shown = test
            .windows
            .read_with(test.cx, |it, _| it.workspace().clone());
        shown == test.workspace && test.cx.debug_bounds("tasks-view").is_some()
    });

    // A second agent cannot take the same task, nor one that waits for it.
    let error = test.give(ID).await.unwrap_err().to_string();
    assert_eq!(error, "An agent has this task already.");
    let error = test.give("task-2").await.unwrap_err().to_string();
    assert_eq!(error, "task-1 has to be done first.");

    std::fs::write(run.folder.join("a.txt"), "by the agent\n").unwrap();
    std::fs::write(run.folder.join("backlog/other.md"), "not kept\n").unwrap();
    test.end_turn(&run, acp_v1::StopReason::EndTurn);
    test.wait_for_state(RunState::Waiting);
    let log = git(&run.folder, &["log", "--format=%s", "--name-only", "-1"]);
    assert_eq!(log, "task-1: Print the bracket\n\na.txt\n");

    // It goes on in the same conversation, and says that it is done.
    test.act(TaskAction::Continue, ID).await.unwrap();
    let again = test.wait_for_state(RunState::Working);
    assert_eq!(again.thread, run.thread);
    test.cx.update(|_, cx| {
        TaskRuns::global(cx).update(cx, |runs, cx| {
            let done = |it: &mut Run| it.summary = Some("Done.".into());
            runs.change(&run.root, ID, done, cx);
        });
    });
    test.end_turn(&run, acp_v1::StopReason::EndTurn);
    test.wait_for_state(RunState::Ready);
    test.wait_until("the task is in review", |test| {
        test.status().0 == "In Review"
    });

    let discarded = test.act(TaskAction::Discard, ID);
    let detail = test.wait_for_prompt("Discard the work on task-1?");
    assert!(detail.ends_with("\n\na.txt"), "{detail}");
    test.cx.simulate_prompt_answer("Cancel");
    discarded.await.unwrap();
    assert!(test.run().is_some() && run.folder.exists());

    let discarded = test.act(TaskAction::Discard, ID);
    test.wait_for_prompt("Discard");
    test.cx.simulate_prompt_answer("Discard Work");
    discarded.await.unwrap();
    assert_eq!(test.run(), None);
    assert!(!run.checkout.exists());
    assert_eq!(
        git(&test.root, &["branch", "--format=%(refname:short)"]),
        "main\n"
    );
    assert_eq!(test.status(), ("To Do".to_owned(), vec![], None));
    let text = std::fs::read_to_string(test.root.join("a.txt")).unwrap();
    assert_eq!(text, "two\n");
}

#[gpui::test]
async fn test_work_can_be_committed_before_an_agent_starts(cx: &mut TestAppContext) {
    let mut test = open(true, cx).await;
    let error = test.give(ID).await.unwrap_err().to_string();
    assert!(error.starts_with("Trust this project"), "{error}");
    test.trust();
    std::fs::write(test.root.join("a.txt"), "two\n").unwrap();

    let given = test.give(ID);
    test.wait_for_prompt("One file");
    test.cx.simulate_prompt_answer("Cancel");
    given.await.unwrap();
    assert_eq!(test.run(), None);
    assert_eq!(test.status().0, "To Do");

    let given = test.give(ID);
    test.wait_for_prompt("One file");
    test.cx.simulate_prompt_answer("Commit Them First");
    let run = test.wait_for_state(RunState::Working);
    given.await.unwrap();
    let text = std::fs::read_to_string(run.folder.join("a.txt")).unwrap();
    assert_eq!(text, "two\n");

    // Nothing was changed, so there is nothing to ask.
    test.act(TaskAction::Discard, ID).await.unwrap();
    assert!(!test.cx.has_pending_prompt());
    assert_eq!(test.run(), None);
    assert!(!run.checkout.exists());
}

#[gpui::test]
async fn test_a_queue_starts_the_next_task_when_there_is_room(cx: &mut TestAppContext) {
    let mut test = open(true, cx).await;
    test.trust();
    let stub = || AgentChoice {
        id: "stub".into(),
        name: "Stub".into(),
    };
    let add = |test: &mut TestAgents, title: &str| {
        let task = project_tasks::Task {
            title: title.into(),
            status: "To Do".into(),
            ..Default::default()
        };
        test.store.update(test.cx, |store, cx| store.add(task, cx))
    };
    for title in ["Three", "Four", "Five"] {
        add(&mut test, title).await.unwrap();
    }
    let ids = |test: &mut TestAgents| {
        let tasks = test.store.read_with(test.cx, |store, _| {
            let tasks = store.tasks().iter();
            tasks
                .map(|it| (it.task.title.clone(), it.task.id.clone()))
                .collect::<Vec<_>>()
        });
        move |title: &str| tasks.iter().find(|it| it.0 == title).unwrap().1.clone()
    };
    let id = ids(&mut test);
    std::fs::write(test.root.join("a.txt"), "two\n").unwrap();

    // Task 2 waits for task 1, so the others go first. Two work at once.
    let queued = test.act(TaskAction::Queue(stub()), "task-2");
    test.wait_for_prompt("One file");
    test.cx.simulate_prompt_answer("Start Without Them");
    queued.await.unwrap();
    for title in ["Three", "Four", "Five"] {
        test.act(TaskAction::Queue(stub()), &id(title))
            .await
            .unwrap();
    }
    let root = test.root.clone();
    let state = move |test: &mut TestAgents| {
        test.cx.update(|_, cx| {
            let runs = TaskRuns::global(cx).read(cx);
            let working: Vec<_> = runs.runs().iter().map(|it| it.task.clone()).collect();
            let queue = runs.queue(&root).cloned().unwrap_or_default();
            let queued: Vec<_> = queue.tasks.into_iter().map(|it| it.task).collect();
            (working, queued, queue.paused)
        })
    };
    let expected = (
        vec![id("Three"), id("Four")],
        vec!["task-2".to_owned(), id("Five")],
        None,
    );
    test.wait_until("two tasks work", |test| state(test) == expected);
    // The same work that is not committed does not ask again.
    assert!(!test.cx.has_pending_prompt());

    let run_of = |test: &mut TestAgents, id: &str| {
        let (root, id) = (test.root.clone(), id.to_owned());
        test.cx.update(|_, cx| {
            TaskRuns::global(cx)
                .read(cx)
                .run(&root, &id)
                .cloned()
                .unwrap()
        })
    };
    let first = run_of(&mut test, &id("Three"));
    test.wait_until("the first agent works", |test| {
        let thread = test.thread(&first);
        thread.is_some_and(|it| {
            it.read_with(test.cx, |it, _| {
                it.status() == acp_thread::ThreadStatus::Generating
            })
        })
    });
    test.end_turn(&first, acp_v1::StopReason::EndTurn);
    test.wait_until("the last one starts", |test| {
        let (working, queued, _) = state(test);
        working.len() == 3 && queued == ["task-2"]
    });

    // A failure pauses the queue, so that the next one does not fail too.
    let second = run_of(&mut test, &id("Four"));
    test.end_turn(&second, acp_v1::StopReason::Refusal);
    test.wait_until("the queue is paused", |test| {
        state(test)
            .2
            .is_some_and(|it| it.contains("The agent refused."))
    });
    let done = test.store.update(test.cx, |store, cx| {
        store.change(ID, |it| it.status = "Done".into(), cx)
    });
    done.await.unwrap();
    test.cx.run_until_parked();
    assert_eq!(state(&mut test).1, ["task-2"]);

    let root = test.root.clone();
    test.cx.update(|_, cx| {
        TaskRuns::global(cx).update(cx, |runs, cx| {
            runs.change_queue(&root, |it| it.paused = None, cx);
        });
    });
    test.wait_until("the blocked task starts", |test| {
        let (working, queued, _) = state(test);
        working.len() == 4 && queued.is_empty()
    });
}

#[gpui::test]
async fn test_a_project_without_git_gets_it_only_if_the_person_agrees(cx: &mut TestAppContext) {
    let mut test = open(false, cx).await;
    test.trust();
    let given = test.give(ID);
    test.wait_for_prompt("This project is not under version control yet.");
    test.cx.simulate_prompt_answer("Cancel");
    given.await.unwrap();
    assert!(!test.root.join(".git").exists());
    assert_eq!(test.run(), None);
}

#[gpui::test]
async fn test_a_person_stops_an_agent_and_keeps_its_work(cx: &mut TestAppContext) {
    let mut test = open(true, cx).await;
    test.trust();
    test.give(ID).await.unwrap();
    let run = test.wait_for_state(RunState::Working);
    test.wait_until("the agent works", |test| {
        let Some(thread) = test.thread(&run) else {
            return false;
        };
        thread.read_with(test.cx, |it, _| {
            it.status() == acp_thread::ThreadStatus::Generating
        })
    });
    std::fs::write(run.folder.join("b.txt"), "half\n").unwrap();
    test.act(TaskAction::Stop, ID).await.unwrap();
    let stopped = test.wait_for_state(RunState::Stopped);
    assert_eq!(stopped.problem, None);
    test.wait_until("the work is committed", |_| {
        git(&run.folder, &["log", "-1", "--format=%s"]).starts_with("task-1")
    });
    assert!(run.folder.join("b.txt").exists());

    test.act(TaskAction::Continue, ID).await.unwrap();
    test.wait_for_state(RunState::Working);
    test.end_turn(&run, acp_v1::StopReason::Refusal);
    let refused = test.wait_for_state(RunState::Stopped);
    assert_eq!(refused.problem.as_deref(), Some("The agent refused."));

    test.act(TaskAction::Show, ID).await.unwrap();
    let shown = test
        .windows
        .read_with(test.cx, |it, _| it.workspace().clone());
    assert_ne!(shown, test.workspace);
}
