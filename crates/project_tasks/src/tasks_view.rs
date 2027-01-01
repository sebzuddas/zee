use std::{cmp::Ordering, collections::BTreeMap, path::PathBuf, sync::Arc};

use anyhow::{Result, anyhow};
use collections::HashSet;
use editor::{Editor, EditorEvent};
use engineering_workbench::{MenuChoice, PlacedMenu, Redo, Undo, choice_menu, run_in_background};
use gpui::{
    App, Entity, EventEmitter, FocusHandle, Focusable, KeyContext, Pixels, Point, Subscription,
    Task as Job, WeakEntity, Window,
};
use language::Point as TextPoint;
use project::Project;
use serde_json::{Value, json};
use ui::{Tooltip, prelude::*};
use workspace::{
    Item, ItemId, SerializableItem, WorkbenchKind, Workspace, WorkspaceId, item::ItemEvent,
};

use crate::{
    calendar::{readable, today},
    comments::CodeComment,
    runs::{Queue, RunState, TaskAction, TaskAgents, TaskRuns, state_label},
    systems::{self, System},
    task_file::{Task, TaskContext},
    task_place::{back_to_tasks, run_of},
    task_store::{TaskStore, id_order},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Page {
    List,
    Board,
    Breakdown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Group {
    Status,
    Element,
    Owner,
    File,
    Nothing,
}

impl Group {
    const ALL: [Self; 5] = [
        Self::Status,
        Self::Element,
        Self::Owner,
        Self::File,
        Self::Nothing,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Element => "Work Breakdown",
            Self::Owner => "Owner",
            Self::File => "File",
            Self::Nothing => "Nothing",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sort {
    Number,
    DueDate,
    Title,
}

impl Sort {
    const ALL: [Self; 3] = [Self::Number, Self::DueDate, Self::Title];

    fn title(self) -> &'static str {
        match self {
            Self::Number => "Number",
            Self::DueDate => "Due Date",
            Self::Title => "Title",
        }
    }
}

/// Where a person adds a task. It gets what the tasks there have in common.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Spot {
    /// At the top of the page.
    Top,
    Status(String),
    Owner(Option<String>),
    File(Option<String>),
    Element(Option<ElementId>),
}

/// An element of the work breakdown structure of one of the systems.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ElementId {
    pub system: String,
    pub id: String,
}

impl ElementId {
    pub fn of(context: &TaskContext) -> Option<Self> {
        Some(Self {
            system: context.system.clone()?,
            id: context.element.clone()?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Field {
    Title,
    Owner,
    Description,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Typing {
    NewTask(Spot),
    Field(String, Field),
    /// Below this element of a system, or at the top of it.
    NewElement(String, Option<SharedString>),
    ElementTitle(ElementId),
}

pub(crate) struct TypedText {
    pub what: Typing,
    pub editor: Entity<Editor>,
    _events: Subscription,
}

/// A card or a row that a person drags.
#[derive(Clone)]
pub(crate) struct DraggedTask {
    pub id: String,
    pub title: SharedString,
}

pub(crate) struct DragPreview(pub SharedString);

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(rems(20.))
            .px_2()
            .py_1()
            .elevation_2(cx)
            .child(Label::new(self.0.clone()).truncate())
    }
}

pub struct TasksView {
    pub(crate) store: Entity<TaskStore>,
    project: Entity<Project>,
    pub(crate) workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    pub(crate) page: Page,
    pub(crate) group: Group,
    sort: Sort,
    hides_done: bool,
    filter: Option<Entity<Editor>>,
    /// Groups of the list that a person closed or opened. Comments start closed.
    toggled: HashSet<SharedString>,
    pub(crate) selected: Option<String>,
    pub(crate) typing: Option<TypedText>,
    menu: Option<PlacedMenu>,
    message: Option<SharedString>,
    pub(crate) systems: Vec<System>,
    pub(crate) are_systems_read: bool,
    pub(crate) systems_error: Option<SharedString>,
    _systems: Job<()>,
    _session_changes: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl TasksView {
    pub fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = TaskStore::for_project(&project, cx);
        store.update(cx, |store, cx| store.reload(cx));
        let changes = cx.observe(&store, |_, _, cx| cx.notify());
        let runs = cx.observe(&TaskRuns::global(cx), |_, _, cx| cx.notify());
        let files = cx.subscribe(&project, |this, project, event, cx| {
            if matches!(event, project::Event::WorktreeUpdatedEntries(..))
                && systems::files(project.read(cx), cx).len() != this.systems.len()
            {
                this.open_systems(cx);
            }
        });
        let mut this = Self {
            store,
            project,
            workspace,
            focus_handle: cx.focus_handle(),
            page: Page::List,
            group: Group::Status,
            sort: Sort::Number,
            hides_done: false,
            filter: None,
            toggled: HashSet::default(),
            selected: None,
            typing: None,
            menu: None,
            message: None,
            systems: Vec::new(),
            are_systems_read: false,
            systems_error: None,
            _systems: Job::ready(()),
            _session_changes: Vec::new(),
            _subscriptions: vec![changes, files, runs],
        };
        this.open_systems(cx);
        this
    }

    /// Goes to the tasks of the project, or opens them in the active pane.
    pub fn show(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let open = workspace
            .active_pane()
            .read(cx)
            .items_of_type::<Self>()
            .next();
        let open = open.or_else(|| workspace.item_of_type::<Self>(cx));
        if let Some(view) = open {
            workspace.reveal_item(&view, window, cx);
            return view;
        }
        let project = workspace.project().clone();
        let weak = cx.weak_entity();
        let view = cx.new(|cx| Self::new(project, weak, cx));
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
        view
    }

    /// The tasks in the folder of an agent are an old copy, and changes to them are lost.
    fn render_copy_notice(
        &self,
        root: PathBuf,
        task: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let workspace = self.workspace.clone();
        v_flex()
            .debug_selector(|| "tasks-copy-notice".into())
            .size_full()
            .p_4()
            .gap_2()
            .items_start()
            .bg(cx.theme().colors().editor_background)
            .track_focus(&self.focus_handle)
            .child(Label::new(format!(
                "An agent works on {task} in this copy of the project."
            )))
            .child(Label::new("The tasks are in the project itself.").color(Color::Muted))
            .child(
                div().debug_selector(|| "tasks-of-project".into()).child(
                    Button::new("tasks-of-project", "Go to Tasks")
                        .style(ButtonStyle::Filled)
                        .on_click(move |_, window, cx| {
                            back_to_tasks(
                                root.clone(),
                                task.clone(),
                                workspace.clone(),
                                window,
                                cx,
                            );
                        }),
                ),
            )
    }

    fn open_systems(&mut self, cx: &mut Context<Self>) {
        let project = self.project.clone();
        self._systems = cx.spawn(async move |this, cx| {
            let opened = systems::open(&project, cx).await;
            let shown = this.update(cx, |this, cx| {
                this.are_systems_read = true;
                match opened {
                    Ok(systems) => {
                        this.systems_error = None;
                        let sessions = systems.iter().map(|it| &it.session);
                        this._session_changes = sessions
                            .map(|it| cx.observe(it, |this, _, cx| this.read_systems(cx)))
                            .collect();
                        this.systems = systems;
                    }
                    Err(error) => this.systems_error = Some(format!("{error:#}").into()),
                }
                cx.notify();
            });
            if shown.is_err() {
                log::debug!("the tasks closed before the systems were read");
            }
        });
    }

    fn read_systems(&mut self, cx: &mut Context<Self>) {
        let systems = self.systems.clone();
        self._systems = cx.spawn(async move |this, cx| {
            let mut read = Vec::new();
            for system in systems {
                match system.read(cx).await {
                    Ok(system) => read.push(system),
                    Err(error) => {
                        log::debug!("a system could not be read again: {error:#}");
                        return;
                    }
                }
            }
            let shown = this.update(cx, |this, cx| {
                this.systems = read;
                cx.notify();
            });
            if shown.is_err() {
                log::debug!("the tasks closed before the systems were read");
            }
        });
    }

    pub(crate) fn system(&self, file: &str) -> Option<&System> {
        self.systems.iter().find(|it| it.file == file)
    }

    /// What a person calls an element.
    pub(crate) fn element_label(&self, element: &ElementId) -> SharedString {
        let found = self
            .system(&element.system)
            .and_then(|it| it.element(&element.id));
        match found {
            Some(found) => found.label(),
            None => element.id.clone().into(),
        }
    }

    /// The title and the kind of a requirement of a task.
    pub(crate) fn statement(&self, context: &TaskContext) -> Option<SharedString> {
        let key = context.requirement.as_deref()?;
        let system = self.system(context.system.as_deref()?)?;
        let mut items = system.view.items.iter();
        items
            .find(|it| it.key == *key)
            .map(|it| it.statement.clone())
    }

    /// Changes the work breakdown structure of a system.
    pub(crate) fn change_breakdown(
        &mut self,
        file: &str,
        command: &'static str,
        arguments: Value,
        cx: &mut Context<Self>,
    ) {
        let Some(system) = self.system(file) else {
            return;
        };
        let (session, path) = (system.session.clone(), system.path.clone());
        let (project, store) = (self.project.clone(), self.store.clone());
        let job = cx.spawn(async move |_, cx| {
            run_in_background(&project, &session, &path, command, arguments, cx).await?;
            store.update(cx, |store, cx| store.remember_breakdown(session, path, cx));
            Ok(())
        });
        self.perform(job, cx);
    }

    /// Shows why something did not work.
    pub(crate) fn perform(&mut self, job: Job<Result<()>>, cx: &mut Context<Self>) {
        self.message = None;
        cx.spawn(async move |this, cx| {
            let Err(error) = job.await else {
                return Ok(());
            };
            this.update(cx, |this, cx| {
                this.message = Some(format!("{error:#}").into());
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    pub(crate) fn change(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut Task),
        cx: &mut Context<Self>,
    ) {
        let job = self
            .store
            .update(cx, |store, cx| store.change(id, change, cx));
        self.perform(job, cx);
    }

    fn step(&mut self, is_undo: bool, cx: &mut Context<Self>) {
        self.typing = None;
        let job = self.store.update(cx, |store, cx| store.step(is_undo, cx));
        self.perform(job, cx);
        cx.notify();
    }

    /// Opens a field for a text. `lines` is more than one for longer texts.
    pub(crate) fn start_typing(
        &mut self,
        what: Typing,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit(cx);
        let is_long = matches!(what, Typing::Field(_, Field::Description));
        let editor = cx.new(|cx| {
            let mut editor = match is_long {
                true => Editor::auto_height(3, 16, window, cx),
                false => Editor::single_line(window, cx),
            };
            let placeholder = match what {
                Typing::NewTask(_) => "What is there to do?",
                Typing::NewElement(..) => "What is this work called?",
                _ => "",
            };
            editor.set_placeholder_text(placeholder, window, cx);
            editor.set_text(text, window, cx);
            if !is_long {
                editor.select_all(&editor::actions::SelectAll, window, cx);
            }
            editor
        });
        window.focus(&editor.focus_handle(cx), cx);
        let events = cx.subscribe(&editor, |this, editor, event: &EditorEvent, cx| {
            let is_open = this.typing.as_ref().is_some_and(|it| it.editor == editor);
            if is_open && matches!(event, EditorEvent::Blurred) {
                this.commit(cx);
            }
        });
        self.typing = Some(TypedText {
            what,
            editor,
            _events: events,
        });
        cx.notify();
    }

    pub(crate) fn typed(&self, what: &Typing) -> Option<&TypedText> {
        self.typing.as_ref().filter(|it| it.what == *what)
    }

    /// Takes over what was typed, and closes the field.
    pub(crate) fn commit(&mut self, cx: &mut Context<Self>) {
        let Some(typing) = self.typing.take() else {
            return;
        };
        let text = typing.editor.read(cx).text(cx).trim().to_owned();
        cx.notify();
        match typing.what {
            Typing::NewTask(spot) => self.add_task(text, &spot, cx),
            Typing::Field(id, field) => self.set_field(&id, field, text, cx),
            Typing::NewElement(..) | Typing::ElementTitle(_) if text.is_empty() => {}
            Typing::NewElement(system, parent) => {
                let add = json!({ "title": text, "parent": parent });
                self.change_breakdown(&system, "add_element", add, cx);
            }
            Typing::ElementTitle(ElementId { system, id }) => {
                let set = json!({ "id": id, "title": text });
                self.change_breakdown(&system, "set_element_title", set, cx);
            }
        }
    }

    /// Enter adds a task and goes on with the next one.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(typing) = &self.typing else {
            return;
        };
        let what = typing.what.clone();
        let is_empty = typing.editor.read(cx).text(cx).trim().is_empty();
        self.commit(cx);
        match what {
            Typing::NewTask(_) if !is_empty => self.start_typing(what, "", window, cx),
            _ => window.focus(&self.focus_handle, cx),
        }
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.typing.take().is_none() {
            self.selected = None;
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn add_task(&mut self, title: String, spot: &Spot, cx: &mut Context<Self>) {
        if title.is_empty() {
            return;
        }
        let mut task = Task {
            title,
            ..Task::default()
        };
        match spot {
            Spot::Top => {}
            Spot::Status(status) => task.status.clone_from(status),
            Spot::Owner(owner) => task.assignees = owner.iter().cloned().collect(),
            Spot::File(file) => task.references = file.iter().cloned().collect(),
            Spot::Element(element) => {
                task.context.system = element.as_ref().map(|it| it.system.clone());
                task.context.element = element.as_ref().map(|it| it.id.clone());
            }
        }
        let added = self.store.update(cx, |store, cx| store.add(task, cx));
        let job = cx.background_spawn(async move { added.await.map(|_| ()) });
        self.perform(job, cx);
    }

    fn set_field(&mut self, id: &str, field: Field, text: String, cx: &mut Context<Self>) {
        let set = move |task: &mut Task| match field {
            Field::Title => task.title = text,
            Field::Owner => {
                let owners = text.split(',').map(str::trim);
                let owners = owners.filter(|it| !it.is_empty());
                task.assignees = owners.map(Into::into).collect();
            }
            Field::Description => task.description = text,
        };
        self.change(id, set, cx);
    }

    pub(crate) fn make_task(&mut self, comment: CodeComment, cx: &mut Context<Self>) {
        let added = self
            .store
            .update(cx, |store, cx| store.add_from_comment(comment, cx));
        let job = cx.spawn(async move |this, cx| {
            let id = added.await?;
            // Most want to say more about it.
            this.update(cx, |this, cx| {
                this.selected = Some(id);
                cx.notify();
            })
        });
        self.perform(job, cx);
    }

    pub(crate) fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        self.commit(cx);
        self.selected = Some(id.into());
        cx.notify();
    }

    pub(crate) fn go_to_file(&self, file: &str, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.store.read(cx).root().join(file);
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let gone = workspace.update(cx, |workspace, cx| {
                workspace.go_to_file(path, window, cx);
            });
            if gone.is_err() {
                log::debug!("the window closed before the file opened");
            }
        });
    }

    /// Shows a part of a design, or an item of a system, in its workbench.
    pub(crate) fn go_to_item(
        &self,
        file: &str,
        name: String,
        reference: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = self.store.read(cx).root().join(file);
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let gone = workspace.update(cx, |workspace, cx| {
                workspace.show_design_item(path, name, reference, window, cx);
            });
            if gone.is_err() {
                log::debug!("the window closed before the design opened");
            }
        });
    }

    pub(crate) fn go_to_comment(
        &mut self,
        comment: &CodeComment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.store.read(cx).project_path(&comment.file, cx) else {
            return;
        };
        let row = comment.row;
        let workspace = self.workspace.clone();
        let job = cx.spawn_in(window, async move |_, cx| {
            let opened = workspace.update_in(cx, |workspace, window, cx| {
                workspace.open_path_in_workbench(WorkbenchKind::Programming, path, window, cx)
            });
            let editor = opened?.await?.downcast::<Editor>();
            let editor = editor.ok_or_else(|| anyhow!("The file did not open as text."))?;
            editor.update_in(cx, |editor, window, cx| {
                editor.go_to_singleton_buffer_point(TextPoint::new(row, 0), window, cx);
            })
        });
        self.perform(job, cx);
    }

    pub(crate) fn choice(
        label: impl Into<SharedString>,
        cx: &Context<Self>,
        choose: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> MenuChoice {
        let this = cx.weak_entity();
        MenuChoice::new(label, move |window, cx| {
            if let Err(error) = this.update(cx, |this, cx| choose(this, window, cx)) {
                log::debug!("the tasks closed before the choice: {error}");
            }
        })
    }

    pub(crate) fn open_menu(
        &mut self,
        groups: Vec<Vec<MenuChoice>>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit(cx);
        let focus_handle = self.focus_handle.clone();
        let menu = PlacedMenu::open(groups, position, focus_handle, window, cx, |this| {
            this.menu = None;
        });
        self.menu = Some(menu);
        cx.notify();
    }

    /// What a right click on a task offers on every page.
    pub(crate) fn task_choices(&self, id: &str, cx: &Context<Self>) -> Vec<Vec<MenuChoice>> {
        let store = self.store.read(cx);
        let Some(stored) = store.task(id) else {
            return Vec::new();
        };
        let statuses = store.statuses().iter().map(|status| {
            let (id, status) = (id.to_owned(), status.clone());
            let is_on = stored.task.status == status;
            Self::choice(status.clone(), cx, move |this, _, cx| {
                let status = status.clone();
                this.change(&id, |it| it.status = status, cx);
            })
            .on(is_on)
        });
        let file = store.relative(&stored.path);
        let archived = id.to_owned();
        let has_run = TaskRuns::global(cx)
            .read(cx)
            .run(store.root(), id)
            .is_some();
        let mut groups = self.agent_choices(&stored.task, cx);
        groups.extend([
            statuses.collect(),
            vec![
                Self::choice("Open as Text", cx, move |this, window, cx| {
                    this.go_to_file(&file, window, cx);
                }),
                Self::choice("Archive", cx, move |this, _, cx| {
                    let job = this
                        .store
                        .update(cx, |store, cx| store.archive(&archived, cx));
                    this.perform(job, cx);
                })
                .unavailable(has_run.then_some("An agent works on it.")),
            ],
        ]);
        groups
    }

    /// Does something about the agent of a task.
    pub(crate) fn act(
        &mut self,
        action: TaskAction,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(agents) = TaskAgents::get(cx) else {
            return;
        };
        let (workspace, id) = (self.workspace.clone(), id.to_owned());
        // Going to another folder looks at all tabs, and so at this one.
        let job = cx.spawn_in(window, async move |_, cx| {
            let acted = workspace.update_in(cx, |workspace, window, cx| {
                (agents.act)(action, id, workspace, window, cx)
            });
            acted?.await
        });
        self.perform(job, cx);
    }

    /// What a person can do with agents about a task now.
    pub(crate) fn agent_choices(&self, task: &Task, cx: &Context<Self>) -> Vec<Vec<MenuChoice>> {
        let store = self.store.read(cx);
        let choice = |label: String, action: TaskAction| {
            let id = task.id.clone();
            Self::choice(label, cx, move |this, window, cx| {
                this.act(action.clone(), &id, window, cx);
            })
        };
        let runs = TaskRuns::global(cx).read(cx);
        if runs.is_starting(store.root(), &task.id) {
            return Vec::new();
        }
        if let Some(run) = runs.run(store.root(), &task.id) {
            let next = match run.state {
                RunState::Working => choice("Stop the Agent".into(), TaskAction::Stop),
                _ => choice("Let the Agent Continue".into(), TaskAction::Continue),
            };
            let mut choices = vec![
                choice("Show Conversation".into(), TaskAction::Show),
                next,
                choice("Discard Work…".into(), TaskAction::Discard),
            ];
            if run.state == RunState::Ready {
                choices.insert(0, choice("Accept Work".into(), TaskAction::Accept));
            }
            if !run.is_in_turn {
                choices.insert(0, choice("Review…".into(), TaskAction::Review));
            }
            return vec![choices];
        }
        if task.context.proposed_by.is_some() {
            let (accepted, rejected) = (task.id.clone(), task.id.clone());
            return vec![vec![
                Self::choice("Accept Task", cx, move |this, _, cx| {
                    let accept = |it: &mut Task| it.context.proposed_by = None;
                    let store = this.store.clone();
                    let job = store.update(cx, |store, cx| store.change(&accepted, accept, cx));
                    this.perform(job, cx);
                }),
                Self::choice("Reject Task", cx, move |this, _, cx| {
                    let store = this.store.clone();
                    let job = store.update(cx, |store, cx| store.archive(&rejected, cx));
                    this.perform(job, cx);
                }),
            ]];
        }
        let Some(agents) = TaskAgents::get(cx).filter(|_| !store.is_done(task)) else {
            return Vec::new();
        };
        let blockers = store.blockers(task);
        let names: Vec<_> = blockers.iter().map(|it| it.id.as_str()).collect();
        let blocked =
            (!names.is_empty()).then(|| format!("{} has to be done first.", names.join(" and ")));
        let agents_of = agents;
        let agents = (agents_of.choices)(&self.project, cx).into_iter();
        let gives = agents.map(|agent| {
            choice(format!("Give to {}", agent.name), TaskAction::Give(agent))
                .unavailable(blocked.clone())
        });
        let gives = gives.collect();
        if runs.is_queued(store.root(), &task.id) {
            let id = task.id.clone();
            let remove = Self::choice("Remove from Queue", cx, move |this, _, cx| {
                this.change_queue(|queue| queue.tasks.retain(|it| it.task != id), cx);
            });
            return vec![gives, vec![remove]];
        }
        // A task can wait in the queue for those before it.
        let queues = (agents_of.choices)(&self.project, cx).into_iter();
        let queues = queues.map(|agent| {
            choice(
                format!("Add to Queue for {}", agent.name),
                TaskAction::Queue(agent),
            )
        });
        vec![gives, queues.collect()]
    }

    fn change_queue(&self, change: impl FnOnce(&mut Queue), cx: &mut Context<Self>) {
        let root = self.store.read(cx).root().to_path_buf();
        TaskRuns::global(cx).update(cx, |runs, cx| runs.change_queue(&root, change, cx));
    }

    fn swap_queued(&self, from: usize, to: usize, cx: &mut Context<Self>) {
        self.change_queue(
            |queue| {
                if from.max(to) < queue.tasks.len() {
                    queue.tasks.swap(from, to);
                }
            },
            cx,
        );
    }

    /// The tasks that agents take next, in their order.
    fn render_queue(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let store = self.store.read(cx);
        let queue = TaskRuns::global(cx).read(cx).queue(store.root())?.clone();
        let last = queue.tasks.len().saturating_sub(1);
        let button = |id: String, icon, tooltip: &'static str| {
            let selector = id.clone();
            let button = IconButton::new(SharedString::from(id), icon)
                .icon_size(IconSize::XSmall)
                .tooltip(Tooltip::text(tooltip));
            (button, selector)
        };
        let tasks = queue.tasks.iter().enumerate().map(|(index, queued)| {
            let id = &queued.task;
            let title = store.task(id).map(|it| it.task.title.clone());
            let text = format!("{id} {}", title.unwrap_or_default());
            let waits = store.task(id).is_some_and(|it| {
                let blockers = store.blockers(&it.task);
                !blockers.is_empty()
            });
            let agent = match waits {
                true => format!("{}, waits for another task", queued.agent.name),
                false => queued.agent.name.clone(),
            };
            let (earlier, earlier_id) = button(
                format!("queue-earlier-{id}"),
                IconName::ChevronLeft,
                "Earlier",
            );
            let (later, later_id) =
                button(format!("queue-later-{id}"), IconName::ChevronRight, "Later");
            let (remove, remove_id) = button(
                format!("queue-remove-{id}"),
                IconName::Close,
                "Remove from Queue",
            );
            let removed = id.clone();
            h_flex()
                .debug_selector(move || remove_id.replace("remove", "task"))
                .flex_none()
                .gap_0p5()
                .pl_2()
                .pr_0p5()
                .rounded_sm()
                .bg(cx.theme().colors().element_background)
                .child(
                    v_flex()
                        .py_0p5()
                        .pr_1()
                        .max_w(rems(14.))
                        .child(Label::new(text).size(LabelSize::XSmall).truncate())
                        .child(
                            Label::new(agent)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                )
                .when(index > 0, |it| {
                    let earlier = earlier.on_click(cx.listener(move |this, _, _, cx| {
                        this.swap_queued(index, index.saturating_sub(1), cx)
                    }));
                    it.child(div().debug_selector(move || earlier_id).child(earlier))
                })
                .when(index < last, |it| {
                    let later =
                        later.on_click(cx.listener(move |this, _, _, cx| {
                            this.swap_queued(index, index + 1, cx)
                        }));
                    it.child(div().debug_selector(move || later_id).child(later))
                })
                .child(remove.on_click(cx.listener(move |this, _, _, cx| {
                    this.change_queue(|queue| queue.tasks.retain(|it| it.task != removed), cx);
                })))
        });
        let tasks: Vec<_> = tasks.collect();
        let is_paused = queue.paused.is_some();
        let (label, tooltip) = match is_paused {
            true => ("Resume", "Start the next task when there is room"),
            false => ("Pause", "Start nothing more. Agents that work go on."),
        };
        Some(
            v_flex()
                .debug_selector(|| "task-queue".into())
                .w_full()
                .flex_none()
                .px_2()
                .py_1()
                .gap_1()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            Label::new("Queue")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .child(
                            h_flex()
                                .id("queued-tasks")
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .overflow_x_scroll()
                                .children(tasks),
                        )
                        .child(
                            div().debug_selector(|| "pause-queue".into()).child(
                                Button::new("pause-queue", label)
                                    .label_size(LabelSize::Small)
                                    .tooltip(Tooltip::text(tooltip))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let paused =
                                            (!is_paused).then(|| "You paused it.".to_owned());
                                        this.change_queue(|queue| queue.paused = paused, cx);
                                    })),
                            ),
                        )
                        .child(
                            div().debug_selector(|| "empty-queue".into()).child(
                                Button::new("empty-queue", "Empty")
                                    .label_size(LabelSize::Small)
                                    .tooltip(Tooltip::text(
                                        "Take all tasks out of the queue. Agents that work go on.",
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.change_queue(|queue| queue.tasks.clear(), cx);
                                    })),
                            ),
                        ),
                )
                .children(queue.paused.map(|reason| {
                    Label::new(format!("Paused. {reason}"))
                        .size(LabelSize::XSmall)
                        .color(Color::Warning)
                }))
                .into_any_element(),
        )
    }

    /// The state of the work of an agent, which leads to its conversation.
    fn render_state(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (label, state) = state_label(self.store.read(cx).root(), &task.id, cx)?;
        let color = match state {
            RunState::Working => Color::Accent,
            RunState::Waiting => Color::Warning,
            RunState::Stopped => Color::Muted,
            RunState::Ready => Color::Success,
        };
        let (id, selector) = (task.id.clone(), task.id.clone());
        let (action, hint) = match state {
            RunState::Ready => (TaskAction::Review, "Review the Work"),
            _ => (TaskAction::Show, "Show Conversation"),
        };
        let run = TaskRuns::global(cx).read(cx);
        let run = run.run(self.store.read(cx).root(), &task.id);
        let problem = run.and_then(|it| it.problem.clone()).unwrap_or_default();
        Some(
            div()
                .id(SharedString::from(format!("agent-{id}")))
                .debug_selector(move || format!("agent-{selector}"))
                .cursor_pointer()
                .child(
                    Label::new(label)
                        .size(LabelSize::XSmall)
                        .color(color)
                        .single_line(),
                )
                .tooltip(move |_, cx| Tooltip::with_meta(hint, None, problem.clone(), cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.act(action.clone(), &id, window, cx);
                }))
                .into_any_element(),
        )
    }

    /// What the details of a task say about its agent.
    pub(crate) fn render_agent(&self, task: &Task, cx: &mut Context<Self>) -> Option<AnyElement> {
        let choices = self.agent_choices(task, cx).into_iter().flatten().collect();
        let state = self.render_state(task, cx);
        let store = self.store.read(cx);
        let run = TaskRuns::global(cx).read(cx).run(store.root(), &task.id);
        let small = |text: String, color| Label::new(text).size(LabelSize::XSmall).color(color);
        let branch = run.map(|it| small(format!("Branch {}", it.branch), Color::Muted));
        let problem = run.and_then(|it| it.problem.clone());
        let summary = run.and_then(|it| it.summary.clone());
        if state.is_none() && Vec::is_empty(&choices) {
            return None;
        }
        let proposed = &task.context.proposed_by;
        let label = match (run, proposed) {
            (Some(_), _) => "More…",
            (None, Some(_)) => "Accept or Reject…",
            (None, None) => "Give to Agent…",
        };
        Some(
            v_flex()
                .w_full()
                .gap_0p5()
                .children(state)
                .children(branch)
                .children(summary.map(|it| Label::new(it).size(LabelSize::Small)))
                .children(problem.map(|it| small(it, Color::Warning)))
                .when(!choices.is_empty(), |it| {
                    it.child(choice_menu("task-agent", label, choices))
                })
                .into_any_element(),
        )
    }

    fn filter_text(&self, cx: &App) -> String {
        let text = self.filter.as_ref().map(|it| it.read(cx).text(cx));
        text.unwrap_or_default().trim().to_lowercase()
    }

    /// The tasks that the filters let through, in their order.
    pub(crate) fn shown_tasks(&self, cx: &App) -> Vec<Task> {
        let store = self.store.read(cx);
        let filter = self.filter_text(cx);
        let tasks = store.tasks().iter().map(|it| &it.task);
        let tasks = tasks.filter(|it| !(self.hides_done && store.is_done(it)));
        let tasks = tasks.filter(|it| {
            let element = ElementId::of(&it.context).map(|it| self.element_label(&it));
            let text = [
                it.id.as_str(),
                &it.title,
                &it.status,
                &it.assignees.join(" "),
                &it.references.join(" "),
                it.context.part.as_deref().unwrap_or_default(),
                it.context.requirement.as_deref().unwrap_or_default(),
                element.as_deref().unwrap_or_default(),
            ]
            .join(" ");
            let text = text.to_lowercase();
            filter.split_whitespace().all(|word| text.contains(word))
        });
        let mut tasks: Vec<_> = tasks.cloned().collect();
        tasks.sort_by(|one, other| match self.sort {
            Sort::Number => Ordering::Equal,
            // Those without a date are last.
            Sort::DueDate => (one.due_date.is_none(), &one.due_date)
                .cmp(&(other.due_date.is_none(), &other.due_date)),
            Sort::Title => one.title.to_lowercase().cmp(&other.title.to_lowercase()),
        });
        tasks
    }

    pub(crate) fn shown_comments(&self, cx: &App) -> BTreeMap<Arc<str>, Vec<CodeComment>> {
        let filter = self.filter_text(cx);
        let files = self.store.read(cx).comments_by_file().into_iter();
        let files = files.map(|(file, comments)| {
            let comments = comments.into_iter().filter(|it| {
                let text = format!("{} {}", it.file, it.text).to_lowercase();
                filter.split_whitespace().all(|word| text.contains(word))
            });
            (file, comments.cloned().collect::<Vec<_>>())
        });
        files.filter(|(_, comments)| !comments.is_empty()).collect()
    }

    pub(crate) fn is_toggled(&self, group: &str) -> bool {
        self.toggled.contains(group)
    }

    pub(crate) fn toggle(&mut self, group: SharedString, cx: &mut Context<Self>) {
        if !self.toggled.remove(&group) {
            self.toggled.insert(group);
        }
        cx.notify();
    }

    /// The owners of all tasks, for a person to choose from.
    pub(crate) fn owners(&self, cx: &App) -> Vec<String> {
        let tasks = self.store.read(cx).tasks().iter();
        let mut owners: Vec<_> = tasks.flat_map(|it| it.task.assignees.clone()).collect();
        owners.sort();
        owners.dedup();
        owners
    }

    fn show_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.commit(cx);
        self.page = page;
        cx.notify();
    }

    pub(crate) fn typed_text(&self, what: &Typing, cx: &mut Context<Self>) -> Option<AnyElement> {
        let typed = self.typed(what)?;
        Some(
            div()
                .debug_selector(|| "typing".into())
                .w_full()
                .px_1()
                .rounded_sm()
                .border_1()
                .border_color(cx.theme().colors().border_focused)
                .bg(cx.theme().colors().editor_background)
                .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                    this.confirm(window, cx);
                }))
                .child(typed.editor.clone())
                .into_any_element(),
        )
    }

    fn render_auto_accept(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        TaskAgents::get(cx)?;
        let root = self.store.read(cx).root().to_path_buf();
        let runs = TaskRuns::global(cx);
        if runs.read(cx).run_in(&root).is_some() {
            return None;
        }
        let accepts = runs.read(cx).accepts_by_itself(&root);
        let button = Button::new("auto-accept", "Auto-Accept Work")
            .label_size(LabelSize::Small)
            .selected_style(ButtonStyle::Filled)
            .toggle_state(accepts)
            .tooltip(|_, cx| {
                let more = "What agents finish from now on goes into your files without a \
                            review. Work still waits for you if you changed the same files, or \
                            if a check of its requirement fails.";
                Tooltip::with_meta("Accept Finished Work Automatically", None, more, cx)
            })
            .on_click(move |_, _, cx| {
                runs.update(cx, |runs, cx| {
                    runs.set_accepts_by_itself(&root, !accepts, cx);
                });
            });
        let button = div().debug_selector(|| "auto-accept".into()).child(button);
        Some(button.into_any_element())
    }

    fn render_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let filter = self.filter.get_or_insert_with(|| {
            let editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Filter", window, cx);
                editor
            });
            let events = cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    cx.notify();
                }
            });
            self._subscriptions.push(events);
            editor
        });
        let filter = div()
            .debug_selector(|| "task-filter".into())
            .w(rems(14.))
            .px_2()
            .py_0p5()
            .rounded_sm()
            .border_1()
            .border_color(cx.theme().colors().border)
            .child(filter.clone());
        let pages = [
            ("tasks-list", "List", Page::List),
            ("tasks-board", "Board", Page::Board),
            ("tasks-breakdown", "Work Breakdown", Page::Breakdown),
        ];
        let pages = pages.map(|(id, label, page)| {
            div().debug_selector(move || id.into()).child(
                Button::new(id, label)
                    .label_size(LabelSize::Small)
                    .selected_style(ButtonStyle::Filled)
                    .toggle_state(self.page == page)
                    .on_click(cx.listener(move |this, _, _, cx| this.show_page(page, cx))),
            )
        });
        let groups = Group::ALL.map(|group| {
            Self::choice(group.title(), cx, move |this, _, cx| {
                this.group = group;
                cx.notify();
            })
            .on(self.group == group)
        });
        let sorts = Sort::ALL.map(|sort| {
            Self::choice(sort.title(), cx, move |this, _, cx| {
                this.sort = sort;
                cx.notify();
            })
            .on(self.sort == sort)
        });
        let store = self.store.read(cx);
        let step = |id: &'static str, icon, label: &'static str, is_undo: bool, can: bool| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .disabled(!can)
                .tooltip(Tooltip::text(label))
                .on_click(cx.listener(move |this, _, _, cx| this.step(is_undo, cx)))
        };
        let undo = step("undo", IconName::Undo, "Undo", true, store.can_undo());
        let redo = step("redo", IconName::Redo, "Redo", false, store.can_redo());
        h_flex()
            .flex_none()
            .w_full()
            .flex_wrap()
            .p_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(h_flex().children(pages))
            .child(undo)
            .child(redo)
            .child(filter)
            .when(self.page == Page::List, |bar| {
                let label = format!("Group by {}", self.group.title());
                bar.child(choice_menu("group-tasks", label, groups.into()))
            })
            .when(self.page != Page::Breakdown, |bar| {
                let label = format!("Sort by {}", self.sort.title());
                bar.child(choice_menu("sort-tasks", label, sorts.into()))
            })
            .child(
                Button::new("hide-done", "Hide Done")
                    .label_size(LabelSize::Small)
                    .selected_style(ButtonStyle::Filled)
                    .toggle_state(self.hides_done)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.hides_done = !this.hides_done;
                        cx.notify();
                    })),
            )
            .children(self.render_auto_accept(cx))
            .child(div().flex_1())
            .child(
                div().debug_selector(|| "add-task".into()).child(
                    Button::new("add-task", "Add Task")
                        .style(ButtonStyle::Outlined)
                        .label_size(LabelSize::Small)
                        .start_icon(Icon::new(IconName::Plus).size(IconSize::XSmall))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.start_typing(Typing::NewTask(Spot::Top), "", window, cx);
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_messages(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let problems = self.store.read(cx).problems().iter();
        let problems = problems.map(|it| SharedString::from(format!("Not shown: {it}")));
        let messages = self.message.clone().into_iter().chain(problems);
        let messages = messages.enumerate().map(|(index, text)| {
            h_flex()
                .debug_selector(move || format!("task-message-{index}"))
                .w_full()
                .px_2()
                .py_1()
                .gap_2()
                .bg(cx.theme().status().warning_background)
                .child(
                    Icon::new(IconName::Warning)
                        .size(IconSize::Small)
                        .color(Color::Warning),
                )
                .child(div().flex_1().min_w_0().child(Label::new(text)))
                .when(index == 0 && self.message.is_some(), |row| {
                    row.child(
                        IconButton::new("close-message", IconName::Close)
                            .icon_size(IconSize::XSmall)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.message = None;
                                cx.notify();
                            })),
                    )
                })
                .into_any_element()
        });
        messages.collect()
    }

    /// Small facts of a task, the same on a row and on a card.
    pub(crate) fn render_facts(&self, task: &Task, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let state = self.render_state(task, cx);
        let has_agent = state.is_some();
        let store = self.store.read(cx);
        let small = |text: String, color: Color| {
            Label::new(text)
                .size(LabelSize::XSmall)
                .color(color)
                .single_line()
        };
        let mut facts: Vec<_> = state.into_iter().collect();
        if let Some(agent) = &task.context.proposed_by {
            let text = format!("Proposed by {agent}");
            facts.push(small(text, Color::Accent).into_any_element());
        }
        let blockers = store.blockers(task);
        if !blockers.is_empty() {
            let names: Vec<_> = blockers.iter().map(|it| it.id.as_str()).collect();
            let text = format!("Blocked by {}", names.join(", "));
            facts.push(small(text, Color::Error).into_any_element());
        }
        if let Some(date) = &task.due_date {
            let today = today().to_string();
            let is_late = *date < today && !store.is_done(task);
            let color = if is_late { Color::Error } else { Color::Muted };
            facts.push(small(format!("Due {}", readable(date)), color).into_any_element());
        }
        // The state names the agent already.
        if !task.assignees.is_empty() && !has_agent {
            let text = task.assignees.join(", ");
            facts.push(small(text, Color::Muted).into_any_element());
        }
        facts
    }

    pub(crate) fn dragged(task: &Task) -> DraggedTask {
        DraggedTask {
            id: task.id.clone(),
            title: format!("{} {}", task.id, task.title).into(),
        }
    }
}

