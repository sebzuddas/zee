//! A task as a Markdown file in the format of Backlog.md. Only the lines that a
//! change is about are written again, so what other programs and people put into the
//! file stays.

use std::ops::Range;

use anyhow::{Context as _, Result, bail};
use serde_yaml::Value;

const FENCE: &str = "---";
const DESCRIPTION_BEGIN: &str = "<!-- SECTION:DESCRIPTION:BEGIN -->";
const DESCRIPTION_END: &str = "<!-- SECTION:DESCRIPTION:END -->";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub status: String,
    pub assignees: Vec<String>,
    /// As year-month-day.
    pub due_date: Option<String>,
    pub dependencies: Vec<String>,
    /// Files and web addresses. The files are relative to the project.
    pub references: Vec<String>,
    pub description: String,
    pub context: TaskContext,
}

/// What Zee knows about a task and Backlog.md does not. It is under one key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskContext {
    /// The file of the design that has the part.
    pub design: Option<String>,
    pub part: Option<String>,
    /// Lets the workbench of the design find the part again.
    pub reference: Option<String>,
    /// The file of the system that has the requirement and the element.
    pub system: Option<String>,
    pub requirement: Option<String>,
    /// In the work breakdown structure.
    pub element: Option<String>,
    /// The file with the comment that the task was made from.
    pub comment: Option<String>,
    /// The git branch with the work of an agent.
    pub branch: Option<String>,
    /// The agent that suggested it. Nobody works on it before the person agrees.
    pub proposed_by: Option<String>,
}

impl TaskContext {
    fn fields(&self) -> [(&'static str, &Option<String>); 9] {
        [
            ("design", &self.design),
            ("part", &self.part),
            ("reference", &self.reference),
            ("system", &self.system),
            ("requirement", &self.requirement),
            ("element", &self.element),
            ("comment", &self.comment),
            ("branch", &self.branch),
            ("proposed_by", &self.proposed_by),
        ]
    }
}

struct Parts {
    /// Between the fences.
    fields: Range<usize>,
    body: Range<usize>,
}

fn parts(text: &str) -> Result<Parts> {
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().unwrap_or_default();
    if first.trim_end() != FENCE {
        bail!("It does not begin with the fields of a task.");
    }
    let start = first.len();
    let mut end = start;
    for line in lines {
        if line.trim_end() == FENCE {
            return Ok(Parts {
                fields: start..end,
                body: end + line.len()..text.len(),
            });
        }
        end += line.len();
    }
    bail!("The fields of the task have no end.")
}

fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        _ => None,
    }
    .filter(|it| !it.is_empty())
}

fn list_of(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Sequence(values)) => values.iter().filter_map(text_of).collect(),
        Some(value) => text_of(value).into_iter().collect(),
        None => Vec::new(),
    }
}

fn description_range(body: &str) -> Option<Range<usize>> {
    let start = body.find(DESCRIPTION_BEGIN)? + DESCRIPTION_BEGIN.len();
    let end = start + body.get(start..)?.find(DESCRIPTION_END)?;
    Some(start..end)
}

pub fn parse(text: &str) -> Result<Task> {
    let parts = parts(text)?;
    let fields = text.get(parts.fields).unwrap_or_default();
    let fields: Value = serde_yaml::from_str(fields).context("Its fields cannot be read.")?;
    let field = |name: &str| fields.get(name).and_then(text_of);
    let body = text.get(parts.body).unwrap_or_default();
    let description = description_range(body).and_then(|it| body.get(it));
    let own = fields.get("zee");
    let own = |name: &str| own.and_then(|it| it.get(name)).and_then(text_of);
    Ok(Task {
        id: field("id").context("The task has no ID.")?,
        title: field("title").unwrap_or_default(),
        status: field("status").unwrap_or_default(),
        assignees: list_of(fields.get("assignee")),
        // Backlog.md can add a time to dates.
        due_date: field("due_date").map(|it| it.chars().take(10).collect()),
        dependencies: list_of(fields.get("dependencies")),
        references: list_of(fields.get("references")),
        description: description.unwrap_or_default().trim().into(),
        context: TaskContext {
            design: own("design"),
            part: own("part"),
            reference: own("reference"),
            system: own("system"),
            requirement: own("requirement"),
            element: own("element"),
            comment: own("comment"),
            branch: own("branch"),
            proposed_by: own("proposed_by"),
        },
    })
}

