//! What agents did and decided in a project, along the bottom of the window. The
//! person holds agents to a decision here.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use editor::{Editor, scroll::Autoscroll};
use engineering_engine::AgentRequest;
use engineering_workbench::{
    AgentRules, OpenAgentTimeline, RequirementKeeper, TaskFolders, hold_decision, release_decision,
};
use fs::Fs;
use gpui::{
    Anchor, AnyView, DismissEvent, Div, ElementId, Entity, EventEmitter, FocusHandle, Focusable,
    MouseButton, ScrollHandle, Stateful, Subscription, Task, WeakEntity,
};
use project::{DisableAiSettings, Project};
use project_tasks::TaskRuns;
use serde::{Deserialize, Serialize};
use settings::{HeldDecision, Settings as _, SettingsStore};
use time::{OffsetDateTime, UtcOffset};
use ui::{ButtonLike, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    AddDesignItemsToAgent, ShowTimelineItem, TIMELINE_REFERENCE, Workspace,
    dock::{Dock, DockPosition, Panel, PanelEvent},
    item::DesignItem,
};

use crate::{
    ALWAYS, ALWAYS_THESE_TYPES, NOT_ALLOWED,
    activity::{self, Decision, Entry, Event},
    command_tools::shorten,
    holds::describe_measure,
    notes::{self, NOTES_FILE, notes_folder},
};

const LONGEST_LINE: usize = 300;
const LONGEST_NAME: usize = 40;
/// How much of the timeline goes to an agent at once.
const LONGEST_TEXT: usize = 8000;
/// The status bar is drawn often, so it has only the newest rows.
const ROWS_IN_STRIP: usize = 200;

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let project = workspace.project().clone();
        let handle = workspace.weak_handle();
        let timeline = cx.new(|cx| Timeline::new(project, handle, cx));
        workspace.add_panel(timeline.clone(), window, cx);
        let strip = cx.new(|cx| TimelineStrip::new(timeline, workspace, cx));
        let status_bar = workspace.status_bar().clone();
        status_bar.update(cx, |status_bar, cx| status_bar.set_center_item(strip, cx));
        workspace.register_action(|workspace, _: &OpenAgentTimeline, window, cx| {
            workspace.focus_panel::<Timeline>(window, cx);
        });
        workspace.register_action(|workspace, item: &ShowTimelineItem, window, cx| {
            let Some(timeline) = workspace.focus_panel::<Timeline>(window, cx) else {
                return;
            };
            // Without a place, it is about the whole timeline.
            if let Ok(wanted) = serde_json::from_str::<Position>(&item.0) {
                timeline.update(cx, |timeline, cx| {
                    timeline.wanted = Some(wanted);
                    cx.notify();
                });
            }
        });
    })
    .detach();
}

/// Where an element is in the record, so that a message to an agent can lead
/// back to it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Position {
    time: i64,
    conversation: String,
    request: u64,
    step: usize,
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// Starts what an agent did for one message or call.
    Request {
        time: i64,
        agent: SharedString,
        task: Option<SharedString>,
    },
    Element(Arc<Element>),
}

/// Something in the timeline that a person can click.
#[derive(Clone, Debug, PartialEq)]
struct Element {
    position: Position,
    icon: IconName,
    heading: SharedString,
    text: SharedString,
    is_problem: bool,
    agent: SharedString,
    abs_path: PathBuf,
    place: SharedString,
    /// The new files that this made.
    files: Vec<PathBuf>,
    /// The note that this is about or serves, such as "R-1".
    note: Option<String>,
    /// What each command was, or what a decision says besides its text.
    details: Vec<(SharedString, SharedString)>,
    decision: Option<Decision>,
    /// Whether a later note took the place of this decision.
    is_replaced: bool,
}

impl Element {
    fn is_commands(&self) -> bool {
        self.icon == IconName::PlayFilled && !self.is_problem
    }

    /// The file that this is about, unless it is about a folder.
    fn file(&self) -> Option<&PathBuf> {
        let path = &self.abs_path;
        path.extension().is_some().then_some(path)
    }

    fn text_for_agent(&self) -> String {
        let (heading, text) = (&self.heading, &self.text);
        let (agent, time, place) = (&self.agent, clock(self.position.time), &self.place);
        let mut lines = vec![format!("{time}, {agent}, {place}: {heading}: {text}")];
        lines.extend(
            self.details
                .iter()
                .map(|(label, value)| match label.is_empty() {
                    true => format!("- {value}"),
                    false => format!("- {label}: {value}"),
                }),
        );
        lines.join("\n")
    }

    fn design_item(&self) -> DesignItem {
        let name = match &self.decision {
            Some(decision) => format!("{}: {}", decision.name, self.text),
            None => format!("{}: {}", self.heading, self.text),
        };
        let position = serde_json::to_string(&self.position).log_err();
        DesignItem {
            abs_path: self.abs_path.clone(),
            name: shorten(&name, LONGEST_NAME).into(),
            reference: format!("{TIMELINE_REFERENCE}{}", position.unwrap_or_default()),
            details: format!(
                "From Zee's timeline of what agents did:\n{}",
                shorten(&self.text_for_agent(), LONGEST_TEXT)
            ),
        }
    }
}

/// Work on a task that is accepted is in the project itself, and its folder is gone.
fn moved_back(entry: &Entry, gone: &BTreeSet<PathBuf>) -> Entry {
    let mut entry = entry.clone();
    let Some(task) = entry.task.as_ref().filter(|it| gone.contains(&it.folder)) else {
        return entry;
    };
    let moved = |path: &Path| match path.strip_prefix(&task.folder) {
        Ok(inside) if inside.as_os_str().is_empty() => task.project.clone(),
        Ok(inside) => task.project.join(inside),
        Err(_) => path.to_path_buf(),
    };
    entry.place = moved(&entry.place);
    if let Event::Command { files, .. } | Event::Create { files } = &mut entry.event {
        for file in files {
            *file = moved(file);
        }
    }
    entry
}

