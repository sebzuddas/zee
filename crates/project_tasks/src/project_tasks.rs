//! The Tasks workbench: what there is to do in a project, as a list, as a board, and
//! as its work breakdown structure. The tasks are Markdown files in the format of
//! Backlog.md, and the `TODO` and `FIXME` comments in the code are among them.

mod board;
mod calendar;
mod comments;
mod details;
mod list;
mod runs;
mod systems;
mod task_file;
mod task_form;
mod task_place;
mod task_store;
mod tasks_view;
#[cfg(test)]
mod tests;
mod work_breakdown;

use engineering_workbench::TaskKeeper;
use gpui::{App, AppContext as _, actions};
use workspace::{
    Workbench, WorkbenchKind, Workspace, register_serializable_item, register_workbench,
};

pub use runs::{
    AgentChoice, Queue, Queued, Run, RunState, TaskAction, TaskAgents, TaskRuns, open_project,
    tasks_for_agent,
};
pub use task_file::{Task, TaskContext};
pub use task_place::TaskPlaceButton;
pub use task_store::{StoredTask, TaskStore};
pub use tasks_view::TasksView;

actions!(
    project_tasks,
    [
        /// Shows the tasks of the project.
        OpenTasks,
    ]
);

pub fn init(cx: &mut App) {
    register_serializable_item::<TasksView>(cx);
    TaskKeeper(task_form::ask).register(cx);
    TaskRuns::init(cx);
    register_workbench(
        WorkbenchKind::Tasks,
        Workbench {
            // It has no files of its own, but the registry asks for this.
            open: |project, _, _, cx| {
                Box::new(cx.new(|cx| TasksView::new(project, gpui::WeakEntity::new_invalid(), cx)))
            },
            new_document: Some(("Open Tasks", || Box::new(OpenTasks))),
            combine: None,
            start: Some(|workspace, window, cx| {
                TasksView::show(workspace, window, cx);
            }),
        },
        cx,
    );
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &OpenTasks, window, cx| {
            workspace.show_workbench(WorkbenchKind::Tasks, window, cx);
        });
    })
    .detach();
}
