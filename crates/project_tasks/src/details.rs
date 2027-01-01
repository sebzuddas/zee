//! Everything about the task that is selected, where each field can be changed.

use engineering_workbench::{MenuChoice, choice_menu, editable_value};
use serde_json::json;
use ui::{Tooltip, prelude::*};

use crate::{
    calendar::date_menu,
    task_file::Task,
    tasks_view::{ElementId, Field, TasksView, Typing, in_order},
};

fn is_address(reference: &str) -> bool {
    reference.starts_with("https://") || reference.starts_with("http://")
}

impl TasksView {
    fn label(text: &'static str) -> Label {
        Label::new(text).size(LabelSize::Small).color(Color::Muted)
    }

    fn render_field(
        &self,
        task: &Task,
        field: Field,
        text: String,
        empty: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let typing = Typing::Field(task.id.clone(), field);
        if let Some(typed) = self.typed_text(&typing, cx) {
            return typed;
        }
        let shown = match text.is_empty() {
            true => Label::new(empty).color(Color::Placeholder),
            false => Label::new(text.clone()),
        };
        let name = format!("{field:?}");
        div()
            .w_full()
            .debug_selector({
                let name = name.clone();
                move || format!("field-{name}")
            })
            .child(
                editable_value(SharedString::from(name), shown, cx).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.start_typing(typing.clone(), &text, window, cx);
                    },
                )),
            )
            .into_any_element()
    }

    /// A link with a button that takes it away.
    fn render_link(
        &self,
        id: String,
        text: SharedString,
        go: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        remove: impl Fn(&mut Task) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let task = self.selected.clone().unwrap_or_default();
        let selector = id.clone();
        h_flex()
            .w_full()
            .gap_1()
            .child(
                div()
                    .id(SharedString::from(id.clone()))
                    .debug_selector(move || selector)
                    .flex_1()
                    .min_w_0()
                    .cursor_pointer()
                    .child(Label::new(text).color(Color::Accent).truncate())
                    .on_click(cx.listener(move |this, _, window, cx| go(this, window, cx))),
            )
            .child(
                IconButton::new(SharedString::from(format!("remove-{id}")), IconName::Close)
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text("Remove from the Task"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change(&task, remove.clone(), cx);
                    })),
            )
            .into_any_element()
    }

    fn dependency_choices(&self, task: &Task, cx: &Context<Self>) -> Vec<MenuChoice> {
        let store = self.store.read(cx);
        let others = store.tasks().iter().map(|it| &it.task);
        let others = others.filter(|it| it.id != task.id && !task.dependencies.contains(&it.id));
        others
            .map(|other| {
                let (id, added) = (task.id.clone(), other.id.clone());
                let waits = store.depends_on(&other.id, &task.id);
                Self::choice(
                    format!("{} {}", other.id, other.title),
                    cx,
                    move |this, _, cx| {
                        let added = added.clone();
                        this.change(
                            &id,
                            |it| {
                                it.dependencies.push(added);
                                in_order(&mut it.dependencies);
                            },
                            cx,
                        );
                    },
                )
                .unavailable(waits.then(|| format!("It waits for {} already.", task.id)))
            })
            .collect()
    }

    pub(crate) fn element_choices(
        &self,
        cx: &Context<Self>,
        choose: impl Fn(&mut Self, Option<ElementId>, &mut Context<Self>) + Clone + 'static,
    ) -> Vec<MenuChoice> {
        let none = choose.clone();
        let mut choices = vec![Self::choice("No Element", cx, move |this, _, cx| {
            none(this, None, cx)
        })];
        for system in &self.systems {
            for element in &system.work.elements {
                let id = ElementId {
                    system: system.file.clone(),
                    id: element.id.to_string(),
                };
                let choose = choose.clone();
                let label = match self.systems.len() {
                    1 => element.label(),
                    _ => format!("{} ({})", element.label(), system.file).into(),
                };
                choices.push(Self::choice(label, cx, move |this, _, cx| {
                    choose(this, Some(id.clone()), cx)
                }));
            }
        }
        choices
    }

    fn requirement_choices(&self, task: &Task, cx: &Context<Self>) -> Vec<MenuChoice> {
        let systems = self.systems.iter();
        // The element and the requirement of a task are in the same system.
        let systems = systems.filter(|it| {
            task.context.element.is_none() || task.context.system.as_ref() == Some(&it.file)
        });
        let items = systems.flat_map(|system| system.requirements().map(move |it| (system, it)));
        items
            .map(|(system, item)| {
                let (id, file, key) = (task.id.clone(), system.file.clone(), item.key.to_string());
                let statement: String = item.statement.chars().take(60).collect();
                Self::choice(format!("{key} {statement}"), cx, move |this, _, cx| {
                    let (file, key) = (file.clone(), key.clone());
                    this.change(
                        &id,
                        |it| {
                            it.context.system = Some(file);
                            it.context.requirement = Some(key);
                        },
                        cx,
                    );
                })
            })
            .collect()
    }

    pub(crate) fn render_details(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let store = self.store.read(cx);
        let task = store.task(self.selected.as_deref()?)?.task.clone();
        let id = task.id.clone();
        let statuses = store.statuses().iter().map(|status| {
            let (id, status) = (id.clone(), status.clone());
            let is_on = task.status == status;
            Self::choice(status.clone(), cx, move |this, _, cx| {
                let status = status.clone();
                this.change(&id, |it| it.status = status, cx);
            })
            .on(is_on)
        });
        let statuses = statuses.collect();
        let blockers = store.blockers(&task);
        let blocked = (!blockers.is_empty()).then(|| {
            let names: Vec<_> = blockers.iter().map(|it| it.id.as_str()).collect();
            let text = format!("Blocked until {} is done.", names.join(" and "));
            Label::new(text).size(LabelSize::Small).color(Color::Error)
        });
        let comment = task.context.comment.clone();
        let (found, are_read) = (store.comment_of(&id).cloned(), store.are_comments_read());
        let code = comment.map(|file| match found {
            Some(comment) => self.render_link(
                "task-comment".into(),
                format!("{file}, line {}", comment.row + 1).into(),
                move |this, window, cx| this.go_to_comment(&comment, window, cx),
                |it| it.context.comment = None,
                cx,
            ),
            None if !are_read => Self::label("Reading the code…").into_any_element(),
            None => Label::new(format!("The comment in {file} is gone."))
                .size(LabelSize::Small)
                .color(Color::Warning)
                .into_any_element(),
        });

        let owners = self.owners(cx).into_iter().map(|owner| {
            let id = id.clone();
            let is_on = task.assignees.contains(&owner);
            Self::choice(owner.clone(), cx, move |this, _, cx| {
                let owner = owner.clone();
                this.change(&id, |it| it.assignees = vec![owner], cx);
            })
            .on(is_on)
        });
        let owners: Vec<_> = owners.collect();
        let dependencies: Vec<_> = task
            .dependencies
            .iter()
            .map(|other| {
                let found = self.store.read(cx).task(other);
                let title = found.map_or("is gone", |it| it.task.title.as_str());
                let text = format!("{other} {title}").into();
                let (shown, removed) = (other.clone(), other.clone());
                self.render_link(
                    format!("depends-on-{other}"),
                    text,
                    move |this, _, cx| this.select(&shown, cx),
                    move |it| it.dependencies.retain(|it| *it != removed),
                    cx,
                )
            })
            .collect();
        let files: Vec<_> = task
            .references
            .iter()
            .map(|file| {
                let (shown, removed) = (file.clone(), file.clone());
                self.render_link(
                    format!("task-file-{file}"),
                    file.clone().into(),
                    move |this, window, cx| match is_address(&shown) {
                        true => cx.open_url(&shown),
                        false => this.go_to_file(&shown, window, cx),
                    },
                    move |it| it.references.retain(|it| *it != removed),
                    cx,
                )
            })
            .collect();
        let context = &task.context;
        let part = context.part.clone().zip(context.design.clone());
        let part = part.map(|(part, design)| {
            let reference = context.reference.clone();
            let name = part.clone();
            self.render_link(
                "task-part".into(),
                format!("{part} in {design}").into(),
                move |this, window, cx| match &reference {
                    Some(reference) => {
                        this.go_to_item(&design, name.clone(), reference.clone(), window, cx)
                    }
                    None => this.go_to_file(&design, window, cx),
                },
                |it| {
                    it.context.part = None;
                    it.context.design = None;
                    it.context.reference = None;
                },
                cx,
            )
        });
        let requirement = context.requirement.clone().zip(context.system.clone());
        let requirement = requirement.map(|(key, system)| {
            let text = match self.statement(context) {
                Some(statement) => format!("{key} {statement}"),
                None => key.clone(),
            };
            self.render_link(
                "task-requirement".into(),
                text.into(),
                move |this, window, cx| {
                    let reference = json!({ "key": key }).to_string();
                    this.go_to_item(&system, key.clone(), reference, window, cx);
                },
                |it| {
                    it.context.requirement = None;
                    if it.context.element.is_none() {
                        it.context.system = None;
                    }
                },
                cx,
            )
        });
        let element = ElementId::of(context).map(|it| self.element_label(&it));
        let element = element.unwrap_or_else(|| "No Element".into());
        let moved = id.clone();
        let elements = self.element_choices(cx, move |this, element, cx| {
            this.set_element(&moved, element, cx);
        });
        let requirements = self.requirement_choices(&task, cx);
        let others = self.dependency_choices(&task, cx);
        let menu_id = id.clone();
        let agent = self.render_agent(&task, cx);

        let section = |label: &'static str| v_flex().w_full().gap_0p5().child(Self::label(label));
        let title = self.render_field(&task, Field::Title, task.title.clone(), "", cx);
        let owner = task.assignees.join(", ");
        let owner = self.render_field(&task, Field::Owner, owner, "Nobody", cx);
        let (this, dated) = (cx.weak_entity(), task.id.clone());
        let date = date_menu(
            "task-due-date",
            task.due_date.as_deref(),
            move |date, _, cx| {
                let changed = this.update(cx, |this, cx| {
                    this.change(&dated, |it| it.due_date = date, cx);
                });
                if let Err(error) = changed {
                    log::debug!("the tasks closed before the date was chosen: {error}");
                }
            },
        );
        let description = task.description.clone();
        let description = self.render_field(
            &task,
            Field::Description,
            description,
            "Say more about it",
            cx,
        );
        Some(
            v_flex()
                .id("task-details")
                .debug_selector(|| "task-details".into())
                .flex_none()
                .h_full()
                .w(rems(20.))
                .overflow_y_scroll()
                .p_3()
                .gap_3()
                .border_l_1()
                .border_color(cx.theme().colors().border)
                .bg(cx.theme().colors().panel_background)
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .child(Label::new(id).color(Color::Muted))
                        .child(
                            h_flex()
                                .child(
                                    IconButton::new("task-menu", IconName::Ellipsis)
                                        .icon_size(IconSize::Small)
                                        .tooltip(Tooltip::text("More"))
                                        .on_click(cx.listener(
                                            move |this, event: &gpui::ClickEvent, window, cx| {
                                                let groups = this.task_choices(&menu_id, cx);
                                                let position = event.position();
                                                this.open_menu(groups, position, window, cx);
                                            },
                                        )),
                                )
                                .child(
                                    IconButton::new("close-details", IconName::Close)
                                        .icon_size(IconSize::Small)
                                        .tooltip(Tooltip::text("Close Details"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.commit(cx);
                                            this.selected = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .child(title)
                .children(blocked)
                .child(section("Status").child(choice_menu(
                    "task-status",
                    task.status.clone(),
                    statuses,
                )))
                .child(
                    section("Owner").child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .child(owner)
                            .when(!owners.is_empty(), |it| {
                                it.child(choice_menu("task-owners", "", owners))
                            }),
                    ),
                )
                .children(agent.map(|it| section("Agent").child(it)))
                .child(section("Due Date").child(date))
                .child(
                    section("Depends On")
                        .children(dependencies)
                        .when(!others.is_empty(), |it| {
                            it.child(choice_menu("add-dependency", "Add…", others))
                        }),
                )
                .child(
                    section("Files").children(files).child(
                        div().debug_selector(|| "add-file".into()).child(
                            Button::new("add-file", "Add…")
                                .label_size(LabelSize::Small)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.choose_file(window, cx);
                                })),
                        ),
                    ),
                )
                .children(part.map(|it| section("Part").child(it)))
                .children(code.map(|it| section("Comment").child(it)))
                .when(!self.systems.is_empty(), |panel| {
                    panel
                        .child(
                            section("Requirement")
                                .children(requirement)
                                .child(choice_menu("task-requirements", "Choose…", requirements)),
                        )
                        .child(section("Work Breakdown").child(choice_menu(
                            "task-element",
                            element,
                            elements,
                        )))
                })
                .child(section("Description").child(description))
                .into_any_element(),
        )
    }

    pub(crate) fn set_element(
        &mut self,
        id: &str,
        element: Option<ElementId>,
        cx: &mut Context<Self>,
    ) {
        self.change(id, |it| put_in(it, element), cx);
    }

    fn choose_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let options = gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add".into()),
        };
        let folder = self.store.read(cx).root().to_path_buf();
        let chosen = workspace::choose_paths(Some(&folder), options, cx);
        let job = cx.spawn_in(window, async move |this, cx| {
            let Some(paths) = chosen.await?? else {
                return Ok(());
            };
            this.update(cx, |this, cx| {
                let store = this.store.read(cx);
                let outside = paths.iter().any(|it| !it.starts_with(store.root()));
                anyhow::ensure!(!outside, "Tasks can only have files of this project.");
                let files: Vec<_> = paths.iter().map(|it| store.relative(it)).collect();
                let add = |task: &mut Task| {
                    let new = files.into_iter();
                    let new: Vec<_> = new.filter(|it| !task.references.contains(it)).collect();
                    task.references.extend(new);
                };
                this.change(&id, add, cx);
                Ok(())
            })?
        });
        self.perform(job, cx);
    }
}

/// Puts a task into an element, or takes it out.
pub(crate) fn put_in(task: &mut Task, element: Option<ElementId>) {
    let context = &mut task.context;
    match element {
        Some(ElementId { system, id }) => {
            if context.system.as_ref() != Some(&system) {
                // The name of the requirement means something else there.
                context.requirement = None;
            }
            context.system = Some(system);
            context.element = Some(id);
        }
        None => {
            context.element = None;
            if context.requirement.is_none() {
                context.system = None;
            }
        }
    }
}
