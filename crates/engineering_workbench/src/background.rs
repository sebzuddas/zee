//! Designs that are open without a tab, for agents.

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use engineering_engine::{EngineAdapter, EngineSession, EngineStatus, SaveMode};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, AppContext as _, AsyncApp, AsyncWindowContext, Context, Entity, EntityId, Global,
    PromptLevel, Subscription, Task, WeakEntity, Window,
};
use project::{Project, ProjectPath};
use serde_json::Value;
use workspace::Workspace;

use crate::{CreateDesign, Design, Discipline, Jobs, design::Opener};

/// An engine takes memory, so a design without changes closes when no agent
/// used it for this long.
const IDLE_TIME: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
struct Disciplines(Vec<(Discipline, Option<CreateDesign>)>);

impl Global for Disciplines {}

struct GlobalBackgroundDesigns(Entity<BackgroundDesigns>);

impl Global for GlobalBackgroundDesigns {}

#[derive(Default)]
pub struct BackgroundDesigns {
    designs: Vec<BackgroundDesign>,
    _close_idle: Option<Task<()>>,
}

struct BackgroundDesign {
    design: Entity<Design>,
    used: Instant,
    _changes: Subscription,
}

/// Lets designs of a discipline open without a tab, and agents create them.
pub fn register_discipline(discipline: Discipline, create: Option<CreateDesign>, cx: &mut App) {
    let disciplines = &mut cx.default_global::<Disciplines>().0;
    disciplines.push((discipline, create));
}

/// The discipline whose workbench opens files with this extension.
fn discipline_for(extension: Option<&str>, cx: &App) -> Option<(Discipline, Option<CreateDesign>)> {
    let disciplines = cx.try_global::<Disciplines>().into_iter();
    let mut disciplines = disciplines.flat_map(|disciplines| &disciplines.0);
    let found = disciplines.find(|(discipline, _)| discipline.kind.accepts_extension(extension));
    found.copied()
}

/// How a workbench creates an empty design whose files have this extension.
pub fn creator_for(extension: &str, cx: &App) -> Option<CreateDesign> {
    discipline_for(Some(extension), cx)?.1
}

pub(crate) fn init(cx: &mut App) {
    workspace::before_closing(BackgroundDesigns::show_unsaved, cx);
}

impl BackgroundDesigns {
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(designs) = cx.try_global::<GlobalBackgroundDesigns>() {
            return designs.0.clone();
        }
        let designs = cx.new(|_| Self::default());
        cx.set_global(GlobalBackgroundDesigns(designs.clone()));
        designs
    }

    /// The designs of a project, in the order in which they were opened.
    pub fn of_project(&self, project: &Entity<Project>, cx: &App) -> Vec<Entity<Design>> {
        let designs = self.designs.iter().map(|open| &open.design);
        designs
            .filter(|design| design.read(cx).project() == project)
            .cloned()
            .collect()
    }

    pub(crate) fn has(&self, session: EntityId, cx: &App) -> bool {
        let mut designs = self.designs.iter();
        designs.any(|open| {
            let open = open.design.read(cx).session();
            open.is_some_and(|open| open.entity_id() == session)
        })
    }

    /// Keeps a design open for longer.
    pub fn touch(&mut self, session: &Entity<EngineSession>, cx: &App) {
        for open in &mut self.designs {
            if open.design.read(cx).session() == Some(session) {
                open.used = cx.background_executor().now();
            }
        }
    }

    /// Lets go of a design, for example because a tab shows it now.
    pub fn close(&mut self, session: &Entity<EngineSession>, cx: &mut Context<Self>) {
        let count = self.designs.len();
        self.designs
            .retain(|open| open.design.read(cx).session() != Some(session));
        if self.designs.len() != count {
            cx.notify();
        }
    }

    fn add(&mut self, design: Entity<Design>, cx: &mut Context<Self>) {
        self.designs.push(BackgroundDesign {
            _changes: cx.observe(&design, |_, _, cx| cx.notify()),
            design,
            used: cx.background_executor().now(),
        });
        if self._close_idle.is_none() {
            self._close_idle = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(IDLE_TIME / 10).await;
                    let closed = this.update(cx, |this, cx| this.close_idle(IDLE_TIME, cx));
                    if closed.is_err() {
                        return;
                    }
                }
            }));
        }
        cx.notify();
    }

    fn close_idle(&mut self, idle_time: Duration, cx: &mut Context<Self>) {
        let count = self.designs.len();
        let now = cx.background_executor().now();
        self.designs.retain(|open| {
            let design = open.design.read(cx);
            let session = design.session();
            now.duration_since(open.used) < idle_time
                || design.is_dirty(cx)
                || session.is_some_and(|session| Jobs::needs(session.entity_id(), cx))
        });
        if self.designs.len() != count {
            cx.notify();
        }
    }

    /// Gives unsaved designs of a closing window a tab, so that the person is
    /// asked about them like about any other. Those that no workbench can show
    /// are asked about here.
    fn show_unsaved(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Task<Result<()>> {
        let project = workspace.project().clone();
        let designs = Self::global(cx).read(cx).of_project(&project, cx);
        let unsaved: Vec<_> = designs
            .into_iter()
            .filter(|design| design.read(cx).is_dirty(cx))
            .collect();
        cx.spawn_in(window, async move |workspace, cx| {
            for design in unsaved {
                if design.read_with(cx, |design, _| design.kind().is_some()) {
                    show(&workspace, &design, cx).await?;
                } else {
                    ask_about(&design, cx).await?;
                }
            }
            Ok(())
        })
    }
}

