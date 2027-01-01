//! Keeps a record of what agents do with designs, for the person to read.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result};
use collections::HashMap;
use engineering_engine::AgentRequest;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, AppContext as _, Entity, EventEmitter, Global, Task};
use project_tasks::TaskRuns;
use serde::{Deserialize, Serialize};
use settings::Measure;
use time::OffsetDateTime;
use util::ResultExt as _;

const FILE: &str = "agent_activity.jsonl";
const OLD_FILE: &str = "agent_activity.old.jsonl";
/// A full record becomes the old one, which replaces the one before it.
const MOST_BYTES: u64 = 10 * 1024 * 1024;
const LONGEST_ARGUMENTS: usize = 2000;
const SHOWN_ENTRIES: usize = 1000;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct Entry {
    /// In seconds since 1970.
    pub time: i64,
    pub agent: String,
    pub conversation: String,
    /// The message or call that the agent worked on.
    pub request: u64,
    /// The design, or else the folder of the project.
    pub place: PathBuf,
    /// The version of the design after this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    /// The task that the agent worked on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskPlace>,
    #[serde(flatten)]
    pub event: Event,
}

/// A task and where the work on it was done, which is gone once it is accepted.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct TaskPlace {
    pub id: String,
    /// The main folder of the project.
    pub project: PathBuf,
    /// The folder that the agent had for the task.
    pub folder: PathBuf,
}

