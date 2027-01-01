//! The way back from the folder where an agent works on a task.

use std::path::PathBuf;

use gpui::{Entity, Subscription, WeakEntity, Window};
use project::Project;
use ui::{Tooltip, prelude::*};
use workspace::{
    HideStatusItem, MultiWorkspace, OpenMode, PathList, StatusItemView, WorkbenchKind, Workspace,
    item::ItemHandle, notifications::NotifyTaskExt as _,
};

use crate::{TasksView, runs::TaskRuns};

/// The work whose folder is open in a window, if it is one.
pub(crate) fn run_of<'a>(project: &Entity<Project>, cx: &'a App) -> Option<&'a crate::Run> {
    let folder = project.read(cx).visible_worktrees(cx).next()?;
    let folder = folder.read(cx).abs_path();
    TaskRuns::try_global(cx)?.read(cx).run_in(&folder)
}

/// Shows a task in the project that the folder of its agent is a copy of.
pub(crate) fn back_to_tasks(
    root: PathBuf,
    task: String,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(windows) = window.root::<MultiWorkspace>().flatten() else {
        return;
    };
    let source = workspace.clone();
    let opened = windows.update(cx, |windows, cx| {
        let paths = PathList::new(&[root]);
        let mode = OpenMode::Activate;
        windows.find_or_create_local_workspace(paths, None, None, mode, Some(source), window, cx)
    });
    let shown = window.spawn(cx, async move |cx| {
        let project = opened.await?;
        project.update_in(cx, |project, window, cx| {
            project.show_workbench(WorkbenchKind::Tasks, window, cx);
            let view = TasksView::show(project, window, cx);
            view.update(cx, |view, cx| view.select(&task, cx));
        })
    });
    shown.detach_and_notify_err(workspace, window, cx);
}

/// Says which task an agent works on in this folder, and leads back to the board.
pub struct TaskPlaceButton {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    _changes: Option<Subscription>,
}

impl TaskPlaceButton {
    pub fn new(workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let runs = TaskRuns::try_global(cx);
        Self {
            workspace: workspace.weak_handle(),
            project: workspace.project().clone(),
            _changes: runs.map(|runs| cx.observe(&runs, |_, _, cx| cx.notify())),
        }
    }
}

impl Render for TaskPlaceButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(run) = run_of(&self.project, cx) else {
            return div().hidden();
        };
        let (root, task) = (run.root.clone(), run.task.clone());
        let workspace = self.workspace.clone();
        div().debug_selector(|| "back-to-tasks".into()).child(
            Button::new("back-to-tasks", format!("{task}: Back to Tasks"))
                .label_size(LabelSize::Small)
                .start_icon(Icon::new(IconName::ArrowLeft).size(IconSize::Small))
                .tooltip(Tooltip::text(
                    "This folder is a copy of the project for one task. Go back to the project.",
                ))
                .on_click(move |_, window, cx| {
                    back_to_tasks(root.clone(), task.clone(), workspace.clone(), window, cx);
                }),
        )
    }
}

impl StatusItemView for TaskPlaceButton {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        // Without it a person would not know that they look at a copy.
        None
    }
}
