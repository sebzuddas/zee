//! Agents that are not in the Agent panel: how they find the running Zee, and
//! how it asks the person about them.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use acp_thread::PermissionOptions;
use agent_client_protocol::v2::schema as acp;
use anyhow::{Context as _, Result, bail};
use context_server::listener::Cancellation;
use futures::{FutureExt as _, channel::oneshot, select_biased};
use gpui::{
    App, AppContext as _, AsyncApp, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    WindowHandle,
};
use project::Project;
use serde::{Deserialize, Serialize};
use ui::prelude::*;
use uuid::Uuid;
use workspace::{
    MultiWorkspace, Workspace,
    notifications::{Notification, NotificationId, SuppressEvent},
};

const FILE: &str = "zee_agent_server.json";
const LONGEST_DETAILS: usize = 1500;

/// Where the running Zee listens. Only this user can read the file.
#[derive(Deserialize, Serialize)]
pub(crate) struct Address {
    pub socket: PathBuf,
    pub token: String,
}

impl Address {
    pub fn write(&self, folder: &Path) -> Result<()> {
        std::fs::create_dir_all(folder)?;
        // A temporary file is private from the start, unlike one that is
        // written first and protected later.
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.write_all(serde_json::to_string(self)?.as_bytes())?;
        file.persist(folder.join(FILE))?;
        Ok(())
    }

    pub fn read(folder: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(folder.join(FILE)).context("Zee is not running")?;
        Ok(serde_json::from_str(&text)?)
    }
}

/// The client and its connection stand in for a conversation.
#[derive(Clone)]
pub(crate) struct Outside {
    pub client: Arc<str>,
    pub connection: u64,
}

fn workspaces(cx: &App) -> Vec<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    let windows = cx.windows().into_iter();
    let windows = windows.filter_map(|window| window.downcast::<MultiWorkspace>());
    windows
        .filter_map(|window| {
            let workspaces = window.read(cx).ok()?.workspaces();
            Some(workspaces.map(move |workspace| (window, workspace.clone())))
        })
        .flatten()
        .collect()
}

/// The open project that a folder is in. The innermost one counts if projects
/// are in each other.
pub(crate) fn project_of(folder: &Path, cx: &App) -> Result<Entity<Project>> {
    let projects = workspaces(cx).into_iter();
    let projects = projects.map(|(_, workspace)| workspace.read(cx).project().clone());
    let found = projects
        .filter(|project| project.read(cx).is_local())
        .filter_map(|project| {
            let worktrees = project.read(cx).visible_worktrees(cx);
            let depth = worktrees
                .map(|worktree| worktree.read(cx).abs_path())
                .filter(|place| folder.starts_with(place))
                .map(|place| place.components().count())
                .max()?;
            Some((depth, project))
        })
        .max_by_key(|(depth, _)| *depth);
    let (_, project) = found.with_context(|| {
        format!(
            "No project that is open in Zee contains {}. The person has to open it in Zee, or \
             start you in the folder of an open one.",
            folder.display()
        )
    })?;
    Ok(project)
}

/// Asks in the window of the project, without taking the keyboard from what the
/// person does there.
pub(crate) async fn ask(
    client: &str,
    project: &Entity<Project>,
    question: String,
    details: Option<serde_json::Value>,
    options: PermissionOptions,
    cancellation: &Cancellation,
    cx: &mut AsyncApp,
) -> Result<acp::PermissionOption> {
    let PermissionOptions::Flat(options) = options else {
        bail!("The question has no simple answers.");
    };
    let (sender, answer) = oneshot::channel();
    let id = NotificationId::composite::<Question>(SharedString::from(Uuid::new_v4().to_string()));
    let title = format!("{client}, an agent outside Zee, asks:");
    let details = details.map(|details| {
        let details = in_words(&details);
        crate::command_tools::shorten(&details, LONGEST_DETAILS)
    });
    let workspace = cx.update(|cx| {
        let mut workspaces = workspaces(cx).into_iter();
        let found = workspaces.find(|(_, workspace)| workspace.read(cx).project() == project);
        let (_, workspace) = found.context("The project has no window, so nobody can answer.")?;
        workspace.update(cx, |workspace, cx| {
            workspace.show_notification(id.clone(), cx, |cx| {
                cx.new(|cx| Question {
                    title: title.into(),
                    question: question.into(),
                    details: details.map(Into::into),
                    options,
                    sender: Some(sender),
                    focus_handle: cx.focus_handle(),
                })
            })
        });
        anyhow::Ok(workspace)
    })?;
    let mut answer = answer.fuse();
    loop {
        let mut pause = cx
            .background_executor()
            .timer(Duration::from_millis(500))
            .fuse();
        select_biased! {
            answer = answer => {
                return answer.context("The person closed the question, so nothing was done.");
            }
            _ = pause => if cancellation.is_cancelled() {
                workspace.update(cx, |workspace, cx| workspace.dismiss_notification(&id, cx));
                bail!("The question was taken back.");
            }
        }
    }
}

/// People read simple values more easily without the marks of JSON.
fn in_words(details: &serde_json::Value) -> String {
    let lines = details.as_object().and_then(|details| {
        let lines = details
            .iter()
            .map(|(name, value)| Some(format!("{name}: {}", value.as_str()?)));
        lines.collect::<Option<Vec<_>>>()
    });
    match lines {
        Some(lines) => lines.join("\n"),
        None => serde_json::to_string_pretty(details).unwrap_or_default(),
    }
}

struct Question {
    title: SharedString,
    question: SharedString,
    details: Option<SharedString>,
    options: Vec<acp::PermissionOption>,
    sender: Option<oneshot::Sender<acp::PermissionOption>>,
    focus_handle: FocusHandle,
}

impl EventEmitter<DismissEvent> for Question {}
impl EventEmitter<SuppressEvent> for Question {}
impl Notification for Question {}

impl Focusable for Question {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Question {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let buttons = self.options.iter().enumerate().map(|(index, option)| {
            let chosen = option.clone();
            let button = Button::new(("answer", index), option.name.clone())
                .style(ButtonStyle::Outlined)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(sender) = this.sender.take()
                        && sender.send(chosen.clone()).is_err()
                    {
                        log::info!("the agent does not wait for the answer any more");
                    }
                    cx.emit(DismissEvent);
                }));
            div()
                .debug_selector(|| format!("answer-{index}"))
                .child(button)
        });
        v_flex()
            .occlude()
            .w_full()
            .p_3()
            .gap_2()
            .elevation_3(cx)
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        Label::new(self.title.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        IconButton::new("close", IconName::Close)
                            .icon_size(IconSize::Small)
                            .aria_label("Close")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    ),
            )
            .child(Label::new(self.question.clone()))
            .children(self.details.clone().map(|details| {
                div()
                    .id("details")
                    .max_h(rems(12.))
                    .overflow_y_scroll()
                    .child(
                        Label::new(details)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .buffer_font(cx),
                    )
            }))
            .child(h_flex().flex_wrap().gap_1().children(buttons))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_only_the_user_can_read_the_address() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = tempfile::tempdir().unwrap();
        let address = Address {
            socket: "/a".into(),
            token: "b".into(),
        };
        address.write(folder.path()).unwrap();
        address.write(folder.path()).unwrap();
        assert_eq!(Address::read(folder.path()).unwrap().token, "b");
        let file = std::fs::metadata(folder.path().join(FILE)).unwrap();
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
    }
}
