//! Links something in a design of another workbench to a requirement or a part.

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use anyhow::{Context as _, Result};
use engineering_engine::{EngineSession, SaveMode};
use engineering_workbench::{
    BackgroundDesigns, LinkTarget, RequirementKeeper, SearchChoice, SearchPicker, numbers_in,
    open_in_background, search_picker, shown_number,
};
use futures::channel::oneshot;
use gpui::{
    App, AsyncApp, AsyncWindowContext, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Subscription, Task, WeakEntity, Window,
};
use project::{Project, ProjectPath};
use serde_json::json;
use ui::prelude::*;
use workspace::{ModalView, Workspace};

use crate::{
    system_view::{ItemKind, SystemView},
    words::Words,
};

pub(crate) const KEEPER: RequirementKeeper = RequirementKeeper {
    files: systems_of,
    link,
    show,
};

fn systems_of(project: &Project, cx: &App) -> Vec<ProjectPath> {
    let mut found = Vec::new();
    for worktree in project.visible_worktrees(cx) {
        let worktree = worktree.read(cx);
        // A folder that git ignores can be the whole project.
        let files = worktree.files(true, 0);
        let files = files.filter(|it| it.path.extension() == Some("sysml"));
        found.extend(files.map(|it| ProjectPath {
            worktree_id: worktree.id(),
            path: it.path.clone(),
        }));
    }
    found
}

struct OpenSystem {
    session: Entity<EngineSession>,
    abs_path: PathBuf,
    view: SystemView,
}

async fn open(
    project: &Entity<Project>,
    path: ProjectPath,
    cx: &mut AsyncApp,
) -> Result<OpenSystem> {
    let abs_path = project.read_with(cx, |project, cx| project.absolute_path(&path, cx));
    let session = open_in_background(project, path, cx).await?;
    let view = session.update(cx, |session, cx| session.query_as("view", json!({}), cx));
    Ok(OpenSystem {
        view: view.await?,
        session,
        abs_path: abs_path.context("The system is not in the project.")?,
    })
}

struct ChoiceModal {
    picker: Entity<SearchPicker>,
    _dismissed: Subscription,
}

impl EventEmitter<DismissEvent> for ChoiceModal {}
impl ModalView for ChoiceModal {}

impl Focusable for ChoiceModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.picker.focus_handle(cx)
    }
}

impl Render for ChoiceModal {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "link-choices".into())
            .child(self.picker.clone())
    }
}

/// The number of the choice that a person makes, or nothing if they close the list.
async fn choose(
    workspace: &WeakEntity<Workspace>,
    placeholder: &'static str,
    choices: Vec<(String, String)>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<usize>> {
    let (sender, chosen) = oneshot::channel();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, |window, cx| {
            let sender = Rc::new(RefCell::new(Some(sender)));
            let picker = search_picker(
                placeholder,
                move |text, _| {
                    let text = text.to_lowercase();
                    let found = choices.iter().enumerate().filter(|(_, (label, detail))| {
                        format!("{label} {detail}").to_lowercase().contains(&text)
                    });
                    let found = found.map(|(index, (label, detail))| SearchChoice {
                        id: index.to_string().into(),
                        label: label.clone().into(),
                        detail: detail.clone().into(),
                    });
                    Task::ready(Ok(found.collect()))
                },
                move |choice, _, _| {
                    let sender = sender.borrow_mut().take();
                    if let (Some(sender), Ok(index)) = (sender, choice.id.parse())
                        && sender.send(Some(index)).is_err()
                    {
                        log::debug!("nobody waits for the choice any more");
                    }
                },
                window,
                cx,
            );
            ChoiceModal {
                _dismissed: cx.subscribe(&picker, |_, _, _: &DismissEvent, cx| {
                    cx.emit(DismissEvent);
                }),
                picker,
            }
        });
    })?;
    Ok(chosen.await.ok().flatten())
}