/// The oldest request comes first. Commands that worked and follow each other are
/// one element, because an agent can run hundreds.
fn rows(entries: &[Entry], places: &[Arc<Path>], only_decisions: bool) -> Vec<Row> {
    let is_same = |a: &Entry, b: &Entry| {
        a.agent == b.agent && a.conversation == b.conversation && a.request == b.request
    };
    let mut later_names = BTreeSet::new();
    let mut requests = Vec::new();
    for entries in entries.chunk_by(is_same).rev() {
        let mut steps = Vec::new();
        for (step, entry) in entries.iter().enumerate().rev() {
            let is_about_decision = matches!(&entry.event, Event::Decision(_) | Event::Hold { .. });
            if is_about_decision || !only_decisions {
                steps.push(element(entry, step, places, &later_names));
            }
            if let Event::Decision(Decision { name, .. }) | Event::Note { name, .. } = &entry.event
            {
                later_names.insert(name.clone());
            }
        }
        steps.reverse();
        let mut joined: Vec<Element> = Vec::new();
        for step in steps {
            match joined.last_mut() {
                Some(last)
                    if last.is_commands()
                        && step.is_commands()
                        && last.abs_path == step.abs_path =>
                {
                    last.details.extend(step.details);
                    last.files.extend(step.files);
                    last.heading = format!("{} commands", last.details.len()).into();
                    last.place = step.place;
                    let mut names = last.text.split(", ");
                    if !names.any(|name| name == step.text.as_ref()) {
                        last.text = format!("{}, {}", last.text, step.text).into();
                    }
                }
                _ => joined.push(step),
            }
        }
        let Some(first) = joined.first() else {
            continue;
        };
        let request = Row::Request {
            time: first.position.time,
            agent: first.agent.clone(),
            task: entries
                .iter()
                .find_map(|it| Some(it.task.as_ref()?.id.clone().into())),
        };
        let elements = joined.into_iter().map(|it| Row::Element(Arc::new(it)));
        requests.push(std::iter::once(request).chain(elements).collect::<Vec<_>>());
    }
    requests.into_iter().rev().flatten().collect()
}

fn element(
    entry: &Entry,
    step: usize,
    places: &[Arc<Path>],
    later_names: &BTreeSet<String>,
) -> Element {
    let mut is_problem = false;
    let mut details = Vec::new();
    let mut decided = None;
    let mut made = Vec::new();
    let mut note = None;
    let short = |file: &Path| {
        let mut names = places.iter().filter_map(|it| file.strip_prefix(it).ok());
        names.next().unwrap_or(file).to_string_lossy().into_owned()
    };
    let (icon, heading, text) = match &entry.event {
        Event::Decision(decision) => {
            decided = Some(decision.clone());
            let requirement = decision.requirement.as_deref().unwrap_or_default();
            note = words(requirement).find_map(|(_, name)| name.map(Into::into));
            details = decision_details(decision, entry.version);
            let heading = format!("Decision {}", decision.name);
            (IconName::Bookmark, heading, decision.text.clone())
        }
        Event::Command {
            command,
            arguments,
            problem,
            files,
        } => {
            is_problem = problem.is_some();
            made = files.clone();
            let arguments = if arguments == "{}" { "" } else { arguments };
            let line = format!("{command} {arguments}");
            details.push(("".into(), shorten(line.trim_end(), LONGEST_LINE).into()));
            let heading = match problem {
                Some(problem) => {
                    details.push(("Problem".into(), problem.clone().into()));
                    "Failed command"
                }
                None => "1 command",
            };
            (IconName::PlayFilled, heading.into(), command.clone())
        }
        Event::Create { files } => {
            made = files.clone();
            let names: Vec<_> = files.iter().map(|file| short(file)).collect();
            (IconName::File, "Created".into(), names.join(", "))
        }
        Event::Check {
            failing_steps,
            problems,
        } => {
            is_problem = failing_steps + problems > 0;
            let found = match failing_steps + problems {
                0 => "Nothing found".into(),
                _ => format!("{failing_steps} failing steps, {problems} problems"),
            };
            (IconName::Check, "Check".into(), found)
        }
        Event::Save { problem: None } => (IconName::Check, "Save".into(), "Saved".into()),
        Event::Save {
            problem: Some(problem),
        } => {
            is_problem = true;
            (IconName::Warning, "Not saved".into(), problem.clone())
        }
        Event::Undo { steps: 1 } => (IconName::Undo, "Undo".into(), "Undid 1 step".into()),
        Event::Undo { steps } => (
            IconName::Undo,
            "Undo".into(),
            format!("Undid {steps} steps"),
        ),
        Event::Answer { question, answer } => {
            let answer = match answer.as_str() {
                "allow" => "You allowed it",
                ALWAYS | ALWAYS_THESE_TYPES => "You always allow it",
                NOT_ALLOWED => "You refused",
                other => other,
            };
            (IconName::CircleHelp, answer.into(), question.clone())
        }
        Event::Note { name, text } => {
            note = Some(name.clone());
            (IconName::Notepad, format!("Note {name}"), text.clone())
        }
        Event::Task { name, text, what } => {
            (IconName::ListTodo, format!("{what} {name}"), text.clone())
        }
        Event::Hold {
            name,
            text,
            is_held,
        } => {
            let what = if *is_held { "Holds" } else { "Released" };
            (IconName::Pin, format!("{what} {name}"), text.clone())
        }
    };
    let place = short(&entry.place);
    // What is in the notes has the version of the design that it is about.
    let version = entry
        .version
        .filter(|_| !place.is_empty() && !entry.place.ends_with(NOTES_FILE));
    let version = version.map_or(String::new(), |version| format!(", version {version}"));
    Element {
        position: Position {
            time: entry.time,
            conversation: entry.conversation.clone(),
            request: entry.request,
            step,
        },
        icon,
        heading: heading.into(),
        text: text.trim_end().to_owned().into(),
        is_problem,
        agent: entry.agent.clone().into(),
        abs_path: entry.place.clone(),
        place: format!("{place}{version}").into(),
        files: made,
        note,
        details,
        is_replaced: decided
            .as_ref()
            .is_some_and(|decision| later_names.contains(&decision.name)),
        decision: decided,
    }
}

/// The words of a text, with the name of the note that a word is, such as "R-1,".
fn words(text: &str) -> impl Iterator<Item = (&str, Option<&str>)> {
    text.split_whitespace().map(|word| {
        let name = word.trim_matches(|letter: char| !letter.is_alphanumeric());
        (word, is_requirement_or_note(name).then_some(name))
    })
}

fn decision_details(
    decision: &Decision,
    version: Option<u64>,
) -> Vec<(SharedString, SharedString)> {
    let measured = decision.measure.as_ref().map(|measure| {
        let value = decision.value;
        let value = value.map_or(String::new(), |value| format!(" (it was {value})"));
        format!("{}{value}", describe_measure(measure))
    });
    let design = decision.design.as_ref().map(|design| {
        let version = version.map_or(String::new(), |it| format!(", version {it}"));
        format!("{design}{version}")
    });
    let details = [
        ("Why", decision.why.clone()),
        ("Alternatives", decision.alternatives.clone()),
        ("Evidence", decision.evidence.clone()),
        ("Requirement", decision.requirement.clone()),
        ("Design", design),
        ("Measure", measured),
    ];
    let details = details.into_iter();
    details
        .filter_map(|(label, value)| Some((label.into(), value?.into())))
        .collect()
}

/// Keeps to the newest element, at the right, unless the person has scrolled away
/// from it.
struct NewestEnd {
    handle: ScrollHandle,
    /// Where it stopped doing that for a popup, which would move away from under
    /// the pointer.
    held_back_at: Option<Pixels>,
}

impl NewestEnd {
    fn new() -> Self {
        Self {
            handle: ScrollHandle::new(),
            held_back_at: None,
        }
    }

