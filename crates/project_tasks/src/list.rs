//! The tasks as a list, in groups that open and close.

use std::rc::Rc;

use gpui::{MouseButton, MouseDownEvent, uniform_list};
use ui::{Disclosure, Tooltip, prelude::*};

use crate::{
    comments::CodeComment,
    task_file::Task,
    tasks_view::{
        DragPreview, DraggedTask, ElementId, Group, Grouped, Page, Spot, TasksView, Typing,
        main_file,
    },
};

const COMMENTS: &str = "comments";

pub(crate) enum Row {
    Group {
        key: SharedString,
        title: SharedString,
        count: usize,
        is_open: bool,
        depth: usize,
    },
    Task(Task),
    Comment(CodeComment),
    Add(Spot),
    Note(SharedString),
}

impl TasksView {
    /// The groups of the list. Those of the status are there without tasks too.
    fn groups(&self, tasks: Vec<Task>, cx: &App) -> Grouped {
        let mut groups: Grouped = Vec::new();
        if self.group == Group::Status {
            let statuses = self.store.read(cx).statuses().iter();
            let statuses =
                statuses.map(|it| (Spot::Status(it.clone()), it.clone().into(), Vec::new()));
            groups.extend(statuses);
        }
        if self.group == Group::Element {
            // In the order of the structure, and not of the tasks.
            for system in &self.systems {
                for element in &system.work.elements {
                    let id = ElementId {
                        system: system.file.clone(),
                        id: element.id.to_string(),
                    };
                    groups.push((Spot::Element(Some(id)), element.label(), Vec::new()));
                }
            }
        }
        for task in tasks {
            let (spot, title) = match self.group {
                Group::Status => {
                    let status = task.status.clone();
                    (Spot::Status(status.clone()), status)
                }
                Group::Owner => {
                    let owner = task.assignees.first().cloned();
                    let title = owner.clone().unwrap_or_else(|| "Nobody".into());
                    (Spot::Owner(owner), title)
                }
                Group::File => {
                    let file = main_file(&task);
                    let title = file.clone().unwrap_or_else(|| "No File".into());
                    (Spot::File(file), title)
                }
                Group::Element => {
                    let element = ElementId::of(&task.context);
                    let title = element.as_ref().map(|it| self.element_label(it));
                    let title = title.unwrap_or_else(|| "No Element".into());
                    (Spot::Element(element), title.to_string())
                }
                Group::Nothing => (Spot::Top, "All Tasks".into()),
            };
            match groups.iter_mut().find(|it| it.0 == spot) {
                Some(group) => group.2.push(task),
                None => groups.push((spot, title.into(), vec![task])),
            }
        }
        if self.group == Group::Element {
            groups.retain(|it| !it.2.is_empty());
        }
        groups
    }

    pub(crate) fn rows(&self, cx: &App) -> Vec<Row> {
        let tasks = self.shown_tasks(cx);
        let has_none = tasks.is_empty();
        let mut rows = Vec::new();
        for (spot, title, tasks) in self.groups(tasks, cx) {
            let key: SharedString = format!("{:?}-{title}", self.group).into();
            let is_open = !self.is_toggled(&key);
            rows.push(Row::Group {
                key,
                title,
                count: tasks.len(),
                is_open,
                depth: 0,
            });
            if is_open {
                rows.extend(tasks.into_iter().map(Row::Task));
                if spot != Spot::Top {
                    rows.push(Row::Add(spot));
                }
            }
        }
        if has_none && rows.is_empty() {
            rows.push(Row::Note("There are no tasks here.".into()));
        }
        let comments = self.shown_comments(cx);
        if !self.store.read(cx).are_comments_read() {
            rows.push(Row::Note("Reading the comments in the code…".into()));
        } else if !comments.is_empty() {
            // A project can have hundreds, so a person opens them.
            let is_open = self.is_toggled(COMMENTS);
            rows.push(Row::Group {
                key: COMMENTS.into(),
                title: "TODO and FIXME in Code".into(),
                count: comments.values().map(Vec::len).sum(),
                is_open,
                depth: 0,
            });
            for (file, comments) in comments.into_iter().filter(|_| is_open) {
                let key: SharedString = format!("{COMMENTS}-{file}").into();
                let is_open = !self.is_toggled(&key);
                rows.push(Row::Group {
                    key,
                    title: SharedString::new(&*file),
                    count: comments.len(),
                    is_open,
                    depth: 1,
                });
                if is_open {
                    rows.extend(comments.into_iter().map(Row::Comment));
                }
            }
        }
        rows
    }