fn link(
    target: LinkTarget,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    cx.spawn_in(window, async move |workspace, cx| {
        let linked = link_to_chosen(target, &project, &workspace, cx).await;
        if let Err(error) = linked {
            workspace.update(cx, |workspace, cx| {
                workspace.show_design_notice(format!("{error:#}"), cx);
            })?;
        }
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

async fn link_to_chosen(
    target: LinkTarget,
    project: &Entity<Project>,
    workspace: &WeakEntity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let paths = project.read_with(cx, |project, cx| systems_of(project, cx));
    let has_several = paths.len() > 1;
    let mut systems = Vec::new();
    for path in paths {
        systems.push(open(project, path, cx).await?);
    }
    let words = cx.update(|_, cx| Words::now(cx))?;
    let mut places = Vec::new();
    let mut choices = Vec::new();
    for (index, system) in systems.iter().enumerate() {
        let parts = system.view.items.iter();
        let parts = parts.filter(|it| it.kind == ItemKind::Part);
        let requirements = system.view.requirements().into_iter();
        let requirements = requirements.filter(|it| it.kind == ItemKind::Requirement);
        for item in requirements.chain(parts) {
            let label = match item.statement.is_empty() {
                true => item.key.to_string(),
                false => format!("{}: {}", item.key, item.statement),
            };
            let file = system.abs_path.file_name().unwrap_or_default();
            let detail = match has_several {
                true => file.to_string_lossy().into_owned(),
                false => words.kind(item.kind).into(),
            };
            choices.push((label, detail));
            places.push((index, item.key.clone(), item.kind));
        }
    }
    anyhow::ensure!(
        !choices.is_empty(),
        "This project has no requirements yet. Start a system in Systems Engineering first."
    );
    let chosen = choose(workspace, "Which requirement is it about?", choices, cx).await?;
    let Some((index, key, kind)) = chosen.and_then(|it| places.into_iter().nth(it)) else {
        return Ok(());
    };
    let system = systems.into_iter().nth(index);
    let system = system.context("The system closed.")?;

    let mut measure = None;
    if let Some((session, reading)) = target.reading.filter(|_| kind == ItemKind::Requirement) {
        let numbers = session.update(cx, |session, cx| {
            session.query(reading.command, reading.arguments.clone(), cx)
        });
        let numbers = numbers_in(&numbers.await?);
        let named: Vec<_> = numbers
            .into_iter()
            .map(|(pointer, value)| (number_name(&pointer), pointer, value))
            .collect();
        if !named.is_empty() {
            let numbers = named.iter().map(|(name, _, value)| {
                let value = shown_number(*value);
                (
                    format!("{} its {name}", words.to_check()),
                    format!("Now {value}"),
                )
            });
            let only_link = ("Only link it".to_owned(), String::new());
            let choices = std::iter::once(only_link).chain(numbers).collect();
            let chosen = choose(workspace, "Which number matters?", choices, cx).await?;
            let Some(chosen) = chosen else {
                return Ok(());
            };
            let number = chosen.checked_sub(1);
            measure = number
                .and_then(|it| named.into_iter().nth(it))
                .map(|(label, pointer, _)| {
                    json!({
                        "label": label,
                        "command": reading.command,
                        "arguments": reading.arguments,
                        "value": pointer,
                    })
                });
        }
    }

    let is_measured = measure.is_some();
    let link = json!({
        "item": key,
        "file": target.abs_path,
        "name": target.name,
        "reference": target.reference.map(|it| it.to_string()),
        "measure": measure,
    });
    add_link(project, &system, link, cx).await?;
    workspace.update_in(cx, |workspace, window, cx| {
        if is_measured {
            // The limits are typed there.
            let reference = json!({ "key": key }).to_string();
            workspace.show_design_item(system.abs_path, key.into(), reference, window, cx);
        }
        workspace.show_design_notice(
            match is_measured {
                true => format!(
                    "Type its limits under Designs and Files, and then click {}.",
                    words.to_check()
                ),
                false => format!("{} is linked.", target.name),
            },
            cx,
        );
    })
}

/// What a person calls the number at a JSON pointer, such as "length (mm)".
fn number_name(pointer: &str) -> String {
    // One thing is measured, but engines answer with a list.
    let pointer = pointer.strip_prefix("/items/0/").unwrap_or(pointer);
    let mut words: Vec<_> = pointer
        .split(['/', '_'])
        .filter(|it| !it.is_empty())
        .map(|it| it.replace("~1", "/").replace("~0", "~"))
        .collect();
    // A number after the name is its place in a list, which people count from one.
    let place = words.last().and_then(|it| it.parse::<usize>().ok());
    if place.is_some() {
        words.pop();
    }
    let unit = words.last().and_then(|it| match it.as_str() {
        "mm" => Some("mm"),
        "mm2" => Some("mm²"),
        "mm3" => Some("mm³"),
        "deg" => Some("°"),
        "g" => Some("g"),
        "kg" => Some("kg"),
        _ => None,
    });
    if unit.is_some() && words.len() > 1 {
        words.pop();
    }
    let mut name = words.join(" ");
    if let Some(place) = place {
        name = format!("{name} {}", place + 1);
    }
    match unit {
        Some(unit) => format!("{name} ({unit})"),
        None => name,
    }
}

async fn add_link(
    project: &Entity<Project>,
    system: &OpenSystem,
    link: serde_json::Value,
    cx: &mut AsyncApp,
) -> Result<()> {
    let session = &system.session;
    let is_hidden_and_saved = cx.update(|cx| {
        let path = project
            .read(cx)
            .project_path_for_absolute_path(&system.abs_path, cx);
        if !session.read(cx).has_unsaved_changes()
            && let Some(path) = path
        {
            // Text with unsaved changes would be lost.
            drop(project.update(cx, |project, cx| project.reserve_local_edit(&path, cx))?);
        }
        let designs = BackgroundDesigns::global(cx).read(cx);
        let hidden = designs.of_project(project, cx);
        let is_hidden = hidden
            .iter()
            .any(|it| it.read(cx).session() == Some(session));
        anyhow::Ok(is_hidden && !session.read(cx).has_unsaved_changes())
    })?;
    let linked = session.update(cx, |session, cx| session.run("link_design", link, cx));
    linked.await?;
    if is_hidden_and_saved {
        // Nobody would see that a system without a tab has changes to save.
        let saved = session.update(cx, |session, cx| session.save(SaveMode::Unfinished, cx));
        saved.await?;
    }
    Ok(())
}

fn show(
    name: SharedString,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<bool>> {
    let project = workspace.project().clone();
    let paths = systems_of(project.read(cx), cx);
    cx.spawn_in(window, async move |workspace, cx| {
        for path in paths {
            let system = open(&project, path, cx).await?;
            if system.view.item(&name).is_none() {
                continue;
            }
            workspace.update_in(cx, |workspace, window, cx| {
                let reference = json!({ "key": name }).to_string();
                workspace.show_design_item(system.abs_path, name.into(), reference, window, cx);
            })?;
            return Ok(true);
        }
        Ok(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_numbers_have_names_that_people_use() {
        for (pointer, name) in [
            ("/items/0/length_mm", "length (mm)"),
            ("/items/0/area_mm2", "area (mm²)"),
            ("/total/volume_mm3", "total volume (mm³)"),
            ("/items/0/center_mm/2", "center 3 (mm)"),
            ("/steepest_angle_deg", "steepest angle (°)"),
            ("/Length", "Length"),
            ("/a~1b", "a/b"),
        ] {
            assert_eq!(number_name(pointer), name);
        }
    }
}
