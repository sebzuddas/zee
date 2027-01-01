//! What speaks for a requirement: the designs that it is linked to, checks and their
//! results, and stages that a person validated.

use std::sync::Arc;

use anyhow::{Context as _, Result, ensure};
use engineering_workbench::{
    MenuChoice, beyond_limits, choice_menu, open_in_background, read_measure, shown_number,
};
use gpui::{AsyncApp, Entity};
use project::Project;
use serde_json::{Value, json};
use time::{OffsetDateTime, macros::format_description};
use ui::{Tooltip, prelude::*};
use workspace::Workspace;

use crate::{
    details::{section, small},
    system_view::{DesignLink, Stage, SystemView},
    systems_canvas::{Field, Place, SystemsCanvas},
    words::Words,
};

/// Who decides something, and when.
fn signed(mut arguments: Value) -> Value {
    let by = std::env::var("USER").unwrap_or_else(|_| "Somebody".into());
    let format = format_description!("[year]-[month]-[day] [hour]:[minute] UTC");
    let at = OffsetDateTime::now_utc().format(format);
    arguments["by"] = by.into();
    arguments["at"] = at.unwrap_or_default().into();
    arguments
}

/// Measures the designs that a requirement is linked to. Gives an error if that
/// says nothing about the requirement.
pub(crate) async fn measure(
    project: &Entity<Project>,
    links: Vec<DesignLink>,
    cx: &mut AsyncApp,
) -> Result<(bool, String)> {
    let mut passed = true;
    let mut notes = Vec::new();
    for link in links {
        let Some(measured) = link.measure.filter(|it| it.has_limits()) else {
            continue;
        };
        let file = &link.file;
        let path = project.read_with(cx, |project, cx| {
            project.project_path_for_absolute_path(&link.path, cx)
        });
        let path = path.with_context(|| format!("{file} is not in this project."))?;
        let session = open_in_background(project, path, cx).await?;
        session.update(cx, |it, cx| it.check_disk(cx)).await?;
        let is_saved = session.read_with(cx, |session, _| !session.has_unsaved_changes());
        ensure!(
            is_saved,
            "Save {file} first, so that the result is about the saved file."
        );
        let what = format!("{} of {} in {file}", measured.label, link.name);
        let problem = match read_measure(&session, &measured.measure, cx).await {
            Ok(value) => match beyond_limits(&measured.measure, value) {
                Some(problem) => problem,
                None => {
                    notes.push(format!("{what}: it is {}.", shown_number(value)));
                    continue;
                }
            },
            Err(error) => format!("it cannot be measured any more: {error:#}"),
        };
        passed = false;
        notes.push(format!("{what}: {problem}."));
    }
    ensure!(
        !notes.is_empty(),
        "There is no number with a limit to check."
    );
    Ok((passed, notes.join(" ")))
}

impl SystemsCanvas {
    /// Results are out of date when a design changes, which the engine of the system
    /// does not notice.
    pub(crate) fn handle_project_event(
        &mut self,
        project: Entity<Project>,
        event: &project::Event,
        cx: &mut Context<Self>,
    ) {
        let project::Event::WorktreeUpdatedEntries(worktree, changes) = event else {
            return;
        };
        let (Some(view), Some(worktree)) =
            (&self.view, project.read(cx).worktree_for_id(*worktree, cx))
        else {
            return;
        };
        let worktree = worktree.read(cx);
        let mut changed = changes.iter().map(|(path, _, _)| worktree.absolutize(path));
        if !changed.any(|path| view.evidence.designs.iter().any(|it| it.path == path)) {
            return;
        }
        let Some(session) = self.design.read(cx).session().cloned() else {
            return;
        };
        let version = session.read(cx).design_version();
        let view = session.update(cx, |session, cx| {
            session.query_as::<SystemView>("view", json!({}), cx)
        });
        cx.spawn(async move |this, cx| {
            let view = view.await?;
            this.update(cx, |this, cx| {
                // A later change brings its own view.
                if session.read(cx).design_version() == version {
                    this.show_view(Arc::new(view), cx);
                }
            })
        })
        .detach_and_log_err(cx);
    }

