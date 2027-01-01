//! A document as blocks. One block at a time is an editor, and a slash in it opens
//! what can be inserted.

use editor::{Editor, actions::Backspace};
use engineering_workbench::MenuChoice;
use gpui::{
    FontWeight, MouseButton, MouseDownEvent, PromptLevel, Window, list, prelude::FluentBuilder as _,
};
use markdown::{Markdown, MarkdownElement, MarkdownFont, MarkdownStyle};
use serde_json::json;
use ui::{Tooltip, prelude::*};
use zed_actions::editor::{MoveDown, MoveUp};

use crate::{
    diagram::DiagramId,
    system_view::{Block, BlockKind, Conflict, Item, ItemKind, LinkKind, Stage},
    systems_canvas::{NewBlock, SystemsCanvas, Target, heading_size, written},
    words::Words,
};

/// Lines longer than this are hard to read.
const TEXT_WIDTH: Rems = rems(46.);
/// How many items a slash offers at once.
const MOST_ITEMS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DocumentRow {
    Block(usize),
    /// The new block that is being typed.
    New,
    /// The space after the last block, where a click starts a new one.
    End,
}

/// Something that a slash inserts.
#[derive(Clone, Debug)]
enum Insert {
    New(NewBlock),
    Table,
    Diagram(DiagramId),
    /// A heading over the requirements of a part or an interface.
    Part(SharedString),
    /// An item that the model has already.
    Show(SharedString),
}

#[derive(Clone)]
struct DraggedBlock {
    stage: Stage,
    index: usize,
    text: SharedString,
}

struct DragPreview(SharedString);

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(rems(24.))
            .px_2()
            .py_1()
            .elevation_2(cx)
            .child(Label::new(self.0.clone()).truncate())
    }
}

const TEXT: NewBlock = NewBlock::Text(BlockKind::Paragraph, None);

impl SystemsCanvas {
    fn blocks(&self, stage: Stage) -> &[Block] {
        let document = self.view.as_ref().and_then(|it| it.document(stage));
        document.map_or(&[], |it| &it.blocks)
    }

    pub(crate) fn document_rows(&self, stage: Stage) -> Vec<DocumentRow> {
        let count = self.blocks(stage).len();
        let mut rows: Vec<_> = (0..count).map(DocumentRow::Block).collect();
        if let Some(Target::New {
            stage: typed,
            index,
            ..
        }) = self.editing.as_ref().map(|it| &it.target)
            && *typed == stage
        {
            rows.insert((*index).min(count), DocumentRow::New);
        }
        rows.push(DocumentRow::End);
        rows
    }

    pub(crate) fn render_document(&mut self, stage: Stage, cx: &mut Context<Self>) -> AnyElement {
        let document = self.view.as_ref().and_then(|it| it.document(stage));
        let is_new = !document.is_some_and(|it| it.exists) && self.editing.is_none();
        if is_new {
            return self.render_missing_document(stage, cx);
        }
        let rows = list(
            self.rows.clone(),
            cx.processor(move |this, index: usize, window, cx| {
                let row = this.document_rows(stage).get(index).copied();
                let content = match row {
                    Some(DocumentRow::Block(index)) => this.render_block(stage, index, window, cx),
                    Some(DocumentRow::New) => this.render_typed_block(stage, cx),
                    Some(DocumentRow::End) => this.render_end(stage, cx),
                    None => div().into_any_element(),
                };
                h_flex()
                    .w_full()
                    .justify_center()
                    .px_4()
                    // The list does not count its own padding when it scrolls to a row.
                    .when(index == 0, |row| row.pt_6())
                    .child(div().w_full().max_w(TEXT_WIDTH).child(content))
                    .into_any_element()
            }),
        );
        v_flex()
            .size_full()
            .children(self.render_validation(stage, cx))
            .child(rows.flex_1().w_full())
            .into_any_element()
    }

