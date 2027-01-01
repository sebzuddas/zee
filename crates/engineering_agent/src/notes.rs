//! The project notes: goals, requirements, decisions, and what must not change,
//! in one text file that people can edit as well.

use std::{collections::BTreeSet, ops::Range, path::Path, sync::Arc};

use anyhow::{Context as _, Result, bail, ensure};
use context_server::{
    listener::{Caller, McpServerTool, ToolResponse},
    types::ToolAnnotations,
};
use engineering_workbench::{
    AgentRules, RequirementKeeper, TaskFolders, beyond_limits, read_measure, require_trust,
};
use gpui::{App, AsyncApp, Entity, WeakEntity};
use language::Buffer;
use project::{Project, ProjectPath};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use settings::{Measure, Settings as _};
use util::{ResultExt as _, paths::PathStyle, rel_path::RelPath};

use crate::{
    AgentServer,
    activity::{self, Decision, Event},
    command_tools::{annotations, json_response, shorten},
    holds,
    tools::{conversation, find_design},
};

pub(crate) const NOTES_FILE: &str = "zee-notes.md";
const TITLE: &str = "# Project Notes\n";
const REMOVED: &str = "(removed)";
const LONGEST_NOTES: usize = 24_000;

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NoteKind {
    Goal,
    Requirement,
    Decision,
    /// Something that must not change.
    Fixed,
}

impl NoteKind {
    const ALL: [Self; 4] = [Self::Goal, Self::Requirement, Self::Decision, Self::Fixed];

    fn heading(self) -> &'static str {
        match self {
            Self::Goal => "## Goals",
            Self::Requirement => "## Requirements",
            Self::Decision => "## Decisions",
            Self::Fixed => "## Do Not Change",
        }
    }

    fn letter(self) -> char {
        match self {
            Self::Goal => 'G',
            Self::Requirement => 'R',
            Self::Decision => 'D',
            Self::Fixed => 'F',
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Goal => "goal",
            Self::Requirement => "requirement",
            Self::Decision => "decision",
            Self::Fixed => "what must not change",
        }
    }
}

#[derive(Debug, PartialEq)]
struct Note {
    name: String,
    text: String,
    design: Option<String>,
    range: Range<usize>,
}

/// The notes with a short name, such as `### R-1: The wall is 3 mm thick`. Other
/// text belongs to the person and stays as it is.
fn parse(text: &str) -> Vec<Note> {
    let mut notes: Vec<Note> = Vec::new();
    let mut is_open = false;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let end = start + line.len();
        let heading = line.trim_end();
        if let Some(rest) = heading.strip_prefix("### ")
            && let Some((name, text)) = rest.split_once(": ")
            && is_name(name)
        {
            notes.push(Note {
                name: name.into(),
                text: text.into(),
                design: None,
                range: start..end,
            });
            is_open = true;
        } else if !line.starts_with("- ") {
            is_open = false;
        } else if is_open && let Some(note) = notes.last_mut() {
            note.range.end = end;
            if let Some(design) = heading.strip_prefix("- Design: ") {
                note.design = Some(design.into());
            }
        }
        start = end;
    }
    notes
}

/// The line of a note in the text of the notes, counted from 0.
pub(crate) fn line_of(text: &str, name: &str) -> Option<usize> {
    let note = parse(text).into_iter().find(|note| note.name == name)?;
    Some(text.get(..note.range.start)?.matches('\n').count())
}

pub(crate) fn is_name(name: &str) -> bool {
    let number = name.split_once('-').and_then(|(letter, number)| {
        let is_kind = |kind: &NoteKind| letter == kind.letter().to_string();
        NoteKind::ALL.iter().any(is_kind).then_some(number)
    });
    number.is_some_and(|number| number.parse::<u32>().is_ok())
}

/// Names are not used again, so that what was said about one stays true.
fn next_name<'a>(kind: NoteKind, names: impl Iterator<Item = &'a str>) -> String {
    let prefix = format!("{}-", kind.letter());
    let numbers = names.filter_map(|name| name.strip_prefix(&prefix)?.parse::<u32>().ok());
    format!("{prefix}{}", numbers.max().unwrap_or(0) + 1)
}

