//! Keeps a record of what agents do with designs, for the person to read.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result};
use editor::{Editor, MultiBufferOffset};
use engineering_engine::AgentRequest;
use engineering_workbench::OpenAgentActivity;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, AppContext as _, AsyncWindowContext, Context, Global, WeakEntity, Window};
use language::Capability;
use multi_buffer::MultiBuffer;
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, UtcOffset};
use util::ResultExt as _;
use workspace::{Workspace, notifications::NotifyTaskExt as _};

const FILE: &str = "agent_activity.jsonl";
const OLD_FILE: &str = "agent_activity.old.jsonl";
/// A full record becomes the old one, which replaces the one before it.
const MOST_BYTES: u64 = 10 * 1024 * 1024;
const LONGEST_ARGUMENTS: usize = 2000;
const SHOWN_ENTRIES: usize = 1000;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Entry {
    /// In seconds since 1970.
    time: i64,
    pub agent: String,
    pub conversation: String,
    /// The message or call that the agent worked on.
    pub request: u64,
    /// The design, or else the folder of the project.
    pub place: PathBuf,
    /// The version of the design after this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum Event {
    Command {
        command: String,
        arguments: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
    },
    Check {
        failing_steps: usize,
        problems: usize,
    },
    Save {
        #[serde(skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
    },
    Undo {
        steps: usize,
    },
    /// What the person said when Zee asked them.
    Answer {
        question: String,
        answer: String,
    },
}

struct Activity {
    folder: Arc<Path>,
    entries: mpsc::UnboundedSender<Entry>,
}

impl Global for Activity {}

/// Records into a folder from now on.
pub(crate) fn init(folder: Arc<Path>, cx: &mut App) {
    let (entries, mut added) = mpsc::unbounded::<Entry>();
    cx.background_spawn({
        let folder = folder.clone();
        async move {
            while let Some(entry) = added.next().await {
                append(&folder, &entry)
                    .context("could not record what an agent did")
                    .log_err();
            }
        }
    })
    .detach();
    cx.set_global(Activity { folder, entries });
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(open_activity);
    })
    .detach();
}

pub(crate) fn record(
    request: &AgentRequest,
    place: PathBuf,
    version: Option<u64>,
    event: Event,
    cx: &App,
) {
    let Some(activity) = cx.try_global::<Activity>() else {
        return;
    };
    let entry = Entry {
        time: OffsetDateTime::now_utc().unix_timestamp(),
        agent: request.agent.to_string(),
        conversation: request.conversation.to_string(),
        request: request.number,
        place,
        version,
        event,
    };
    activity.entries.unbounded_send(entry).log_err();
}

pub(crate) fn command_event(
    command: String,
    arguments: &serde_json::Value,
    problem: Option<String>,
) -> Event {
    Event::Command {
        command,
        arguments: crate::command_tools::shorten(&arguments.to_string(), LONGEST_ARGUMENTS),
        problem,
    }
}

fn append(folder: &Path, entry: &Entry) -> Result<()> {
    let path = folder.join(FILE);
    let mut line = serde_json::to_string(entry)?;
    line.push('\n');
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    std::fs::create_dir_all(folder)?;
    let mut file: File = options.open(&path)?;
    if file.metadata()?.len() > MOST_BYTES {
        std::fs::rename(&path, folder.join(OLD_FILE))?;
        file = options.open(&path)?;
    }
    file.write_all(line.as_bytes())?;
    Ok(())
}

/// The entries about places in some folders, the oldest first.
pub(crate) fn read(folder: &Path, places: &[Arc<Path>]) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for file in [OLD_FILE, FILE] {
        let text = match std::fs::read_to_string(folder.join(file)) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        // Zee can have stopped in the middle of the last line.
        let read = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Entry>(line).ok());
        entries.extend(read.filter(|entry| {
            let mut places = places.iter();
            places.any(|place| entry.place.starts_with(place))
        }));
    }
    let extra = entries.len().saturating_sub(SHOWN_ENTRIES);
    entries.drain(..extra);
    Ok(entries)
}

