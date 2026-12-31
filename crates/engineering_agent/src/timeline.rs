//! What agents did and decided in a project, along the bottom of the window. The
//! person holds agents to a decision here.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use engineering_engine::AgentRequest;
use engineering_workbench::{AgentRules, OpenAgentTimeline, hold_decision, release_decision};
use fs::Fs;
use gpui::{
    Anchor, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, ScrollHandle, Subscription,
    Task, WeakEntity,
};
use project::{DisableAiSettings, Project};
use serde::{Deserialize, Serialize};
use settings::{HeldDecision, Settings as _, SettingsStore};
use time::{OffsetDateTime, UtcOffset};
use ui::{ButtonLike, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    AddDesignItemsToAgent, HideStatusItem, ShowTimelineItem, StatusItemView, TIMELINE_REFERENCE,
    Workspace,
    dock::{Dock, DockPosition, Panel, PanelEvent},
    item::{DesignItem, ItemHandle},
};

use crate::{
    ALWAYS, ALWAYS_THESE_TYPES, NOT_ALLOWED,
    activity::{self, Decision, Entry, Event},
    command_tools::shorten,
    holds::describe_measure,
    notes::{NOTES_FILE, notes_folder},
};

const LONGEST_LINE: usize = 300;
const LONGEST_NAME: usize = 40;
/// How much of the timeline goes to an agent at once.
const LONGEST_TEXT: usize = 8000;

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let project = workspace.project().clone();
        let handle = workspace.weak_handle();
        let timeline = cx.new(|cx| Timeline::new(project, handle, cx));
        workspace.add_panel(timeline, window, cx);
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
    let (icon, heading, text) = match &entry.event {
        Event::Decision(decision) => {
            decided = Some(decision.clone());
            details = decision_details(decision, entry.version);
            let heading = format!("Decision {}", decision.name);
            (IconName::Bookmark, heading, decision.text.clone())
        }
        Event::Command {
            command,
            arguments,
            problem,
        } => {
            is_problem = problem.is_some();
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
        Event::Note { name, text } => (IconName::Notepad, format!("Note {name}"), text.clone()),
        Event::Hold {
            name,
            text,
            is_held,
        } => {
            let what = if *is_held { "Holds" } else { "Released" };
            (IconName::Pin, format!("{what} {name}"), text.clone())
        }
    };
    let mut names = places
        .iter()
        .filter_map(|place| entry.place.strip_prefix(place).ok());
    let place = names.next().unwrap_or(&entry.place).to_string_lossy();
    let version = entry.version.filter(|_| !place.is_empty());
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
        details,
        is_replaced: decided
            .as_ref()
            .is_some_and(|decision| later_names.contains(&decision.name)),
        decision: decided,
    }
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