/// The text with a note in it, in place of an older one with its name.
fn with_note(text: &str, kind: NoteKind, name: &str, note: &str) -> String {
    let mut text = text.to_owned();
    if let Some(old) = parse(&text).into_iter().find(|old| old.name == name) {
        text.replace_range(old.range, note);
        return text;
    }
    if text.trim().is_empty() {
        text = TITLE.into();
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let mut start = 0;
    let mut end_of_section = None;
    for line in text.split_inclusive('\n') {
        if line.trim_end() == kind.heading() {
            end_of_section = Some(text.len());
        } else if end_of_section == Some(text.len())
            && (line.starts_with("## ") || line.starts_with("# "))
        {
            end_of_section = Some(start);
            break;
        }
        start += line.len();
    }
    match end_of_section {
        Some(end) => {
            let before = text.get(..end).unwrap_or_default().trim_end().to_owned();
            let after = text.get(end..).unwrap_or_default();
            let gap = if after.is_empty() { "" } else { "\n" };
            format!("{before}\n\n{note}{gap}{after}")
        }
        None => format!("{}\n\n{}\n\n{note}", text.trim_end(), kind.heading()),
    }
}

/// Text of an agent in one line, so that it cannot look like another note.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The top folder of the project, whose notes agents read, if it is trusted. The
/// text of others would reach the agent like an instruction.
fn notes_path(project: &Entity<Project>, cx: &mut App) -> Result<(Arc<Path>, ProjectPath)> {
    let worktree = project.read(cx).visible_worktrees(cx).next();
    let worktree = worktree.context("The project has no folder.")?;
    let (worktree_id, folder) = (worktree.read(cx).id(), worktree.read(cx).abs_path());
    require_trust(project, worktree_id, "Reading the project notes", cx)?;
    let path = RelPath::new(Path::new(NOTES_FILE), PathStyle::local())?.into_arc();
    Ok((folder, ProjectPath { worktree_id, path }))
}

/// A person can have the notes open, so this goes through their buffer.
async fn open(project: &Entity<Project>, cx: &mut AsyncApp) -> Result<(Arc<Path>, Entity<Buffer>)> {
    let (folder, path) = cx.update(|cx| notes_path(project, cx))?;
    let buffer = project.update(cx, |project, cx| project.open_buffer(path, cx));
    Ok((folder, buffer.await?))
}

/// The folder by which decisions are held, also in a project without notes.
pub(crate) fn notes_folder(project: &Entity<Project>, cx: &App) -> Option<Arc<Path>> {
    let worktree = project.read(cx).visible_worktrees(cx).next()?;
    Some(worktree.read(cx).abs_path())
}

/// The files that keep the requirements of a project, once it has a system.
fn requirement_files(project: &Entity<Project>, cx: &App) -> Vec<String> {
    let Some(keeper) = RequirementKeeper::get(cx) else {
        return Vec::new();
    };
    let files = (keeper.files)(project.read(cx), cx).into_iter();
    files.map(|it| it.path.as_unix_str().to_owned()).collect()
}

/// What the notes require of a design, with what they require of all of them.
pub(crate) async fn requirements_of(
    project: &Entity<Project>,
    design: &str,
    cx: &mut AsyncApp,
) -> Vec<String> {
    // Notes that cannot be read do not keep a design from being opened.
    let Some((_, buffer)) = open(project, cx).await.log_err() else {
        return Vec::new();
    };
    let text = buffer.read_with(cx, |buffer, _| buffer.text());
    let files = cx.update(|cx| requirement_files(project, cx));
    let elsewhere = files.into_iter().filter(|it| it != design).map(|it| {
        format!("{it} has requirements of this project. Read those that matter with `read_model`.")
    });
    let notes = parse(&text)
        .into_iter()
        .filter(|note| {
            let is_binding = note.name.starts_with(['R', 'F']);
            let is_about = note.design.as_ref().is_none_or(|about| about == design);
            is_binding && is_about && note.text != REMOVED
        })
        .map(|note| format!("{}: {}", note.name, note.text));
    elsewhere.chain(notes).collect()
}

#[derive(Clone)]
pub(crate) struct ReadNotes(pub WeakEntity<AgentServer>);

/// Reads the project notes: goals, requirements, decisions, and what must not
/// change, and the decisions that the person holds. Read them before you design,
/// and look for what matters to the task.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct ReadNotesInput {}

impl McpServerTool for ReadNotes {
    type Input = ReadNotesInput;
    type Output = ();

    const NAME: &'static str = "read_notes";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Read Project Notes", true)
    }

    async fn run(
        &self,
        _: ReadNotesInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let project = conversation(&self.0, &caller, cx)?.project()?;
        let (_, buffer) = open(&project, cx).await?;
        let text = buffer.read_with(cx, |buffer, _| buffer.text());
        let notes = match text.trim().is_empty() {
            true => "There are no notes yet. `write_note` starts them.".into(),
            false => shorten(&text, LONGEST_NOTES),
        };
        json_response(&json!({
            "file": NOTES_FILE,
            "notes": notes,
            // Requirements in these files count more than those in the notes.
            "requirements_are_in": cx.update(|cx| requirement_files(&project, cx)),
            "held_decisions": cx.update(|cx| holds::describe(&project, cx)),
        }))
    }
}

