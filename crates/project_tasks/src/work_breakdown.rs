//! The work breakdown structure with the tasks of each element.

use engineering_workbench::MenuChoice;
use gpui::{MouseButton, MouseDownEvent};
use serde_json::json;
use ui::{Disclosure, prelude::*};

use crate::{
    details::put_in,
    systems::{Element, System},
    task_file::Task,
    tasks_view::{DragPreview, DraggedTask, ElementId, Spot, TasksView, Typing},
};

#[derive(Clone)]
struct DraggedElement {
    id: ElementId,
    title: SharedString,
}

/// An element and all that are below it.
fn with_below<'a>(elements: &'a [Element], id: &str) -> &'a [Element] {
    let Some(start) = elements.iter().position(|it| it.id == *id) else {
        return &[];
    };
    let rest = elements.get(start..).unwrap_or_default();
    let depth = rest.first().map_or(0, |it| it.depth);
    let below = rest.iter().skip(1).take_while(|it| it.depth > depth);
    rest.get(..1 + below.count()).unwrap_or_default()
}

impl TasksView {
    fn tasks_in(&self, element: &ElementId, cx: &App) -> Vec<Task> {
        let tasks = self.store.read(cx).tasks().iter().map(|it| &it.task);
        let tasks = tasks.filter(|it| ElementId::of(&it.context).as_ref() == Some(element));
        tasks.cloned().collect()
    }

    /// How many of the tasks in an element and below it are done, and how many there are.
    pub(crate) fn progress(&self, system: &System, id: &str, cx: &App) -> (usize, usize) {
        let elements = with_below(&system.work.elements, id);
        let store = self.store.read(cx);
        let tasks = store.tasks().iter().map(|it| &it.task).filter(|it| {
            it.context.system.as_ref() == Some(&system.file)
                && elements
                    .iter()
                    .any(|element| it.context.element.as_deref() == Some(&*element.id))
        });
        tasks.fold((0, 0), |(done, all), it| {
            (done + usize::from(store.is_done(it)), all + 1)
        })
    }

    pub(crate) fn render_breakdown(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let note = |text: SharedString| Label::new(text).color(Color::Muted);
        let page = v_flex()
            .id("work-breakdown")
            .debug_selector(|| "work-breakdown".into())
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .gap_1();
        if let Some(error) = &self.systems_error {
            return page.child(note(error.clone())).into_any_element();
        }
        if !self.are_systems_read {
            return page
                .child(note("Reading the system…".into()))
                .into_any_element();
        }
        if self.systems.is_empty() {
            let text = "The work breakdown comes from the parts of your system. Start a system in \
                        Systems Engineering to use it. The list and the board work without one.";
            return page.child(note(text.into())).into_any_element();
        }
        let shown = self.shown_tasks(cx);
        let mut index = 0;
        let mut rows = Vec::new();
        for system in self.systems.clone() {
            if self.systems.len() > 1 {
                let title = Label::new(system.file.clone()).color(Color::Muted);
                rows.push(div().pt_2().child(title).into_any_element());
            }
            self.render_system(&system, &shown, &mut index, &mut rows, cx);
        }
        page.children(rows).into_any_element()
    }

