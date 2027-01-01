//! What connects designs to the requirements of a project, wherever those are
//! kept: linking something in a design to one, and measuring designs for them.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use engineering_engine::EngineSession;
use gpui::{
    App, AsyncApp, Entity, FocusHandle, Global, SharedString, Task, WeakEntity, Window, actions,
};
use project::{Project, ProjectPath};
use serde_json::Value;
use settings::Measure;
use ui::ContextMenu;
use util::ResultExt as _;
use workspace::Workspace;

use crate::MenuChoice;

actions!(
    engineering_workbench,
    [
        /// Links what is selected in a design to a requirement.
        LinkToRequirement,
    ]
);

/// A command that reads numbers of something from its design.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub command: &'static str,
    pub arguments: Value,
}

/// A file, or something in a design, that a person wants to link to a requirement.
#[derive(Clone)]
pub struct LinkTarget {
    pub abs_path: PathBuf,
    pub name: SharedString,
    /// Lets the workbench find it again. A whole file has none.
    pub reference: Option<Value>,
    pub reading: Option<(Entity<EngineSession>, Reading)>,
}

/// The workbench that keeps the requirements of a project.
#[derive(Clone, Copy)]
pub struct RequirementKeeper {
    /// The files of a project that have requirements.
    pub files: fn(&Project, &App) -> Vec<ProjectPath>,
    pub link: fn(LinkTarget, &mut Workspace, &mut Window, &mut gpui::Context<Workspace>),
    /// Shows a requirement by its name, and tells whether there is one.
    pub show: fn(
        SharedString,
        &mut Workspace,
        &mut Window,
        &mut gpui::Context<Workspace>,
    ) -> Task<Result<bool>>,
    /// Measures the designs of a requirement in a file, without keeping the result.
    /// None if it has nothing that can be measured.
    pub check: fn(
        Entity<Project>,
        ProjectPath,
        SharedString,
        &mut App,
    ) -> Task<Result<Option<(bool, String)>>>,
}

impl Global for RequirementKeeper {}

impl RequirementKeeper {
    pub fn register(self, cx: &mut App) {
        cx.set_global(self);
    }

    pub fn get(cx: &App) -> Option<Self> {
        cx.try_global::<Self>().copied()
    }
}

/// Links the selection of a design to a requirement.
pub fn link_to_requirement(focus_handle: &FocusHandle) -> MenuChoice {
    let focus_handle = focus_handle.clone();
    MenuChoice::new("Link to Requirement…", move |window, cx| {
        window.focus(&focus_handle, cx);
        focus_handle.dispatch_action(&LinkToRequirement, window, cx);
    })
}

/// Whether a person can link a whole file: the project has requirements, and the
/// file is not where they are kept.
pub fn can_link_file(abs_path: &Path, project: &Project, cx: &App) -> bool {
    let Some(keeper) = RequirementKeeper::get(cx) else {
        return false;
    };
    let systems = (keeper.files)(project, cx).into_iter();
    let mut systems = systems
        .filter_map(|it| project.absolute_path(&it, cx))
        .peekable();
    systems.peek().is_some() && systems.all(|it| it != abs_path)
}

pub fn add_file_link(
    menu: ContextMenu,
    abs_path: PathBuf,
    workspace: WeakEntity<Workspace>,
) -> ContextMenu {
    menu.entry("Link to Requirement…", None, move |window, cx| {
        let Some(keeper) = RequirementKeeper::get(cx) else {
            return;
        };
        let name = abs_path.file_name().unwrap_or_default().to_string_lossy();
        let target = LinkTarget {
            name: name.into_owned().into(),
            abs_path: abs_path.clone(),
            reference: None,
            reading: None,
        };
        let linked = workspace.update(cx, |workspace, cx| {
            (keeper.link)(target, workspace, window, cx)
        });
        linked.log_err();
    })
}

/// Reads the number of a measure from its design.
pub async fn read_measure(
    session: &Entity<EngineSession>,
    measure: &Measure,
    cx: &mut AsyncApp,
) -> Result<f64> {
    let arguments = match &measure.arguments {
        Value::Null => Value::Object(Default::default()),
        arguments => arguments.clone(),
    };
    let reply = session.update(cx, |session, cx| {
        session.query(&measure.command, arguments, cx)
    });
    let reply = reply.await?;
    let value = reply.pointer(&measure.value);
    let value =
        value.with_context(|| format!("{} has no value at {}", measure.command, measure.value))?;
    number(value).with_context(|| format!("{} is not a number", measure.value))
}

/// Some engines write numbers with a unit.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.split_whitespace().next()?.parse().ok(),
        _ => None,
    }
}

/// The numbers in the reply of a command, by their JSON pointers.
pub fn numbers_in(reply: &Value) -> Vec<(String, f64)> {
    fn collect(value: &Value, path: &str, found: &mut Vec<(String, f64)>) {
        match value {
            Value::Object(values) => {
                for (name, value) in values {
                    let name = name.replace('~', "~0").replace('/', "~1");
                    collect(value, &format!("{path}/{name}"), found);
                }
            }
            Value::Array(values) => {
                for (index, value) in values.iter().enumerate() {
                    collect(value, &format!("{path}/{index}"), found);
                }
            }
            _ => found.extend(number(value).map(|number| (path.to_owned(), number))),
        }
    }
    let mut found = Vec::new();
    collect(reply, "", &mut found);
    found
}

/// A length that was typed as 3 can come back as 2.9999999.
fn tolerance(limit: f64) -> f64 {
    limit.abs().max(1e-3) * 1e-6
}

pub fn shown_number(value: f64) -> f64 {
    (value * 1e6).round() / 1e6
}

/// Why a value is not within the limits of a measure.
pub fn beyond_limits(measure: &Measure, value: f64) -> Option<String> {
    let shown = shown_number(value);
    if let Some(limit) = measure.at_least
        && (value.is_nan() || value < limit - tolerance(limit))
    {
        return Some(format!("it is {shown}, not at least {limit}"));
    }
    if let Some(limit) = measure.at_most
        && (value.is_nan() || value > limit + tolerance(limit))
    {
        return Some(format!("it is {shown}, not at most {limit}"));
    }
    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn test_limits_allow_for_rounding() {
        let measure = Measure {
            command: "inspect".into(),
            arguments: Value::Null,
            value: "/wall".into(),
            at_least: Some(3.0),
            at_most: Some(5.0),
        };
        assert_eq!(beyond_limits(&measure, 2.999_999_9), None);
        assert_eq!(beyond_limits(&measure, 5.0), None);
        let thin = beyond_limits(&measure, 2.0);
        assert_eq!(thin.as_deref(), Some("it is 2, not at least 3"));
        assert!(beyond_limits(&measure, 5.1).is_some());
        assert!(beyond_limits(&measure, f64::NAN).is_some());
    }

    #[test]
    fn test_finds_the_numbers_of_a_reply() {
        let reply = json!({ "edge": { "length": 2.5, "a/b": ["3 mm", "round"] }, "ok": true });
        let mut numbers = numbers_in(&reply);
        numbers.sort_by(|one, other| one.0.cmp(&other.0));
        assert_eq!(
            numbers,
            [
                ("/edge/a~1b/0".to_owned(), 3.),
                ("/edge/length".to_owned(), 2.5)
            ]
        );
        for (pointer, value) in numbers {
            assert_eq!(number(reply.pointer(&pointer).unwrap()), Some(value));
        }
    }
}
