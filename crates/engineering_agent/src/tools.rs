use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, bail, ensure};
use context_server::{
    listener::{Caller, McpServerTool, ToolResponse},
    types::{ToolAnnotations, ToolResponseContent},
};
use engineering_engine::{EngineSession, EngineStatus, SaveMode, own_tool};
use engineering_workbench::{
    AgentRules, BackgroundDesigns, allow_tool, creator_for, has_workbench, open_in_background,
    open_with_tool, require_trust,
};
use gpui::{App, AppContext as _, AsyncApp, Entity, WeakEntity};
use project::{Project, ProjectPath};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use settings::Settings as _;
use util::{paths::PathStyle, rel_path::RelPath};

use crate::{
    AgentServer, Conversation, OwnDesign, Saves,
    activity::Event,
    command_tools::record_on,
    holds,
    job_tools::{JobSummary, unfinished_jobs},
    notes::requirements_of,
    own_tools::OwnTool,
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
/// project with `open_design`, and make new ones with `create_design`. Read the skill of the workbench with `read_skill`
/// before the first change.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct OverviewInput {}

#[derive(Serialize, JsonSchema)]
pub(crate) struct OverviewOutput {
    designs: Vec<DesignSummary>,
    workbenches: Vec<Workbench>,
    /// Decisions that the person holds. If a task would break one, stop and ask.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    held_decisions: Vec<String>,
    /// Why tools of the project cannot be used.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    problems: Vec<String>,
    /// Background jobs that wait or run, of all agents.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    jobs: Vec<JobSummary>,
}

#[derive(Serialize, JsonSchema)]
struct Workbench {
    workbench: String,
    /// Whether the project brings it. Such a tool has no tab in Zee.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    is_from_project: bool,
    purpose: String,
    engine: String,
    /// The files that it opens.
    extensions: Vec<String>,
    /// What only the person can do there. Nothing if the tool does not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    not_for_agents: Option<Vec<String>>,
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
        let conversation = conversation(&self.0, &caller, cx)?;
        let project = conversation.project()?;
        let own = conversation.own_tools(&self.0, cx).await?;
        let designs = cx.update(|cx| {
            let designs = open_designs(&project, cx);
            let designs = designs.into_iter();
            designs
                .map(|(design, session)| summarize(design, &session, &project, cx))
                .collect()
        });
        let workbenches = self.0.read_with(cx, |server, _| {
            let built_in = server.tools.iter().map(|tool| (tool, false));
            let own = own.tools.iter().map(|tool| (&tool.description, true));
            built_in
                .chain(own)
                .map(|(tool, is_from_project)| Workbench {
                    workbench: tool.title.clone(),
                    is_from_project,
                    purpose: tool.purpose.clone(),
                    engine: tool.engine.clone(),
                    extensions: tool.extensions.clone(),
                    not_for_agents: tool.gaps.clone(),
                })
                .collect()
        })?;
        let output = OverviewOutput {
            designs,
            workbenches,
            held_decisions: cx.update(|cx| holds::describe(&project, cx)),
            problems: own.problems,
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
    /// What the project notes require of it, and what must not change.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    requirements: Vec<String>,
    /// Decisions that the person holds. If a task would break one, stop and ask.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    held_decisions: Vec<String>,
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
        let conversation = conversation(&self.0, &caller, cx)?;
        let project = conversation.project()?;
        let path = project.read_with(cx, |project, cx| {
            let path = project.find_project_path(&file, cx)?;
            project.entry_for_path(&path, cx)?.is_file().then_some(path)
        });
        let path = path.with_context(|| format!("There is no file {file} in the project."))?;
        let session = match own_tool_for(&path, &conversation, &self.0, cx).await? {
            Some(tool) => open_in_own_tool(tool, path, &conversation, &self.0, cx).await?,
            None => open_in_background(&project, path, cx).await?,
        };
        let output = opened(&session, &project, cx).await;
        Ok(ToolResponse {
            content: vec![ToolResponseContent::Text {
                text: serde_json::to_string(&output)?,
            }],
            structured_content: output,
        })
    }
}

#[derive(Clone)]
pub(crate) struct CreateDesign(pub WeakEntity<AgentServer>);

/// Creates an empty design in the project and opens it without a tab. Use this
/// instead of writing the file yourself. Zee asks the person first, unless they
/// always allow to save files of this type.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct CreateDesignInput {
    /// The workbench, as `overview` names it.
    workbench: String,
    /// The path in the project without an extension, such as `circuits/divider`.
    name: String,
}