    /// Checks requirements one after the other and keeps the results.
    pub(crate) fn check(&mut self, keys: Vec<SharedString>, cx: &mut Context<Self>) {
        self.commit(cx);
        let Some(view) = self.view.clone() else {
            return;
        };
        let project = self.design.read(cx).project().clone();
        self.checking = Some(cx.spawn(async move |this, cx| {
            for key in keys {
                let links = view.designs_of(&key).cloned().collect();
                let measured = measure(&project, links, cx).await;
                let recorded = this.update(cx, |this, cx| match measured {
                    Ok((passed, note)) => {
                        let result = json!({ "item": key, "passed": passed, "note": note });
                        Some(this.change("record_result", signed(result), cx))
                    }
                    Err(error) => {
                        let error = error.context(format!("{key} was not checked"));
                        let design = this.design.clone();
                        design.update(cx, |design, cx| design.show_error(&error, cx));
                        None
                    }
                });
                match recorded {
                    Ok(Some(recorded)) => {
                        recorded.await;
                    }
                    Ok(None) => break,
                    Err(closed) => return log::debug!("the system closed: {closed}"),
                }
            }
            let done = this.update(cx, |this, cx| {
                this.checking = None;
                cx.notify();
            });
            if let Err(closed) = done {
                log::debug!("the system closed: {closed}");
            }
        }));
        cx.notify();
    }

    pub(crate) fn render_check(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        keys: Vec<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_checking = self.checking.is_some();
        let label = match is_checking {
            true => Words::now(cx).checking().into(),
            false => label.into(),
        };
        let check = Button::new(id, label)
            .style(ButtonStyle::Outlined)
            .label_size(LabelSize::Small)
            .disabled(is_checking)
            .tooltip(Tooltip::text(
                "Measure the linked designs and keep the result",
            ))
            .on_click(cx.listener(move |this, _, _, cx| this.check(keys.clone(), cx)));
        div()
            .debug_selector(move || id.into())
            .child(check)
            .into_any_element()
    }

    pub(crate) fn limits_command(
        &self,
        index: usize,
        field: Field,
        text: &str,
    ) -> Option<(&'static str, Value)> {
        let link = self.view.as_ref()?.evidence.designs.get(index)?;
        let measure = &link.measure.as_ref()?.measure;
        // A person can type the unit as well.
        let number = text.split_whitespace().next();
        let typed = match number.map(|it| (it, it.parse::<f64>())) {
            None => Value::Null,
            Some((_, Ok(number))) => json!(number),
            Some((text, Err(_))) => text.into(),
        };
        let (mut at_least, mut at_most) = (json!(measure.at_least), json!(measure.at_most));
        let changed = match field {
            Field::AtLeast(_) => &mut at_least,
            _ => &mut at_most,
        };
        if *changed == typed {
            return None;
        }
        *changed = typed;
        let arguments = json!({
            "item": link.item,
            "file": link.file,
            "name": link.name,
            "at_least": at_least,
            "at_most": at_most,
        });
        Some(("set_limits", arguments))
    }

    pub(crate) fn render_designs(
        &self,
        key: &SharedString,
        view: &SystemView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let links = view.evidence.designs.iter().enumerate();
        let links = links.filter(|(_, it)| it.item == *key);
        let rows = links.map(|(index, link)| self.render_design(index, link, cx));
        let rows: Vec<_> = rows.collect();
        let hint = rows.is_empty().then(|| {
            small("Right-click something in a design and choose Link to Requirement.")
                .color(Color::Placeholder)
        });
        section("Designs and Files")
            .children(rows)
            .children(hint)
            .into_any_element()
    }

