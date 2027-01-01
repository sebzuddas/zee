//! Asks for the rest of a task that is about a file or a part of a design.

use std::rc::Rc;

use editor::Editor;
use engineering_workbench::{MenuChoice, TaskFolders, TaskTarget, choice_menu};
use gpui::{App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Task as Job, Window};
use serde_json::Value;
use ui::prelude::*;
use workspace::{ModalView, Workspace};

use crate::{
    calendar::date_menu,
    runs::tasks_for_agent,
    systems,
    task_file::{Task, TaskContext},
    task_store::TaskStore,
    tasks_view::in_order,
};

pub(crate) struct TaskForm {
    store: Entity<TaskStore>,
    workspace: gpui::WeakEntity<Workspace>,
    about: SharedString,
    title: Entity<Editor>,
    description: Entity<Editor>,
    task: Task,
    /// What a person calls the element that Zee found.
    pub(crate) element: Option<SharedString>,
    error: Option<SharedString>,
    is_adding: bool,
    _find_element: Job<()>,
}

pub(crate) fn ask(
    target: TaskTarget,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let weak = cx.weak_entity();
    let project = workspace.project().clone();
    let store = match tasks_for_agent(&project, cx) {
        Ok((store, _)) => store,
        Err(error) => return workspace.show_error(error, cx),
    };
    workspace.toggle_modal(window, cx, |window, cx| {
        store.update(cx, |store, cx| store.reload(cx));
        let file = store
            .read(cx)
            .relative(&TaskFolders::original(&target.abs_path, cx));
        let about = match &target.part {
            Some((part, _)) => format!("{part} in {file}"),
            None => file.clone(),
        };
        // An item of a system model is a requirement or a part, and not geometry.
        let item = target
            .part
            .as_ref()
            .and_then(|(_, it)| it.get("key")?.as_str());
        let item = item.map(SharedString::new);
        let context = match &target.part {
            Some((part, reference)) if item.is_none() => TaskContext {
                design: Some(file.clone()),
                part: Some(part.to_string()),
                reference: Some(Value::to_string(reference)),
                ..TaskContext::default()
            },
            _ => TaskContext::default(),
        };
        let find_element = cx.spawn(async move |this: gpui::WeakEntity<TaskForm>, cx| {
            let systems = match systems::open(&project, cx).await {
                Ok(systems) => systems,
                Err(error) => {
                    log::debug!("no element for the new task: {error:#}");
                    return;
                }
            };
            let part = target.part.as_ref().map(|(name, _)| &**name);
            let fits = systems.iter().filter_map(|system| {
                let items = match &item {
                    Some(item) if system.path == target.abs_path => vec![item],
                    Some(_) => return None,
                    None => system.linked_to(&target.abs_path, part),
                };
                let is_requirement = |it: &&SharedString| {
                    let mut requirements = system.requirements();
                    requirements.any(|requirement| requirement.key == **it)
                };
                let mut requirements = items.iter().copied().filter(is_requirement);
                let requirement = requirements
                    .next()
                    .filter(|_| requirements.next().is_none());
                let element = system.only_element(&items);
                let found = requirement.is_some() || element.is_some();
                found.then(|| (system, requirement.cloned(), element.cloned()))
            });
            let fits: Vec<_> = fits.collect();
            let [(system, requirement, element)] = fits.as_slice() else {
                return;
            };
            let shown = this.update(cx, |this, cx| {
                let context = &mut this.task.context;
                context.system = Some(system.file.clone());
                context.requirement = requirement.as_ref().map(ToString::to_string);
                context.element = element.as_ref().map(|it| it.id.to_string());
                this.element = element.as_ref().map(|it| it.label());
                cx.notify();
            });
            if shown.is_err() {
                log::debug!("the form closed before its element was found");
            }
        });
        let line = |placeholder: &'static str, window: &mut Window, cx: &mut Context<TaskForm>| {
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text(placeholder, window, cx);
                editor
            })
        };
        TaskForm {
            title: line("What is there to do?", window, cx),
            description: cx.new(|cx| {
                let mut editor = Editor::auto_height(3, 10, window, cx);
                editor.set_placeholder_text("Say more about it", window, cx);
                editor
            }),
            store,
            workspace: weak,
            about: about.into(),
            task: Task {
                references: vec![file],
                context,
                ..Task::default()
            },
            element: None,
            error: None,
            is_adding: false,
            _find_element: find_element,
        }
    });
}

impl EventEmitter<DismissEvent> for TaskForm {}
impl ModalView for TaskForm {}

