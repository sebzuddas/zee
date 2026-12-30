//! What agents did and decided in a project, in a tab. The person holds agents
//! to a decision here.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use engineering_engine::AgentRequest;
use engineering_workbench::{AgentRules, OpenAgentTimeline, hold_decision, release_decision};
use fs::Fs;
use gpui::{
    Entity, EventEmitter, FocusHandle, Focusable, ListAlignment, ListState, Subscription, Task,
    list,
};
use project::Project;
use settings::{HeldDecision, Settings as _, SettingsStore};
use time::{OffsetDateTime, UtcOffset};
use ui::{Tooltip, prelude::*};
use workspace::{
    Workspace,
    item::{Item, ItemEvent},
};

use crate::{
    ALWAYS, ALWAYS_THESE_TYPES, NOT_ALLOWED,
    activity::{self, Decision, Entry, Event},
    holds::describe_measure,
    notes::{NOTES_FILE, notes_folder},
};

const LONGEST_LINE: usize = 300;

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(open);
    })
    .detach();
}

fn open(
    workspace: &mut Workspace,
    _: &OpenAgentTimeline,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let opened = workspace.items_of_type::<Timeline>(cx).next();
    if let Some(timeline) = opened {
        workspace.activate_item(&timeline, true, true, window, cx);
        return;
    }
    let project = workspace.project().clone();
    let timeline = cx.new(|cx| Timeline::new(project, cx));
    workspace.add_item_to_active_pane(Box::new(timeline), None, true, window, cx);
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// Starts what an agent did for one message or call.
    Request { time: i64, agent: SharedString },
    Step {
        icon: IconName,
        place: SharedString,
        text: SharedString,
        is_problem: bool,
    },
    Decision {
        decision: Box<Decision>,
        version: Option<u64>,
        /// Whether a later note took its place.
        is_replaced: bool,
    },
}

/// The newest request comes first, and its steps in the order of the work.
fn rows(entries: &[Entry], places: &[Arc<Path>], only_decisions: bool) -> Vec<Row> {
    let is_same = |a: &Entry, b: &Entry| {
        a.agent == b.agent && a.conversation == b.conversation && a.request == b.request
    };
    let mut later_names = BTreeSet::new();
    let mut requests = Vec::new();
    for entries in entries.chunk_by(is_same).rev() {
        let mut steps: Vec<_> = entries
            .iter()
            .rev()
            .filter_map(|entry| {
                let is_about_decision =
                    matches!(&entry.event, Event::Decision(_) | Event::Hold { .. });
                let row = row(entry, places, &later_names);
                match &entry.event {
                    Event::Decision(Decision { name, .. }) | Event::Note { name, .. } => {
                        later_names.insert(name.clone());
                    }
                    _ => {}
                }
                (is_about_decision || !only_decisions).then_some(row)
            })
            .collect();
        let Some(first) = entries.first().filter(|_| !steps.is_empty()) else {
            continue;
        };
        requests.push(Row::Request {
            time: first.time,
            agent: first.agent.clone().into(),
        });
        steps.reverse();
        requests.append(&mut steps);
    }
    requests
}