    /// Call this before there are more rows. An element without a width follows them.
    fn follow(&mut self, rows: usize, has_popup: bool) {
        let offset = self.handle.offset().x;
        // Scrolling to an element leaves out the padding after it.
        let is_at_end = self.held_back_at.take() == Some(offset)
            || offset - px(40.) <= -self.handle.max_offset().x;
        if is_at_end && has_popup {
            self.held_back_at = Some(offset);
        } else if is_at_end {
            self.handle.scroll_to_item(rows);
        }
    }
}

pub(crate) struct Timeline {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    entries: Vec<Entry>,
    rows: Vec<Row>,
    scroll: NewestEnd,
    rows_in_strip: Vec<Row>,
    strip_scroll: NewestEnd,
    only_decisions: bool,
    only_task: Option<SharedString>,
    is_started: bool,
    is_reading: bool,
    error: Option<SharedString>,
    /// An element to show with its popup, as soon as the record is read.
    wanted: Option<Position>,
    shown: Option<usize>,
    popup: PopoverMenuHandle<Details>,
    /// The popup that is open, if any.
    details: Option<WeakEntity<Details>>,
    focus_handle: FocusHandle,
    _read: Task<()>,
    _changes: Vec<Subscription>,
}

impl Timeline {
    fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let folders = cx.subscribe(&project, |this, _, event, cx| {
            use project::Event::{WorktreeAdded, WorktreeRemoved};
            if this.is_started && matches!(event, WorktreeAdded(_) | WorktreeRemoved(_)) {
                this.read(cx);
            }
        });
        let settings = cx.observe_global::<SettingsStore>(|this, cx| {
            this.start(cx);
            cx.notify();
        });
        let mut this = Self {
            project,
            workspace,
            entries: Vec::new(),
            rows: Vec::new(),
            scroll: NewestEnd::new(),
            rows_in_strip: Vec::new(),
            strip_scroll: NewestEnd::new(),
            only_decisions: false,
            only_task: None,
            is_started: false,
            is_reading: false,
            error: None,
            wanted: None,
            shown: None,
            popup: PopoverMenuHandle::default(),
            details: None,
            focus_handle: cx.focus_handle(),
            _read: Task::ready(()),
            _changes: vec![folders, settings],
        };
        this.start(cx);
        this
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.is_started || DisableAiSettings::get_global(cx).disable_ai {
            return;
        }
        let Some((_, new_entries)) = activity::source(cx) else {
            return;
        };
        self.is_started = true;
        let changes = cx.subscribe(&new_entries, |this, _, entry: &Entry, cx| {
            if entry.is_about(&Self::places(&this.project, cx)) {
                this.entries.push(entry.clone());
                this.arrange(cx);
            }
        });
        self._changes.push(changes);
        self.read(cx);
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let Some((folder, _)) = activity::source(cx) else {
            return;
        };
        self.is_reading = true;
        let places = Self::places(&self.project, cx);
        let read = cx.background_spawn(async move { activity::read(&folder, &places) });
        self._read = cx.spawn(async move |this, cx| {
            let read = read.await;
            let shown = this.update(cx, |this, cx| {
                this.is_reading = false;
                match read {
                    Ok(mut entries) => {
                        // What came while the record was read can be in it already.
                        let new = std::mem::take(&mut this.entries);
                        let new = new.into_iter();
                        let new: Vec<_> = new.filter(|entry| !entries.contains(entry)).collect();
                        entries.extend(new);
                        this.entries = entries;
                    }
                    Err(error) => this.error = Some(format!("{error:#}").into()),
                }
                this.arrange(cx);
            });
            if shown.is_err() {
                log::debug!("the timeline was closed before it was read");
            }
        });
    }

    fn places(project: &Entity<Project>, cx: &App) -> Vec<Arc<Path>> {
        let worktrees = project.read(cx).visible_worktrees(cx);
        worktrees.map(|it| it.read(cx).abs_path()).collect()
    }

    fn arrange(&mut self, cx: &mut Context<Self>) {
        let mut places = Self::places(&self.project, cx);
        let runs = TaskRuns::try_global(cx);
        let tasks = self.entries.iter().filter_map(|it| it.task.as_ref());
        let folders: BTreeSet<_> = tasks.map(|it| it.folder.clone()).collect();
        let is_there = |folder: &PathBuf| {
            let runs = runs.as_ref().map(|it| it.read(cx).runs());
            runs.is_some_and(|runs| runs.iter().any(|it| it.folder == *folder))
        };
        let (there, gone): (BTreeSet<_>, BTreeSet<_>) = folders.into_iter().partition(is_there);
        places.extend(there.into_iter().map(Arc::from));
        let entries = self.entries.iter().map(|it| moved_back(it, &gone));
        let entries: Vec<_> = entries.collect();
        let wanted = |entry: &&Entry| {
            let only = self.only_task.as_ref();
            only.is_none_or(|only| entry.task.as_ref().is_some_and(|it| it.id == only.as_ref()))
        };
        let shown: Vec<_> = entries.iter().filter(wanted).cloned().collect();
        let details = self.details.as_ref();
        let has_popup = details.is_some_and(|details| details.upgrade().is_some());
        self.rows = rows(&shown, &places, self.only_decisions);
        self.scroll.follow(self.rows.len(), has_popup);
        self.rows_in_strip = rows(&entries, &places, false);
        let older = self.rows_in_strip.len().saturating_sub(ROWS_IN_STRIP);
        self.rows_in_strip.drain(..older);
        self.strip_scroll
            .follow(self.rows_in_strip.len(), has_popup);
        cx.notify();
    }

    fn elements(&self) -> impl Iterator<Item = (usize, &Arc<Element>)> {
        let rows = self.rows.iter().enumerate();
        rows.filter_map(|(index, row)| match row {
            Row::Element(element) => Some((index, element)),
            Row::Request { .. } => None,
        })
    }

    /// Scrolls to the element that a message leads to, and opens its popup.
    fn show_wanted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_reading {
            return;
        }
        let Some(wanted) = self.wanted.take() else {
            return;
        };
        let find = |this: &Self| {
            let mut elements = this.elements();
            let found = elements.find(|(_, element)| element.position == wanted);
            found.map(|(index, _)| index)
        };
        let mut found = find(self);
        if found.is_none() && (self.only_decisions || self.only_task.is_some()) {
            self.only_decisions = false;
            self.only_task = None;
            self.arrange(cx);
            found = find(self);
        }
        let Some(index) = found else {
            let workspace = self.workspace.clone();
            cx.defer(move |cx| {
                let message = "That is no longer in the timeline.".to_owned();
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_design_notice(message, cx)
                    })
                    .log_err();
            });
            return;
        };
        self.shown = Some(index);
        self.scroll.handle.scroll_to_item(index);
        // The popup opens at its element, which is drawn first.
        let popup = self.popup.clone();
        window.defer(cx, move |window, cx| popup.show(window, cx));
    }

    /// Adds the newest part of what is shown.
    fn add_all_to_agent(&self, window: &mut Window, cx: &mut Context<Self>) {
        let mut texts = Vec::new();
        let mut length = 0;
        let elements: Vec<_> = self.elements().collect();
        for (_, element) in elements.into_iter().rev() {
            let text = shorten(&element.text_for_agent(), LONGEST_TEXT / 4);
            length += text.len();
            if length > LONGEST_TEXT {
                texts.push("(Earlier steps are left out.)".into());
                break;
            }
            texts.push(text);
        }
        texts.reverse();
        let folders = Self::places(&self.project, cx);
        let Some(folder) = folders.first() else {
            return;
        };
        let item = DesignItem {
            abs_path: folder.to_path_buf(),
            name: "Agent Timeline".into(),
            reference: TIMELINE_REFERENCE.into(),
            details: format!(
                "Zee's timeline of what agents did, the newest last:\n{}",
                texts.join("\n")
            ),
        };
        window.dispatch_action(Box::new(AddDesignItemsToAgent(vec![item])), cx);
    }

    /// The task of a message. A click shows only what was done for it, or all again.
    fn render_task(
        &self,
        index: usize,
        task: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_only = self.only_task.as_ref() == Some(&task);
        let tooltip = match is_only {
            true => "Show everything again",
            false => "Show only this task",
        };
        let color = if is_only { Color::Accent } else { Color::Muted };
        let selector = format!("timeline-{task}");
        div()
            .id(("timeline-task", index))
            .debug_selector(move || selector)
            .cursor_pointer()
            .child(
                Label::new(task.clone())
                    .size(LabelSize::XSmall)
                    .color(color),
            )
            .tooltip(Tooltip::text(tooltip))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.only_task = (!is_only).then(|| task.clone());
                this.shown = None;
                this.arrange(cx);
            }))
    }

    fn held(&self, cx: &App) -> Vec<HeldDecision> {
        let Some(folder) = notes_folder(&self.project, cx) else {
            return Vec::new();
        };
        let rules = AgentRules::get_global(cx);
        let folder = TaskFolders::original(&folder, cx);
        rules.held_decisions(&folder).cloned().collect()
    }

    fn hold(&self, decision: &Decision, cx: &mut Context<Self>) {
        let Some(folder) = notes_folder(&self.project, cx) else {
            return;
        };
        let held = HeldDecision {
            project: folder.to_string_lossy().into_owned(),
            name: decision.name.clone(),
            text: decision.text.clone(),
            design: decision.design.clone(),
            measure: decision.measure.clone(),
        };
        hold_decision(held, <dyn Fs>::global(cx), cx);
        self.record(&folder, &decision.name, &decision.text, true, cx);
    }

    fn release(&self, name: &str, text: &str, cx: &mut Context<Self>) {
        let Some(folder) = notes_folder(&self.project, cx) else {
            return;
        };
        release_decision(&folder, name.to_owned(), <dyn Fs>::global(cx), cx);
        self.record(&folder, name, text, false, cx);
    }

    fn record(&self, folder: &Path, name: &str, text: &str, is_held: bool, cx: &mut App) {
        let person = AgentRequest {
            agent: "You".into(),
            conversation: SharedString::default(),
            number: 0,
        };
        let event = Event::Hold {
            name: name.into(),
            text: text.into(),
            is_held,
        };
        let place: PathBuf = folder.join(NOTES_FILE);
        activity::record(&person, place, None, event, cx);
    }

    fn render_place(&self, id: impl Into<ElementId>, element: &Element) -> AnyElement {
        let place = element.place.clone();
        match element.file() {
            Some(file) => {
                file_link(id, place, file.clone(), self.workspace.clone()).into_any_element()
            }
            None => Label::new(place)
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .truncate()
                .into_any_element(),
        }
    }

    fn render_element(
        &self,
        index: usize,
        element: &Arc<Element>,
        held: &[HeldDecision],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let color = color(element);
        let is_held = element
            .decision
            .as_ref()
            .is_some_and(|it| is_held(it, held));
        let width = if element.decision.is_some() { 15. } else { 10. };
        let selector = match &element.decision {
            Some(decision) => format!("timeline-{}", decision.name),
            None => format!("timeline-{index}"),
        };
        let card = v_flex()
            .size_full()
            .py_1()
            .overflow_hidden()
            .text_left()
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .child(Icon::new(element.icon).size(IconSize::XSmall).color(color))
                    .child(
                        Label::new(element.heading.clone())
                            .size(LabelSize::XSmall)
                            .color(color)
                            .truncate(),
                    )
                    .when(is_held, |this| {
                        this.child(Icon::new(IconName::Pin).size(IconSize::XSmall))
                    }),
            )
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .text_ui_sm(cx)
                    .line_clamp(2)
                    .text_ellipsis()
                    .when(element.is_replaced, |this| this.line_through())
                    .child(element.text.clone()),
            )
            .child(match element.files.as_slice() {
                [file, others @ ..] if element.is_commands() => {
                    let others = match others.len() {
                        0 => String::new(),
                        others => format!(" and {others} more"),
                    };
                    let text = format!("New: {}{others}", file_name(file));
                    let id = ("element-file", index);
                    file_link(id, text.into(), file.clone(), self.workspace.clone())
                        .into_any_element()
                }
                _ => self.render_place(("element-file", index), element),
            });
        let label = format!("{}: {}", element.heading, element.text);
        let (timeline, shown) = (cx.entity(), element.clone());
        div()
            .flex_none()
            .debug_selector(move || selector)
            .child(
                PopoverMenu::new(("timeline-popup", index))
                    .menu(move |_, cx| {
                        let (timeline, element) = (timeline.clone(), shown.clone());
                        Some(cx.new(|cx| Details::new(timeline, element, cx)))
                    })
                    .when(self.shown == Some(index), |menu| {
                        menu.with_handle(self.popup.clone())
                    })
                    .anchor(Anchor::BottomLeft)
                    .attach(Anchor::TopLeft)
                    .trigger(
                        ButtonLike::new(("timeline-element", index))
                            .style(ButtonStyle::Outlined)
                            .width(rems(width))
                            .height(rems(5.).into())
                            .aria_label(label)
                            .child(card),
                    ),
            )
            .into_any_element()
    }
}