/// Saves an unsaved design or lets go of it, as the person decides. An error
/// keeps the window open.
async fn ask_about(design: &Entity<Design>, cx: &mut AsyncWindowContext) -> Result<()> {
    let (name, session) = design.read_with(cx, |design, _| {
        (design.file_name().clone(), design.session().cloned())
    });
    let session = session.context("The design is not open any more.")?;
    let question = format!("{name} has unsaved changes. Do you want to save them?");
    let detail = "An agent has it open without a tab.";
    let answers = ["Save", "Don't Save", "Cancel"];
    let answer = cx.prompt(PromptLevel::Warning, &question, Some(detail), &answers);
    match answer.await {
        Ok(0) => {
            let saved = session.update(cx, |session, cx| session.save(SaveMode::Unfinished, cx));
            saved.await?;
        }
        Ok(1) => {}
        _ => anyhow::bail!("{name} is not saved, so the window stays open."),
    }
    cx.update(|_, cx| {
        let designs = BackgroundDesigns::global(cx);
        designs.update(cx, |designs, cx| designs.close(&session, cx));
    })
}

/// Shows a design in a tab of its workbench, with its unsaved changes.
pub async fn show(
    workspace: &WeakEntity<Workspace>,
    design: &Entity<Design>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let (kind, path, session) = design.read_with(cx, |design, _| {
        (
            design.kind(),
            design.project_path().clone(),
            design.session().cloned(),
        )
    });
    let kind = kind.context("No workbench shows this design.")?;
    let opened = workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_path_in_workbench(kind, path, window, cx)
    })?;
    let shown = opened.await?;
    // The tab connects to the session on its own. Until then, only the design
    // without a tab keeps the changes.
    let Some(session) = session else {
        return Ok(());
    };
    let (sender, mut released) = mpsc::unbounded();
    let _released = cx.update(|_, cx| {
        let designs = BackgroundDesigns::global(cx);
        cx.observe(&designs, move |_, _| {
            if let Err(closed) = sender.unbounded_send(()) {
                log::debug!("nobody waits for the tab any more: {closed}");
            }
        })
    })?;
    while cx.update(|_, cx| {
        let designs = BackgroundDesigns::global(cx).read(cx).designs.iter();
        let mut sessions = designs.map(|open| open.design.read(cx).session());
        sessions.any(|open| open == Some(&session))
    })? {
        released.next().await.context("the tab did not open")?;
    }
    drop(shown);
    Ok(())
}