    pub(crate) fn render_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let rows = Rc::new(self.rows(cx));
        let count = rows.len();
        let this = cx.entity();
        uniform_list("tasks", count, move |range, _, cx| {
            this.update(cx, |this, cx| {
                let shown = range.filter_map(|index| Some((index, rows.get(index)?)));
                shown
                    .map(|(index, row)| this.render_row(index, row, cx))
                    .collect::<Vec<_>>()
            })
        })
        .size_full()
        .p_2()
        .into_any_element()
    }

    fn render_row(&mut self, index: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let line = h_flex().w_full().h_7().px_2().gap_2().overflow_hidden();
        match row {
            Row::Note(text) => line
                .child(Label::new(text.clone()).color(Color::Muted))
                .into_any_element(),
            Row::Group {
                key,
                title,
                count,
                is_open,
                depth,
            } => {
                let (toggled, selector) = (key.clone(), key.clone());
                line.id(("group", index))
                    .debug_selector(move || format!("group-{selector}"))
                    .cursor_pointer()
                    .pl(rems(0.5 + *depth as f32))
                    .child(Disclosure::new(("open-group", index), *is_open))
                    .child(Label::new(title.clone()).single_line())
                    .child(
                        Label::new(count.to_string())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(toggled.clone(), cx)))
                    .into_any_element()
            }
            Row::Task(task) => self.render_task_row(task, index, rems(1.75), cx),
            Row::Comment(comment) => {
                let (shown, made) = (comment.clone(), comment.clone());
                let word = if comment.text.starts_with("FIXME") {
                    ("FIXME", Color::Error)
                } else {
                    ("TODO", Color::Warning)
                };
                line.id(("comment", index))
                    .debug_selector(move || format!("comment-{index}"))
                    .group("comment")
                    .pl(rems(3.))
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|it| it.bg(cx.theme().colors().element_hover))
                    .child(Label::new(word.0).size(LabelSize::XSmall).color(word.1))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(comment.title()).truncate()),
                    )
                    .child(
                        div()
                            .debug_selector(move || format!("make-task-{index}"))
                            .child(
                                Button::new(("make-task", index), "Make Task")
                                    .label_size(LabelSize::XSmall)
                                    .tooltip(Tooltip::text(
                                        "Gives it a date, an owner, and more. Its name goes into the comment.",
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.make_task(made.clone(), cx);
                                    })),
                            ),
                    )
                    .child(
                        Label::new(format!("Line {}", comment.row + 1))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.go_to_comment(&shown, window, cx);
                    }))
                    .into_any_element()
            }
            Row::Add(spot) => line
                .pl(rems(1.75))
                .child(self.render_add(spot, index, cx))
                .into_any_element(),
        }
    }

    /// A button that turns into a field for the title of a new task.
    pub(crate) fn render_add(
        &self,
        spot: &Spot,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let typing = Typing::NewTask(spot.clone());
        if let Some(typed) = self.typed_text(&typing, cx) {
            return typed;
        }
        let selector = match spot {
            Spot::Status(name) => format!("add-to-{name}"),
            _ => format!("add-to-{index}"),
        };
        div()
            .debug_selector(move || selector)
            .child(
                Button::new(("add-to", index), "Add Task")
                    .label_size(LabelSize::Small)
                    .color(Color::Muted)
                    .start_icon(
                        Icon::new(IconName::Plus)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.start_typing(typing.clone(), "", window, cx);
                    })),
            )
            .into_any_element()
    }

    pub(crate) fn render_task_row(
        &mut self,
        task: &Task,
        index: usize,
        indent: Rems,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = task.id.clone();
        let (clicked, pressed, selector) = (id.clone(), id.clone(), id.clone());
        let is_done = self.store.read(cx).is_done(task);
        let colors = cx.theme().colors();
        let element = ElementId::of(&task.context)
            .filter(|_| match self.page {
                Page::List => self.group != Group::Element,
                Page::Board => true,
                Page::Breakdown => false,
            })
            .map(|it| self.element_label(&it));
        h_flex()
            .id(("task", index))
            .debug_selector(move || format!("task-{selector}"))
            .w_full()
            .h_7()
            .px_2()
            .pl(indent)
            .gap_2()
            .overflow_hidden()
            .rounded_sm()
            .cursor_pointer()
            .hover(|it| it.bg(colors.element_hover))
            .when(self.selected.as_ref() == Some(&id), |it| {
                it.bg(colors.element_selected)
            })
            .child(
                div().flex_none().w(rems(5.)).child(
                    Label::new(id)
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .single_line(),
                ),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(task.title.clone())
                        .truncate()
                        .when(is_done, |it| it.color(Color::Muted)),
                ),
            )
            .children(self.render_facts(task, cx))
            .children(element.map(|it| {
                Label::new(it)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .single_line()
            }))
            .when(self.group != Group::Status, |it| {
                let status = Label::new(task.status.clone());
                it.child(status.size(LabelSize::XSmall).single_line())
            })
            .on_drag(Self::dragged(task), |dragged: &DraggedTask, _, _, cx| {
                let title = dragged.title.clone();
                cx.new(|_| DragPreview(title))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.select(&clicked, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let groups = this.task_choices(&pressed, cx);
                    this.open_menu(groups, event.position, window, cx);
                }),
            )
            .into_any_element()
    }
}