/// The path of a new design. Only ordinary places in the project will do.
fn new_path(name: &str) -> Result<&Path> {
    let path = Path::new(name);
    let mut parts = path.components();
    let is_ordinary = parts.all(
        |part| matches!(part, Component::Normal(part) if !part.to_string_lossy().starts_with('.')),
    );
    ensure!(
        is_ordinary && !name.is_empty(),
        "{name} is not a place in the project for a new design."
    );
    ensure!(
        path.extension().is_none(),
        "Leave out the extension of {name}. The workbench adds it."
    );
    Ok(path)
}

impl McpServerTool for CreateDesign {
    type Input = CreateDesignInput;
    type Output = OpenDesignOutput;

    const NAME: &'static str = "create_design";

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations {
            title: Some("Create Design".into()),
            read_only_hint: Some(false),
            destructive_hint: Some(false),
            idempotent_hint: Some(false),
            open_world_hint: Some(false),
        }
    }

    async fn run(
        &self,
        CreateDesignInput { workbench, name }: CreateDesignInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<OpenDesignOutput>> {
        let conversation = conversation(&self.0, &caller, cx)?;
        let project = conversation.project()?;
        let tool = self.0.read_with(cx, |server, _| {
            let mut tools = server.tools.iter();
            let tool = tools.find(|tool| tool.title.eq_ignore_ascii_case(&workbench));
            tool.cloned()
        })?;
        let tool =
            tool.with_context(|| format!("No workbench named {workbench} creates files."))?;
        let main_type = tool
            .extensions
            .first()
            .context("The tool opens no files.")?;
        let file_types: BTreeSet<_> = match tool.creates.is_empty() {
            true => [main_type.clone()].into(),
            false => tool.creates.iter().cloned().collect(),
        };
        let path = new_path(&name)?;
        let (worktree, folder, create) = cx.update(|cx| {
            let worktree = project.read(cx).visible_worktrees(cx).next();
            let worktree = worktree.context("The project has no folder.")?;
            let (id, folder) = (worktree.read(cx).id(), worktree.read(cx).abs_path());
            require_trust(&project, id, &tool.title, cx)?;
            let create = creator_for(main_type, cx);
            let create = create.with_context(|| format!("{workbench} creates no files."))?;
            anyhow::Ok((id, folder, create))
        })?;
        let chosen = folder.join(path);
        let files: Vec<_> = file_types
            .iter()
            .map(|file_type| chosen.with_extension(file_type))
            .collect();
        if let Some(file) = files.iter().find(|file| file.exists()) {
            bail!("{} already exists.", file.display());
        }
        let question = format!("Create {name}.{main_type}");
        let saves = Saves {
            project: folder.clone(),
            file_types,
        };
        conversation
            .ask(question, &chosen, None, Some(saves), cx)
            .await?;
        let executor = cx.background_executor().clone();
        let created = cx.background_spawn(async move {
            if let Some(parent) = chosen.parent() {
                std::fs::create_dir_all(parent)?;
            }
            create(chosen, executor).await
        });
        let created = created.await?;
        let is_main = |file: &&PathBuf| {
            let extension = file.extension().and_then(|extension| extension.to_str());
            extension == Some(main_type.as_str())
        };
        let file = created.iter().find(is_main).or(created.last());
        let file = file.context("The workbench created nothing.")?;
        let path = file.strip_prefix(&folder)?;
        let path = ProjectPath {
            worktree_id: worktree,
            path: RelPath::new(path, PathStyle::local())?.into_arc(),
        };
        let session = open_in_background(&project, path, cx).await?;
        let request = conversation.request(cx)?;
        let event = Event::Create {
            files: created.clone(),
        };
        record_on(&session, &request, event, cx);
        let output = opened(&session, &project, cx).await;
        Ok(ToolResponse {
            content: vec![ToolResponseContent::Text {
                text: serde_json::to_string(&output)?,
            }],
            structured_content: output,
        })
    }
}

async fn opened(
    session: &Entity<EngineSession>,
    project: &Entity<Project>,
    cx: &mut AsyncApp,
) -> OpenDesignOutput {
    let design = cx.update(|cx| path_in_project(session.read(cx).project(), project.read(cx), cx));
    let requirements = requirements_of(project, &design, cx).await;
    cx.update(|cx| {
        let documents = session.read(cx).state().documents.iter();
        OpenDesignOutput {
            documents: documents.map(|it| it.path.to_string()).collect(),
            requirements,
            held_decisions: holds::describe(project, cx),
            summary: summarize(design, session, project, cx),
        }
    })
}