impl Focusable for TaskForm {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.title.focus_handle(cx)
    }
}

impl TaskForm {
    fn add(&mut self, cx: &mut Context<Self>) {
        if self.is_adding {
            return;
        }
        let text = |editor: &Entity<Editor>| editor.read(cx).text(cx).trim().to_owned();
        let mut task = self.task.clone();
        task.title = text(&self.title);
        task.description = text(&self.description);
        self.is_adding = true;
        let added = self.store.update(cx, |store, cx| store.add(task, cx));
        cx.spawn(async move |this, cx| {
            let added = added.await;
            this.update(cx, |this, cx| {
                this.is_adding = false;
                match added {
                    Ok(id) => this.tell(format!("Added {id} to Tasks."), cx),
                    Err(error) => this.error = Some(format!("{error:#}").into()),
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn tell(&mut self, message: String, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        cx.emit(DismissEvent);
        cx.defer(move |cx| {
            let told = workspace.update(cx, |workspace, cx| {
                workspace.show_design_notice(message, cx);
            });
            if told.is_err() {
                log::debug!("the window closed before the message");
            }
        });
    }

    fn choices(&self, cx: &Context<Self>) -> Vec<MenuChoice> {
        let tasks = self.store.read(cx).tasks().iter().map(|it| &it.task);
        let this = cx.weak_entity();
        let choices = tasks.map(|task| {
            let (id, this) = (Rc::<str>::from(task.id.as_str()), this.clone());
            let is_on = self.task.dependencies.contains(&task.id);
            MenuChoice::new(format!("{} {}", task.id, task.title), move |_, cx| {
                let changed = this.update(cx, |this, cx| {
                    let dependencies = &mut this.task.dependencies;
                    match dependencies.iter().position(|it| **it == *id) {
                        Some(position) => drop(dependencies.remove(position)),
                        None => dependencies.push(id.to_string()),
                    }
                    in_order(dependencies);
                    cx.notify();
                });
                if changed.is_err() {
                    log::debug!("the form closed before the choice");
                }
            })
            .on(is_on)
        });
        choices.collect()
    }
}

impl Render for TaskForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().colors().border;
        let field = |label: &'static str, id: &'static str, editor: &Entity<Editor>| {
            v_flex()
                .w_full()
                .gap_0p5()
                .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
                .child(
                    div()
                        .debug_selector(move || id.into())
                        .w_full()
                        .px_2()
                        .py_0p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(border)
                        .child(editor.clone()),
                )
        };
        let choices = self.choices(cx);
        let this = cx.weak_entity();
        let date = date_menu(
            "form-date",
            self.task.due_date.as_deref(),
            move |date, _, cx| {
                let changed = this.update(cx, |this, cx| {
                    this.task.due_date = date;
                    cx.notify();
                });
                if let Err(error) = changed {
                    log::debug!("the form closed before the date was chosen: {error}");
                }
            },
        );
        let waits = match self.task.dependencies.is_empty() {
            true => "Nothing".to_owned(),
            false => self.task.dependencies.join(", "),
        };
        let requirement = self.task.context.requirement.clone();
        let belongs = requirement
            .map(SharedString::from)
            .into_iter()
            .chain(self.element.clone());
        let belongs: Vec<_> = belongs.collect();
        v_flex()
            .key_context("TaskForm")
            .debug_selector(|| "task-form".into())
            .w(rems(30.))
            .p_4()
            .gap_3()
            .elevation_3(cx)
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.add(cx)))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .child(
                v_flex()
                    .child(Headline::new("Add Task").size(HeadlineSize::Small))
                    .child(Label::new(self.about.clone()).color(Color::Muted)),
            )
            .child(field("Title", "form-title", &self.title))
            .child(field("Description", "form-description", &self.description))
            .child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_0p5()
                            .child(
                                Label::new("Due Date")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(date),
                    )
                    .when(!choices.is_empty(), |row| {
                        row.child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    Label::new("Depends On")
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                                .child(choice_menu("form-depends-on", waits, choices)),
                        )
                    }),
            )
            .when(!belongs.is_empty(), |form| {
                let text = format!("Belongs to {}", belongs.join(" and "));
                form.child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
            })
            .children(
                self.error
                    .clone()
                    .map(|it| Label::new(it).color(Color::Error)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-task", "Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        div().debug_selector(|| "form-add".into()).child(
                            Button::new("form-add", "Add Task")
                                .style(ButtonStyle::Filled)
                                .disabled(self.is_adding)
                                .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
                        ),
                    ),
            )
    }
}