fn file_name(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// Needs are only in a system, not in the notes.
fn is_requirement_or_note(name: &str) -> bool {
    let need = name.strip_prefix("N-").map(str::parse::<u32>);
    matches!(need, Some(Ok(_))) || notes::is_name(name)
}

/// Shows a requirement in the system of the project, or a note in the project
/// notes, wherever it is by now.
fn go_to_note(
    timeline: &Entity<Timeline>,
    name: String,
    window: &mut Window,
    cx: &mut App,
) -> Option<()> {
    let timeline = timeline.read(cx);
    let folder = notes_folder(&timeline.project, cx)?;
    let workspace = timeline.workspace.upgrade()?;
    let keeper = RequirementKeeper::get(cx).filter(|keeper| {
        let files = (keeper.files)(timeline.project.read(cx), cx);
        name.starts_with(['R', 'N']) && !files.is_empty()
    });
    workspace.update(cx, |workspace, cx| {
        let Some(keeper) = keeper else {
            return show_in_notes(folder, name, workspace, window, cx);
        };
        let shown = (keeper.show)(name.clone().into(), workspace, window, cx);
        cx.spawn_in(window, async move |workspace, cx| {
            match shown.await {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => log::error!("could not look for {name} in the system: {error:#}"),
            }
            workspace.update_in(cx, |workspace, window, cx| {
                show_in_notes(folder, name, workspace, window, cx);
            })
        })
        .detach_and_log_err(cx);
    });
    Some(())
}

fn show_in_notes(
    folder: Arc<Path>,
    name: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let shown = workspace.show_file(vec![folder.join(NOTES_FILE)], window, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let found = match shown.await {
            Ok(item) => item.downcast::<Editor>().map_or(Ok(false), |editor| {
                editor.update_in(cx, |editor, window, cx| {
                    let text = editor.text(cx);
                    let Some(line) = notes::line_of(&text, &name) else {
                        return false;
                    };
                    let start = language::Point::new(line as u32, 0);
                    editor.go_to_singleton_buffer_point(start, window, cx);
                    editor.request_autoscroll(Autoscroll::center(), cx);
                    true
                })
            })?,
            Err(error) => {
                log::error!("could not open the project notes: {error:#}");
                false
            }
        };
        if !found {
            let message = format!("{name} is not in the project notes any more.");
            workspace.update(cx, |workspace, cx| {
                workspace.show_design_notice(message, cx)
            })?;
        }
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

/// Where a link or button of a popup goes.
#[derive(Clone)]
enum Target {
    File(PathBuf),
    Note(String),
}

/// Goes to the file at a click, and to nothing else around it.
fn file_link(
    id: impl Into<ElementId>,
    text: SharedString,
    file: PathBuf,
    workspace: WeakEntity<Workspace>,
) -> Stateful<Div> {
    let selector = format!("file-{}", file_name(&file));
    div()
        .id(id)
        .debug_selector(move || selector)
        .max_w_full()
        .cursor_pointer()
        .hover(|this| this.underline())
        .tooltip(Tooltip::text("Go to File"))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            go_to_file(&workspace, file.clone(), window, cx);
        })
        .child(
            Label::new(text)
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .truncate(),
        )
}

fn go_to_file(workspace: &WeakEntity<Workspace>, file: PathBuf, window: &mut Window, cx: &mut App) {
    workspace
        .update(cx, |workspace, cx| workspace.go_to_file(file, window, cx))
        .log_err();
}

fn color(element: &Element) -> Color {
    match (element.is_problem, &element.decision) {
        (true, _) => Color::Error,
        (false, Some(_)) if !element.is_replaced => Color::Accent,
        _ => Color::Muted,
    }
}

fn is_held(decision: &Decision, held: &[HeldDecision]) -> bool {
    let mut held = held.iter();
    held.any(|held| held.name == decision.name && held.text == decision.text)
}

/// What an element of the timeline is about, in a popup at the element.
struct Details {
    timeline: Entity<Timeline>,
    element: Arc<Element>,
    focus_handle: FocusHandle,
    _changes: Subscription,
}

impl Details {
    fn new(timeline: Entity<Timeline>, element: Arc<Element>, cx: &mut Context<Self>) -> Self {
        let details = cx.weak_entity();
        timeline.update(cx, |timeline, _| timeline.details = Some(details));
        Self {
            _changes: cx.observe(&timeline, |_, _, cx| cx.notify()),
            timeline,
            element,
            focus_handle: cx.focus_handle(),
        }
    }

    fn go_to(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        match target {
            Target::File(file) => {
                let workspace = self.timeline.read(cx).workspace.clone();
                go_to_file(&workspace, file, window, cx);
            }
            Target::Note(name) => {
                go_to_note(&self.timeline, name, window, cx);
            }
        }
    }

    fn link(
        &self,
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        size: LabelSize,
        target: Target,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (selector, tooltip) = match &target {
            Target::File(file) => (format!("link-{}", file_name(file)), "Go to File"),
            Target::Note(name) => (format!("link-{name}"), "Go to Note"),
        };
        div()
            .id(id)
            .debug_selector(move || selector)
            .max_w_full()
            .cursor_pointer()
            .hover(|this| this.underline())
            .tooltip(Tooltip::text(tooltip))
            .on_click(
                cx.listener(move |this, _, window, cx| this.go_to(target.clone(), window, cx)),
            )
            .child(Label::new(text).size(size).color(Color::Accent))
            .into_any_element()
    }

    /// The design that this is about.
    fn design(&self, cx: &App) -> Option<PathBuf> {
        let decision = self.element.decision.as_ref();
        if let Some(design) = decision.and_then(|decision| decision.design.as_ref()) {
            let folder = notes_folder(&self.timeline.read(cx).project, cx)?;
            return Some(folder.join(design));
        }
        let file = self.element.file()?;
        (file.file_name()? != NOTES_FILE).then(|| file.clone())
    }

    fn render_value(
        &self,
        label: &str,
        value: &SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_decision = self.element.decision.is_some();
        match (label, self.design(cx)) {
            ("Design", Some(design)) if is_decision => self.link(
                "design",
                value.clone(),
                LabelSize::Small,
                Target::File(design),
                cx,
            ),
            ("Requirement", _) if is_decision => {
                let words = words(value).enumerate().map(|(index, (word, name))| {
                    let word = word.to_owned();
                    match name {
                        Some(name) => {
                            let note = Target::Note(name.to_owned());
                            self.link(("requirement", index), word, LabelSize::Small, note, cx)
                        }
                        None => Label::new(word).size(LabelSize::Small).into_any_element(),
                    }
                });
                let words: Vec<_> = words.collect();
                h_flex()
                    .flex_wrap()
                    .gap_x_1()
                    .children(words)
                    .into_any_element()
            }
            _ => Label::new(value.clone())
                .size(LabelSize::Small)
                .into_any_element(),
        }
    }

    fn render_go_to(
        &self,
        selector: &'static str,
        label: &'static str,
        tooltip: &'static str,
        target: Target,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .debug_selector(move || selector.into())
            .child(
                Button::new(selector, label)
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .tooltip(explained(label, tooltip))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.go_to(target.clone(), window, cx)
                    })),
            )
            .into_any_element()
    }

    fn render_hold(&self, decision: &Decision, cx: &mut Context<Self>) -> AnyElement {
        if self.element.is_replaced {
            return Label::new("Changed later")
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element();
        }
        let decision = decision.clone();
        let is_held = is_held(&decision, &self.timeline.read(cx).held(cx));
        let (label, key, title, tooltip) = match (is_held, &decision.measure) {
            (true, _) => (
                "Release",
                "release",
                "Let agents change this decision",
                "They no longer have to keep to it or ask you.",
            ),
            (false, Some(_)) => (
                "Hold",
                "hold",
                "Make agents keep to this decision",
                "Every agent is told about it. Zee measures it after each change, and asks you if \
                 a change breaks it.",
            ),
            (false, None) => (
                "Hold",
                "hold",
                "Make agents keep to this decision",
                "Every agent is told to keep to it, or to ask you first. This one has no number \
                 that Zee can measure, so Zee relies on the agent.",
            ),
        };
        let selector = format!("{key}-{}", decision.name);
        div()
            .debug_selector(move || selector)
            .child(
                Button::new("hold", label)
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .tooltip(explained(title, tooltip))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.timeline.update(cx, |timeline, cx| match is_held {
                            true => timeline.release(&decision.name, &decision.text, cx),
                            false => timeline.hold(&decision, cx),
                        })
                    })),
            )
            .into_any_element()
    }
}