fn describe(entries: &[Entry], places: &[Arc<Path>], offset: UtcOffset) -> String {
    let mut text = String::new();
    let mut last_request = None;
    for entry in entries {
        let request = (&entry.conversation, entry.request);
        if last_request != Some(request) {
            let time = OffsetDateTime::from_unix_timestamp(entry.time);
            let time = time.unwrap_or(OffsetDateTime::UNIX_EPOCH).to_offset(offset);
            let (date, hour, minute) = (time.date(), time.hour(), time.minute());
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("{date} {hour:02}:{minute:02}  {}\n", entry.agent));
            last_request = Some(request);
        }
        let mut names = places
            .iter()
            .filter_map(|place| entry.place.strip_prefix(place).ok());
        let place = names.next().unwrap_or(&entry.place).to_string_lossy();
        let what = match &entry.event {
            Event::Command {
                command,
                arguments,
                problem,
            } => {
                let arguments = if arguments == "{}" { "" } else { arguments };
                let problem = problem.as_ref();
                let problem = problem.map_or(String::new(), |it| format!("  failed: {it}"));
                format!("ran {command} {arguments}{problem}")
            }
            Event::Check {
                failing_steps,
                problems,
            } => format!("checked: {failing_steps} failing steps, {problems} problems"),
            Event::Save { problem: None } => "saved".into(),
            Event::Save {
                problem: Some(problem),
            } => format!("not saved: {problem}"),
            Event::Undo { steps } => format!("undid {steps} steps"),
            Event::Answer { question, answer } => {
                format!("Zee asked \"{question}\", and the answer was {answer}")
            }
        };
        let version = entry.version;
        let version = version.map_or(String::new(), |version| format!(" (version {version})"));
        let place = if place.is_empty() {
            String::new()
        } else {
            format!("{place}{version}: ")
        };
        text.push_str(&format!("  {place}{}\n", what.trim_end()));
    }
    text
}

fn open_activity(
    workspace: &mut Workspace,
    _: &OpenAgentActivity,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(activity) = cx.try_global::<Activity>() else {
        return;
    };
    let folder = activity.folder.clone();
    let worktrees = workspace.project().read(cx).visible_worktrees(cx);
    let places = worktrees.map(|it| it.read(cx).abs_path()).collect();
    let opened = cx.spawn_in(window, async move |workspace, cx| {
        show(&workspace, folder, places, cx).await
    });
    opened.detach_and_notify_err(cx.weak_entity(), window, cx);
}

async fn show(
    workspace: &WeakEntity<Workspace>,
    folder: Arc<Path>,
    places: Vec<Arc<Path>>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let text = cx.background_spawn(async move {
        let entries = read(&folder, &places)?;
        anyhow::Ok(match entries.is_empty() {
            true => "No agent has worked on the designs of this project yet.\n".to_owned(),
            false => describe(&entries, &places, offset),
        })
    });
    let text = text.await?;
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone())?;
    let buffer = project.update(cx, |project, cx| project.create_buffer(None, false, cx));
    let buffer = buffer.await?;
    buffer.update(cx, |buffer, cx| {
        buffer.set_text(text, cx);
        buffer.set_capability(Capability::ReadOnly, cx);
    });
    let buffer =
        cx.new(|cx| MultiBuffer::singleton(buffer, cx).with_title("Agent Activity".into()));
    workspace.update_in(cx, |workspace, window, cx| {
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_multibuffer(buffer, Some(project), window, cx);
            editor.set_read_only(true);
            let end: MultiBufferOffset = editor.buffer().read(cx).len(cx);
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges(Some(end..end));
            });
            editor
        });
        workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_describes_each_request_once() {
        let entry = |request, version, event| Entry {
            time: 1_767_100_000,
            agent: "Codex".into(),
            conversation: "one".into(),
            request,
            place: "/project/parts/plate.sc".into(),
            version,
            event,
        };
        let hole = serde_json::json!({ "diameter": 6 });
        let entries = [
            entry(1, Some(2), command_event("solid.hole".into(), &hole, None)),
            entry(1, Some(2), Event::Save { problem: None }),
            entry(2, None, Event::Undo { steps: 1 }),
        ];
        let folder = tempfile::tempdir().unwrap();
        for entry in &entries {
            append(folder.path(), entry).unwrap();
        }
        let places = [Arc::from(Path::new("/project"))];
        assert_eq!(read(folder.path(), &places).unwrap(), entries);
        let elsewhere = [Arc::from(Path::new("/other"))];
        assert!(read(folder.path(), &elsewhere).unwrap().is_empty());
        assert_eq!(
            describe(&entries, &places, UtcOffset::UTC),
            "2025-12-30 13:06  Codex\n  parts/plate.sc (version 2): ran solid.hole \
             {\"diameter\":6}\n  parts/plate.sc (version 2): saved\n\n2025-12-30 13:06  Codex\n  \
             parts/plate.sc: undid 1 steps\n"
        );
    }
}