    fn render_missing_document(&self, stage: Stage, cx: &mut Context<Self>) -> AnyElement {
        let words = Words::now(cx);
        let about: String = match stage {
            Stage::ConceptOfOperations => {
                "Who uses the system, for what, where, and under which limits. Its needs are where \
                 requirements come from."
                    .into()
            }
            Stage::SystemRequirements => {
                "What the system shall do and be, so that somebody can test it.".into()
            }
            Stage::SystemArchitecture => words.about_architecture(),
            Stage::DetailedDesign => words.about_design(),
            Stage::ComponentTests => words.about_component_tests(),
            Stage::Integration => words.about_integration(),
            Stage::SystemVerification => {
                "How somebody shows that the whole system does what its requirements say.".into()
            }
            Stage::Validation => {
                "How the people who use the system find out that it does what they need.".into()
            }
        };
        let items = self.view.iter().flat_map(|it| &it.items);
        let waiting = items.filter(|it| it.stage == Some(stage) && it.kind.is_documented());
        let waiting: Vec<_> = waiting.map(|it| it.key.to_string()).collect();
        let waiting = (!waiting.is_empty()).then(|| {
            Label::new(format!("It will include {}.", waiting.join(", "))).size(LabelSize::Small)
        });
        let start = Button::new("start-template", "Start from Template")
            .style(ButtonStyle::Filled)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.change("create_document", json!({ "stage": stage }), cx)
                    .detach();
            }));
        let empty =
            Button::new("start-empty", "Start Empty")
                .style(ButtonStyle::Outlined)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_block(stage, 0, TEXT, window, cx)
                }));
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .p_4()
            .child(Headline::new(stage.title()).size(HeadlineSize::Small))
            .child(
                div()
                    .max_w(rems(30.))
                    .text_center()
                    .child(Label::new(about).color(Color::Muted)),
            )
            .children(waiting)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "start-template".into())
                            .child(start),
                    )
                    .child(div().debug_selector(|| "start-empty".into()).child(empty)),
            )
            .child(
                Label::new("The template follows NASA's Systems Engineering Handbook, shortened.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element()
    }

    /// Where a block goes once the text that is being typed has been taken over, which
    /// can add or remove blocks before it.
    fn index_after_commit(&self, stage: Stage, index: usize, cx: &App) -> usize {
        let Some(editing) = &self.editing else {
            return index;
        };
        let text = editing.editor.read(cx).text(cx);
        let text = text.trim();
        if self.typed_stage() != Some(stage) || self.command_for(&editing.target, text).is_none() {
            return index;
        }
        match &editing.target {
            Target::New {
                index: at, block, ..
            } if *at <= index => match block {
                NewBlock::Text(kind, _) => index + count_blocks(*kind, text),
                NewBlock::Item(_) => index + 1,
            },
            Target::Block { index: at, was, .. } if *at < index => {
                (index + count_blocks(was.kind, text)).saturating_sub(1)
            }
            _ => index,
        }
    }

    pub(crate) fn start_block(
        &mut self,
        stage: Stage,
        index: usize,
        block: NewBlock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = Target::New {
            stage,
            index,
            block,
        };
        let text = match block {
            NewBlock::Text(BlockKind::List, _) => "- ",
            _ => "",
        };
        self.edit(target, text, window, cx);
    }

    fn render_end(&self, stage: Stage, cx: &mut Context<Self>) -> AnyElement {
        let count = self.blocks(stage).len();
        div()
            .id("end")
            .debug_selector(|| "document-end".into())
            .w_full()
            .h(rems(10.))
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    // Blocks that were just added may not be in the view yet.
                    let end = match this.editing.as_ref().map(|it| &it.target) {
                        Some(Target::New { index, .. }) => count.max(*index),
                        _ => count,
                    };
                    let index = this.index_after_commit(stage, end, cx);
                    this.start_block(stage, index, TEXT, window, cx)
                }),
            )
            .drag_over::<DraggedBlock>(|end, _, _, cx| {
                end.border_t_2()
                    .border_color(cx.theme().colors().border_focused)
            })
            .on_drop(
                cx.listener(move |this, dragged: &DraggedBlock, window, cx| {
                    this.drop_block(dragged, count, window, cx)
                }),
            )
            .when(self.editing.is_none(), |end| {
                let add = Icon::new(IconName::Plus)
                    .size(IconSize::Small)
                    .color(Color::Muted);
                end.child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_none().w_10().child(add))
                        .child(
                            Label::new("Write, or type / to insert")
                                .color(Color::Placeholder)
                                .size(LabelSize::Small),
                        ),
                )
            })
            .into_any_element()
    }

    fn drop_block(
        &mut self,
        dragged: &DraggedBlock,
        before: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let DraggedBlock { stage, index, .. } = *dragged;
        // The block leaves its place first, so the others after it move up.
        let to = if index < before { before - 1 } else { before };
        if to == index {
            return;
        }
        let mut arguments = json!({ "stage": stage, "from": index, "to": to });
        let moved = self.change("move_block", arguments.clone(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(reply) = moved.await else {
                return Ok(());
            };
            // The section of a part says what its requirements are about.
            let Some(asks) = reply["asks"].as_str() else {
                return Ok(());
            };
            let answers = ["Move", "Cancel"];
            let answer =
                cx.update(|window, cx| window.prompt(PromptLevel::Info, asks, None, &answers, cx))?;
            if answer.await == Ok(0) {
                arguments["with_about"] = true.into();
                this.update(cx, |this, cx| {
                    this.change("move_block", arguments, cx).detach();
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn render_typed_block(&self, stage: Stage, cx: &mut Context<Self>) -> AnyElement {
        let kind = match self.editing.as_ref().map(|it| &it.target) {
            Some(Target::New {
                block: NewBlock::Item(kind),
                ..
            }) => Some(Words::now(cx).kind(*kind)),
            _ => None,
        };
        let label = kind.map(|it| Label::new(it).size(LabelSize::Small).color(Color::Accent));
        v_flex()
            .w_full()
            .py_1()
            // Below the text of the other blocks, which have buttons before it.
            .pl_12()
            .children(label)
            .child(self.render_editor(cx))
            .children(self.render_inserts(stage, cx))
            .into_any_element()
    }

    fn render_block(
        &mut self,
        stage: Stage,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(block) = self.blocks(stage).get(index).cloned() else {
            return div().into_any_element();
        };
        let is_edited = matches!(
            self.editing.as_ref().map(|it| &it.target),
            Some(Target::Block { stage: edited, index: at, .. }) if *edited == stage && *at == index
        );
        let content = match (&block.item, block.kind) {
            (Some(key), _) => self.render_item_block(stage, index, key.clone(), is_edited, cx),
            _ if is_edited => v_flex()
                .when(block.kind == BlockKind::Heading, |it| it.pt_2())
                .child(self.render_editor(cx))
                .children(self.render_inserts(stage, cx))
                .into_any_element(),
            (None, BlockKind::Heading) => div()
                .pt_2()
                .text_size(heading_size(block.level))
                .font_weight(FontWeight::SEMIBOLD)
                .child(block.text.clone())
                .children(block.part.as_ref().map(|part| {
                    Label::new(Words::now(cx).about_below(part))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                }))
                .into_any_element(),
            (None, BlockKind::Table) => self.render_stage_table(stage, cx),
            (None, BlockKind::Diagram) => self.render_diagram_block(index, &block.text, cx),
            _ => self.render_text(&block.text, window, cx),
        };
        let is_heading = block.kind == BlockKind::Heading;
        let can_type = !is_edited && !matches!(block.kind, BlockKind::Table | BlockKind::Diagram);
        let group = SharedString::from(format!("block-{index}"));
        let dragged = DraggedBlock {
            stage,
            index,
            text: match block.kind {
                BlockKind::Diagram => DiagramId::read(&block.text).title(Words::now(cx)).into(),
                _ => block.text.clone(),
            },
        };
        let add = div()
            .id(("add", index))
            .debug_selector(move || format!("add-{index}"))
            .flex_none()
            .w_5()
            .pt_1()
            .rounded_sm()
            .visible_on_hover(group.clone())
            .cursor_pointer()
            .hover(|it| it.bg(cx.theme().colors().element_hover))
            .tooltip(Tooltip::text("Add a Block Below (Option-Click for Above)"))
            // As with the text of a block, a click could miss after the rows moved.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let place = if event.modifiers.alt {
                        index
                    } else {
                        index + 1
                    };
                    let place = this.index_after_commit(stage, place, cx);
                    this.start_block(stage, place, TEXT, window, cx)
                }),
            )
            .child(
                Icon::new(IconName::Plus)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            );
        let handle = div()
            .id(("handle", index))
            .debug_selector(move || format!("handle-{index}"))
            .flex_none()
            .w_5()
            .pt_1()
            .visible_on_hover(group.clone())
            .cursor_grab()
            .on_drag(dragged, |dragged, _, _, cx| {
                let text = dragged.text.clone();
                cx.new(|_| DragPreview(text))
            })
            .tooltip(Tooltip::text("Drag to Move"))
            .child(
                Icon::new(IconName::Menu)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            );
        let menu_block = block.clone();
        h_flex()
            .id(("block", index))
            .debug_selector(move || format!("block-{index}"))
            .group(group)
            .w_full()
            .items_start()
            .gap_2()
            .py_1()
            .border_t_2()
            .border_color(gpui::transparent_black())
            .drag_over::<DraggedBlock>(|row, _, _, cx| {
                row.border_color(cx.theme().colors().border_focused)
            })
            .on_drop(
                cx.listener(move |this, dragged: &DraggedBlock, window, cx| {
                    this.drop_block(dragged, index, window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.select(menu_block.item.clone(), cx);
                    let groups = this.block_choices(stage, index, &menu_block, cx);
                    this.open_menu(groups, event.position, window, cx);
                }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .items_start()
                    // A heading has space above it.
                    .when(is_heading, |it| it.pt_3())
                    .child(add)
                    .child(handle),
            )
            .child(
                div()
                    .id(("text", index))
                    .flex_1()
                    .min_w_0()
                    .when(can_type, |text| {
                        // Taking over other text can move the rows before the button is up
                        // again, so a click would miss.
                        text.cursor_text().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.edit_block(stage, index, block.clone(), window, cx)
                            }),
                        )
                    })
                    .child(content),
            )
            .into_any_element()
    }

    fn edit_block(
        &mut self,
        stage: Stage,
        index: usize,
        block: Block,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(block.item.clone(), cx);
        let text = block.text.clone();
        let target = Target::Block {
            stage,
            index,
            was: block,
        };
        self.edit(target, &text, window, cx);
    }

    fn render_text(
        &mut self,
        text: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The questions of a template.
        let hint = text.strip_prefix('*').and_then(|it| it.strip_suffix('*'));
        if let Some(hint) = hint.filter(|it| !it.contains('*')) {
            return Label::new(hint.to_owned())
                .italic()
                .color(Color::Placeholder)
                .into_any_element();
        }
        let markdown = self.texts.entry(text.clone()).or_insert_with(|| {
            let source = text.clone();
            cx.new(|cx| Markdown::new(source, None, None, cx))
        });
        let style = MarkdownStyle::themed(MarkdownFont::Agent, window, cx);
        MarkdownElement::new(markdown.clone(), style).into_any_element()
    }

    fn render_item_block(
        &mut self,
        stage: Stage,
        index: usize,
        key: SharedString,
        is_edited: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(view) = self.view.clone() else {
            return div().into_any_element();
        };
        let mut conflicts = view.conflicts.iter();
        let conflict = conflicts.find(|it| it.stage == stage && it.index == index);
        if let Some(conflict) = conflict {
            return self.render_conflict(key, conflict, cx);
        }
        let Some(item) = view.item(&key) else {
            return div().into_any_element();
        };
        let colors = cx.theme().colors();
        let is_selected = self.selected.as_ref() == Some(&key);
        let border = match is_selected {
            true => colors.border_selected,
            false => colors.border,
        };
        let statement = match (is_edited, item.statement.is_empty()) {
            (true, _) => self.render_editor(cx),
            (false, true) => Label::new("No description")
                .color(Color::Placeholder)
                .into_any_element(),
            (false, false) => Label::new(item.statement.clone()).into_any_element(),
        };
        let links = self.links_in_words(item, Words::now(cx));
        v_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_0p5()
            .rounded_sm()
            .border_1()
            .border_color(border)
            .bg(cx.theme().colors().elevated_surface_background)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Label::new(key.clone())
                            .size(LabelSize::Small)
                            .color(Color::Accent),
                    )
                    .children(item.title.clone().filter(|it| *it != key).map(|title| {
                        Label::new(title)
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD)
                    })),
            )
            .child(statement)
            .children((!links.is_empty()).then(|| {
                Label::new(links)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
            }))
            .into_any_element()
    }

    fn links_in_words(&self, item: &Item, words: Words) -> String {
        let Some(view) = &self.view else {
            return String::new();
        };
        let key = &item.key;
        let named = |label: &str, keys: Vec<SharedString>| {
            (!keys.is_empty()).then(|| format!("{label} {}", keys.join(", ")))
        };
        let check = view.check_of(key).and_then(|it| it.method);
        let about = item.about.as_ref().map(|it| format!("About {it}"));
        let parts = match item.kind {
            ItemKind::Part => vec![named(words.fulfils(), view.targets(LinkKind::Satisfy, key))],
            _ => vec![
                about,
                named(words.comes_from(), view.sources(LinkKind::Derive, key)),
                named(words.leads_to(), view.targets(LinkKind::Derive, key)),
                named(&words.fulfilled_by(), view.sources(LinkKind::Satisfy, key)),
                check.map(|it| format!("{} {}", words.checked_by(), it.title().to_lowercase())),
            ],
        };
        let parts: Vec<_> = parts.into_iter().flatten().collect();
        parts.join("  ·  ")
    }

    /// Both versions of a statement that something else changed, to choose one.
    fn render_conflict(
        &self,
        key: SharedString,
        conflict: &Conflict,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Conflict {
            stage,
            index,
            model,
        } = conflict.clone();
        let document = self.blocks(stage).get(index).map(|it| it.text.clone());
        let title = match model {
            Some(_) => format!("{key} was changed outside of Zee"),
            None => format!("{key} is not in the system any more"),
        };
        let choose = |id: &'static str, label: &'static str, take_document: bool| {
            let button = Button::new((id, index), label)
                .style(ButtonStyle::Outlined)
                .label_size(LabelSize::Small)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let arguments = json!({
                        "stage": stage, "index": index, "take_document": take_document,
                    });
                    this.change("resolve_copy", arguments, cx).detach();
                }));
            div().debug_selector(move || id.into()).child(button)
        };
        let version = |name: &'static str, text: SharedString| {
            v_flex()
                .child(Label::new(name).size(LabelSize::XSmall).color(Color::Muted))
                .child(Label::new(text))
        };
        let has_model = model.is_some();
        v_flex()
            .w_full()
            .p_2()
            .gap_1()
            .rounded_sm()
            .border_1()
            .border_color(cx.theme().status().warning_border)
            .child(Label::new(title).color(Color::Warning))
            .child(version("In this document", document.unwrap_or_default()))
            .children(model.map(|it| version("In the system", it)))
            .child(
                h_flex()
                    .gap_2()
                    .when(has_model, |buttons| {
                        buttons.child(choose("use-document", "Use the Document's", true))
                    })
                    .child(match has_model {
                        true => choose("use-model", "Keep the System's", false),
                        false => choose("use-model", "Remove from Document", false),
                    }),
            )
            .into_any_element()
    }

    /// What a right click on a block offers.
    fn block_choices(
        &self,
        stage: Stage,
        index: usize,
        block: &Block,
        cx: &Context<Self>,
    ) -> Vec<Vec<MenuChoice>> {
        let add = |label: &'static str, index: usize| {
            Self::choice(label, cx, move |this, window, cx| {
                this.start_block(stage, index, TEXT, window, cx)
            })
        };
        let mut groups = vec![vec![add("Add Above", index), add("Add Below", index + 1)]];
        let place = json!({ "stage": stage, "index": index, "was": block.text });
        if let Some(key) = &block.item {
            groups.push(self.item_choices(key, cx));
        } else if !matches!(block.kind, BlockKind::Table | BlockKind::Diagram) {
            let plain = plain(block);
            let mut kinds = Vec::new();
            for (label, kind, level) in TEXT_KINDS {
                if (kind, level) == (block.kind, block.level) {
                    continue;
                }
                let mut arguments = place.clone();
                arguments["kind"] = json!(kind);
                arguments["level"] = json!(level);
                arguments["text"] = written(kind, &plain).into();
                let label = format!("Turn into {label}");
                kinds.push(Self::change_choice(label, "set_block", arguments, cx));
            }
            let words = Words::now(cx);
            for kind in item_kinds(stage).filter(|it| !it.is_named()) {
                let mut arguments = place.clone();
                arguments["kind"] = json!(kind);
                let label = format!("Turn into {}", words.kind(kind));
                kinds.push(Self::change_choice(label, "turn_into_item", arguments, cx));
            }
            groups.push(kinds);
        }
        let label = match block.item {
            Some(_) => "Remove from Document",
            None => "Remove",
        };
        groups.push(vec![Self::change_choice(label, "remove_block", place, cx)]);
        groups
    }

    /// What the text after a slash can insert, while a person types it.
    fn inserts(&self, stage: Stage, cx: &App) -> Vec<(SharedString, Insert)> {
        let Some(editing) = &self.editing else {
            return Vec::new();
        };
        let is_text = match &editing.target {
            Target::New { block, .. } => *block == TEXT,
            Target::Block { was, .. } => was.kind == BlockKind::Paragraph,
            Target::Field { .. } => false,
        };
        let text = editing.editor.read(cx).text(cx);
        let Some(query) = text.strip_prefix('/').filter(|_| is_text) else {
            return Vec::new();
        };
        if query.contains('\n') {
            return Vec::new();
        }
        let query = query.trim().to_lowercase();
        let words = Words::now(cx);
        let items =
            item_kinds(stage).map(|it| (words.kind(it).into(), Insert::New(NewBlock::Item(it))));
        let mut inserts: Vec<(SharedString, Insert)> = items.collect();
        let table = match stage.is_left() {
            true => "Table of Requirements",
            false => "Table of Tests",
        };
        inserts.push((table.into(), Insert::Table));
        for id in [DiagramId::TRACE, DiagramId::structure(None)] {
            let label = words.diagram_entry(id.kind);
            inserts.push((label.into(), Insert::Diagram(id)));
        }
        inserts.extend(
            TEXT_KINDS.map(|(label, kind, level)| {
                (label.into(), Insert::New(NewBlock::Text(kind, level)))
            }),
        );
        inserts.retain(|(label, insert)| {
            let others = match insert {
                Insert::New(NewBlock::Item(kind)) => Words::aliases(*kind),
                Insert::Diagram(id) => Words::diagram_aliases(id.kind),
                _ => String::new(),
            };
            label.to_lowercase().contains(&query) || others.contains(&query)
        });
        if let Some(view) = self.view.as_ref().filter(|_| !query.is_empty()) {
            let parts = view.items.iter().filter(|part| {
                let mut others = view.items.iter();
                others.any(|it| it.parent.as_ref() == Some(&part.key))
            });
            let insides = parts.map(|part| {
                let id = DiagramId::structure(Some(part.key.clone()));
                (id.title(words).into(), Insert::Diagram(id))
            });
            let is_wanted =
                |(label, _): &(SharedString, Insert)| label.to_lowercase().contains(&query);
            inserts.extend(insides.filter(is_wanted).take(MOST_ITEMS));
            let blocks = self.blocks(stage);
            let has_heading =
                |key: &SharedString| blocks.iter().any(|it| it.part.as_ref() == Some(key));
            let built = view.items.iter().filter(|it| {
                // Needs are about the whole system.
                stage != Stage::ConceptOfOperations && it.kind.is_built() && !has_heading(&it.key)
            });
            let headings = built.map(|it| {
                let label = format!("Heading for {}", it.key);
                (label.into(), Insert::Part(it.key.clone()))
            });
            inserts.extend(headings.filter(is_wanted).take(MOST_ITEMS));
        }
        let known = self.view.iter().flat_map(|it| &it.items);
        let known = known.filter(|it| it.kind.is_documented());
        let known = known.filter_map(|it| {
            let label = format!("Show {}: {}", it.key, it.statement);
            let is_wanted = !query.is_empty() && label.to_lowercase().contains(&query);
            is_wanted.then(|| (label.into(), Insert::Show(it.key.clone())))
        });
        inserts.extend(known.take(MOST_ITEMS));
        inserts
    }

    fn render_inserts(&self, stage: Stage, cx: &mut Context<Self>) -> Option<AnyElement> {
        let inserts = self.inserts(stage, cx);
        let chosen = self.editing.as_ref()?.choice;
        if inserts.is_empty() {
            return None;
        }
        let colors = cx.theme().colors();
        let (selected, hover) = (colors.element_selected, colors.element_hover);
        let rows = inserts
            .into_iter()
            .enumerate()
            .map(|(index, (label, insert))| {
                div()
                    .id(("insert", index))
                    .debug_selector(move || format!("insert-{index}"))
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .when(index == chosen, |row| row.bg(selected))
                    .hover(|row| row.bg(hover))
                    // With the button up, the editor has lost the focus and its text.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            this.insert(insert.clone(), window, cx);
                        }),
                    )
                    .child(Label::new(label).size(LabelSize::Small).truncate())
            });
        let menu = v_flex()
            .debug_selector(|| "inserts".into())
            .mt_1()
            .w(rems(22.))
            .p_1()
            .elevation_2(cx)
            .children(rows);
        Some(menu.into_any_element())
    }

    fn insert(&mut self, insert: Insert, window: &mut Window, cx: &mut Context<Self>) {
        let (stage, index) = match self.editing.as_ref().map(|it| &it.target) {
            Some(Target::New { stage, index, .. }) => (*stage, *index),
            Some(Target::Block { stage, index, .. }) => (*stage, *index + 1),
            _ => return,
        };
        self.stop_editing(cx);
        let mut arguments = json!({ "stage": stage, "index": index });
        match insert {
            Insert::New(block) => return self.start_block(stage, index, block, window, cx),
            Insert::Table => arguments["kind"] = json!(BlockKind::Table),
            Insert::Diagram(id) => {
                arguments["kind"] = json!(BlockKind::Diagram);
                arguments["text"] = id.written().into();
            }
            Insert::Part(part) => {
                arguments["kind"] = json!(BlockKind::Heading);
                arguments["level"] = json!(2);
                arguments["part"] = json!(part);
            }
            Insert::Show(key) => {
                arguments["kind"] = json!(BlockKind::Item);
                arguments["item"] = json!(key);
            }
        }
        self.change("add_block", arguments, cx).detach();
        window.focus(&self.focus_handle, cx);
    }

    /// The row of the block that is being typed.
    pub(crate) fn typed_row(&self, stage: Stage) -> Option<usize> {
        let typed = match &self.editing.as_ref()?.target {
            Target::New { .. } => DocumentRow::New,
            Target::Block { index, .. } => DocumentRow::Block(*index),
            Target::Field { .. } => return None,
        };
        let rows = self.document_rows(stage);
        rows.iter().position(|it| *it == typed)
    }

    pub(crate) fn typed_stage(&self) -> Option<Stage> {
        match &self.editing.as_ref()?.target {
            Target::New { stage, .. } | Target::Block { stage, .. } => Some(*stage),
            Target::Field { .. } => None,
        }
    }

    fn move_choice(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self
            .typed_stage()
            .map_or(0, |stage| self.inserts(stage, cx).len());
        if count == 0 {
            return;
        }
        if let Some(editing) = &mut self.editing {
            editing.choice = (editing.choice + count).wrapping_add_signed(by) % count;
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(crate) fn choose_above(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_choice(-1, cx);
    }

    pub(crate) fn choose_below(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_choice(1, cx);
    }

    /// Backspace in a new block without text takes it away.
    pub(crate) fn remove_empty(
        &mut self,
        _: &Backspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_empty = self.editing.as_ref().is_some_and(|it| {
            matches!(it.target, Target::New { .. }) && it.editor.read(cx).text(cx).is_empty()
        });
        if is_empty {
            cx.stop_propagation();
            self.stop_editing(cx);
            window.focus(&self.focus_handle, cx);
        }
    }

    pub(crate) fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        let is_field = matches!(
            self.editing.as_ref().map(|it| &it.target),
            Some(Target::Field { .. })
        );
        if is_field {
            self.stop_editing(cx);
        } else {
            // A longer text would be lost too easily.
            self.commit(cx);
        }
        window.focus(&self.focus_handle, cx);
    }

    /// Enter ends a block and starts the next one, as in other block editors.
    pub(crate) fn confirm(
        &mut self,
        _: &menu::Confirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = &self.editing else {
            return;
        };
        let (editor, choice) = (editing.editor.clone(), editing.choice);
        let text = editor.read(cx).text(cx);
        let (stage, index, kind) = match &editing.target {
            Target::Field { .. } => {
                self.commit(cx);
                return window.focus(&self.focus_handle, cx);
            }
            Target::New {
                stage,
                index,
                block,
            } => match block {
                NewBlock::Text(kind, _) => (*stage, *index, *kind),
                NewBlock::Item(_) => (*stage, *index, BlockKind::Item),
            },
            Target::Block { stage, index, was } => (*stage, *index, was.kind),
        };
        let inserts = self.inserts(stage, cx);
        if let Some((_, insert)) = inserts.into_iter().nth(choice) {
            return self.insert(insert, window, cx);
        }
        let add_line = |line: &str, window: &mut Window, cx: &mut Context<Self>| {
            editor.update(cx, |editor: &mut Editor, cx| {
                editor.insert(line, window, cx)
            });
        };
        match kind {
            BlockKind::Code => return add_line("\n", window, cx),
            BlockKind::List => {
                let last = text.lines().last().unwrap_or_default().trim();
                if !["-", "*", "+", ""].contains(&last) {
                    return add_line("\n- ", window, cx);
                }
                let rest = text.trim_end().trim_end_matches(['-', '*', '+']);
                let rest = rest.trim_end().to_owned();
                editor.update(cx, |editor, cx| editor.set_text(rest, window, cx));
            }
            _ => {}
        }
        if text.trim().is_empty() {
            self.commit(cx);
            return window.focus(&self.focus_handle, cx);
        }
        let next = index + count_blocks(kind, &text);
        self.start_block(stage, next, TEXT, window, cx);
    }
}