fn explained(
    title: &'static str,
    text: &'static str,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| Tooltip::with_meta(title, None, text, cx)
}

/// What the parts of a decision are, for a person who sees one for the first time.
fn explain(label: &str) -> Option<&'static str> {
    Some(match label {
        "Why" => "The reason that the agent gave",
        "Alternatives" => "What the agent considered and did not choose",
        "Evidence" => "What the agent says supports the decision",
        "Requirement" => "The requirement that the decision serves",
        "Design" => "The design that the decision is about, and its version at that time",
        "Measure" => "How Zee checks the decision while you hold it",
        _ => return None,
    })
}

impl EventEmitter<DismissEvent> for Details {}

impl Focusable for Details {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The frame of the popups, which close with Escape or a click elsewhere.
fn popup<T: EventEmitter<DismissEvent>>(
    selector: &'static str,
    focus_handle: &FocusHandle,
    cx: &mut Context<T>,
) -> Div {
    v_flex()
        .debug_selector(move || selector.into())
        .key_context("menu")
        .track_focus(focus_handle)
        .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
        .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
        .elevation_2(cx)
        .occlude()
        .w(rems(28.))
        .max_h(rems(26.))
        .p_3()
        .gap_2()
}

impl Render for Details {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let element = self.element.clone();
        let (agent, time) = (&element.agent, clock(element.position.time));
        let when = match element.place.is_empty() {
            true => format!("{agent}, {time}"),
            false => format!("{agent}, {time},"),
        };
        let place = match element.file() {
            Some(file) => {
                let file = Target::File(file.clone());
                self.link("file", element.place.clone(), LabelSize::XSmall, file, cx)
            }
            None => Label::new(element.place.clone())
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .into_any_element(),
        };
        let folder = element.abs_path.parent();
        let files = element.files.iter().enumerate().map(|(index, file)| {
            let name = folder.and_then(|folder| file.strip_prefix(folder).ok());
            let name = name.unwrap_or(file).to_string_lossy().into_owned();
            self.link(
                ("made", index),
                name,
                LabelSize::Small,
                Target::File(file.clone()),
                cx,
            )
        });
        let files: Vec<_> = files.collect();
        let details = element.details.iter().enumerate();
        let details = details.map(|(index, (label, value))| {
            h_flex()
                .items_start()
                .gap_2()
                .when(!label.is_empty(), |this| {
                    this.child(
                        div()
                            .id(("label", index))
                            .w_24()
                            .flex_none()
                            .when_some(explain(label), |this, text| {
                                this.tooltip(Tooltip::text(text))
                            })
                            .child(
                                Label::new(label.clone())
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    )
                })
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .child(self.render_value(label, value, cx)),
                )
        });
        let details: Vec<_> = details.collect();
        let hold = element.decision.as_ref();
        let hold = hold.map(|decision| self.render_hold(decision, cx));
        let to_design = self.design(cx).map(|design| {
            let tooltip = "Opens it as it is now, which can be a later version.";
            let design = Target::File(design);
            self.render_go_to("go-to-design", "Go to Design", tooltip, design, cx)
        });
        let to_note = element.note.clone().map(|name| {
            let label = match name.starts_with("R-") {
                true => "Go to Requirement",
                false => "Go to Note",
            };
            let tooltip = "Opens the project notes at this place.";
            self.render_go_to("go-to-note", label, tooltip, Target::Note(name), cx)
        });
        popup("timeline-details", &self.focus_handle, cx)
            .child(
                v_flex()
                    .flex_none()
                    .child(
                        Label::new(element.heading.clone())
                            .size(LabelSize::Small)
                            .color(if element.is_problem {
                                Color::Error
                            } else {
                                Color::Muted
                            }),
                    )
                    .child(Label::new(element.text.clone()))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(Label::new(when).size(LabelSize::XSmall).color(Color::Muted))
                            .child(div().min_w_0().child(place)),
                    ),
            )
            .when(!files.is_empty(), |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .items_start()
                        .gap_2()
                        .child(
                            div().w_24().flex_none().child(
                                Label::new("New files")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                        )
                        .child(v_flex().min_w_0().flex_1().children(files)),
                )
            })
            .when(!details.is_empty(), |this| {
                this.child(
                    v_flex()
                        .id("details")
                        .min_h_0()
                        .overflow_y_scroll()
                        .gap_1()
                        .children(details),
                )
            })
            .child(
                h_flex()
                    .flex_none()
                    .flex_wrap()
                    .gap_2()
                    .justify_end()
                    .children(to_design)
                    .children(to_note)
                    .children(hold)
                    .child(
                        div().debug_selector(|| "add-element".into()).child(
                            Button::new("add-element", "Add to Agent")
                                .style(ButtonStyle::Outlined)
                                .label_size(LabelSize::Small)
                                .tooltip(explained(
                                    "Add to your message",
                                    "The agent gets these details, so that you can ask about them.",
                                ))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let item = this.element.design_item();
                                    cx.emit(DismissEvent);
                                    let add = AddDesignItemsToAgent(vec![item]);
                                    window.dispatch_action(Box::new(add), cx);
                                })),
                        ),
                    ),
            )
    }
}