impl Entry {
    pub fn is_about(&self, places: &[Arc<Path>]) -> bool {
        let mut places = places.iter();
        places.any(|place| {
            let task = self.task.as_ref();
            self.place.starts_with(place) || task.is_some_and(|it| it.project.starts_with(place))
        })
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum Event {
    Command {
        command: String,
        arguments: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
        /// What the command wrote besides the design, such as an export.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<PathBuf>,
    },
    /// The agent made a new design.
    Create {
        files: Vec<PathBuf>,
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
    /// What the agent decided, as it said itself.
    Decision(Decision),
    /// Another project note than a decision was written.
    Note {
        name: String,
        text: String,
    },
    /// The agent suggested, took, or finished a task.
    Task {
        name: String,
        text: String,
        what: String,
    },
    /// The person holds a decision from now on, or does not any more.
    Hold {
        name: String,
        text: String,
        is_held: bool,
    },
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub(crate) struct Decision {
    pub name: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternatives: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requirement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measure: Option<Measure>,
    /// What the measure read when the agent decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
}

/// Tells about each new entry.
pub(crate) struct NewEntries;

impl EventEmitter<Entry> for NewEntries {}

struct Activity {
    folder: Arc<Path>,
    entries: mpsc::UnboundedSender<Entry>,
    new_entries: Entity<NewEntries>,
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
    let new_entries = cx.new(|_| NewEntries);
    cx.set_global(Activity {
        folder,
        entries,
        new_entries,
    });
}

/// Where the record is, and what tells about new entries.
pub(crate) fn source(cx: &App) -> Option<(Arc<Path>, Entity<NewEntries>)> {
    let activity = cx.try_global::<Activity>()?;
    Some((activity.folder.clone(), activity.new_entries.clone()))
}

pub(crate) fn record(
    request: &AgentRequest,
    place: PathBuf,
    version: Option<u64>,
    event: Event,
    cx: &mut App,
) {
    let Some(activity) = cx.try_global::<Activity>() else {
        return;
    };
    let runs = TaskRuns::try_global(cx);
    let run = runs.and_then(|runs| runs.read(cx).run_in(&place).cloned());
    let task = run.map(|run| TaskPlace {
        id: run.task,
        project: run.root,
        folder: run.folder,
    });
    let entry = Entry {
        time: OffsetDateTime::now_utc().unix_timestamp(),
        agent: request.agent.to_string(),
        conversation: request.conversation.to_string(),
        request: request.number,
        place,
        version,
        task,
        event,
    };
    let new_entries = activity.new_entries.clone();
    activity.entries.unbounded_send(entry.clone()).log_err();
    new_entries.update(cx, |_, cx| cx.emit(entry));
}

pub(crate) fn command_event(
    command: String,
    arguments: &serde_json::Value,
    problem: Option<String>,
    files: Vec<PathBuf>,
) -> Event {
    Event::Command {
        command,
        arguments: crate::command_tools::shorten(&arguments.to_string(), LONGEST_ARGUMENTS),
        problem,
        files,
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
        entries.extend(read.filter(|entry| entry.is_about(places)));
    }
    let extra = entries.len().saturating_sub(SHOWN_ENTRIES);
    entries.drain(..extra);
    Ok(entries)
}

/// A command of an agent that changed a design.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskCommand {
    pub design: PathBuf,
    /// With its arguments.
    pub text: String,
}

/// What an agent did to the designs of a task, the oldest first.
pub fn commands_of_task(project: &Path, task: &str, cx: &App) -> Task<Result<Vec<TaskCommand>>> {
    let Some((folder, _)) = source(cx) else {
        return Task::ready(Ok(Vec::new()));
    };
    let (project, task) = (Arc::<Path>::from(project), task.to_owned());
    cx.background_spawn(async move {
        let entries = read(&folder, std::slice::from_ref(&project))?;
        let entries = entries.into_iter().filter(|entry| {
            let place = entry.task.as_ref();
            place.is_some_and(|it| it.id == task && *it.project == *project)
        });
        Ok(changes(entries))
    })
}

fn changes(entries: impl Iterator<Item = Entry>) -> Vec<TaskCommand> {
    let mut versions = HashMap::<PathBuf, u64>::default();
    let mut commands = Vec::new();
    for entry in entries {
        let Some(version) = entry.version else {
            continue;
        };
        // A design has the first version when it opens, and starts again with it when it
        // is opened another time.
        let before = versions.insert(entry.place.clone(), version).unwrap_or(1);
        if let Event::Command {
            command,
            arguments,
            problem: None,
            ..
        } = entry.event
            && version > before
        {
            commands.push(TaskCommand {
                design: entry.place,
                text: format!("{command} {arguments}"),
            });
        }
    }
    commands
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_keeps_what_belongs_to_the_project() {
        let entry = |event| Entry {
            time: 1_767_100_000,
            agent: "Codex".into(),
            conversation: "one".into(),
            request: 1,
            place: "/project/parts/plate.sc".into(),
            version: Some(2),
            task: None,
            event,
        };
        let hole = serde_json::json!({ "diameter": 6 });
        let entries = [
            entry(command_event("solid.hole".into(), &hole, None, Vec::new())),
            entry(Event::Save { problem: None }),
            entry(Event::Decision(Decision {
                name: "D-1".into(),
                text: "The wall is at least 3 mm".into(),
                why: Some("It carries the motor".into()),
                measure: Some(Measure {
                    command: "inspect".into(),
                    arguments: serde_json::json!({ "body": 1 }),
                    value: "/wall".into(),
                    at_least: Some(3.0),
                    at_most: None,
                }),
                value: Some(3.5),
                ..Decision::default()
            })),
        ];
        let folder = tempfile::tempdir().unwrap();
        for entry in &entries {
            append(folder.path(), entry).unwrap();
        }
        let places = [Arc::from(Path::new("/project"))];
        assert_eq!(read(folder.path(), &places).unwrap(), entries);
        let elsewhere = [Arc::from(Path::new("/other"))];
        assert!(read(folder.path(), &elsewhere).unwrap().is_empty());

        // Work on a task is in another folder, and still belongs to the project.
        let mut on_task = entry(Event::Undo { steps: 1 });
        on_task.task = Some(TaskPlace {
            id: "TASK-1".into(),
            project: "/other".into(),
            folder: "/project".into(),
        });
        append(folder.path(), &on_task).unwrap();
        assert_eq!(read(folder.path(), &elsewhere).unwrap(), [on_task]);
    }
    #[test]
    fn test_lists_only_commands_that_changed_a_design() {
        let entry = |place: &str, version, name: &str, problem: Option<&str>| Entry {
            time: 1_767_100_000,
            agent: "Codex".into(),
            conversation: "one".into(),
            request: 1,
            place: place.into(),
            version: Some(version),
            task: None,
            event: Event::Command {
                command: name.into(),
                arguments: "{}".into(),
                problem: problem.map(Into::into),
                files: Vec::new(),
            },
        };
        let entries = [
            entry("/plate.sc", 1, "inspect", None),
            entry("/plate.sc", 2, "solid.box", None),
            entry("/rail.sc", 2, "solid.hole", None),
            entry("/plate.sc", 2, "inspect", None),
            entry("/plate.sc", 3, "solid.fillet", Some("no edge")),
            // It was closed and opened again.
            entry("/plate.sc", 1, "inspect", None),
            entry("/plate.sc", 2, "solid.move", None),
        ];
        let found = changes(entries.into_iter()).into_iter();
        let found: Vec<_> = found.map(|it| it.text).collect();
        assert_eq!(found, ["solid.box {}", "solid.hole {}", "solid.move {}"]);
    }
}