    fn render_system(
        &mut self,
        system: &System,
        shown: &[Task],
        index: &mut usize,
        rows: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let file = system.file.clone();
        if system.work.elements.is_empty() {
            let text = "Make an element of work for each part, and for project management, \
                        systems engineering, integration, and testing.";
            rows.push(
                v_flex()
                    .gap_2()
                    .items_start()
                    .child(Label::new(text).color(Color::Muted))
                    .child(
                        div().debug_selector(|| "create-breakdown".into()).child(
                            Button::new(
                                SharedString::from(format!("create-{file}")),
                                "Create from the Architecture",
                            )
                            .style(ButtonStyle::Outlined)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.change_breakdown(
                                        &file,
                                        "generate_breakdown",
                                        json!({}),
                                        cx,
                                    );
                                },
                            )),
                        ),
                    )
                    .into_any_element(),
            );
            return;
        }
        if !system.work.missing.is_empty() {
            let parts = system.work.missing.join(", ");
            let file = file.clone();
            rows.push(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        Icon::new(IconName::Warning)
                            .size(IconSize::Small)
                            .color(Color::Warning),
                    )
                    .child(Label::new(format!("No element of work yet for: {parts}")))
                    .child(
                        div().debug_selector(|| "add-missing".into()).child(
                            Button::new(SharedString::from(format!("add-missing-{file}")), "Add")
                                .label_size(LabelSize::Small)
                                .style(ButtonStyle::Outlined)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.change_breakdown(
                                        &file,
                                        "generate_breakdown",
                                        json!({}),
                                        cx,
                                    );
                                })),
                        ),
                    )
                    .into_any_element(),
            );
        }
        let mut closed_depth = None;
        for element in &system.work.elements {
            if closed_depth.is_some_and(|depth| element.depth > depth) {
                continue;
            }
            let key = SharedString::from(format!("element-{file}-{}", element.id));
            let is_open = !self.is_toggled(&key);
            closed_depth = (!is_open).then_some(element.depth);
            rows.push(self.render_element(system, element, key, is_open, cx));
            let id = ElementId {
                system: file.clone(),
                id: element.id.to_string(),
            };
            let indent = rems(element.depth as f32 * 1.25 + 2.75);
            let adds = Typing::NewElement(file.clone(), Some(element.id.clone()));
            if is_open {
                let tasks = shown
                    .iter()
                    .filter(|it| ElementId::of(&it.context).as_ref() == Some(&id));
                for task in tasks {
                    *index += 1;
                    rows.push(self.render_task_row(task, *index, indent, cx));
                }
            }
            for typing in [Typing::NewTask(Spot::Element(Some(id))), adds] {
                if let Some(typed) = self.typed_text(&typing, cx) {
                    rows.push(div().w_full().pl(indent).child(typed).into_any_element());
                }
            }
        }
        let adds = Typing::NewElement(file, None);
        rows.push(match self.typed_text(&adds, cx) {
            Some(typed) => typed,
            None => h_flex()
                .child(
                    div().debug_selector(|| "add-element".into()).child(
                        Button::new(
                            SharedString::from(format!("add-element-{}", system.file)),
                            "Add Element",
                        )
                        .label_size(LabelSize::Small)
                        .color(Color::Muted)
                        .start_icon(
                            Icon::new(IconName::Plus)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.start_typing(adds.clone(), "", window, cx);
                            },
                        )),
                    ),
                )
                .into_any_element(),
        });
    }

    fn render_element(
        &mut self,
        system: &System,
        element: &Element,
        key: SharedString,
        is_open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = ElementId {
            system: system.file.clone(),
            id: element.id.to_string(),
        };
        if let Some(typed) = self.typed_text(&Typing::ElementTitle(id.clone()), cx) {
            return typed;
        }
        let (done, all) = self.progress(system, &element.id, cx);
        let dragged = DraggedElement {
            id: id.clone(),
            title: element.label(),
        };
        let (pressed, onto, below, adds) = (id.clone(), id.clone(), id.clone(), id);
        let selector = element.id.clone();
        let toggled = key.clone();
        h_flex()
            .id(key.clone())
            .debug_selector(move || format!("element-{selector}"))
            .group("element")
            .w_full()
            .h_7()
            .flex_none()
            .px_2()
            .pl(rems(element.depth as f32 * 1.25 + 0.25))
            .gap_2()
            .rounded_sm()
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(|it| it.bg(cx.theme().colors().element_hover))
            .drag_over::<DraggedTask>(|it, _, _, cx| {
                it.border_color(cx.theme().colors().border_focused)
            })
            .drag_over::<DraggedElement>(|it, _, _, cx| {
                it.border_color(cx.theme().colors().border_focused)
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedTask, _, cx| {
                this.set_element(&dragged.id, Some(onto.clone()), cx);
            }))
            .on_drop(cx.listener(move |this, dragged: &DraggedElement, _, cx| {
                if dragged.id.system == below.system && dragged.id != below {
                    let to = json!({ "id": dragged.id.id, "parent": below.id });
                    this.change_breakdown(&below.system, "move_element", to, cx);
                }
            }))
            .child(
                Disclosure::new(SharedString::from(format!("open-{key}")), is_open)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle(toggled.clone(), cx))),
            )
            .child(Label::new(element.number.clone()).color(Color::Muted))
            .child(
                div()
                    .min_w_0()
                    .child(Label::new(element.title.clone()).truncate()),
            )
            .when(element.is_gone, |it| {
                it.child(
                    Label::new("Its part is gone")
                        .size(LabelSize::XSmall)
                        .color(Color::Warning),
                )
            })
            .child(div().flex_1())
            .when(all > 0, |it| {
                it.child(
                    Label::new(format!("{done} of {all} done"))
                        .size(LabelSize::XSmall)
                        .color(if done == all {
                            Color::Success
                        } else {
                            Color::Muted
                        }),
                )
            })
            .child(
                div()
                    .debug_selector({
                        let id = element.id.clone();
                        move || format!("add-below-{id}")
                    })
                    .child(
                        IconButton::new(SharedString::from(format!("add-{key}")), IconName::Plus)
                            .icon_size(IconSize::XSmall)
                            .tooltip(ui::Tooltip::text("Add Task Below"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let spot = Spot::Element(Some(adds.clone()));
                                this.start_typing(Typing::NewTask(spot), "", window, cx);
                            })),
                    ),
            )
            .on_drag(dragged, |dragged: &DraggedElement, _, _, cx| {
                let title = dragged.title.clone();
                cx.new(|_| DragPreview(title))
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let groups = this.choices_for_element(&pressed, cx);
                    this.open_menu(groups, event.position, window, cx);
                }),
            )
            .into_any_element()
    }

    fn choices_for_element(&self, id: &ElementId, cx: &Context<Self>) -> Vec<Vec<MenuChoice>> {
        let Some(system) = self.system(&id.system) else {
            return Vec::new();
        };
        let Some(element) = system.element(&id.id) else {
            return Vec::new();
        };
        let elements = system.work.elements.iter();
        let siblings = elements.filter(|it| it.parent == element.parent);
        let siblings: Vec<_> = siblings.map(|it| it.id.clone()).collect();
        let place = siblings.iter().position(|it| *it == element.id);
        let place = place.unwrap_or_default();
        let to = |label: &'static str, parent: Option<SharedString>, index: Option<usize>| {
            let id = id.clone();
            Self::choice(label, cx, move |this, _, cx| {
                let to = json!({ "id": id.id, "parent": parent, "index": index });
                this.change_breakdown(&id.system, "move_element", to, cx);
            })
        };
        let mut moves = Vec::new();
        if place > 0 {
            moves.push(to("Move Up", element.parent.clone(), Some(place - 1)));
        }
        if place + 1 < siblings.len() {
            moves.push(to("Move Down", element.parent.clone(), Some(place + 1)));
        }
        if let Some(above) = place.checked_sub(1).and_then(|it| siblings.get(it)) {
            moves.push(to("Move In", Some(above.clone()), None));
        }
        if let Some(parent) = element.parent.as_ref().and_then(|it| system.element(it)) {
            let uncles = system.work.elements.iter();
            let uncles = uncles.filter(|it| it.parent == parent.parent);
            let after = uncles.take_while(|it| it.id != parent.id).count() + 1;
            moves.push(to("Move Out", parent.parent.clone(), Some(after)));
        }

        let (task, below, renamed) = (id.clone(), id.clone(), id.clone());
        let title = element.title.clone();
        let adds = vec![
            Self::choice("Add Task Below", cx, move |this, window, cx| {
                let spot = Spot::Element(Some(task.clone()));
                this.start_typing(Typing::NewTask(spot), "", window, cx);
            }),
            Self::choice("Add Element Below", cx, move |this, window, cx| {
                let parent = Some(below.id.clone().into());
                let typing = Typing::NewElement(below.system.clone(), parent);
                this.start_typing(typing, "", window, cx);
            }),
            Self::choice("Rename", cx, move |this, window, cx| {
                let typing = Typing::ElementTitle(renamed.clone());
                this.start_typing(typing, &title, window, cx);
            }),
        ];
        let removed = id.clone();
        let mut ends = Vec::new();
        if element.is_gone {
            let kept = id.clone();
            ends.push(Self::choice(
                "Keep as Work of Its Own",
                cx,
                move |this, _, cx| {
                    let id = json!({ "id": kept.id });
                    this.change_breakdown(&kept.system, "keep_element", id, cx);
                },
            ));
        }
        let count = self.tasks_in(id, cx).len();
        let label = match count {
            0 => "Remove",
            _ => "Remove…",
        };
        ends.push(Self::choice(label, cx, move |this, window, cx| {
            if count == 0 {
                this.remove_element(&removed, None, cx);
                return;
            }
            // Its tasks are not lost, so the person says where they go.
            let element = removed.clone();
            let choices = this.element_choices(cx, move |this, to, cx| {
                if to.as_ref() != Some(&element) {
                    this.remove_element(&element, to, cx);
                }
            });
            let heading = format!("Move its {count} tasks to:");
            let heading = Self::choice(heading, cx, |_, _, _| {});
            let heading = heading.unavailable(Some("Choose where its tasks go."));
            let position = window.mouse_position();
            // The menu that this was chosen in closes first.
            cx.defer_in(window, move |this, window, cx| {
                this.open_menu(vec![vec![heading], choices], position, window, cx);
            });
        }));
        vec![adds, moves, ends]
    }

    fn remove_element(&mut self, id: &ElementId, to: Option<ElementId>, cx: &mut Context<Self>) {
        let tasks = self.tasks_in(id, cx).into_iter().map(|mut task| {
            put_in(&mut task, to.clone());
            (task.id.clone(), task)
        });
        let tasks: Vec<_> = tasks.collect();
        let moved = match tasks.is_empty() {
            true => gpui::Task::ready(Ok(())),
            false => self
                .store
                .update(cx, |store, cx| store.change_many(tasks, cx)),
        };
        let id = id.clone();
        let job = cx.spawn(async move |this, cx| {
            moved.await?;
            this.update(cx, |this, cx| {
                let removed = json!({ "id": id.id });
                this.change_breakdown(&id.system, "remove_element", removed, cx);
            })
        });
        self.perform(job, cx);
    }
}