/// Every held decision, also one whose element is too old for the timeline.
struct HeldDecisions {
    timeline: Entity<Timeline>,
    focus_handle: FocusHandle,
    _changes: Subscription,
}

impl EventEmitter<DismissEvent> for HeldDecisions {}

impl Focusable for HeldDecisions {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for HeldDecisions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let held = self.timeline.read(cx).held(cx);
        let rows: Vec<_> = held
            .into_iter()
            .enumerate()
            .map(|(index, held)| {
                let check = match &held.measure {
                    Some(measure) => {
                        format!("Checked after each change: {}", describe_measure(measure))
                    }
                    None => "Agents are told, but Zee cannot check it".into(),
                };
                let (name, text) = (held.name, held.text);
                let selector = format!("release-{name}");
                h_flex()
                    .gap_3()
                    .justify_between()
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(Label::new(format!("{name}: {text}")).size(LabelSize::Small))
                            .child(
                                Label::new(check)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    )
                    .child(
                        div().flex_none().debug_selector(move || selector).child(
                            Button::new(("release", index), "Release")
                                .label_size(LabelSize::Small)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.timeline.update(cx, |timeline, cx| {
                                        timeline.release(&name, &text, cx)
                                    })
                                })),
                        ),
                    )
            })
            .collect();
        let is_empty = rows.is_empty();
        popup("held-decisions", &self.focus_handle, cx).child(
            v_flex()
                .id("held")
                .min_h_0()
                .overflow_y_scroll()
                .gap_2()
                .when(is_empty, |this| {
                    this.child(Label::new("No decision is held.").color(Color::Muted))
                })
                .children(rows),
        )
    }
}