/// The tool of the project for a file that no workbench opens.
async fn own_tool_for(
    path: &ProjectPath,
    conversation: &Conversation,
    server: &WeakEntity<AgentServer>,
    cx: &mut AsyncApp,
) -> Result<Option<OwnTool>> {
    let Some(extension) = path.path.extension() else {
        return Ok(None);
    };
    if cx.update(|cx| has_workbench(extension, cx)) {
        return Ok(None);
    }
    let own = conversation.own_tools(server, cx).await?;
    Ok(own.tools.into_iter().find(|tool| {
        let mut extensions = tool.description.extensions.iter();
        extensions.any(|own| own.eq_ignore_ascii_case(extension))
    }))
}

/// Opens a design with the program of a tool, once the person allowed the tool
/// as it is now.
async fn open_in_own_tool(
    tool: OwnTool,
    path: ProjectPath,
    conversation: &Conversation,
    server: &WeakEntity<AgentServer>,
    cx: &mut AsyncApp,
) -> Result<Entity<EngineSession>> {
    let OwnTool {
        description,
        folder,
        program,
    } = tool;
    let title = description.title.clone();
    let project = conversation.project()?;
    cx.update(|cx| require_trust(&project, path.worktree_id, &title, cx))?;
    let design = project.read_with(cx, |project, cx| project.absolute_path(&path, cx));
    let design = design.context("The file is not in the project.")?;
    let fingerprint = cx
        .background_spawn({
            let (folder, program) = (folder.clone(), program.clone());
            async move { own_tool::fingerprint(&folder, &program) }
        })
        .await?;

    let open = server.read_with(cx, |server, cx| {
        let own = server.own_designs.iter().find_map(|own| {
            let session = own.session.upgrade()?;
            (**session.read(cx).project() == *design).then_some((session, &own.fingerprint))
        });
        own.map(|(session, allowed)| (session, *allowed == fingerprint))
    })?;
    if let Some((session, is_current)) = open {
        let has_changes = session.read_with(cx, |session, _| session.has_unsaved_changes());
        let is_ready = session.read_with(cx, |session, _| *session.status() == EngineStatus::Ready);
        if is_current && is_ready {
            cx.update(|cx| {
                BackgroundDesigns::global(cx).update(cx, |open, cx| open.touch(&session, cx))
            });
            return Ok(session);
        }
        ensure!(
            !has_changes || !is_ready,
            "{title} changed while the design has unsaved changes in the earlier version. Save              or undo them first."
        );
        // The program that runs is the earlier one, so it has to go first.
        cx.update(|cx| {
            BackgroundDesigns::global(cx).update(cx, |open, cx| open.close(&session, cx))
        });
    }

    let is_allowed = cx.update(|cx| AgentRules::get_global(cx).allows_tool(&folder, &fingerprint));
    if !is_allowed {
        let details = json!({
            "program": folder.join(&program),
            "access": "It runs with your own access to files, programs, and the network.",
            "allowed": "Until something in the folder of the tool changes.",
        });
        let question = format!("Run {title}, a tool of this project");
        conversation
            .ask(question, &folder, Some(details), None, cx)
            .await?;
        cx.update(|cx| {
            let fs = project.read(cx).fs().clone();
            allow_tool(&folder, fingerprint.clone(), fs, cx);
        });
    }
    let engine = own_tool::OwnTool {
        title: title.into(),
        folder,
        program,
        fingerprint: fingerprint.clone(),
        design,
    };
    let session = open_with_tool(&project, path, Arc::new(engine), cx).await?;
    server.update(cx, |server, _| {
        let designs = &mut server.own_designs;
        designs.retain(|own| own.session.upgrade().is_some_and(|open| open != session));
        designs.push(OwnDesign {
            session: session.downgrade(),
            description,
            fingerprint,
        });
    })?;
    Ok(session)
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
        let place = session.read_with(cx, |session, _| session.project().clone());
        let saves = cx.update(|cx| {
            let file_types = file_types(session.read(cx));
            let project = worktree_folder(&project, session.read(cx).project(), cx)?;
            Some(Saves {
                project,
                file_types,
            })
        });
        let question = format!("Save {design}");
        conversation.ask(question, &place, None, saves, cx).await?;
        let saved = session.update(cx, |session, cx| session.save(SaveMode::Checked, cx));
        let saved = saved.await;
        let problem = saved.as_ref().err().map(|error| format!("{error:#}"));
        let request = conversation.request(cx)?;
        record_on(&session, &request, Event::Save { problem }, cx);
        let saved = saved?;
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
