use std::{collections::BTreeSet, path::Path, sync::Arc};

use anyhow::{Context as _, Result};
use context_server::{
    listener::{Caller, McpServerTool, ToolResponse},
    types::{ToolAnnotations, ToolResponseContent},
};
use engineering_engine::{EngineSession, EngineStatus, SaveMode};
use engineering_workbench::{BackgroundDesigns, open_in_background};
use gpui::{App, AsyncApp, Entity, WeakEntity};
use project::Project;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AgentServer, Conversation, Saves,
    job_tools::{JobSummary, unfinished_jobs},
    path_in_project,
};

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
    cx: &mut App,
) -> Result<Entity<EngineSession>> {
    let mut designs = open_designs(project, cx).into_iter();
    let found = designs.find(|(path, _)| **path == *design);
    let (_, session) = found
        .with_context(|| format!("{design} is not open. Open it with `open_design` first."))?;
    BackgroundDesigns::global(cx).update(cx, |designs, cx| designs.touch(&session, cx));
    Ok(session)
}

/// The top folder of the project that a file is in.
pub(crate) fn worktree_folder(
    project: &Entity<Project>,
    file: &Path,
    cx: &App,
) -> Option<Arc<Path>> {
    let mut worktrees = project.read(cx).visible_worktrees(cx);
    worktrees.find_map(|worktree| {
        let folder = worktree.read(cx).abs_path();
        file.starts_with(&folder).then_some(folder)
    })
}

#[derive(Clone)]
pub(crate) struct Overview(pub WeakEntity<AgentServer>);

/// Lists the engineering designs that are open in Zee, such as parts, boards,
/// and simulations, and the workbenches. Start here. Open other files of the
/// project with `open_design`. Read the skill of the workbench with `read_skill`
/// before the first change.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct OverviewInput {}

#[derive(Serialize, JsonSchema)]
pub(crate) struct OverviewOutput {
    designs: Vec<DesignSummary>,
    workbenches: Vec<Workbench>,
    /// Background jobs that wait or run, of all agents.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    jobs: Vec<JobSummary>,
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
struct DesignSummary {
    /// Names the design in other tools.
    design: Arc<str>,
    engine: String,
    /// Raised by every change.
    version: u64,
    has_unsaved_changes: bool,
    /// Whether the person sees it in a tab.
    has_tab: bool,
    /// Why the engine does not run.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

fn summarize(
    design: Arc<str>,
    session: &Entity<EngineSession>,
    project: &Entity<Project>,
    cx: &mut App,
) -> DesignSummary {
    let background = BackgroundDesigns::global(cx).read(cx);
    let mut background = background.of_project(project, cx).into_iter();
    let has_tab = !background.any(|design| design.read(cx).session() == Some(session));
    let session = session.read(cx);
    DesignSummary {
        design,
        engine: session.engine_name().into(),
        version: session.design_version(),
        has_unsaved_changes: session.has_unsaved_changes(),
        has_tab,
        problem: match session.status() {
            EngineStatus::Failed(problem) => Some(problem.to_string()),
            EngineStatus::Starting | EngineStatus::Ready => None,
        },
    }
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
            let designs = open_designs(&project, cx);
            let designs = designs.into_iter();
            designs
                .map(|(design, session)| summarize(design, &session, &project, cx))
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
            jobs: cx.update(|cx| unfinished_jobs(&project, cx)),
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
pub(crate) struct OpenDesign(pub WeakEntity<AgentServer>);

/// Opens a design of the project so that other tools can work with it. The
/// person does not see it in a tab, but Zee lists it. A design that is open
/// already stays as it is. One without unsaved changes closes when it is not
/// used for ten minutes.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct OpenDesignInput {
    /// The path of the file in the project, such as `parts/plate.sc`.
    file: String,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct OpenDesignOutput {
    #[serde(flatten)]
    summary: DesignSummary,
    /// The files that belong to the design.
    documents: Vec<String>,
}

impl McpServerTool for OpenDesign {
    type Input = OpenDesignInput;
    type Output = OpenDesignOutput;

    const NAME: &'static str = "open_design";

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            title: Some("Open Design".into()),
            read_only_hint: Some(true),
            destructive_hint: Some(false),
            idempotent_hint: Some(true),
            open_world_hint: Some(false),
        }
    }

    async fn run(
        &self,
        OpenDesignInput { file }: OpenDesignInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<OpenDesignOutput>> {
        let project = conversation(&self.0, &caller, cx)?.project()?;
        let path = project.read_with(cx, |project, cx| {
            let path = project.find_project_path(&file, cx)?;
            project.entry_for_path(&path, cx)?.is_file().then_some(path)
        });
        let path = path.with_context(|| format!("There is no file {file} in the project."))?;
        let session = open_in_background(&project, path, cx).await?;
        let output = cx.update(|cx| {
            let design = path_in_project(session.read(cx).project(), project.read(cx), cx);
            let documents = session.read(cx).state().documents.iter();
            OpenDesignOutput {
                documents: documents.map(|it| it.path.to_string()).collect(),
                summary: summarize(design, &session, &project, cx),
            }
        });
        Ok(ToolResponse {
            content: vec![ToolResponseContent::Text {
                text: serde_json::to_string(&output)?,
            }],
            structured_content: output,
        })
    }
}

/// The types of the files that a design is saved to.
fn file_types(session: &EngineSession) -> BTreeSet<String> {
    let documents = session.state().documents.iter();
    let mut files: Vec<&Path> = documents.map(|it| Path::new(it.path.as_ref())).collect();
    if files.is_empty() {
        files.push(session.project());
    }
    files
        .into_iter()
        .filter_map(|file| Some(file.extension()?.to_string_lossy().to_lowercase()))
        .collect()
}

#[derive(Clone)]
pub(crate) struct Save(pub WeakEntity<AgentServer>);

/// Saves an open design to its file. Zee asks the person first, unless they
/// always allow it.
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
        let saves = cx.update(|cx| {
            let file_types = file_types(session.read(cx));
            let project = worktree_folder(&project, session.read(cx).project(), cx)?;
            Some(Saves {
                project,
                file_types,
            })
        });
        let question = format!("Save {design}");
        conversation.ask(question, None, saves, cx).await?;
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