#[derive(Clone)]
pub(crate) struct WriteNote(pub WeakEntity<AgentServer>);

/// Adds, changes, or removes one of the project notes. Record a decision when
/// you choose between real alternatives, with why. Do not describe the design,
/// which its file already does. Zee asks the person about requirements and about
/// what must not change. The person can hold a decision, and then only they can
/// change it.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct WriteNoteInput {
    kind: NoteKind,
    /// The short name of a note to change, such as "D-1". Leave it out to add
    /// one.
    #[serde(default)]
    name: Option<String>,
    /// The note in one sentence. Without it, the named note is removed.
    #[serde(default)]
    text: Option<String>,
    /// For a decision: the reason.
    #[serde(default)]
    why: Option<String>,
    /// For a decision: what else was possible, and why not.
    #[serde(default)]
    alternatives: Option<String>,
    /// For a decision: the calculation, check, or source behind it.
    #[serde(default)]
    evidence: Option<String>,
    /// For a decision: the requirement that it serves, such as "R-1".
    #[serde(default)]
    requirement: Option<String>,
    /// The design that the note is about, as `overview` names it.
    #[serde(default)]
    design: Option<String>,
    /// For a decision about a number in the design: how to read it, so that Zee
    /// can check it when the person holds the decision. The design has to be
    /// open.
    #[serde(default)]
    measure: Option<Measure>,
}

impl WriteNoteInput {
    fn lines(&self, name: &str, version: Option<u64>) -> String {
        let Some(text) = &self.text else {
            return format!("### {name}: {REMOVED}\n");
        };
        let mut lines = format!("### {name}: {}\n", one_line(text));
        let measure = self.measure.as_ref().map(holds::describe_measure);
        for (label, value) in [
            ("Why", &self.why),
            ("Alternatives", &self.alternatives),
            ("Evidence", &self.evidence),
            ("Requirement", &self.requirement),
            ("Design", &self.design),
            ("Version", &version.map(|version| version.to_string())),
            ("Measure", &measure),
        ] {
            if let Some(value) = value {
                lines.push_str(&format!("- {label}: {}\n", one_line(value)));
            }
        }
        lines
    }
}

impl McpServerTool for WriteNote {
    type Input = WriteNoteInput;
    type Output = ();