fn clock(time: i64) -> String {
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let time = OffsetDateTime::from_unix_timestamp(time);
    let time = time.unwrap_or(OffsetDateTime::UNIX_EPOCH).to_offset(offset);
    let (date, hour, minute) = (time.date(), time.hour(), time.minute());
    format!("{date} {hour:02}:{minute:02}")
}

impl EventEmitter<PanelEvent> for Timeline {}

impl Focusable for Timeline {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for Timeline {
    fn persistent_name() -> &'static str {
        "Agent Timeline"
    }

    fn panel_key() -> &'static str {
        "AgentTimeline"
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Bottom
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(150.)
    }

    fn min_size(&self, _: &Window, _: &App) -> Option<Pixels> {
        Some(px(130.))
    }

    /// [`TimelineStrip`] opens it instead of a button.
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        None
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        None
    }

    fn toggle_action(&self) -> Box<dyn gpui::Action> {
        Box::new(OpenAgentTimeline)
    }

    fn activation_priority(&self) -> u32 {
        8
    }

    fn enabled(&self, cx: &App) -> bool {
        !DisableAiSettings::get_global(cx).disable_ai
    }
}

impl Render for Timeline {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.show_wanted(window, cx);
        let held = self.held(cx);
        let message = match (&self.error, self.is_reading, self.rows.is_empty()) {
            (Some(error), ..) => Some(error.clone()),
            (None, true, _) => Some("Reading…".into()),
            (None, false, true) if self.only_decisions => {
                Some("Agents have recorded no decisions yet.".into())
            }
            (None, false, true) => {
                Some("No agent has worked on the designs of this project yet.".into())
            }
            (None, false, false) => None,
        };
        let rows: Vec<_> = self.rows.iter().enumerate().collect();
        let rows = rows.into_iter().map(|(index, row)| match row {
            Row::Request { time, agent, task } => {
                let clock = clock(*time);
                let (date, time) = clock.split_once(' ').unwrap_or(("", &clock));
                let line =
                    |text: String| Label::new(text).size(LabelSize::XSmall).color(Color::Muted);
                v_flex()
                    .flex_none()
                    .h(rems(5.))
                    .pl_2()
                    .pr_1()
                    .justify_center()
                    .when(index > 0, |this| {
                        this.border_l_1()
                            .border_color(cx.theme().colors().border_variant)
                    })
                    .child(Label::new(agent.clone()).size(LabelSize::Small))
                    .children(task.clone().map(|task| self.render_task(index, task, cx)))
                    .child(line(time.to_owned()))
                    .child(line(date.to_owned()))
                    .into_any_element()
            }
            Row::Element(element) => self.render_element(index, element, &held, cx),
        });
        let rows: Vec<_> = rows.collect();
        let timeline = cx.entity();
        v_flex()
            .debug_selector(|| "agent-timeline".into())
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(cx.theme().colors().panel_background)
            .child(
                h_flex()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .justify_between()
                    .child(Label::new("Agent Timeline").size(LabelSize::Small))
                    .child(
                        h_flex()
                            .gap_1()
                            .when(!held.is_empty(), |this| {
                                this.child(
                                    div().debug_selector(|| "held".into()).child(
                                        PopoverMenu::new("held-decisions")
                                            .menu(move |_, cx| {
                                                let timeline = timeline.clone();
                                                Some(cx.new(|cx| HeldDecisions {
                                                    _changes:
                                                        cx.observe(&timeline, |_, _, cx| {
                                                            cx.notify()
                                                        }),
                                                    timeline,
                                                    focus_handle: cx.focus_handle(),
                                                }))
                                            })
                                            .anchor(Anchor::BottomRight)
                                            .attach(Anchor::TopRight)
                                            .trigger(
                                                Button::new("held", format!("{} Held", held.len()))
                                                    .label_size(LabelSize::Small),
                                            ),
                                    ),
                                )
                            })
                            .child(
                                div().debug_selector(|| "only-decisions".into()).child(
                                    Button::new("only-decisions", "Only Decisions")
                                        .label_size(LabelSize::Small)
                                        .toggle_state(self.only_decisions)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.only_decisions = !this.only_decisions;
                                            this.shown = None;
                                            this.arrange(cx);
                                        })),
                                ),
                            )
                            .child(
                                div().debug_selector(|| "add-timeline".into()).child(
                                    Button::new("add-timeline", "Add to Agent")
                                        .label_size(LabelSize::Small)
                                        .disabled(self.rows.is_empty())
                                        .tooltip(Tooltip::text(
                                            "Add what is shown here to the message",
                                        ))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.add_all_to_agent(window, cx)
                                        })),
                                ),
                            ),
                    ),
            )
            .map(|this| match message {
                Some(message) => {
                    this.child(div().p_3().child(Label::new(message).color(Color::Muted)))
                }
                None => this.child(
                    h_flex()
                        .id("timeline-elements")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .px_2()
                        .pb_2()
                        .gap_2()
                        .items_start()
                        .overflow_x_scroll()
                        .track_scroll(&self.scroll.handle)
                        .children(rows)
                        .child(div().flex_none().w_px()),
                ),
            })
    }
}

/// A small timeline that is always in the middle of the status bar, and opens the
/// wide one.
struct TimelineStrip {
    timeline: Entity<Timeline>,
    workspace: WeakEntity<Workspace>,
    dock: Entity<Dock>,
    _changes: [Subscription; 2],
}

impl TimelineStrip {
    fn new(timeline: Entity<Timeline>, workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let dock = workspace.bottom_dock().clone();
        Self {
            workspace: workspace.weak_handle(),
            _changes: [
                cx.observe(&dock, |_, _, cx| cx.notify()),
                cx.observe(&timeline, |_, _, cx| cx.notify()),
            ],
            timeline,
            dock,
        }
    }

