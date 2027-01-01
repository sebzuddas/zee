use std::{path::PathBuf, time::Duration};

use collections::HashSet;
use engineering_engine::simulator::SYSTEMS;
use engineering_workbench::{TaskTarget, Undo, open_in_background};
use gpui::{
    Entity, Focusable as _, Modifiers, MouseButton, Pixels, Point, TestAppContext,
    VisualTestContext, px,
};
use project::{
    Project,
    trusted_worktrees::{self, PathTrust, TrustedWorktrees},
};
use serde_json::{Value, json};
use workspace::{MultiWorkspace, Workspace};

use crate::{
    AgentChoice, Queued, TaskRuns,
    list::Row,
    task_file::{self, Task},
    task_form,
    task_store::TaskStore,
    tasks_view::{Group, Page, TasksView},
};

const CODE: &str = "fn main() {\n    // TODO: handle a missing sensor\n    let text = \"TODO: not a comment\";\n}\n";

struct TestTasks<'a> {
    folder: tempfile::TempDir,
    root: PathBuf,
    project: Entity<Project>,
    workspace: Entity<Workspace>,
    view: Entity<TasksView>,
    store: Entity<TaskStore>,
    cx: &'a mut VisualTestContext,
}

async fn open<'a>(files: &[(&str, &str)], cx: &'a mut TestAppContext) -> TestTasks<'a> {
    cx.executor().allow_parking();
    cx.update(|cx| {
        let settings_store = settings::SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        trusted_worktrees::init(Default::default(), cx);
        systems_workbench::init(cx);
        crate::init(cx);
    });
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    for (file, text) in files {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let file_system = fs::RealFs::new(None, cx.executor());
    let project = Project::test_with_worktree_trust(file_system, [root.as_path()], cx).await;
    cx.update(|cx| {
        let languages = project.read(cx).languages().clone();
        languages.add(language::rust_lang());
        let store = project.read(cx).worktree_store();
        let worktree = project.read(cx).visible_worktrees(cx).next().unwrap();
        let worktree = PathTrust::Worktree(worktree.read(cx).id());
        let trust = TrustedWorktrees::try_get_global(cx).unwrap();
        trust.update(cx, |trust, cx| {
            trust.trust(&store, HashSet::from_iter([worktree]), cx);
        });
    });
    let (windows, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    cx.simulate_resize(gpui::size(px(1400.), px(1000.)));
    let workspace = windows.read_with(cx, |windows, _| windows.workspace().clone());
    let view = workspace.update_in(cx, |workspace, window, cx| {
        TasksView::show(workspace, window, cx)
    });
    let store = view.read_with(cx, |view, _| view.store.clone());
    TestTasks {
        folder,
        root,
        project,
        workspace,
        view,
        store,
        cx,
    }
}

impl TestTasks<'_> {
    fn wait_until(&mut self, what: &str, is_reached: impl Fn(&TasksView, &gpui::App) -> bool) {
        for _ in 0..400 {
            self.cx.run_until_parked();
            if self.view.read_with(self.cx, &is_reached) {
                return;
            }
            // Files and the engine are real, so the test clock cannot stand in.
            self.cx.executor().advance_clock(Duration::from_millis(100));
            std::thread::sleep(Duration::from_millis(20));
        }
        self.view.read_with(self.cx, |view, cx| {
            let store = view.store.read(cx);
            let tasks: Vec<_> = store.tasks().iter().map(|it| &it.task).collect();
            let problems = store.problems();
            let error = &view.systems_error;
            let work: Vec<_> = view.systems.iter().map(|it| &it.work).collect();
            panic!("waited in vain until {what}: {tasks:#?} {problems:?} {error:?} {work:#?}");
        });
    }

    fn wait_for_tasks(&mut self, titles: &[&str]) {
        self.wait_until(&format!("the tasks are {titles:?}"), |view, cx| {
            let tasks = view.store.read(cx).tasks().iter();
            tasks
                .map(|it| it.task.title.as_str())
                .eq(titles.iter().copied())
        });
    }

    fn task(&mut self, id: &str) -> Task {
        self.store
            .read_with(self.cx, |store, _| store.task(id).unwrap().task.clone())
    }

    fn change(&mut self, id: &str, change: impl FnOnce(&mut Task)) {
        self.view
            .update(self.cx, |view, cx| view.change(id, change, cx));
        self.cx.run_until_parked();
    }

    fn text(&mut self, id: &str) -> String {
        let path = self
            .store
            .read_with(self.cx, |store, _| store.task(id).unwrap().path.clone());
        std::fs::read_to_string(path).unwrap()
    }

    fn center(&mut self, name: &'static str) -> Point<Pixels> {
        self.cx.run_until_parked();
        let bounds = self.cx.debug_bounds(name);
        bounds.unwrap_or_else(|| panic!("no {name}")).center()
    }

    fn click(&mut self, name: &'static str) {
        let center = self.center(name);
        self.cx.simulate_click(center, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn write(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.dispatch_action(menu::Confirm);
        self.cx.run_until_parked();
    }

    fn drag(&mut self, from: &'static str, to: &'static str) {
        let (from, to) = (self.center(from), self.center(to));
        let none = Modifiers::default();
        self.cx.simulate_mouse_move(from, None, none);
        self.cx.simulate_mouse_down(from, MouseButton::Left, none);
        for at in [from + gpui::point(px(10.), px(10.)), to] {
            self.cx.simulate_mouse_move(at, MouseButton::Left, none);
        }
        self.cx.simulate_mouse_up(to, MouseButton::Left, none);
        self.cx.run_until_parked();
    }

    fn undo(&mut self) {
        let focus = self
            .view
            .read_with(self.cx, |view, cx| view.focus_handle(cx));
        self.cx.update(|window, cx| window.focus(&focus, cx));
        self.cx.run_until_parked();
        self.cx.dispatch_action(Undo);
        self.cx.run_until_parked();
    }

    fn show(&mut self, page: Page, group: Group) {
        self.view.update(self.cx, |view, cx| {
            view.page = page;
            view.group = group;
            cx.notify();
        });
        self.cx.run_until_parked();
    }

    fn groups(&mut self) -> Vec<(String, usize)> {
        self.view.read_with(self.cx, |view, cx| {
            let rows = view.rows(cx).into_iter();
            let groups = rows.filter_map(|row| match row {
                Row::Group { title, count, .. } => Some((title.to_string(), count)),
                _ => None,
            });
            groups.collect()
        })
    }

    async fn system(&mut self) -> Entity<engineering_engine::EngineSession> {
        let file = self.root.join("case.sysml");
        let path = self.project.read_with(self.cx, |project, cx| {
            project.project_path_for_absolute_path(&file, cx).unwrap()
        });
        let project = self.project.clone();
        let opened = self
            .cx
            .spawn(async move |mut cx| open_in_background(&project, path, &mut cx).await);
        opened.await.unwrap()
    }

    async fn tell_system(&mut self, commands: &[(&'static str, Value)]) {
        let session = self.system().await;
        for (command, arguments) in commands {
            let done = session.update(self.cx, |session, cx| {
                session.run(command, arguments.clone(), cx)
            });
            done.await.unwrap();
        }
    }
}

fn has_engine() -> bool {
    let has = std::env::var_os("ZEE_SYSTEMS").is_some();
    if !has {
        eprintln!("skipped: ZEE_SYSTEMS is not set");
    }
    has
}

#[gpui::test]
async fn test_tasks_are_added_on_the_list_and_the_board(cx: &mut TestAppContext) {
    let mut tasks = open(&[("case.txt", "")], cx).await;
    tasks.wait_until("the folder is read", |view, cx| {
        view.store.read(cx).are_comments_read()
    });
    assert!(
        !tasks.root.join("backlog").exists(),
        "looking at tasks makes no files"
    );

    tasks.click("add-task");
    tasks.write("Print the case");
    tasks.wait_for_tasks(&["Print the case"]);
    // Enter goes on with the next one.
    tasks.write("Order the screws");
    tasks.wait_for_tasks(&["Print the case", "Order the screws"]);
    tasks.cx.dispatch_action(menu::Cancel);
    assert_eq!(tasks.task("TASK-1").status, "To Do");
    let file = tasks.root.join("backlog/tasks/task-1 - Print-the-case.md");
    assert!(file.exists(), "the name is the one Backlog.md gives");

    tasks.click("add-to-In Progress");
    tasks.write("Measure the board");
    tasks.wait_for_tasks(&["Print the case", "Order the screws", "Measure the board"]);
    assert_eq!(tasks.task("TASK-3").status, "In Progress");

    tasks.click("tasks-board");
    tasks.click("add-to-In Review");
    tasks.write("Check the lid");
    tasks.cx.dispatch_action(menu::Cancel);
    tasks.wait_until("the card is there", |view, cx| {
        view.store.read(cx).tasks().len() == 4
    });
    assert_eq!(tasks.task("TASK-4").status, "In Review");
    tasks.drag("card-TASK-1", "column-Done");
    tasks.wait_until("the card moved", |view, cx| {
        let store = view.store.read(cx);
        store
            .task("TASK-1")
            .is_some_and(|it| it.task.status == "Done")
    });
    tasks.undo();
    tasks.wait_until("the card is back", |view, cx| {
        let store = view.store.read(cx);
        store
            .task("TASK-1")
            .is_some_and(|it| it.task.status == "To Do")
    });
    drop(tasks.folder);
}

#[gpui::test]
async fn test_details_change_one_field_at_a_time(cx: &mut TestAppContext) {
    let mut tasks = open(&[("case.txt", "")], cx).await;
    tasks.click("add-task");
    tasks.write("Print the case");
    tasks.wait_for_tasks(&["Print the case"]);
    tasks.write("Order the screws");
    tasks.wait_for_tasks(&["Print the case", "Order the screws"]);
    tasks.cx.dispatch_action(menu::Cancel);
    tasks.click("task-TASK-2");
    tasks.change("TASK-2", |it| it.due_date = Some("2027-02-26".into()));
    tasks.wait_until("there is a date", |view, cx| {
        let store = view.store.read(cx);
        store.task("TASK-2").unwrap().task.due_date.is_some()
    });
    tasks.click("task-due-date");
    tasks.click("later-month");
    tasks.click("day-2027-03-15");
    tasks.wait_until("the date is kept", |view, cx| {
        let store = view.store.read(cx);
        store
            .task("TASK-2")
            .is_some_and(|it| it.task.due_date.as_deref() == Some("2027-03-15"))
    });
    tasks.click("task-due-date");
    tasks.cx.simulate_keystrokes("down left");
    tasks.cx.dispatch_action(menu::Confirm);
    tasks.wait_until("the arrows moved the day", |view, cx| {
        let store = view.store.read(cx);
        let date = &store.task("TASK-2").unwrap().task.due_date;
        date.as_deref() == Some("2027-03-21")
    });
    tasks.click("task-due-date");
    tasks.click("no-date");
    tasks.wait_until("the date is gone", |view, cx| {
        let store = view.store.read(cx);
        store.task("TASK-2").unwrap().task.due_date.is_none()
    });
    tasks.click("field-Title");
    tasks.write("Order eight screws");
    tasks.wait_for_tasks(&["Print the case", "Order eight screws"]);
    assert!(
        !tasks
            .root
            .join("backlog/tasks/task-2 - Order-the-screws.md")
            .exists()
    );

    tasks.change("TASK-2", |it| it.dependencies = vec!["TASK-1".into()]);
    tasks.wait_until("it waits", |view, cx| {
        let store = view.store.read(cx);
        let task = store.task("TASK-2").unwrap();
        store.blockers(&task.task).len() == 1
    });
    tasks.change("TASK-1", |it| it.dependencies = vec!["TASK-2".into()]);
    assert_eq!(tasks.task("TASK-1").dependencies, Vec::<String>::new());
    tasks.center("task-message-0");
    drop(tasks.folder);
}

#[gpui::test]
async fn test_changes_from_elsewhere_are_kept(cx: &mut TestAppContext) {
    let mut tasks = open(&[("case.txt", "")], cx).await;
    tasks.click("add-task");
    tasks.write("Print the case");
    tasks.wait_for_tasks(&["Print the case"]);
    tasks.cx.dispatch_action(menu::Cancel);
    let path = tasks.root.join("backlog/tasks/task-1 - Print-the-case.md");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("To Do", "In Progress") + "\nA note.\n").unwrap();
    // Zee may not have seen it yet.
    tasks.change("TASK-1", |it| it.assignees = vec!["sam".into()]);
    tasks.wait_until("both changes are there", |view, cx| {
        let store = view.store.read(cx);
        let task = &store.task("TASK-1").unwrap().task;
        task.status == "In Progress" && task.assignees == ["sam"]
    });
    assert!(tasks.text("TASK-1").contains("A note."));

    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("In Progress", "Done")).unwrap();
    tasks.wait_until("the change shows by itself", |view, cx| {
        view.store.read(cx).task("TASK-1").unwrap().task.status == "Done"
    });
    // Undoing would also take back what the other program did.
    tasks.undo();
    assert_eq!(
        task_file::parse(&tasks.text("TASK-1")).unwrap().status,
        "Done"
    );
    tasks.center("task-message-0");
    drop(tasks.folder);
}

#[gpui::test]
async fn test_the_person_decides_about_proposals_and_the_queue(cx: &mut TestAppContext) {
    let proposed = "---\nid: TASK-1\ntitle: One\nstatus: To Do\nzee:\n  proposed_by: Codex\n---\n";
    let other = "---\nid: TASK-2\ntitle: Two\nstatus: To Do\n---\n";
    let files = [
        ("backlog/tasks/task-1 - One.md", proposed),
        ("backlog/tasks/task-2 - Two.md", other),
    ];
    let mut test = open(&files, cx).await;
    test.wait_for_tasks(&["One", "Two"]);
    let root = test.root.clone();
    let choices = |test: &mut TestTasks, id: &str| {
        test.view.update(test.cx, |view, cx| {
            let task = view.store.read(cx).task(id).unwrap().task.clone();
            let choices = view.agent_choices(&task, cx).into_iter().flatten();
            choices.collect::<Vec<_>>()
        })
    };
    // Without agents there is nothing to give a task to, and a proposal still asks.
    assert!(choices(&mut test, "TASK-2").is_empty());
    let accept = choices(&mut test, "TASK-1").remove(0);
    test.cx.update(|window, cx| accept.choose(window, cx));
    test.wait_until("the task is accepted", |view, cx| {
        let task = &view.store.read(cx).task("TASK-1").unwrap().task;
        task.context.proposed_by.is_none()
    });
    let text = std::fs::read_to_string(test.root.join(files[0].0)).unwrap();
    assert!(!text.contains("proposed_by"), "{text}");

    let agent = || AgentChoice {
        id: "stub".into(),
        name: "Stub".into(),
    };
    let queue = |test: &mut TestTasks| {
        let root = root.clone();
        test.cx.update(|_, cx| {
            let queue = TaskRuns::global(cx).read(cx).queue(&root).cloned();
            let queue = queue.unwrap_or_default();
            let tasks: Vec<_> = queue.tasks.into_iter().map(|it| it.task).collect();
            (tasks, queue.paused.is_some())
        })
    };
    test.cx.update(|_, cx| {
        TaskRuns::global(cx).update(cx, |runs, cx| {
            runs.change_queue(
                &root,
                |queue| {
                    queue.tasks = ["TASK-1", "TASK-2"]
                        .map(|task| Queued {
                            task: task.into(),
                            agent: agent(),
                        })
                        .into();
                },
                cx,
            );
        });
    });
    test.cx.run_until_parked();
    test.click("queue-later-TASK-1");
    assert_eq!(
        queue(&mut test),
        (vec!["TASK-2".into(), "TASK-1".into()], false)
    );
    test.click("pause-queue");
    assert!(queue(&mut test).1);
    test.click("pause-queue");
    assert!(!queue(&mut test).1);
    test.click("empty-queue");
    assert!(queue(&mut test).0.is_empty());
    assert!(test.cx.debug_bounds("task-queue").is_none());
}

#[gpui::test]
async fn test_comments_in_code_become_tasks(cx: &mut TestAppContext) {
    let files = [("src/control.rs", CODE), ("node_modules/other.rs", CODE)];
    let mut tasks = open(&files, cx).await;
    tasks.wait_until("the comment is found", |view, cx| {
        view.store.read(cx).open_comments().count() == 1
    });
    let last = tasks.groups().pop().unwrap();
    assert_eq!(last, ("TODO and FIXME in Code".into(), 1));
    tasks.click("group-comments");
    let comment = tasks.view.read_with(tasks.cx, |view, cx| {
        view.store.read(cx).open_comments().next().unwrap().clone()
    });
    assert_eq!(
        (comment.row, &*comment.title()),
        (1, "handle a missing sensor")
    );
    tasks
        .view
        .update(tasks.cx, |view, cx| view.make_task(comment, cx));
    tasks.wait_for_tasks(&["handle a missing sensor"]);
    let path = tasks.root.join("src/control.rs");
    let code = std::fs::read_to_string(&path).unwrap();
    assert!(
        code.contains("// TODO(TASK-1): handle a missing sensor"),
        "{code}"
    );
    assert!(code.contains("\"TODO: not a comment\""));
    tasks.wait_until("the task knows its comment", |view, cx| {
        let store = view.store.read(cx);
        store.comment_of("TASK-1").is_some() && store.open_comments().count() == 0
    });
    std::fs::write(&path, "fn main() {}\n").unwrap();
    tasks.wait_until("the comment is gone, and the task is not", |view, cx| {
        let store = view.store.read(cx);
        store.comment_of("TASK-1").is_none() && store.task("TASK-1").is_some()
    });
    drop(tasks.folder);
}

#[gpui::test]
async fn test_the_work_breakdown_has_tasks(cx: &mut TestAppContext) {
    if !has_engine() {
        return;
    }
    let mut tasks = open(&[("case.txt", ""), ("lid.sc", "")], cx).await;
    SYSTEMS
        .create_design(&tasks.root.join("case.sysml"))
        .unwrap();
    tasks.wait_until("the system is found", |view, _| view.systems.len() == 1);
    tasks
        .tell_system(&[
            ("add_item", json!({ "kind": "part", "title": "case" })),
            (
                "add_item",
                json!({ "kind": "part", "title": "lid", "parent": "case" }),
            ),
        ])
        .await;
    tasks.show(Page::Breakdown, Group::Element);
    tasks.click("create-breakdown");
    tasks.wait_until("there are elements", |view, _| {
        let elements = &view.systems[0].work.elements;
        elements.iter().any(|it| it.title == "lid")
    });
    let elements = tasks
        .view
        .read_with(tasks.cx, |view, _| view.systems[0].work.elements.clone());
    let lid = elements.iter().find(|it| it.title == "lid");
    let lid = lid.unwrap().clone();
    let add: &'static str = format!("add-below-{}", lid.id).leak();
    tasks.click(add);
    tasks.write("Design the lid");
    tasks.cx.dispatch_action(menu::Cancel);
    tasks.wait_for_tasks(&["Design the lid"]);
    let context = tasks.task("TASK-1").context;
    assert_eq!(context.system.as_deref(), Some("case.sysml"));
    assert_eq!(context.element.as_deref(), Some(&*lid.id));
    let progress = tasks.view.read_with(tasks.cx, |view, cx| {
        let system = &view.systems[0];
        view.progress(system, lid.parent.as_deref().unwrap(), cx)
    });
    assert_eq!(progress, (0, 1), "an element counts what is below it");

    let testing = elements.iter().find(|it| it.title == "Testing").unwrap();
    let onto: &'static str = format!("element-{}", testing.id).leak();
    tasks.drag("task-TASK-1", onto);
    let id = testing.id.to_string();
    tasks.wait_until("the task moved", move |view, cx| {
        let store = view.store.read(cx);
        store
            .task("TASK-1")
            .unwrap()
            .task
            .context
            .element
            .as_deref()
            == Some(&*id)
    });
    drop(tasks.folder);
}

#[gpui::test]
async fn test_the_form_knows_where_the_work_belongs(cx: &mut TestAppContext) {
    if !has_engine() {
        return;
    }
    let mut tasks = open(&[("lid.sc", "")], cx).await;
    let file = tasks.root.join("case.sysml");
    SYSTEMS.create_design(&file).unwrap();
    tasks.wait_until("the system is found", |view, _| view.systems.len() == 1);
    tasks
        .tell_system(&[
            ("add_item", json!({ "kind": "part", "title": "lid" })),
            ("generate_breakdown", json!({})),
            (
                "link_design",
                json!({ "item": "lid", "file": "lid.sc", "name": "Lid", "reference": "{\"body\":\"b1\"}" }),
            ),
        ])
        .await;
    let target = TaskTarget {
        abs_path: tasks.root.join("lid.sc"),
        part: Some(("Lid".into(), json!({ "body": "b1" }))),
    };
    tasks
        .workspace
        .update_in(tasks.cx, |workspace, window, cx| {
            task_form::ask(target, workspace, window, cx);
        });
    let form = tasks.workspace.read_with(tasks.cx, |workspace, cx| {
        workspace.active_modal::<task_form::TaskForm>(cx).unwrap()
    });
    for _ in 0..200 {
        tasks.cx.run_until_parked();
        if form.read_with(tasks.cx, |form, _| form.element.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    tasks.click("form-title");
    tasks.write("Make the lid thicker");
    tasks.wait_for_tasks(&["Make the lid thicker"]);
    let task = tasks.task("TASK-1");
    assert_eq!(task.references, ["lid.sc"]);
    assert_eq!(task.context.part.as_deref(), Some("Lid"));
    assert_eq!(task.context.system.as_deref(), Some("case.sysml"));
    assert!(task.context.element.is_some());
    let is_open = tasks.workspace.read_with(tasks.cx, |workspace, cx| {
        workspace.active_modal::<task_form::TaskForm>(cx).is_some()
    });
    assert!(!is_open);
    drop(tasks.folder);
}

#[gpui::test]
#[ignore = "measures the source code of Zee itself"]
async fn test_reading_comments_is_quick(cx: &mut TestAppContext) {
    let tasks = open(&[], cx).await;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = root.canonicalize().unwrap();
    let file_system = fs::RealFs::new(None, tasks.cx.executor());
    let started = std::time::Instant::now();
    let project = Project::test(file_system, [root.as_path()], tasks.cx).await;
    project.update(tasks.cx, |project, _| {
        project.languages().add(language::rust_lang());
    });
    println!("the files are known after {:?}", started.elapsed());
    let started = std::time::Instant::now();
    let store = tasks
        .cx
        .update(|_, cx| TaskStore::for_project(&project, cx));
    for _ in 0..3000 {
        tasks.cx.run_until_parked();
        if store.read_with(tasks.cx, |store, _| store.are_comments_read()) {
            break;
        }
        tasks
            .cx
            .executor()
            .advance_clock(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(5));
    }
    let count = store.read_with(tasks.cx, |store, _| store.open_comments().count());
    println!("{count} comments after {:?}", started.elapsed());
    assert!(count > 50);
    drop(tasks.folder);
}
