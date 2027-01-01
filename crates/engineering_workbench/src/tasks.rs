//! What connects files and designs to the tasks of a project, wherever those are kept.

use std::path::PathBuf;

use gpui::{App, FocusHandle, Global, SharedString, WeakEntity, Window, actions};
use serde_json::Value;
use ui::ContextMenu;
use util::ResultExt as _;
use workspace::Workspace;

use crate::MenuChoice;

actions!(
    engineering_workbench,
    [
        /// Adds a task about what is selected in a design, or about the whole file.
        AddTask,
    ]
);

/// What a new task is about.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskTarget {
    pub abs_path: PathBuf,
    /// A whole part of the design, and what its workbench finds it by.
    pub part: Option<(SharedString, Value)>,
}

/// Asks for the rest of a new task.
#[derive(Clone, Copy)]
pub struct TaskKeeper(
    pub fn(TaskTarget, &mut Workspace, &mut Window, &mut gpui::Context<Workspace>),
);

impl Global for TaskKeeper {}

impl TaskKeeper {
    pub fn register(self, cx: &mut App) {
        cx.set_global(self);
    }

    pub fn get(cx: &App) -> Option<Self> {
        cx.try_global::<Self>().copied()
    }
}

/// Adds a task about the selection of a design.
pub fn add_task(focus_handle: &FocusHandle) -> MenuChoice {
    let focus_handle = focus_handle.clone();
    MenuChoice::new("Add Task…", move |window, cx| {
        window.focus(&focus_handle, cx);
        focus_handle.dispatch_action(&AddTask, window, cx);
    })
}

pub fn add_file_task(
    menu: ContextMenu,
    abs_path: PathBuf,
    workspace: WeakEntity<Workspace>,
) -> ContextMenu {
    menu.entry("Add Task…", None, move |window, cx| {
        let Some(TaskKeeper(add)) = TaskKeeper::get(cx) else {
            return;
        };
        let target = TaskTarget {
            abs_path: abs_path.clone(),
            part: None,
        };
        let asked = workspace.update(cx, |workspace, cx| add(target, workspace, window, cx));
        asked.log_err();
    })
}