fn row(entry: &Entry, places: &[Arc<Path>], later_names: &BTreeSet<String>) -> Row {
    let mut is_problem = false;
    let (icon, text) = match &entry.event {
        Event::Decision(decision) => {
            return Row::Decision {
                decision: Box::new(decision.clone()),
                version: entry.version,
                is_replaced: later_names.contains(&decision.name),
            };
        }
        Event::Command {
            command,
            arguments,
            problem,
        } => {
            let arguments = if arguments == "{}" { "" } else { arguments };
            is_problem = problem.is_some();
            let problem = problem.as_ref();
            let problem = problem.map_or(String::new(), |it| format!(" failed: {it}"));
            (
                IconName::PlayFilled,
                format!("{command} {arguments}{problem}"),
            )
        }
        Event::Check {
            failing_steps,
            problems,
        } => {
            is_problem = failing_steps + problems > 0;
            let found = match failing_steps + problems {
                0 => "Checked: nothing found".into(),
                _ => format!("Checked: {failing_steps} failing steps, {problems} problems"),
            };
            (IconName::Check, found)
        }
        Event::Save { problem: None } => (IconName::Check, "Saved".into()),
        Event::Save {
            problem: Some(problem),
        } => {
            is_problem = true;
            (IconName::Warning, format!("Not saved: {problem}"))
        }
        Event::Undo { steps: 1 } => (IconName::Undo, "Undid 1 step".into()),
        Event::Undo { steps } => (IconName::Undo, format!("Undid {steps} steps")),
        Event::Answer { question, answer } => {
            let answer = match answer.as_str() {
                "allow" => "You allowed it",
                ALWAYS | ALWAYS_THESE_TYPES => "You always allow it",
                NOT_ALLOWED => "You refused",
                other => other,
            };
            (IconName::CircleHelp, format!("{question}. {answer}"))
        }
        Event::Note { name, text } => (IconName::Notepad, format!("Noted {name}: {text}")),
        Event::Hold {
            name,
            text,
            is_held,
        } => {
            let what = if *is_held { "Holds" } else { "Released" };
            (IconName::Pin, format!("{what} {name}: {text}"))
        }
    };
    let mut names = places
        .iter()
        .filter_map(|place| entry.place.strip_prefix(place).ok());
    let place = names.next().unwrap_or(&entry.place).to_string_lossy();
    let version = entry.version.filter(|_| !place.is_empty());
    let version = version.map_or(String::new(), |version| format!(", version {version}"));
    Row::Step {
        icon,
        place: format!("{place}{version}").into(),
        text: crate::command_tools::shorten(text.trim_end(), LONGEST_LINE).into(),
        is_problem,
    }
}

struct Timeline {
    project: Entity<Project>,
    entries: Vec<Entry>,
    rows: Vec<Row>,
    list: ListState,
    only_decisions: bool,
    is_reading: bool,
    error: Option<SharedString>,
    focus_handle: FocusHandle,
    _read: Task<()>,
    _changes: Vec<Subscription>,
}

impl Timeline {
    fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let mut changes = vec![cx.observe_global::<SettingsStore>(|_, cx| cx.notify())];
        let places = Self::places(&project, cx);
        let read = match activity::source(cx) {
            Some((folder, new_entries)) => {
                changes.push(cx.subscribe(&new_entries, |this, _, entry: &Entry, cx| {
                    let places = Self::places(&this.project, cx);
                    let mut places = places.iter();
                    if places.any(|place| entry.place.starts_with(place)) {
                        this.entries.push(entry.clone());
                        this.arrange(cx);
                    }
                }));
                let read = cx.background_spawn(async move { activity::read(&folder, &places) });
                cx.spawn(async move |this, cx| {
                    let read = read.await;
                    let shown = this.update(cx, |this, cx| {
                        this.is_reading = false;
                        match read {
                            Ok(mut entries) => {
                                // What came while the record was read can be in
                                // it already.
                                let new = std::mem::take(&mut this.entries);
                                let new = new.into_iter();
                                let new: Vec<_> =
                                    new.filter(|entry| !entries.contains(entry)).collect();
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
                })
            }
            None => Task::ready(()),
        };
        Self {
            is_reading: activity::source(cx).is_some(),
            project,
            entries: Vec::new(),
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            only_decisions: false,
            error: None,
            focus_handle: cx.focus_handle(),
            _read: read,
            _changes: changes,
        }
    }

    fn places(project: &Entity<Project>, cx: &App) -> Vec<Arc<Path>> {
        let worktrees = project.read(cx).visible_worktrees(cx);
        worktrees.map(|it| it.read(cx).abs_path()).collect()
    }

    fn arrange(&mut self, cx: &mut Context<Self>) {
        let places = Self::places(&self.project, cx);
        self.rows = rows(&self.entries, &places, self.only_decisions);
        let position = self.list.logical_scroll_top();
        self.list.reset(self.rows.len());
        self.list.scroll_to(position);
        cx.notify();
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

    fn render_held(&self, held: &[HeldDecision], cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<_> = held
            .iter()
            .enumerate()
            .map(|(index, held)| {
                let check = match &held.measure {
                    Some(measure) => {
                        format!("Checked after each change: {}", describe_measure(measure))
                    }
                    None => "Agents are told, but Zee cannot check it".into(),
                };
                let (name, text) = (held.name.clone(), held.text.clone());
                let selector = format!("release-{name}");
                h_flex()
                    .gap_3()
                    .justify_between()
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(Label::new(format!("{name}: {text}")))
                            .child(Label::new(check).size(LabelSize::Small).color(Color::Muted)),
                    )
                    .child(
                        div().flex_none().debug_selector(move || selector).child(
                            Button::new(("release", index), "Release")
                                .label_size(LabelSize::Small)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.release(&name, &text, cx)
                                })),
                        ),
                    )
            })
            .collect();
        v_flex()
            .id("held-decisions")
            .max_h_1_3()
            .overflow_y_scroll()
            .flex_none()
            .p_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(Label::new("Held Decisions").color(Color::Muted))
            .children(rows)
    }

