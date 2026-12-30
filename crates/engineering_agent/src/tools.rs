use std::sync::Arc;

use anyhow::{Context as _, Result};
use context_server::{
    listener::{Caller, McpServerTool, ToolResponse},
    types::{ToolAnnotations, ToolResponseContent},
};
use engineering_engine::{EngineSession, EngineStatus, SaveMode};
use gpui::{App, AsyncApp, Entity, WeakEntity};
use project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{AgentServer, Conversation, path_in_project};

pub(crate) fn conversation(
    server: &WeakEntity<AgentServer>,
    caller: &Caller,
    cx: &mut AsyncApp,
) -> Result<Conversation> {
    server.read_with(cx, |server, cx| server.conversation(caller, cx))?
}

/// The designs of a project that are open, by their paths.
fn open_designs(project: &Entity<Project>, cx: &App) -> Vec<(Arc<str>, Entity<EngineSession>)> {
    let project = project.read(cx);
    EngineSession::all_open(cx)
        .into_iter()
        .filter(|session| {
            let path = session.read(cx).project();
            project
                .visible_worktrees(cx)
                .any(|worktree| path.starts_with(worktree.read(cx).abs_path()))
        })
        .map(|session| {
            let path = path_in_project(session.read(cx).project(), project, cx);
            (path, session)
        })
        .collect()
}

pub(crate) fn find_design(
    project: &Entity<Project>,
    design: &str,
    cx: &App,
) -> Result<Entity<EngineSession>> {
    let mut designs = open_designs(project, cx).into_iter();
    let found = designs.find(|(path, _)| **path == *design);
    let (_, session) = found.with_context(|| {
        format!("{design} is not open. The tool `overview` lists the open designs.")
    })?;
    Ok(session)
}

#[derive(Clone)]
pub(crate) struct Overview(pub WeakEntity<AgentServer>);

/// Lists the engineering designs that are open in Zee, such as parts, boards,
/// and simulations, and the workbenches. Start here. Then read the skill of the
/// workbench with `read_skill`.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct OverviewInput {}

#[derive(Serialize, JsonSchema)]
pub(crate) struct OverviewOutput {
    designs: Vec<OpenDesign>,
    workbenches: Vec<Workbench>,
}

#[derive(Serialize, JsonSchema)]
struct Workbench {
    workbench: String,
    purpose: String,
    engine: String,
    /// The files that it opens.
    extensions: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
struct OpenDesign {
    /// Names the design in other tools.
    design: Arc<str>,
    engine: String,
    /// Raised by every change.
    version: u64,
    has_unsaved_changes: bool,
    /// Why the engine does not run.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

impl McpServerTool for Overview {
    type Input = OverviewInput;
    type Output = OverviewOutput;

    const NAME: &'static str = "overview";

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            title: Some("Overview".into()),
            read_only_hint: Some(true),
            destructive_hint: Some(false),
            idempotent_hint: Some(true),
            open_world_hint: Some(false),
        }
    }

    async fn run(
        &self,
        _: OverviewInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<OverviewOutput>> {
        let project = conversation(&self.0, &caller, cx)?.project()?;
        let designs = cx.update(|cx| {
            let designs = open_designs(&project, cx).into_iter();
            designs
                .map(|(design, session)| {
                    let session = session.read(cx);
                    OpenDesign {
                        design,
                        engine: session.engine_name().into(),
                        version: session.design_version(),
                        has_unsaved_changes: session.has_unsaved_changes(),
                        problem: match session.status() {
                            EngineStatus::Failed(problem) => Some(problem.to_string()),
                            EngineStatus::Starting | EngineStatus::Ready => None,
                        },
                    }
                })
                .collect()
        });
        let workbenches = self.0.read_with(cx, |server, _| {
            let tools = server.tools.iter();
            tools
                .map(|tool| Workbench {
                    workbench: tool.title.clone(),
                    purpose: tool.purpose.clone(),
                    engine: tool.engine.clone(),
                    extensions: tool.extensions.clone(),
                })
                .collect()
        })?;
        let output = OverviewOutput {
            designs,
            workbenches,
        };
        Ok(ToolResponse {
            content: vec![ToolResponseContent::Text {
                text: serde_json::to_string(&output)?,
            }],
            structured_content: output,
        })
    }
}

#[derive(Clone)]
pub(crate) struct Save(pub WeakEntity<AgentServer>);

/// Saves an open design to its file. Zee asks the person first.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct SaveInput {
    /// The design, as `overview` names it.
    design: String,
}

impl McpServerTool for Save {
    type Input = SaveInput;
    type Output = ();

    const NAME: &'static str = "save";

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            title: Some("Save".into()),
            read_only_hint: Some(false),
            destructive_hint: Some(false),
            idempotent_hint: Some(true),
            open_world_hint: Some(false),
        }
    }

    async fn run(
        &self,
        SaveInput { design }: SaveInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let conversation = conversation(&self.0, &caller, cx)?;
        let project = conversation.project()?;
        let session = cx.update(|cx| find_design(&project, &design, cx))?;
        conversation.ask(format!("Save {design}"), None, cx).await?;
        let saved = session.update(cx, |session, cx| session.save(SaveMode::Checked, cx));
        let saved = saved.await?;
        let mut text = format!("Saved {design}.");
        if let Some(file) = saved.saved_as {
            text = format!("Saved {design} as the new file {}.", file.display());
        }
        Ok(ToolResponse {
            content: vec![ToolResponseContent::Text { text }],
            structured_content: (),
        })
    }
}