impl EventEmitter<ItemEvent> for TasksView {}

impl Focusable for TasksView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for TasksView {
    type Event = ItemEvent;

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTodo))
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "Tasks".into()
    }

    fn to_item_events(event: &Self::Event, emit: &mut dyn FnMut(ItemEvent)) {
        emit(*event)
    }
}

impl SerializableItem for TasksView {
    fn serialized_item_kind() -> &'static str {
        "TasksView"
    }

    fn cleanup(_: WorkspaceId, _: Vec<ItemId>, _: &mut Window, _: &mut App) -> Job<Result<()>> {
        Job::ready(Ok(()))
    }

    fn deserialize(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        _: WorkspaceId,
        _: ItemId,
        _: &mut Window,
        cx: &mut App,
    ) -> Job<Result<Entity<Self>>> {
        Job::ready(Ok(cx.new(|cx| Self::new(project, workspace, cx))))
    }

    fn serialize(
        &mut self,
        _: &mut Workspace,
        _: ItemId,
        _: bool,
        _: &mut Context<Self>,
    ) -> Option<Job<Result<()>>> {
        // The tasks are files, so there is nothing else to store.
        Some(Job::ready(Ok(())))
    }

    fn should_serialize(&self, _: &Self::Event) -> bool {
        false
    }
}