/// A text in single quotes, where only the quote itself has a meaning.
fn quoted(text: &str) -> String {
    let text = text.replace(['\n', '\r'], " ");
    format!("'{}'", text.replace('\'', "''"))
}

/// Backlog.md writes simple texts without quotes, and so do people.
fn scalar(text: &str) -> String {
    let is_simple = text.starts_with(|it: char| it.is_ascii_alphabetic())
        && !text.ends_with(' ')
        && text
            .chars()
            .all(|it| it.is_alphanumeric() || " -_./()".contains(it))
        && serde_yaml::from_str::<Value>(text).is_ok_and(|it| it.as_str() == Some(text));
    match is_simple {
        true => text.into(),
        false => quoted(text),
    }
}

fn list(name: &str, values: &[String]) -> String {
    if values.is_empty() {
        return format!("{name}: []\n");
    }
    let values = values.iter().map(|it| format!("  - {}\n", scalar(it)));
    format!("{name}:\n{}", values.collect::<String>())
}

/// The lines of a field: its name and all that is further in. Comments and empty lines
/// after it belong to what follows.
fn field_range(fields: &str, name: &str, indent: &str) -> Option<Range<usize>> {
    let mut position = 0;
    let mut found: Option<Range<usize>> = None;
    for line in fields.split_inclusive('\n') {
        let end = position + line.len();
        if let Some(range) = &mut found {
            let rest = line.strip_prefix(indent).unwrap_or(line);
            let is_inside = line.starts_with(indent)
                && (rest.starts_with([' ', '\t']) || rest.starts_with("- "));
            let is_blank = line.trim().is_empty() || line.trim_start().starts_with('#');
            if is_inside && !is_blank {
                range.end = end;
            } else if !is_inside && !is_blank {
                break;
            }
        } else if let Some(rest) = line.strip_prefix(indent)
            && rest
                .strip_prefix(name)
                .is_some_and(|it| it.starts_with(':'))
        {
            found = Some(position..end);
        }
        position = end;
    }
    found
}

/// The comment after a value on the same line.
fn comment_after(line: &str) -> Option<&str> {
    let mut quote = None;
    let mut before = ' ';
    for (position, it) in line.char_indices() {
        match quote {
            Some(open) if open == it => quote = None,
            Some(_) => {}
            None if matches!(it, '\'' | '"') && matches!(before, ' ' | '[' | ',') => {
                quote = Some(it);
            }
            None if it == '#' && before.is_whitespace() => {
                return line.get(position..).map(str::trim_end);
            }
            None => {}
        }
        before = it;
    }
    None
}

fn set_field(fields: &mut String, name: &str, indent: &str, written: Option<String>) {
    let range = field_range(fields, name, indent);
    match (range, written) {
        (Some(range), Some(mut written)) => {
            let before = fields.get(range.clone()).unwrap_or_default();
            let first = before.lines().next().unwrap_or_default();
            if let Some(comment) = comment_after(first)
                && let Some(end) = written.find('\n')
            {
                written.insert_str(end, &format!(" {comment}"));
            }
            fields.replace_range(range, &written);
        }
        (Some(range), None) => fields.replace_range(range, ""),
        (None, Some(written)) => {
            if !fields.is_empty() && !fields.ends_with('\n') {
                fields.push('\n');
            }
            fields.push_str(&written);
        }
        (None, None) => {}
    }
}