/// Opens a design of a trusted project without a tab, or finds it if it is open
/// already. Returns once the engine has it.
pub async fn open_in_background(
    project: &Entity<Project>,
    path: ProjectPath,
    cx: &mut AsyncApp,
) -> Result<Entity<EngineSession>> {
    let opener = cx.update(|cx| {
        let found = discipline_for(path.path.extension(), cx);
        found
            .map(|(discipline, _)| discipline)
            .with_context(|| format!("No workbench opens {}.", path.path.as_unix_str()))
    })?;
    open_with(project, path, opener.into(), cx).await
}

/// Changes a design that may have no tab. Then nobody would see that it has changes
/// to save, so it is saved as well, unless it had some before.
pub async fn run_in_background(
    project: &Entity<Project>,
    session: &Entity<EngineSession>,
    abs_path: &Path,
    command: &str,
    arguments: Value,
    cx: &mut AsyncApp,
) -> Result<Value> {
    let is_hidden_and_saved = cx.update(|cx| {
        let project_path = project
            .read(cx)
            .project_path_for_absolute_path(abs_path, cx);
        if !session.read(cx).has_unsaved_changes()
            && let Some(path) = project_path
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
    let done = session.update(cx, |session, cx| session.run(command, arguments, cx));
    let reply = done.await?;
    if is_hidden_and_saved {
        let saved = session.update(cx, |session, cx| session.save(SaveMode::Unfinished, cx));
        saved.await?;
    }
    Ok(reply)
}

/// Whether a workbench opens files with this extension.
pub fn has_workbench(extension: &str, cx: &App) -> bool {
    discipline_for(Some(extension), cx).is_some()
}

/// Like [`open_in_background`], with a tool that has no workbench.
pub async fn open_with_tool(
    project: &Entity<Project>,
    path: ProjectPath,
    engine: Arc<dyn EngineAdapter>,
    cx: &mut AsyncApp,
) -> Result<Entity<EngineSession>> {
    open_with(project, path, Opener::for_tool(engine), cx).await
}

async fn open_with(
    project: &Entity<Project>,
    path: ProjectPath,
    opener: Opener,
    cx: &mut AsyncApp,
) -> Result<Entity<EngineSession>> {
    let (design, already_open) = cx.update(|cx| {
        let abs_path = project.read(cx).absolute_path(&path, cx);
        let abs_path = abs_path.context("The file is not in the project.")?;
        let already_open = EngineSession::all_open(cx);
        let design = cx.new(|cx| Design::new(opener, project.clone(), abs_path, path, cx));
        anyhow::Ok((design, already_open))
    })?;
    let (sender, mut changes) = mpsc::unbounded();
    let _changes = cx.update(|cx| {
        cx.observe(&design, move |_, _| {
            if let Err(closed) = sender.unbounded_send(()) {
                log::debug!("nobody waits for the design any more: {closed}");
            }
        })
    });
    loop {
        let session = design.read_with(cx, |design, cx| {
            if let Some(error) = design.error() {
                anyhow::bail!("{error}");
            }
            let session = design.session().cloned();
            Ok(session.map(|session| (session.read(cx).status().clone(), session)))
        })?;
        match session {
            Some((EngineStatus::Ready, session)) => {
                cx.update(|cx| {
                    let designs = BackgroundDesigns::global(cx);
                    designs.update(cx, |designs, cx| {
                        // Its tab or an earlier call keeps it open.
                        let is_kept =
                            already_open.contains(&session) || designs.has(session.entity_id(), cx);
                        match is_kept {
                            true => designs.touch(&session, cx),
                            false => designs.add(design, cx),
                        }
                    });
                });
                return Ok(session);
            }
            Some((EngineStatus::Failed(problem), _)) => anyhow::bail!("{problem}"),
            Some((EngineStatus::Starting, _)) | None => {
                changes.next().await.context("the design closed")?;
            }
        }
    }
}
