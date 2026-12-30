//! Decisions that the person holds: what agents are told about them, and the
//! check after each change.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, bail, ensure};
use engineering_engine::{AgentRequest, EngineSession};
use engineering_workbench::AgentRules;
use gpui::{App, AsyncApp, Entity, WeakEntity};
use project::Project;
use serde_json::Value;
use settings::{HeldDecision, Measure, Settings as _};

use crate::{
    AgentServer, Conversation,
    activity::Event,
    command_tools::{record_on, require_only_reads},
    notes::notes_folder,
    path_in_project,
};

fn held_in(project: &Entity<Project>, cx: &App) -> Vec<HeldDecision> {
    let Some(folder) = notes_folder(project, cx) else {
        return Vec::new();
    };
    let rules = AgentRules::get_global(cx);
    rules.held_decisions(&folder).cloned().collect()
}

/// What agents are told about the held decisions of a project.
pub(crate) fn describe(project: &Entity<Project>, cx: &App) -> Vec<String> {
    let held = held_in(project, cx).into_iter();
    held.map(|held| {
        let design = held.design.map_or(String::new(), |it| format!(" ({it})"));
        format!("{}: {}{design}", held.name, held.text)
    })
    .collect()
}

pub(crate) fn describe_measure(measure: &Measure) -> String {
    let limits = [("at least", measure.at_least), ("at most", measure.at_most)];
    let limits = limits
        .into_iter()
        .filter_map(|(name, limit)| Some(format!("{name} {}", limit?)));
    let limits = limits.collect::<Vec<_>>().join(" and ");
    format!("{} {} is {limits}", measure.command, measure.value)
}

/// The measure runs on its own later, so it must not need anyone's permission.
pub(crate) fn require_reading(
    server: &WeakEntity<AgentServer>,
    session: &Entity<EngineSession>,
    measure: &Measure,
    cx: &mut AsyncApp,
) -> Result<()> {
    ensure!(
        measure.at_least.is_some() || measure.at_most.is_some(),
        "Give the measure a limit: `at_least`, `at_most`, or both."
    );
    require_only_reads(server, session, &measure.command, &measure.arguments, cx)
}

pub(crate) async fn read(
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
    // Some engines write numbers with a unit.
    let number = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text
            .split_whitespace()
            .next()
            .and_then(|it| it.parse().ok()),
        _ => None,
    };
    number.with_context(|| format!("{} is not a number", measure.value))
}

/// A length that was typed as 3 can come back as 2.9999999.
fn tolerance(limit: f64) -> f64 {
    limit.abs().max(1e-3) * 1e-6
}

pub(crate) fn beyond_limits(measure: &Measure, value: f64) -> Option<String> {
    let shown = (value * 1e6).round() / 1e6;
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

/// The held decisions about a design as they were before a change.
pub(crate) struct HoldCheck {
    held: Vec<HeldDecision>,
    broken_before: BTreeMap<String, String>,
    undo_depth: usize,
    version: u64,
}

async fn broken(
    held: &[HeldDecision],
    session: &Entity<EngineSession>,
    cx: &mut AsyncApp,
) -> BTreeMap<String, String> {
    let mut broken = BTreeMap::new();
    for held in held {
        let Some(measure) = &held.measure else {
            continue;
        };
        let problem = match read(session, measure, cx).await {
            Ok(value) => beyond_limits(measure, value),
            Err(error) => Some(format!("it cannot be measured any more: {error:#}")),
        };
        if let Some(problem) = problem {
            broken.insert(held.name.clone(), problem);
        }
    }
    broken
}

impl HoldCheck {
    pub async fn new(
        project: &Entity<Project>,
        session: &Entity<EngineSession>,
        cx: &mut AsyncApp,
    ) -> Self {
        let (held, undo_depth, version) = cx.update(|cx| {
            let session = session.read(cx);
            let design = path_in_project(session.project(), project.read(cx), cx);
            let mut held = held_in(project, cx);
            held.retain(|held| held.measure.is_some() && held.design.as_deref() == Some(&*design));
            (held, session.state().undo_depth, session.design_version())
        });
        Self {
            broken_before: broken(&held, session, cx).await,
            held,
            undo_depth,
            version,
        }
    }

    /// The decisions that the change broke. What was broken before is not its
    /// fault.
    pub async fn newly_broken(
        &self,
        session: &Entity<EngineSession>,
        cx: &mut AsyncApp,
    ) -> Option<String> {
        let version = session.read_with(cx, |session, _| session.design_version());
        if self.held.is_empty() || version == self.version {
            return None;
        }
        let broken = broken(&self.held, session, cx).await;
        let decisions = self.held.iter().filter_map(|held| {
            let problem = broken.get(&held.name)?;
            let is_new = self.broken_before.get(&held.name) != Some(problem);
            is_new.then(|| format!("{}: {problem} ({})", held.name, held.text))
        });
        let decisions: Vec<_> = decisions.collect();
        (!decisions.is_empty()).then(|| decisions.join("; "))
    }

    /// Asks the person if the change broke a decision, and undoes it if they do
    /// not want to keep it.
    pub async fn finish(
        self,
        conversation: &Conversation,
        session: &Entity<EngineSession>,
        request: &AgentRequest,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let Some(decisions) = self.newly_broken(session, cx).await else {
            return Ok(());
        };
        let place = session.read_with(cx, |session, _| session.project().clone());
        let question = format!("Keep a change that breaks {decisions}");
        let answer = conversation.ask(question, &place, None, None, cx).await;
        let Err(refused) = answer else {
            return Ok(());
        };
        let undone = session.update(cx, |session, cx| {
            session.undo_since(request.clone(), self.undo_depth, cx)
        });
        match undone.await {
            Ok(steps) => {
                record_on(session, request, Event::Undo { steps }, cx);
                bail!(
                    "The change broke a decision that the person holds, so Zee undid it. \
                     {decisions}. {refused:#} Stop here and ask the person how to go on."
                )
            }
            Err(error) => bail!(
                "The change broke a decision that the person holds, and Zee could not undo it: \
                 {error:#} {decisions}. Stop here and tell the person."
            ),
        }
    }
}

#[cfg(test)]
mod tests {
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
        assert_eq!(
            describe_measure(&measure),
            "inspect /wall is at least 3 and at most 5"
        );
    }
}