pub(crate) struct Timeline {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    entries: Vec<Entry>,
    rows: Vec<Row>,
    scroll: ScrollHandle,
    only_decisions: bool,
    is_started: bool,
    is_reading: bool,
    error: Option<SharedString>,
    /// An element to show with its popup, as soon as the record is read.
    wanted: Option<Position>,
    shown: Option<usize>,
    popup: PopoverMenuHandle<Details>,
    /// The popup that is open, if any.
    details: Option<WeakEntity<Details>>,
    /// Where the strip stopped keeping to the newest element for a popup.
    held_back_at: Option<Pixels>,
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
        Self {
            project,
            workspace,
            entries: Vec::new(),
            rows: Vec::new(),
            scroll: ScrollHandle::new(),
            only_decisions: false,
            is_started: false,
            is_reading: false,
            error: None,
            wanted: None,
            shown: None,
            popup: PopoverMenuHandle::default(),
            details: None,
            held_back_at: None,
            focus_handle: cx.focus_handle(),
            _read: Task::ready(()),
            _changes: vec![cx.observe_global::<SettingsStore>(|_, cx| cx.notify())],
        }
    }

    /// Reads the record, which waits until a person wants to see it.
    fn start(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.is_started, true) {
            return;
        }
        let Some((folder, new_entries)) = activity::source(cx) else {
            return;
        };
        self.is_reading = true;
        let changes = cx.subscribe(&new_entries, |this, _, entry: &Entry, cx| {
            let places = Self::places(&this.project, cx);
            let mut places = places.iter();
            if places.any(|place| entry.place.starts_with(place)) {
                this.entries.push(entry.clone());
                this.arrange(cx);
            }
        });
        self._changes.push(changes);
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

    /// Keeps to the newest element unless the person has scrolled away from it, or
    /// has a popup open, which would move away from under the pointer.
    fn arrange(&mut self, cx: &mut Context<Self>) {
        let places = Self::places(&self.project, cx);
        // Scrolling to an element leaves out the padding after it.
        let offset = self.scroll.offset().x;
        let is_at_end = self.held_back_at.take() == Some(offset)
            || offset - px(40.) <= -self.scroll.max_offset().x;
        let details = self.details.as_ref();
        let has_popup = details.is_some_and(|details| details.upgrade().is_some());
        self.rows = rows(&self.entries, &places, self.only_decisions);
        if is_at_end && has_popup {
            self.held_back_at = Some(offset);
        } else if is_at_end {
            // The space after the newest element.
            self.scroll.scroll_to_item(self.rows.len());
        }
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
        if found.is_none() && self.only_decisions {
            self.only_decisions = false;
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
        self.scroll.scroll_to_item(index);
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

    fn held(&self, cx: &App) -> Vec<HeldDecision> {
        let Some(folder) = notes_folder(&self.project, cx) else {
            return Vec::new();
        };
        let rules = AgentRules::get_global(cx);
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

    fn render_element(
        &self,
        index: usize,
        element: &Arc<Element>,
        held: &[HeldDecision],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let color = match (element.is_problem, &element.decision) {
            (true, _) => Color::Error,
            (false, Some(_)) => Color::Accent,
            (false, None) => Color::Muted,
        };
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
            .child(
                Label::new(element.place.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .truncate(),
            );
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

    fn render_hold(&self, decision: &Decision, cx: &mut Context<Self>) -> AnyElement {
        if self.element.is_replaced {
            return Label::new("Changed later")
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element();
        }
        let decision = decision.clone();
        let is_held = is_held(&decision, &self.timeline.read(cx).held(cx));
        let (label, key, tooltip) = match is_held {
            true => (
                "Release",
                "release",
                "Agents no longer have to keep to this",
            ),
            false => ("Hold", "hold", "Agents have to keep to this, or ask you"),
        };
        let selector = format!("{key}-{}", decision.name);
        div()
            .debug_selector(move || selector)
            .child(
                Button::new("hold", label)
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .tooltip(Tooltip::text(tooltip))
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
            false => format!("{agent}, {time}, {}", element.place),
        };
        let details = element.details.iter().map(|(label, value)| {
            h_flex()
                .items_start()
                .gap_2()
                .when(!label.is_empty(), |this| {
                    this.child(
                        div().w_24().flex_none().child(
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
                        .child(Label::new(value.clone()).size(LabelSize::Small)),
                )
        });
        let details: Vec<_> = details.collect();
        let hold = element.decision.as_ref();
        let hold = hold.map(|decision| self.render_hold(decision, cx));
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
                    .child(Label::new(when).size(LabelSize::XSmall).color(Color::Muted)),
            )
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
                    .gap_2()
                    .justify_end()
                    .children(hold)
                    .child(
                        div().debug_selector(|| "add-element".into()).child(
                            Button::new("add-element", "Add to Agent")
                                .style(ButtonStyle::Outlined)
                                .label_size(LabelSize::Small)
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

    /// The docks put the buttons of this dock on the right. [`TimelineButton`] is
    /// on the left, beside the agent panel.
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        None
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        None
    }

    fn toggle_action(&self) -> Box<dyn gpui::Action> {
        Box::new(OpenAgentTimeline)
    }

    fn set_active(&mut self, is_active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if is_active {
            self.start(cx);
        }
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
            Row::Request { time, agent } => {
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
                        .track_scroll(&self.scroll)
                        .children(rows)
                        .child(div().flex_none().w_px()),
                ),
            })
    }
}

/// Opens and closes the timeline, from the status bar.
pub struct TimelineButton {
    workspace: WeakEntity<Workspace>,
    dock: Entity<Dock>,
    _changes: [Subscription; 2],
}

impl TimelineButton {
    pub fn new(workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let dock = workspace.bottom_dock().clone();
        Self {
            workspace: workspace.weak_handle(),
            _changes: [
                cx.observe(&dock, |_, _, cx| cx.notify()),
                cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            ],
            dock,
        }
    }
}

impl Render for TimelineButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if DisableAiSettings::get_global(cx).disable_ai {
            return div().hidden();
        }
        let panel = self.dock.read(cx).visible_panel();
        let is_open = panel.is_some_and(|it| it.panel_key() == Timeline::panel_key());
        div().debug_selector(|| "timeline-button".into()).child(
            IconButton::new(("timeline-button", is_open as u64), IconName::HistoryRerun)
                .icon_size(IconSize::Small)
                .toggle_state(is_open)
                .aria_label("Agent Timeline")
                .tooltip(move |_, cx| match is_open {
                    true => Tooltip::simple("Close Agent Timeline", cx),
                    false => Tooltip::for_action("Agent Timeline", &OpenAgentTimeline, cx),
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

impl StatusItemView for TimelineButton {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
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