/// How many blocks a typed text becomes.
fn count_blocks(kind: BlockKind, text: &str) -> usize {
    match kind {
        // An empty line in a text makes two blocks of it.
        BlockKind::Paragraph => text
            .split("\n\n")
            .filter(|it| !it.trim().is_empty())
            .count(),
        _ => 1,
    }
}

const TEXT_KINDS: [(&str, BlockKind, Option<usize>); 6] = [
    ("Text", BlockKind::Paragraph, None),
    ("Heading 1", BlockKind::Heading, Some(1)),
    ("Heading 2", BlockKind::Heading, Some(2)),
    ("Heading 3", BlockKind::Heading, Some(3)),
    ("List", BlockKind::List, None),
    ("Code", BlockKind::Code, None),
];

/// What belongs in the document of a stage, with the usual kind first.
fn item_kinds(stage: Stage) -> impl Iterator<Item = ItemKind> {
    let kinds: &[ItemKind] = match stage {
        Stage::ConceptOfOperations => &[ItemKind::Need],
        Stage::SystemRequirements => &[ItemKind::Requirement],
        Stage::SystemArchitecture | Stage::DetailedDesign => {
            &[ItemKind::Part, ItemKind::Requirement]
        }
        // What they test belongs to the left side.
        Stage::ComponentTests
        | Stage::Integration
        | Stage::SystemVerification
        | Stage::Validation => &[],
    };
    kinds.iter().copied()
}

/// The text of a block without the signs of its kind.
fn plain(block: &Block) -> String {
    match block.kind {
        BlockKind::List => {
            let lines = block.text.lines().map(|line| {
                let line = line.trim_start();
                let signs = ["- ", "* ", "+ "];
                let text = signs.iter().find_map(|it| line.strip_prefix(it));
                text.unwrap_or(line)
            });
            lines.collect::<Vec<_>>().join("\n")
        }
        BlockKind::Code => {
            let lines = block.text.lines();
            let lines = lines.filter(|it| !it.trim_start().starts_with("```"));
            lines.collect::<Vec<_>>().join("\n")
        }
        _ => block.text.to_string(),
    }
}
