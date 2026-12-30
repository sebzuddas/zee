//! Designs that are open without a tab, for agents.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use engineering_engine::{EngineSession, EngineStatus};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, Global, Subscription, Task, WeakEntity, Window,
};
use project::{Project, ProjectPath};
use workspace::Workspace;

use crate::{Design, Discipline};

/// An engine takes memory, so a design without changes closes when no agent
/// used it for this long.
const IDLE_TIME: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
struct Disciplines(Vec<Discipline>);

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

/// Lets designs of a discipline open without a tab.
pub fn register_discipline(discipline: Discipline, cx: &mut App) {
    cx.default_global::<Disciplines>().0.push(discipline);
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
            now.duration_since(open.used) < idle_time || open.design.read(cx).is_dirty(cx)
        });
        if self.designs.len() != count {
            cx.notify();
        }
    }

    /// Gives unsaved designs of a closing window a tab, so that the person is
    /// asked about them like about any other.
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
                show(&workspace, &design, cx).await?;
            }
            Ok(())
        })
    }
}

/// Shows a design in a tab of its workbench, with its unsaved changes.
pub async fn show(
    workspace: &WeakEntity<Workspace>,
    design: &Entity<Design>,
    cx: &mut gpui::AsyncWindowContext,
) -> Result<()> {
    let (kind, path, session) = design.read_with(cx, |design, _| {
        (
            design.kind(),
            design.project_path().clone(),
            design.session().cloned(),
        )
    });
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
    let design = cx.update(|cx| {
        let abs_path = project.read(cx).absolute_path(&path, cx);
        let abs_path = abs_path.context("The file is not in the project.")?;
        let discipline = discipline_for(&abs_path, cx)?;
        anyhow::Ok(cx.new(|cx| Design::new(discipline, project.clone(), abs_path, path, cx)))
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
                    designs.update(cx, |designs, cx| designs.add(design, cx));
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

fn discipline_for(path: &Path, cx: &App) -> Result<Discipline> {
    let extension = path.extension().and_then(|extension| extension.to_str());
    let disciplines = cx.try_global::<Disciplines>().into_iter();
    let mut disciplines = disciplines.flat_map(|disciplines| &disciplines.0);
    let found = disciplines.find(|discipline| discipline.kind.accepts_extension(extension));
    found
        .copied()
        .with_context(|| format!("No workbench opens {}.", path.display()))
}