fn set_context(fields: &mut String, before: &TaskContext, now: &TaskContext) {
    if before == now {
        return;
    }
    let is_block = field_range(fields, "zee", "").is_some_and(|range| {
        let block = fields.get(range).unwrap_or_default();
        block.lines().count() > 1
    });
    if *now == TaskContext::default() || !is_block {
        let values = now.fields().into_iter();
        let values = values.filter_map(|(name, value)| {
            let value = value.as_ref()?;
            Some(format!("  {name}: {}\n", scalar(value)))
        });
        let values: String = values.collect();
        let written = (!values.is_empty()).then(|| format!("zee:\n{values}"));
        set_field(fields, "zee", "", written);
        return;
    }
    let Some(range) = field_range(fields, "zee", "") else {
        return;
    };
    let block = fields.get(range.clone()).unwrap_or_default().to_owned();
    let (head, inside) = block.split_at(block.find('\n').map_or(block.len(), |it| it + 1));
    let indent: String = inside
        .lines()
        .find(|it| !it.trim().is_empty())
        .map(|it| it.chars().take_while(|it| *it == ' ').collect())
        .unwrap_or_else(|| "  ".into());
    let mut inside = inside.to_owned();
    for ((name, was), (_, value)) in before.fields().into_iter().zip(now.fields()) {
        if was != value {
            let written = value
                .as_ref()
                .map(|it| format!("{indent}{name}: {}\n", scalar(it)));
            set_field(&mut inside, name, &indent, written);
        }
    }
    fields.replace_range(range, &format!("{head}{inside}"));
}

fn with_description(body: &str, description: &str) -> String {
    let description = description.trim();
    let mut body = body.to_owned();
    if let Some(range) = description_range(&body) {
        body.replace_range(range, &format!("\n{description}\n"));
        return body;
    }
    let section =
        format!("\n## Description\n\n{DESCRIPTION_BEGIN}\n{description}\n{DESCRIPTION_END}\n");
    match body.trim().is_empty() {
        true => section,
        false => format!("{section}{body}"),
    }
}

/// The text of a file with a changed task. `now` is a time in UTC.
pub fn edited(text: &str, task: &Task, now: &str) -> Result<String> {
    let before = parse(text)?;
    if before == *task {
        return Ok(text.into());
    }
    let parts = parts(text)?;
    let mut fields = text
        .get(parts.fields.clone())
        .unwrap_or_default()
        .to_owned();
    let mut set = |name: &str, written: Option<String>| set_field(&mut fields, name, "", written);
    if before.title != task.title {
        set("title", Some(format!("title: {}\n", scalar(&task.title))));
    }
    if before.status != task.status {
        set(
            "status",
            Some(format!("status: {}\n", scalar(&task.status))),
        );
    }
    if before.assignees != task.assignees {
        set("assignee", Some(list("assignee", &task.assignees)));
    }
    if before.due_date != task.due_date {
        let date = task.due_date.as_ref();
        set(
            "due_date",
            date.map(|it| format!("due_date: {}\n", quoted(it))),
        );
    }
    if before.dependencies != task.dependencies {
        set(
            "dependencies",
            Some(list("dependencies", &task.dependencies)),
        );
    }
    if before.references != task.references {
        set("references", Some(list("references", &task.references)));
    }
    set(
        "updated_date",
        Some(format!("updated_date: {}\n", quoted(now))),
    );
    set_context(&mut fields, &before.context, &task.context);
    let body = text.get(parts.body).unwrap_or_default();
    let body = match before.description == task.description {
        true => body.to_owned(),
        false => with_description(body, &task.description),
    };
    let text = format!("{FENCE}\n{fields}{FENCE}\n{body}");
    // What another program wrote can have a form that was not thought of.
    if parse(&text)? != *task {
        bail!("The file has a form that Zee cannot change. Edit it as text.");
    }
    Ok(text)
}

pub fn created(task: &Task, now: &str) -> Result<String> {
    let new = format!(
        "{FENCE}\nid: {}\ntitle: {}\nstatus: {}\n{}created_date: {}\nlabels: []\n{}{FENCE}\n",
        scalar(&task.id),
        scalar(&task.title),
        scalar(&task.status),
        list("assignee", &task.assignees),
        quoted(now),
        list("dependencies", &task.dependencies),
    );
    let text = edited(&new, task, now)?;
    // It was not updated yet.
    let without = text
        .split_inclusive('\n')
        .filter(|it| !it.starts_with("updated_date:"));
    Ok(without.collect())
}

