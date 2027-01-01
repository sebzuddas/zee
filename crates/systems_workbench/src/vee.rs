//! The V: what each stage has, how far it is, and what may be missing.

use std::path::PathBuf;

use engineering_workbench::{MenuChoice, choice_menu};
use ui::{Tooltip, prelude::*};
use workspace::Workspace;

use crate::{
    details::small,
    system_view::{GapKind, ItemKind, Stage, Status, SystemView},
    systems_canvas::{Page, SystemsCanvas},
    words::Words,
};

/// How much further in each stage is than the one before.
const STEP: Rems = rems(3.5);
const CARD_WIDTH: Rems = rems(17.);
const WIDTH: Rems = rems(68.);
/// More files than this are counted.
const MOST_FILES: usize = 6;

/// What a stage has at one level of the system.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Progress {
    pub needs: usize,
    pub requirements: usize,
    pub parts: usize,
    pub interfaces: usize,
    /// Of the needs and requirements: how many are fulfilled at the left side, or passed
    /// at the right one.
    pub done: usize,
    pub failed: usize,
    pub out_of_date: usize,
}

impl Progress {
    pub fn new(view: &SystemView, stage: Stage, level: Option<&str>) -> Self {
        let mut progress = Self::default();
        let required = view.requirements_at(stage).into_iter();
        for item in required.filter(|it| view.is_at_level(it, level)) {
            match item.kind {
                ItemKind::Need => progress.needs += 1,
                _ => progress.requirements += 1,
            }
            if stage.is_left() {
                let is_open = view.gap_of(&item.key, GapKind::Unfulfilled);
                progress.done += usize::from(!is_open);
                continue;
            }
            match view.status(item) {
                Status::Passed => progress.done += 1,
                Status::Failed => progress.failed += 1,
                Status::OutOfDate => progress.out_of_date += 1,
                _ => {}
            }
        }
        let built = view.items.iter().filter(|it| it.stage == Some(stage));
        for item in built.filter(|it| view.is_at_level(it, level)) {
            match item.kind {
                ItemKind::Part => progress.parts += 1,
                ItemKind::Interface => progress.interfaces += 1,
                _ => {}
            }
        }
        progress
    }

    fn required(&self) -> usize {
        self.needs + self.requirements
    }

    fn contents(&self, words: Words) -> String {
        let counts = [
            (ItemKind::Need, self.needs),
            (ItemKind::Requirement, self.requirements),
            (ItemKind::Part, self.parts),
            (ItemKind::Interface, self.interfaces),
        ];
        let counts = counts.into_iter().filter(|(_, count)| *count > 0);
        let counts: Vec<_> = counts
            .map(|(kind, count)| words.count(kind, count))
            .collect();
        match counts.is_empty() {
            true => "Nothing yet".into(),
            false => counts.join(", "),
        }
    }
}

impl SystemsCanvas {
    /// Chooses the whole system or one part of it. There is nothing to choose without
    /// parts.
    pub(crate) fn render_level(&self, cx: &Context<Self>) -> Option<AnyElement> {
        const WHOLE: &str = "Whole System";
        let view = self.view.as_ref()?;
        let mut parts = view.items.iter().filter(|it| it.kind == ItemKind::Part);
        let choice = |label: SharedString, level: Option<SharedString>| -> MenuChoice {
            let is_on = self.level == level;
            let choice = Self::choice(label, cx, move |this, _, cx| {
                this.set_level(level.clone(), cx);
            });
            choice.on(is_on)
        };
        let mut choices = vec![choice(WHOLE.into(), None)];
        let first = parts.next()?;
        let parts = std::iter::once(first).chain(parts);
        choices.extend(parts.map(|it| choice(it.key.clone(), Some(it.key.clone()))));
        let level = self.level.clone().unwrap_or(WHOLE.into());
        Some(choice_menu("level", format!("Level: {level}"), choices))
    }

    pub(crate) fn set_level(&mut self, level: Option<SharedString>, cx: &mut Context<Self>) {
        self.commit(cx);
        self.level = level;
        self.refresh_rows(cx);
    }