    fn render_element(
        &self,
        index: usize,
        element: &Arc<Element>,
        held: &[HeldDecision],
    ) -> AnyElement {
        let made = element.files.first().cloned();
        let decision = element.decision.as_ref();
        let name = match (decision, &made) {
            (Some(decision), _) => Some(decision.name.clone()),
            (None, Some(file)) => Some(file_name(file)),
            (None, None) => None,
        };
        let selector = format!("strip-{}", name.clone().unwrap_or(index.to_string()));
        let color = color(element);
        let is_held = decision.is_some_and(|it| is_held(it, held));
        let label = shorten(
            &format!("{}: {}", element.heading, element.text),
            LONGEST_LINE,
        );
        let icon = match made {
            Some(_) => IconName::File,
            None => element.icon,
        };
        let chip = ButtonLike::new(("strip-element", index))
            .size(ButtonSize::None)
            .aria_label(label.clone())
            .child(
                h_flex()
                    .px_0p5()
                    .gap_0p5()
                    .child(Icon::new(icon).size(IconSize::XSmall).color(color))
                    .children(
                        name.map(|name| Label::new(name).size(LabelSize::XSmall).color(color)),
                    )
                    .when(is_held, |this| {
                        this.child(Icon::new(IconName::Pin).size(IconSize::XSmall))
                    }),
            );
        let chip = match made {
            Some(file) => {
                let workspace = self.workspace.clone();
                chip.tooltip(Tooltip::text(label))
                    .on_click(move |_, window, cx| go_to_file(&workspace, file.clone(), window, cx))
                    .into_any_element()
            }
            None => {
                let (timeline, element) = (self.timeline.clone(), element.clone());
                PopoverMenu::new(("strip-popup", index))
                    .menu(move |_, cx| {
                        let (timeline, element) = (timeline.clone(), element.clone());
                        Some(cx.new(|cx| Details::new(timeline, element, cx)))
                    })
                    .anchor(Anchor::BottomLeft)
                    .attach(Anchor::TopLeft)
                    // Without it over the open popup.
                    .trigger_with_tooltip(chip, Tooltip::text(label))
                    .into_any_element()
            }
        };
        div()
            .flex_none()
            .debug_selector(move || selector)
            .child(chip)
            .into_any_element()
    }

    fn render_widen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = self.dock.read(cx).visible_panel();
        let is_open = panel.is_some_and(|it| it.panel_key() == Timeline::panel_key());
        let (icon, label) = match is_open {
            true => (IconName::ChevronDown, "Close Agent Timeline"),
            false => (IconName::ChevronUp, "Widen Agent Timeline"),
        };
        div()
            .flex_none()
            .debug_selector(|| "widen-timeline".into())
            .child(
                IconButton::new(("widen-timeline", is_open as u64), icon)
                    .icon_size(IconSize::Small)
                    .toggle_state(is_open)
                    .aria_label(label)
                    .tooltip(move |_, cx| match is_open {
                        true => Tooltip::simple(label, cx),
                        false => Tooltip::for_action(label, &OpenAgentTimeline, cx),
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.workspace
                            .update(cx, |workspace, cx| match is_open {
                                true => workspace.close_panel::<Timeline>(window, cx),
                                false => {
                                    workspace.focus_panel::<Timeline>(window, cx);
                                }
                            })
                            .log_err();
                    })),
            )
    }
}

impl Render for TimelineStrip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if DisableAiSettings::get_global(cx).disable_ai {
            return div().hidden();
        }
        let timeline = self.timeline.read(cx);
        let held = timeline.held(cx);
        let rows = timeline.rows_in_strip.iter().enumerate();
        let rows = rows.map(|(index, row)| match row {
            Row::Request { time, agent, .. } => div()
                .id(("strip-request", index))
                .flex_none()
                .px_1()
                .tooltip(Tooltip::text(format!("{agent}, {}", clock(*time))))
                .child(div().w_px().h_3().bg(cx.theme().colors().border))
                .into_any_element(),
            Row::Element(element) => self.render_element(index, element, &held),
        });
        let rows: Vec<_> = rows.collect();
        let message = match (&timeline.error, timeline.is_reading) {
            _ if !rows.is_empty() => None,
            (Some(_), _) => Some("The agent timeline could not be read"),
            (None, true) => Some("Reading…"),
            (None, false) => Some("No agent work yet"),
        };
        h_flex()
            .debug_selector(|| "timeline-strip".into())
            .w_full()
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .id("timeline-strip")
                    .flex_1()
                    .min_w_0()
                    .h_5()
                    .px_1()
                    .rounded_sm()
                    .bg(cx.theme().colors().element_background)
                    .overflow_x_scroll()
                    .track_scroll(&timeline.strip_scroll.handle)
                    .children(message.map(|message| {
                        Label::new(message)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                    }))
                    .children(rows)
                    .child(div().flex_none().w_px()),
            )
            .child(self.render_widen(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_commands_are_joined_and_old_decisions_are_replaced() {
        let entry = |request, event| Entry {
            time: request as i64,
            agent: "Codex".into(),
            conversation: "one".into(),
            request,
            place: "/project/plate.sc".into(),
            version: Some(request),
            task: None,
            event,
        };
        let decision = |text: &str| {
            Event::Decision(Decision {
                name: "D-1".into(),
                text: text.into(),
                ..Decision::default()
            })
        };
        let command = |name: &str, problem: Option<&str>| Event::Command {
            command: name.into(),
            arguments: "{}".into(),
            problem: problem.map(Into::into),
            files: Vec::new(),
        };
        let entries = [
            entry(1, decision("Use steel")),
            entry(1, Event::Undo { steps: 1 }),
            entry(2, command("solid.box", None)),
            entry(2, command("solid.hole", None)),
            entry(2, command("solid.box", None)),
            entry(2, command("solid.hole", Some("no face"))),
            entry(2, command("solid.box", None)),
            entry(3, decision("Use brass")),
        ];
        let places = [Arc::from(Path::new("/project"))];
        let shown = |only_decisions| {
            let rows = rows(&entries, &places, only_decisions).into_iter();
            let texts = rows.map(|row| match row {
                Row::Request { time, .. } => format!("request {time}"),
                Row::Element(it) => {
                    let replaced = if it.is_replaced { ", replaced" } else { "" };
                    format!("{}: {} ({}){replaced}", it.heading, it.text, it.place)
                }
            });
            texts.collect::<Vec<_>>()
        };
        assert_eq!(
            shown(false),
            [
                "request 1",
                "Decision D-1: Use steel (plate.sc, version 1), replaced",
                "Undo: Undid 1 step (plate.sc, version 1)",
                "request 2",
                "3 commands: solid.box, solid.hole (plate.sc, version 2)",
                "Failed command: solid.hole (plate.sc, version 2)",
                "1 command: solid.box (plate.sc, version 2)",
                "request 3",
                "Decision D-1: Use brass (plate.sc, version 3)",
            ]
        );
        assert_eq!(
            shown(true),
            [
                "request 1",
                "Decision D-1: Use steel (plate.sc, version 1), replaced",
                "request 3",
                "Decision D-1: Use brass (plate.sc, version 3)",
            ]
        );
        let all = rows(&entries, &places, false);
        let positions = all.iter().filter_map(|row| match row {
            Row::Element(element) => Some(serde_json::to_string(&element.position).unwrap()),
            Row::Request { .. } => None,
        });
        assert_eq!(positions.collect::<BTreeSet<_>>().len(), 6);
    }
}