    const NAME: &'static str = "write_note";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Write Project Note", false)
    }

    async fn run(
        &self,
        input: WriteNoteInput,
        caller: Caller,
        cx: &mut AsyncApp,
    ) -> Result<ToolResponse<()>> {
        let conversation = conversation(&self.0, &caller, cx)?;
        let project = conversation.project()?;
        let kind = input.kind;
        ensure!(
            input.name.is_some() || input.text.is_some(),
            "Give the text of the note."
        );
        let text = input.text.as_deref().map(one_line);
        ensure!(
            text.as_ref().is_none_or(|text| !text.is_empty()),
            "The text of the note is empty."
        );
        let (folder, _) = cx.update(|cx| notes_path(&project, cx))?;
        if kind == NoteKind::Requirement && input.name.is_none() {
            let files = cx.update(|cx| requirement_files(&project, cx));
            ensure!(
                files.is_empty(),
                "The requirements of this project are in {}. Open it and use `propose` there.",
                files.join(", ")
            );
        }
        let held: BTreeSet<_> = cx.update(|cx| {
            let original = TaskFolders::original(&folder, cx);
            let held = AgentRules::get_global(cx).held_decisions(&original);
            held.map(|held| held.name.clone()).collect()
        });
        if let Some(name) = &input.name {
            ensure!(
                name.starts_with(kind.letter()) && is_name(name),
                "{name} is not the name of a {}.",
                kind.title()
            );
            ensure!(
                !held.contains(name),
                "The person holds {name}, so only they can change it. Tell them what you would \
                 change and why, and wait for their answer."
            );
        }
        let mut version = None;
        let mut value = None;
        if let Some(measure) = &input.measure {
            ensure!(kind == NoteKind::Decision, "Only a decision has a measure.");
            let design = input.design.as_deref();
            let design = design.context("A measure needs the design that it is read from.")?;
            let session = cx.update(|cx| find_design(&project, design, cx))?;
            holds::require_reading(&self.0, &session, measure, cx)?;
            let read = read_measure(&session, measure, cx).await?;
            if let Some(problem) = beyond_limits(measure, read) {
                bail!("The decision is not true now: {problem}.");
            }
            value = Some(read);
        }
        if let Some(design) = &input.design {
            let session = cx.update(|cx| find_design(&project, design, cx)).ok();
            version = session.map(|it| it.read_with(cx, |session, _| session.design_version()));
        }

        let notes_file = folder.join(NOTES_FILE);
        if matches!(kind, NoteKind::Requirement | NoteKind::Fixed) {
            let what = kind.title();
            let question = match (&input.name, &text) {
                (None, Some(text)) => format!("Add to the project notes, as {what}: {text}"),
                (Some(name), Some(text)) => {
                    format!("Change {name} in the project notes to: {text}")
                }
                (Some(name), None) => format!("Remove {name} from the project notes"),
                (None, None) => bail!("Give the text of the note."),
            };
            conversation
                .ask(question, &notes_file, None, None, cx)
                .await?;
        }

        let (_, buffer) = open(&project, cx).await?;
        let name = buffer.update(cx, |buffer, cx| {
            ensure!(
                !buffer.is_dirty() && !buffer.has_conflict(),
                "The person is editing {NOTES_FILE}. Ask them to save it first."
            );
            let notes = buffer.text();
            let known = parse(&notes);
            let name = match &input.name {
                Some(name) => {
                    let is_known = known.iter().any(|note| note.name == *name);
                    ensure!(is_known, "There is no note {name}.");
                    name.clone()
                }
                None => {
                    let names = known.iter().map(|note| &note.name).chain(&held);
                    next_name(kind, names.map(String::as_str))
                }
            };
            let lines = input.lines(&name, version);
            buffer.set_text(with_note(&notes, kind, &name, &lines), cx);
            Ok(name)
        })?;
        let saved = project.update(cx, |project, cx| project.save_buffer(buffer, cx));
        saved.await?;

        let event = match (kind, text.clone()) {
            (NoteKind::Decision, Some(text)) => Event::Decision(Decision {
                name: name.clone(),
                text,
                why: input.why,
                alternatives: input.alternatives,
                evidence: input.evidence,
                requirement: input.requirement,
                design: input.design,
                measure: input.measure,
                value,
            }),
            (_, Some(text)) => Event::Note {
                name: name.clone(),
                text,
            },
            (_, None) => Event::Note {
                name: name.clone(),
                text: REMOVED.into(),
            },
        };
        let request = conversation.request(cx)?;
        cx.update(|cx| activity::record(&request, notes_file, version, event, cx));
        json_response(&json!({ "name": name, "file": NOTES_FILE }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_notes_go_into_their_section_and_leave_other_text_alone() {
        let first = with_note("", NoteKind::Decision, "D-1", "### D-1: Use steel\n");
        assert_eq!(
            first,
            "# Project Notes\n\n## Decisions\n\n### D-1: Use steel\n"
        );
        let own = "# Mine\nHello.\n\n## Requirements\nBy hand.\n\n## Decisions\n\n### D-1: Use \
                   steel\n- Why: It is strong\n\nMore.\n\n## Later\nA thought.\n";
        let added = with_note(own, NoteKind::Requirement, "R-1", "### R-1: Light\n");
        assert!(
            added.contains("By hand.\n\n### R-1: Light\n\n## Decisions"),
            "{added}"
        );
        let added = with_note(&added, NoteKind::Decision, "D-2", "### D-2: Two bolts\n");
        assert!(
            added.contains("More.\n\n### D-2: Two bolts\n\n## Later\nA thought."),
            "{added}"
        );
        let changed = with_note(
            &added,
            NoteKind::Decision,
            "D-1",
            "### D-1: Use brass\n- Design: a.sc\n",
        );
        assert!(!changed.contains("steel"), "{changed}");
        assert!(changed.contains("- Design: a.sc\n\nMore.\n"), "{changed}");
        let notes = parse(&changed);
        let names: Vec<_> = notes.iter().map(|note| note.name.as_str()).collect();
        assert_eq!(names, ["R-1", "D-1", "D-2"]);
        assert_eq!(notes[1].design.as_deref(), Some("a.sc"));
        assert!(changed.starts_with("# Mine\nHello.\n"), "{changed}");
    }

    #[test]
    fn test_names_are_not_used_again() {
        let next = |names: &[&str]| next_name(NoteKind::Decision, names.iter().copied());
        assert_eq!(next(&[]), "D-1");
        assert_eq!(next(&["D-2", "R-7"]), "D-3");
        assert!(is_name("F-12") && !is_name("X-1") && !is_name("D-") && !is_name("Note"));
        assert_eq!(one_line("a\n## b\n"), "a ## b");
    }
}