    fn render_row(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(index).cloned() else {
            return gpui::Empty.into_any_element();
        };
        match row {
            Row::Request { time, agent } => h_flex()
                .px_3()
                .pt_4()
                .pb_1()
                .gap_2()
                .child(Label::new(agent))
                .child(
                    Label::new(clock(time))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element(),
            Row::Step {
                icon,
                place,
                text,
                is_problem,
            } => {
                let color = if is_problem {
                    Color::Error
                } else {
                    Color::Muted
                };
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .items_start()
                    .child(
                        h_flex()
                            .h_5()
                            .flex_none()
                            .child(Icon::new(icon).size(IconSize::Small).color(color)),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(div().min_w_0().child(Label::new(text)))
                            .when(!place.is_empty(), |this| {
                                this.child(
                                    Label::new(place).size(LabelSize::Small).color(Color::Muted),
                                )
                            }),
                    )
                    .into_any_element()
            }
            Row::Decision {
                decision,
                version,
                is_replaced,
            } => self.render_decision(index, *decision, version, is_replaced, cx),
        }
    }

    fn render_decision(
        &self,
        index: usize,
        decision: Decision,
        version: Option<u64>,
        is_replaced: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let held = self.held(cx);
        let held = held.iter().find(|held| held.name == decision.name);
        let is_held = held.is_some_and(|held| held.text == decision.text);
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
            ("Why", &decision.why),
            ("Alternatives", &decision.alternatives),
            ("Evidence", &decision.evidence),
            ("Requirement", &decision.requirement),
            ("Design", &design),
            ("Measure", &measured),
        ];
        let details = details.into_iter().filter_map(|(label, value)| {
            let value = value.clone()?;
            Some(
                h_flex()
                    .items_start()
                    .gap_2()
                    .child(
                        div()
                            .w_24()
                            .flex_none()
                            .child(Label::new(label).color(Color::Muted)),
                    )
                    .child(div().min_w_0().flex_1().child(Label::new(value))),
            )
        });
        let details: Vec<_> = details.collect();
        let title = format!("{}: {}", decision.name, decision.text);
        let selector = format!("hold-{}", decision.name);
        let action = match (is_replaced, is_held) {
            (true, _) => Label::new("Changed later")
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element(),
            (false, true) => Button::new(("held", index), "Held")
                .label_size(LabelSize::Small)
                .toggle_state(true)
                .tooltip(Tooltip::text("Release this decision"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.release(&decision.name, &decision.text, cx)
                }))
                .into_any_element(),
            (false, false) => Button::new(("hold", index), "Hold")
                .style(ButtonStyle::Outlined)
                .label_size(LabelSize::Small)
                .tooltip(Tooltip::text("Agents have to keep to this, or ask you"))
                .on_click(cx.listener(move |this, _, _, cx| this.hold(&decision, cx)))
                .into_any_element(),
        };
        div()
            .w_full()
            .px_3()
            .py_1()
            .child(
                v_flex()
                    .w_full()
                    .p_2()
                    .gap_1()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .bg(cx.theme().colors().surface_background)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_start()
                            .justify_between()
                            .child(div().min_w_0().child(Label::new(title)))
                            .child(
                                div()
                                    .flex_none()
                                    .debug_selector(move || selector)
                                    .child(action),
                            ),
                    )
                    .children(details),
            )
            .into_any_element()
    }
}