/// The name that Backlog.md gives to the file of a task.
pub fn file_name(id: &str, title: &str) -> String {
    let is_kept = |it: char| it.is_alphanumeric() || "-_.".contains(it);
    let title: String = title
        .chars()
        .map(|it| if is_kept(it) { it } else { '-' })
        .collect();
    let words = title.split('-').filter(|it| !it.is_empty());
    let title: String = words
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(80)
        .collect();
    format!("{} - {title}.md", id.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2027-01-01T12:00:00Z";
    /// How Backlog.md 2.1.1 leaves a file, with what a person and others added.
    const FILE: &str = "---
# on top
id: TASK-1
title: Print the bracket
status: To Do # beside
assignee:
  - '@sam'
created_date: '2027-01-01T12:00:00Z'
field_updated_at:
  status: '2027-01-01T11:26:32.580Z'
due_date: '2027-01-15'
labels: []
dependencies: []
references:
  - bracket.sc
# before zee
zee:
  # inside
  part: 'Front rail: left'   # the part
  requirement: R-1
  unknown: 7
somebody_else: keep me
workflow_history:
  - at: '2027-01-01T11:26:33Z'
    status: To Do
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Print it in PLA.
<!-- SECTION:DESCRIPTION:END -->

## My own heading

status: not a field
";

    #[test]
    fn test_reads_a_task() {
        let task = parse(FILE).unwrap();
        assert_eq!(task.id, "TASK-1");
        assert_eq!(task.status, "To Do");
        assert_eq!(task.assignees, ["@sam"]);
        assert_eq!(task.due_date.as_deref(), Some("2027-01-15"));
        assert_eq!(task.references, ["bracket.sc"]);
        assert_eq!(task.description, "Print it in PLA.");
        assert_eq!(task.context.part.as_deref(), Some("Front rail: left"));
        assert!(parse("# Only text").is_err());
        assert!(parse("---\nid: TASK-1\n").is_err());
    }

    #[test]
    fn test_changes_only_what_is_different() {
        let task = parse(FILE).unwrap();
        assert_eq!(edited(FILE, &task, NOW).unwrap(), FILE);

        let mut changed = task.clone();
        changed.status = "In Review".into();
        changed.due_date = None;
        changed.dependencies = vec!["TASK-2".into(), "TASK-3".into()];
        changed.context.requirement = Some("R-2".into());
        changed.context.element = Some("wbs-7".into());
        changed.description = "Print it\n\nin PETG.".into();
        let text = edited(FILE, &changed, NOW).unwrap();
        assert_eq!(parse(&text).unwrap(), changed);
        let before: Vec<_> = FILE.lines().collect();
        let gone: Vec<_> = before
            .iter()
            .filter(|it| !text.lines().any(|line| line == **it))
            .collect();
        assert_eq!(
            gone,
            [
                &"status: To Do # beside",
                &"due_date: '2027-01-15'",
                &"dependencies: []",
                &"  requirement: R-1",
                &"Print it in PLA.",
            ]
        );
        assert!(text.contains("status: In Review # beside\n"));
        // And back again.
        let back = edited(&text, &task, NOW).unwrap();
        assert_eq!(parse(&back).unwrap(), task);

        let mut plain = task;
        plain.context = TaskContext::default();
        assert!(!edited(FILE, &plain, NOW).unwrap().contains("requirement"));
    }

    #[test]
    fn test_any_text_comes_back() {
        for text in [
            "Fit: the board",
            "it's # not a comment",
            "true",
            "12",
            "- a list",
            "\"quoted\"",
            "Größe prüfen ✓",
            "null",
            "@sam",
            "{a}",
            "ends with a colon:",
        ] {
            let task = Task {
                id: "TASK-3".into(),
                title: text.into(),
                status: "To Do".into(),
                assignees: vec![text.into()],
                references: vec![text.into()],
                description: text.into(),
                context: TaskContext {
                    part: Some(text.into()),
                    reference: Some(r#"{"type":"body","name":"Front 'rail'"}"#.into()),
                    ..TaskContext::default()
                },
                ..Task::default()
            };
            let written = created(&task, NOW).unwrap();
            assert_eq!(parse(&written).unwrap(), task, "{written}");
            let mut other = task;
            other.title = "Other".into();
            let changed = edited(&written, &other, NOW).unwrap();
            assert_eq!(parse(&changed).unwrap(), other, "{changed}");
        }
    }

    #[test]
    fn test_files_are_named_like_those_of_backlog() {
        for (title, name) in [
            ("Print: both brackets", "task-12 - Print-both-brackets.md"),
            ("Made by Backlog", "task-12 - Made-by-Backlog.md"),
            ("a/b", "task-12 - a-b.md"),
        ] {
            assert_eq!(file_name("TASK-12", title), name);
        }
    }
}