    pub(crate) fn render_vee(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = self.view.clone() else {
            return div().into_any_element();
        };
        let line = cx.theme().colors().border;
        let rows = Stage::PAIRS
            .into_iter()
            .enumerate()
            .map(|(index, (left, right))| {
                h_flex()
                    .w_full()
                    .px(STEP * index as f32)
                    .child(self.render_stage(left, &view, cx))
                    .child(div().flex_1().min_w_4().h_px().bg(line))
                    .child(self.render_stage(right, &view, cx))
            });
        let rows: Vec<_> = rows.collect();
        let vee = v_flex()
            .w_full()
            .max_w(WIDTH)
            .gap_4()
            .children(rows)
            .child(
                h_flex()
                    .justify_center()
                    .child(self.render_implementation(&view, cx)),
            )
            .children(self.render_gaps(&view, cx));
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .p_2()
                    .gap_2()
                    .children(self.render_level(cx))
                    .child(
                        small("The left side says what to build, and the right side how it is tested.")
                            .color(Color::Muted),
                    ),
            )
            .child(
                v_flex()
                    .id("vee")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .items_center()
                    .p_4()
                    .child(vee),
            )
            .into_any_element()
    }

    fn render_stage(&self, stage: Stage, view: &SystemView, cx: &mut Context<Self>) -> AnyElement {
        let words = Words::now(cx);
        let progress = Progress::new(view, stage, self.level.as_deref());
        let required = progress.required();
        let done = match stage.is_left() {
            true => "Covered",
            false => "Passed",
        };
        let done = (required > 0).then(|| {
            let color = match progress.done == required {
                true => Color::Success,
                false => Color::Muted,
            };
            small(format!("{} of {required} {done}", progress.done)).color(color)
        });
        let count = |count: usize, name: &str, color: Color| {
            (count > 0).then(|| small(format!("{count} {name}")).color(color))
        };
        let has_document = view.document(stage).is_some_and(|it| it.exists);
        let (validation, color) = match view.validation_of(stage) {
            Some(it) if it.changes.is_empty() => ("Validated", Color::Success),
            Some(_) => ("Needs Another Look", Color::Warning),
            None if !has_document => ("No Document Yet", Color::Placeholder),
            None => ("Not Validated", Color::Muted),
        };
        let colors = cx.theme().colors();
        let hover = colors.element_hover;
        let selector = format!("stage-{stage:?}").to_lowercase();
        v_flex()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .flex_none()
            .w(CARD_WIDTH)
            .p_2()
            .gap_0p5()
            .rounded_sm()
            .border_1()
            .border_color(colors.border)
            .bg(colors.elevated_surface_background)
            .hover(|card| card.bg(hover))
            .cursor_pointer()
            .tooltip(Tooltip::text("Open This Document"))
            .on_click(cx.listener(move |this, _, _, cx| this.show_page(Page::Document(stage), cx)))
            .child(Label::new(stage.title()))
            .child(small(progress.contents(words)))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_2()
                    .children(done)
                    .children(count(progress.failed, "Failed", Color::Error))
                    .children(count(progress.out_of_date, "Out of Date", Color::Warning)),
            )
            .child(small(validation).color(color))
            .into_any_element()
    }

    fn render_implementation(&self, view: &SystemView, cx: &mut Context<Self>) -> AnyElement {
        let level = self.level.as_deref();
        let mut files: Vec<(SharedString, PathBuf, bool)> = Vec::new();
        for design in &view.evidence.designs {
            let item = view.item(&design.item);
            let is_shown = item.is_some_and(|it| view.is_at_level(it, level));
            let is_known = files.iter().any(|(file, ..)| *file == design.file);
            if is_shown && !is_known {
                files.push((design.file.clone(), design.path.clone(), design.is_missing));
            }
        }
        let summary = match files.len() {
            0 => "No designs or files are linked yet.".into(),
            1 => "1 design or file".into(),
            count => format!("{count} designs and files"),
        };
        let more = files.len().saturating_sub(MOST_FILES);
        let shown = files.into_iter().take(MOST_FILES).enumerate();
        let shown = shown.map(|(index, (file, path, is_missing))| {
            let color = if is_missing {
                Color::Error
            } else {
                Color::Accent
            };
            let button = Button::new(("design-file", index), file)
                .label_size(LabelSize::Small)
                .color(color)
                .tooltip(Tooltip::text(match is_missing {
                    true => "This File Is Gone",
                    false => "Open This File",
                }))
                .on_click(cx.listener(move |_, _, window, cx| {
                    let path = path.clone();
                    if let Some(workspace) = Workspace::for_window(window, cx) {
                        workspace
                            .update(cx, |workspace, cx| workspace.go_to_file(path, window, cx));
                    }
                }));
            div()
                .debug_selector(move || format!("design-file-{index}"))
                .child(button)
        });
        let shown: Vec<_> = shown.collect();
        let more = (more > 0).then(|| small(format!("and {more} more")).color(Color::Muted));
        let colors = cx.theme().colors();
        v_flex()
            .debug_selector(|| "implementation".into())
            .w(rems(24.))
            .p_2()
            .gap_0p5()
            .rounded_sm()
            .border_1()
            .border_color(colors.border)
            .bg(colors.elevated_surface_background)
            .child(Label::new("Implementation"))
            .child(small(summary).color(Color::Muted))
            .child(h_flex().flex_wrap().gap_1().children(shown).children(more))
            .into_any_element()
    }

    fn render_gaps(&self, view: &SystemView, cx: &mut Context<Self>) -> Option<AnyElement> {
        let words = Words::now(cx);
        let level = self.level.as_deref();
        let mut groups = Vec::new();
        for kind in GapKind::ALL {
            let gaps = view.gaps.iter().filter(|it| it.kind == kind);
            let keys = gaps.filter(|gap| {
                let item = view.item(&gap.key);
                item.is_some_and(|it| view.is_at_level(it, level))
            });
            let chips: Vec<_> = keys
                .map(|gap| self.render_chip(gap.key.clone(), "gap", cx))
                .collect();
            if !chips.is_empty() {
                groups.push(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap_2()
                        .child(
                            div()
                                .flex_none()
                                .w(rems(18.))
                                .pt_1()
                                .child(small(words.gap(kind)).color(Color::Muted)),
                        )
                        .child(h_flex().flex_1().flex_wrap().gap_1().children(chips)),
                );
            }
        }
        (!groups.is_empty()).then(|| {
            v_flex()
                .debug_selector(|| "gaps".into())
                .w_full()
                .pt_4()
                .gap_1()
                .child(Label::new("What May Be Missing"))
                .children(groups)
                .into_any_element()
        })
    }
}