fn clock(time: i64) -> String {
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let time = OffsetDateTime::from_unix_timestamp(time);
    let time = time.unwrap_or(OffsetDateTime::UNIX_EPOCH).to_offset(offset);
    let (date, hour, minute) = (time.date(), time.hour(), time.minute());
    format!("{date} {hour:02}:{minute:02}")
}

impl EventEmitter<ItemEvent> for Timeline {}

impl Focusable for Timeline {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for Timeline {
    type Event = ItemEvent;

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Clock))
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "Agent Timeline".into()
    }

    fn to_item_events(event: &Self::Event, emit: &mut dyn FnMut(ItemEvent)) {
        emit(*event)
    }
}

impl Render for Timeline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        v_flex()
            .debug_selector(|| "agent-timeline".into())
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(cx.theme().colors().editor_background)
            .child(
                h_flex()
                    .flex_none()
                    .p_2()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        Label::new("Zee records the steps. The decisions are what agents said.")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        div()
                            .debug_selector(|| "only-decisions".into())
                            .flex_none()
                            .child(
                                Button::new("only-decisions", "Only Decisions")
                                    .label_size(LabelSize::Small)
                                    .toggle_state(self.only_decisions)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.only_decisions = !this.only_decisions;
                                        this.arrange(cx);
                                    })),
                            ),
                    ),
            )
            .when(!held.is_empty(), |this| {
                this.child(self.render_held(&held, cx))
            })
            .map(|this| match message {
                Some(message) => {
                    this.child(div().p_3().child(Label::new(message).color(Color::Muted)))
                }
                None => this.child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, index, _, cx| this.render_row(index, cx)),
                    )
                    .flex_1()
                    .size_full(),
                ),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_the_newest_request_is_first_and_old_decisions_are_replaced() {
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
        let entries = [
            entry(1, decision("Use steel")),
            entry(1, Event::Undo { steps: 1 }),
            entry(2, Event::Save { problem: None }),
            entry(3, decision("Use brass")),
        ];
        let places = [Arc::from(Path::new("/project"))];
        let shown = |only_decisions| {
            let rows = rows(&entries, &places, only_decisions).into_iter();
            let texts = rows.map(|row| match row {
                Row::Request { time, .. } => format!("request {time}"),
                Row::Step { place, text, .. } => format!("{text} ({place})"),
                Row::Decision {
                    decision,
                    is_replaced,
                    ..
                } => format!("{} {is_replaced}", decision.text),
            });
            texts.collect::<Vec<_>>()
        };
        assert_eq!(
            shown(false),
            [
                "request 3",
                "Use brass false",
                "request 2",
                "Saved (plate.sc, version 2)",
                "request 1",
                "Use steel true",
                "Undid 1 step (plate.sc, version 1)",
            ]
        );
        assert_eq!(
            shown(true),
            [
                "request 3",
                "Use brass false",
                "request 1",
                "Use steel true"
            ]
        );
    }
}