    fn render_design(&self, index: usize, link: &DesignLink, cx: &mut Context<Self>) -> AnyElement {
        let shown = link.clone();
        let go = Button::new(
            SharedString::from(format!("design-{index}")),
            match link.reference {
                Some(_) => format!("{} in {}", link.name, link.file),
                None => link.file.to_string(),
            },
        )
        .label_size(LabelSize::Small)
        .color(Color::Accent)
        .tooltip(Tooltip::text(match link.reference {
            Some(_) => "Go to It in Its Design",
            None => "Open This File",
        }))
        .on_click(cx.listener(move |_, _, window, cx| {
            let Some(workspace) = Workspace::for_window(window, cx) else {
                return;
            };
            let (path, name) = (shown.path.clone(), shown.name.to_string());
            workspace.update(cx, |workspace, cx| match shown.reference.clone() {
                Some(reference) => workspace.show_design_item(path, name, reference, window, cx),
                None => workspace.go_to_file(path, window, cx),
            });
        }));
        let removed = json!({ "item": link.item, "file": link.file, "name": link.name });
        let remove = IconButton::new(
            SharedString::from(format!("remove-design-{index}")),
            IconName::Close,
        )
        .icon_size(IconSize::XSmall)
        .tooltip(Tooltip::text("Remove This Link"))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.change("unlink_design", removed.clone(), cx).detach();
        }));
        let limits = link.measure.as_ref().map(|it| {
            let text = |limit: Option<f64>| limit.map(|it| it.to_string()).unwrap_or_default();
            let mut limit = |field, limit: Option<f64>| {
                let text = text(limit).into();
                self.render_field(&link.item, field, Place::Panel, text, "None", cx)
            };
            let at_least = limit(Field::AtLeast(index), it.measure.at_least);
            let at_most = limit(Field::AtMost(index), it.measure.at_most);
            let row = |name: &'static str, field| {
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(small(name).color(Color::Muted))
                    .child(div().flex_1().child(field))
            };
            v_flex()
                .w_full()
                .pl_2()
                .child(small(it.label.clone()))
                .child(row("At Least", at_least))
                .child(row("At Most", at_most))
        });
        let missing = link
            .is_missing
            .then(|| small(format!("{} is gone.", link.file)).color(Color::Error));
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .child(
                        div()
                            .debug_selector(move || format!("design-{index}"))
                            .child(go),
                    )
                    .child(remove),
            )
            .children(missing)
            .children(limits)
            .into_any_element()
    }

    pub(crate) fn render_result(
        &self,
        key: &SharedString,
        view: &SystemView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let result = view.result_of(key).map(|it| {
            let (text, color) = match (it.passed, it.changes.is_empty()) {
                (true, true) => ("Passed", Color::Success),
                (false, true) => ("Failed", Color::Error),
                (true, false) => ("Out of Date (Was Passed)", Color::Warning),
                (false, false) => ("Out of Date (Was Failed)", Color::Warning),
            };
            let changes = (!it.changes.is_empty())
                .then(|| small(format!("Changed since: {}", it.changes.join(", "))));
            let note = (!it.note.is_empty()).then(|| small(it.note.clone()));
            v_flex()
                .w_full()
                .child(Label::new(text).color(color))
                .children(changes)
                .children(note)
                .child(small(format!("{}, {}", it.by, it.at)).color(Color::Muted))
        });
        let mark = |label: &'static str, passed: bool| -> MenuChoice {
            let item = key.clone();
            Self::choice(label, cx, move |this, _, cx| {
                let result = json!({ "item": item, "passed": passed, "note": "Marked by hand." });
                this.change("record_result", signed(result), cx).detach();
            })
        };
        let marks = vec![mark("Passed", true), mark("Failed", false)];
        let check = view.is_measured(key).then(|| {
            self.render_check(
                "check-item",
                Words::now(cx).to_check(),
                vec![key.clone()],
                cx,
            )
        });
        section("Result")
            .children(result)
            .child(h_flex().gap_1().children(check).child(choice_menu(
                "mark-result",
                "Mark as",
                marks,
            )))
            .into_any_element()
    }

    /// Whether a person validated a stage, and what changed since.
    pub(crate) fn render_validation(
        &self,
        stage: Stage,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let view = self.view.as_ref()?;
        let validation = view.validation_of(stage);
        let (status, detail, color, label) = match validation {
            None => (
                "Not Validated",
                "Validate it when it says what you want.".to_owned(),
                Color::Muted,
                "Validate",
            ),
            Some(it) if it.changes.is_empty() => (
                "Validated",
                format!("{}, {}", it.by, it.at),
                Color::Success,
                "Withdraw",
            ),
            Some(it) => (
                "Needs Another Look",
                format!("Changed since {}: {}", it.at, it.changes.join(", ")),
                Color::Warning,
                "Validate Again",
            ),
        };
        let button = Button::new("validate", label)
            .style(ButtonStyle::Outlined)
            .label_size(LabelSize::Small)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.commit(cx);
                let arguments = json!({ "stage": stage });
                let (command, arguments) = match label {
                    "Withdraw" => ("withdraw_validation", arguments),
                    _ => ("validate", signed(arguments)),
                };
                this.change(command, arguments, cx).detach();
            }));
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .px_4()
                .py_1()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(small(status).color(color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(small(detail).color(Color::Muted).truncate()),
                )
                .child(div().debug_selector(|| "validate".into()).child(button))
                .into_any_element(),
        )
    }
}