impl Render for TasksView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut key_context = KeyContext::new_with_defaults(cx.platform_info().os);
        key_context.add("EngineeringView");
        key_context.add("TasksView");
        key_context.add(match self.typing.is_some() {
            true => "editing",
            false => "not_editing",
        });
        let bar = self.render_bar(window, cx);
        let messages = self.render_messages(cx);
        let queue = match self.page {
            Page::List | Page::Board => self.render_queue(cx),
            Page::Breakdown => None,
        };
        let new_task = self
            .typed_text(&Typing::NewTask(Spot::Top), cx)
            .map(|it| div().w_full().p_2().child(it));
        let copy = run_of(&self.project, cx).map(|run| (run.root.clone(), run.task.clone()));
        if let Some((root, task)) = copy {
            return self.render_copy_notice(root, task, cx).into_any_element();
        }
        let page = match self.page {
            _ if !self.store.read(cx).has_folder() => v_flex()
                .p_4()
                .child(Label::new("Open a folder to keep its tasks.").color(Color::Muted))
                .into_any_element(),
            Page::List => self.render_list(cx),
            Page::Board => self.render_board(cx),
            Page::Breakdown => self.render_breakdown(cx),
        };
        let details = self.render_details(cx);
        v_flex()
            .debug_selector(|| "tasks-view".into())
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().colors().editor_background)
            .track_focus(&self.focus_handle)
            .key_context(key_context)
            .on_action(cx.listener(|this, _: &Undo, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| this.cancel(window, cx)))
            .child(bar)
            .children(messages)
            .children(queue)
            .children(new_task)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_start()
                    .child(div().h_full().flex_1().min_w_0().child(page))
                    .children(details),
            )
            .children(self.menu.as_ref().map(|it| it.render()))
            .into_any_element()
    }
}

/// The file of a task that it is most about.
pub(crate) fn main_file(task: &Task) -> Option<String> {
    let design = task.context.design.clone();
    design.or_else(|| task.references.first().cloned())
}

/// Tasks of one group next to each other, in the order of the first of each.
pub(crate) type Grouped = Vec<(Spot, SharedString, Vec<Task>)>;

pub(crate) fn in_order(ids: &mut [String]) {
    ids.sort_by_cached_key(|it| id_order(it));
}
