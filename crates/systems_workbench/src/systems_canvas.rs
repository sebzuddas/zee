//! The canvas of a system: which view is shown, what is selected, and the one text
//! that is being typed.

use std::sync::Arc;

use anyhow::{Context as _, Result};
use collections::HashMap;
use editor::{Editor, EditorEvent};
use engineering_engine::{DesignDocument, Problem};
use engineering_workbench::{
    Design, DesignEvent, Discipline, MenuChoice, PlacedMenu, SelectedItem, Tool, ToolButton,
    WorkbenchCanvas, add_task, add_to_agent, choose_file,
};
use fs::Fs;
use gpui::{
    Entity, FocusHandle, Focusable as _, FontWeight, ListAlignment, ListOffset, ListState,
    MouseButton, Point, Subscription, Task, TextStyleRefinement, Window,
    prelude::FluentBuilder as _,
};
use language::language_settings::SoftWrap;
use markdown::Markdown;
use serde_json::{Value, json};
use settings::{SettingsStore, update_settings_file};
use ui::prelude::*;

use crate::{
    DISCIPLINE, DeleteItem, ExportTable, ImportMarkdown,
    diagram::{DiagramId, DiagramKind, DiagramState},
    system_view::{Block, BlockKind, ItemKind, Stage, SystemView},
    words::Words,
};

/// How far around the visible rows others are kept ready.
const OVERDRAW: Pixels = px(600.);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Page {
    /// All stages at once.
    Vee,
    Document(Stage),
    Table,
    Diagram(DiagramId),
}

/// What a new block will be.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NewBlock {
    Text(BlockKind, Option<usize>),
    Item(ItemKind),
}

/// A value of an item that a person can type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Field {
    Title,
    Statement,
    Criterion,
    /// Limits of the number that is read from a linked design.
    AtLeast(usize),
    AtMost(usize),
}

/// Several places show the same values, and only one of them is edited.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Place {
    Table,
    Panel,
    Diagram,
}

/// What the typed text is for.
#[derive(Clone, Debug)]
pub(crate) enum Target {
    Block {
        stage: Stage,
        index: usize,
        was: Block,
    },
    New {
        stage: Stage,
        index: usize,
        block: NewBlock,
    },
    Field {
        key: SharedString,
        field: Field,
        place: Place,
    },
}

pub(crate) struct Editing {
    pub target: Target,
    pub editor: Entity<Editor>,
    /// The chosen line of the menu that a slash opens.
    pub choice: usize,
    _events: Subscription,
}

pub struct SystemsCanvas {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) design: Entity<Design>,
    pub(crate) view: Option<Arc<SystemView>>,
    pub(crate) page: Page,
    pub(crate) selected: Option<SharedString>,
    /// The part that the V and the table are about, or nothing for the whole system.
    pub(crate) level: Option<SharedString>,
    pub(crate) editing: Option<Editing>,
    /// Text to open for typing with the next frame: one that was refused, so that it is
    /// not lost, or one of an item that is not in the view yet.
    waiting: Option<(Target, String)>,
    /// The item whose deletion waits for a second click.
    pub(crate) deleting: Option<SharedString>,
    pub(crate) filter: Option<Entity<Editor>>,
    pub(crate) rows: ListState,
    pub(crate) diagram: DiagramState,
    pub(crate) texts: HashMap<SharedString, Entity<Markdown>>,
    pub(crate) menu: Option<PlacedMenu>,
    /// An item to scroll to when the rows are known.
    revealed: Option<SharedString>,
    pub(crate) checking: Option<Task<()>>,
    words: Words,
    _events: Vec<Subscription>,
}

impl SystemsCanvas {
    /// Sends a change. Gives nothing if it was refused.
    pub(crate) fn change(
        &self,
        command: &str,
        arguments: Value,
        cx: &mut Context<Self>,
    ) -> Task<Option<Value>> {
        let design = self.design.clone();
        design.update(cx, |design, cx| design.change(command, arguments, cx))
    }

    /// Keeps a subscription for as long as the canvas is there.
    pub(crate) fn keep(&mut self, events: Subscription) {
        self._events.push(events);
    }

    pub(crate) fn show_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.commit(cx);
        if self.page != page {
            self.page = page;
            self.diagram.fit();
            self.rows.reset(self.row_count(cx));
        }
        cx.notify();
    }

    pub(crate) fn select(&mut self, key: Option<SharedString>, cx: &mut Context<Self>) {
        if self.selected != key {
            self.selected = key;
            self.deleting = None;
            cx.notify();
        }
    }

    /// Selects an item and shows it, in the view that is open if that has it.
    pub(crate) fn reveal(&mut self, key: SharedString, cx: &mut Context<Self>) {
        self.select(Some(key.clone()), cx);
        self.revealed = Some(key);
        self.scroll_to_revealed(cx);
    }

    fn scroll_to_revealed(&mut self, cx: &mut Context<Self>) {
        let (Some(key), Some(view)) = (&self.revealed, self.view.clone()) else {
            return;
        };
        let Some(item) = view.item(key) else {
            return;
        };
        if !view.is_at_level(item, self.level.as_deref()) {
            self.level = None;
        }
        let place = |stage: Stage| {
            let document = view.document(stage)?;
            let mut blocks = document.blocks.iter();
            blocks.position(|it| it.item.as_ref() == Some(key))
        };
        let shown = match &self.page {
            Page::Document(stage) => place(*stage).map(|index| (self.page.clone(), index)),
            Page::Vee | Page::Table => None,
            Page::Diagram(id) => {
                let (id, key) = (id.clone(), key.clone());
                if !self.reveal_box(&id, &key) {
                    self.show_page(Page::Diagram(DiagramId::showing(item, &view)), cx);
                }
                self.revealed = None;
                return;
            }
        };
        let shown = shown.or_else(|| {
            let rows = self.table_rows(cx);
            let row = rows.iter().position(|it| it.key == *key)?;
            Some((Page::Table, row))
        });
        let shown = shown.or_else(|| {
            let mut stages = Stage::ALL.into_iter();
            stages.find_map(|stage| Some((Page::Document(stage), place(stage)?)))
        });
        if let Some((page, index)) = shown {
            self.show_page(page, cx);
            self.rows.scroll_to_reveal_item(index);
        } else if self.page == Page::Vee {
            self.show_page(Page::Diagram(DiagramId::showing(item, &view)), cx);
        }
        self.revealed = None;
    }

    fn row_count(&self, cx: &App) -> usize {
        match &self.page {
            Page::Document(stage) => self.document_rows(*stage).len(),
            Page::Table => self.table_rows(cx).len(),
            Page::Vee | Page::Diagram(_) => 0,
        }
    }

    /// Tells the list that its rows are others, and leaves it where it is.
    pub(crate) fn refresh_rows(&mut self, cx: &mut Context<Self>) {
        let top = self.rows.logical_scroll_top();
        let count = self.row_count(cx);
        self.rows.splice(0..self.rows.item_count(), count);
        self.rows.scroll_to(ListOffset {
            item_ix: top.item_ix.min(count),
            offset_in_item: top.offset_in_item,
        });
        cx.notify();
    }

    /// Opens an editor for a text. What was typed before is taken over first.
    pub(crate) fn edit(
        &mut self,
        target: Target,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit(cx);
        let part_name = Words::now(cx).part_name();
        let (placeholder, style) = match &target {
            Target::New { block, .. } => match block {
                NewBlock::Text(BlockKind::Paragraph, _) => ("Write, or type / to insert", None),
                NewBlock::Text(BlockKind::Heading, level) => ("Heading", Some(*level)),
                NewBlock::Text(BlockKind::List, _) => ("List", None),
                NewBlock::Text(..) => ("Text", None),
                NewBlock::Item(ItemKind::Need) => ("What does somebody need?", None),
                NewBlock::Item(ItemKind::Part) => (part_name.as_str(), None),
                NewBlock::Item(_) => ("What shall the system do or be?", None),
            },
            Target::Block { was, .. } if was.kind == BlockKind::Heading => {
                ("Heading", Some(was.level))
            }
            Target::Block { .. } => ("", None),
            Target::Field { field, .. } => match field {
                Field::Title => ("Short name", None),
                Field::Statement => ("Statement", None),
                Field::Criterion => ("What counts as passed?", None),
                Field::AtLeast(_) | Field::AtMost(_) => ("Number", None),
            },
        };
        // The questions of a template are there to be written over.
        let is_hint = text.starts_with('*') && text.ends_with('*') && !text.starts_with("**");
        let selects_all = is_hint || matches!(target, Target::Field { .. });
        let editor = cx.new(|cx| {
            let mut editor = Editor::auto_height_unbounded(1, window, cx);
            editor.set_placeholder_text(placeholder, window, cx);
            editor.set_show_gutter(false, cx);
            editor.set_soft_wrap_mode(SoftWrap::EditorWidth, cx);
            if let Some(level) = style {
                editor.set_text_style_refinement(TextStyleRefinement {
                    font_size: Some(heading_size(level).into()),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                });
            }
            editor.set_text(text, window, cx);
            if selects_all {
                editor.select_all(&editor::actions::SelectAll, window, cx);
            } else {
                editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
            }
            editor
        });
        window.focus(&editor.focus_handle(cx), cx);
        let events = cx.subscribe_in(&editor, window, |this, editor, event, window, cx| {
            if this.editing.as_ref().is_none_or(|it| it.editor != *editor) {
                return;
            }
            match event {
                EditorEvent::Blurred => this.commit(cx),
                EditorEvent::BufferEdited => {
                    if let Some(editing) = &mut this.editing {
                        editing.choice = 0;
                    }
                    Self::reveal_typed(window, cx);
                    cx.notify();
                }
                _ => {}
            }
        });
        self.editing = Some(Editing {
            target,
            editor,
            choice: 0,
            _events: events,
        });
        self.refresh_rows(cx);
        Self::reveal_typed(window, cx);
    }

    /// Scrolls until the typed block and what it offers are visible, as soon as their
    /// height is known.
    fn reveal_typed(window: &mut Window, cx: &mut Context<Self>) {
        cx.on_next_frame(window, |this, _, cx| {
            let Page::Document(stage) = this.page else {
                return;
            };
            let row = this.typed_row(stage);
            if let Some(row) = row {
                this.rows.scroll_to_reveal_item(row);
                cx.notify();
            }
        });
    }

    /// Opens the statement of an item in the table as soon as the item is there.
    pub(crate) fn edit_row(&mut self, key: SharedString, text: &str, cx: &mut Context<Self>) {
        // A filter could hide the row.
        self.filter = None;
        self.reveal(key.clone(), cx);
        let target = Target::Field {
            key,
            field: Field::Statement,
            place: Place::Table,
        };
        self.waiting = Some((target, text.into()));
        cx.notify();
    }

    /// Adds an item, and opens a value of it in a diagram as soon as it is there.
    pub(crate) fn add_and_edit(
        &mut self,
        arguments: Value,
        field: Field,
        text: String,
        cx: &mut Context<Self>,
    ) {
        self.commit(cx);
        let added = self.change("add_item", arguments, cx);
        cx.spawn(async move |this, cx| {
            let Some(reply) = added.await else {
                return Ok(());
            };
            let key = SharedString::from(reply["key"].as_str().unwrap_or_default().to_owned());
            this.update(cx, |this, cx| {
                this.reveal(key.clone(), cx);
                let place = Place::Diagram;
                this.waiting = Some((Target::Field { key, field, place }, text));
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    /// Ends typing without a change.
    pub(crate) fn stop_editing(&mut self, cx: &mut Context<Self>) {
        if self.editing.take().is_some() {
            self.refresh_rows(cx);
        }
    }

    /// Takes over what was typed.
    pub(crate) fn commit(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        let text = editing.editor.read(cx).text(cx);
        let text = text.trim();
        self.refresh_rows(cx);
        let Some((command, arguments)) = self.command_for(&editing.target, text) else {
            return;
        };
        let changed = self.change(command, arguments, cx);
        let refused = (editing.target, text.to_owned());
        cx.spawn(async move |this, cx| {
            let reply = changed.await;
            let kept = this.update(cx, |this, cx| {
                if let Some(reply) = reply {
                    // A part with another name has another key.
                    if let (
                        Target::Field {
                            key,
                            field: Field::Title,
                            ..
                        },
                        Some(now),
                    ) = (&refused.0, reply["key"].as_str())
                        && key != now
                        && this.selected.as_ref().is_none_or(|it| it == key)
                    {
                        this.select(Some(now.to_owned().into()), cx);
                    }
                    return;
                }
                if this.editing.is_none() {
                    this.waiting = Some(refused);
                }
                cx.notify();
            });
            if let Err(error) = kept {
                log::debug!("the system closed before its change was refused: {error}");
            }
        })
        .detach();
    }

    pub(crate) fn command_for(&self, target: &Target, text: &str) -> Option<(&'static str, Value)> {
        match target {
            Target::Block { stage, index, was } => {
                if text == was.text.trim() {
                    return None;
                }
                let place = json!({ "stage": stage, "index": index, "was": was.text });
                if text.is_empty() {
                    // A statement cannot be empty, and its block can be removed by
                    // itself.
                    return was.item.is_none().then_some(("remove_block", place));
                }
                let mut arguments = place;
                arguments["kind"] = json!(was.kind);
                arguments["level"] = json!(was.level);
                arguments["text"] = written(was.kind, text).into();
                Some(("set_block", arguments))
            }
            Target::New {
                stage,
                index,
                block,
            } => {
                if text.is_empty() || text.starts_with('/') {
                    return None;
                }
                Some(match block {
                    NewBlock::Text(kind, level) => (
                        "add_block",
                        json!({
                            "stage": stage,
                            "index": index,
                            "kind": kind,
                            "level": level,
                            "text": written(*kind, text),
                        }),
                    ),
                    NewBlock::Item(kind) => {
                        let mut arguments = json!({ "kind": kind, "stage": stage, "block": index });
                        let value = match kind {
                            ItemKind::Part => "title",
                            _ => "statement",
                        };
                        arguments[value] = text.into();
                        ("add_item", arguments)
                    }
                })
            }
            Target::Field {
                field: field @ (Field::AtLeast(index) | Field::AtMost(index)),
                ..
            } => self.limits_command(*index, *field, text),
            Target::Field { key, field, .. } => {
                let view = self.view.as_ref()?;
                let now = view.item(key).map(|item| match field {
                    Field::Title => item.title.clone().unwrap_or_default(),
                    Field::Statement => item.statement.clone(),
                    Field::Criterion => view
                        .check_of(key)
                        .map(|it| it.statement.clone())
                        .unwrap_or_default(),
                    Field::AtLeast(_) | Field::AtMost(_) => SharedString::default(),
                });
                if now.is_some_and(|it| it == text) {
                    return None;
                }
                Some(match field {
                    Field::AtLeast(_) | Field::AtMost(_) => return None,
                    Field::Title => ("set_title", json!({ "key": key, "title": text })),
                    Field::Statement => ("set_statement", json!({ "key": key, "statement": text })),
                    Field::Criterion => ("set_check", json!({ "key": key, "criterion": text })),
                })
            }
        }
    }

    /// The place of a typed text after blocks were added, moved, or removed.
    fn follow_blocks(target: Target, view: &SystemView) -> Target {
        let Target::Block { stage, index, was } = target else {
            return target;
        };
        let blocks = view.document(stage).map_or(&[][..], |it| &it.blocks);
        let is_same = |it: &Block| it.kind == was.kind && it.item == was.item;
        let is_unchanged = |it: &Block| is_same(it) && it.text == was.text;
        if blocks.get(index).is_some_and(is_unchanged) {
            return Target::Block { stage, index, was };
        }
        let places = blocks.iter().enumerate();
        // A statement is the same block even if somebody else has changed its text.
        let places = places.filter(|(_, it)| match was.item {
            Some(_) => is_same(it),
            None => is_unchanged(it),
        });
        match places.min_by_key(|(place, _)| place.abs_diff(index)) {
            Some((index, block)) => Target::Block {
                stage,
                index,
                was: block.clone(),
            },
            // The block is gone, but not what is being typed.
            None => Target::New {
                stage,
                index: index.min(blocks.len()),
                block: NewBlock::Text(was.kind, was.level),
            },
        }
    }

    pub(crate) fn is_editing_field(&self, key: &str, field: Field, place: Place) -> bool {
        matches!(
            self.editing.as_ref().map(|it| &it.target),
            Some(Target::Field { key: edited, field: edited_field, place: edited_place })
                if *edited == key && *edited_field == field && *edited_place == place
        )
    }

    /// A value that a click opens for typing.
    pub(crate) fn render_field(
        &self,
        key: &SharedString,
        field: Field,
        place: Place,
        text: SharedString,
        hint: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.is_editing_field(key, field, place) {
            return self.render_editor(cx);
        }
        let label = match text.is_empty() {
            true => Label::new(hint).color(Color::Placeholder),
            false => Label::new(text.clone()),
        };
        let target = Target::Field {
            key: key.clone(),
            field,
            place,
        };
        let selector = format!("{place:?}-{key}-{field:?}").to_lowercase();
        engineering_workbench::editable_value(
            SharedString::from(selector.clone()),
            label.size(LabelSize::Small),
            cx,
        )
        .debug_selector(move || selector)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.edit(target.clone(), &text, window, cx);
        }))
        .into_any_element()
    }

    pub(crate) fn choice(
        label: impl Into<SharedString>,
        cx: &Context<Self>,
        choose: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> MenuChoice {
        let this = cx.weak_entity();
        MenuChoice::new(label, move |window, cx| {
            if let Err(error) = this.update(cx, |this, cx| choose(this, window, cx)) {
                log::debug!("the system closed before the choice: {error}");
            }
        })
    }

    /// A choice that changes the system.
    pub(crate) fn change_choice(
        label: impl Into<SharedString>,
        command: &'static str,
        arguments: Value,
        cx: &Context<Self>,
    ) -> MenuChoice {
        Self::choice(label, cx, move |this, _, cx| {
            this.change(command, arguments.clone(), cx).detach();
        })
    }

    pub(crate) fn open_menu(
        &mut self,
        groups: Vec<Vec<MenuChoice>>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit(cx);
        let focus_handle = self.focus_handle.clone();
        let menu = PlacedMenu::open(groups, position, focus_handle, window, cx, |this| {
            this.menu = None;
        });
        self.menu = Some(menu);
        cx.notify();
    }

    /// What a right click on an item offers everywhere.
    pub(crate) fn item_choices(&self, key: &SharedString, cx: &Context<Self>) -> Vec<MenuChoice> {
        let item = self.view.as_ref().and_then(|it| it.item(key));
        let document = item.and_then(|it| it.stage).map(Page::Document);
        let document = document.filter(|_| item.is_some_and(|it| it.kind.is_documented()));
        let table = item.filter(|it| !it.kind.is_named());
        let table = table.map(|_| Page::Table);
        let view = self.view.as_ref();
        let diagram = item.zip(view);
        let diagram = diagram.map(|(it, view)| Page::Diagram(DiagramId::showing(it, view)));
        let others = match &self.page {
            Page::Vee | Page::Document(_) => [("Go to Table", table), ("Go to Diagram", diagram)],
            Page::Table => [("Go to Document", document), ("Go to Diagram", diagram)],
            Page::Diagram(_) => [("Go to Document", document), ("Go to Table", table)],
        };
        let others = others.into_iter();
        let go = others.filter_map(|(label, page)| Some((label, page?)));
        let go = go.map(|(label, page)| {
            let shown = key.clone();
            Self::choice(label, cx, move |this, _, cx| {
                this.show_page(page.clone(), cx);
                this.reveal(shown.clone(), cx);
            })
        });
        let deleted = key.clone();
        let delete = Self::choice("Delete from the System…", cx, move |this, _, cx| {
            this.select(Some(deleted.clone()), cx);
            this.ask_to_delete(deleted.clone(), cx);
        });
        let mut choices = Vec::from_iter(go);
        if item.is_some_and(|it| it.kind != ItemKind::Port) {
            choices.push(add_task(&self.focus_handle));
        }
        choices.push(add_to_agent(&self.focus_handle));
        choices.push(delete);
        choices
    }

    /// Deletes an item, after a second click if something goes with it.
    pub(crate) fn ask_to_delete(&mut self, key: SharedString, cx: &mut Context<Self>) {
        let losses = self.view.as_ref().map(|it| it.losses(&key));
        if losses.is_some_and(|it| !it.is_empty()) {
            self.deleting = Some(key);
            cx.notify();
        } else {
            self.delete(key, cx);
        }
    }

    pub(crate) fn delete(&mut self, key: SharedString, cx: &mut Context<Self>) {
        self.select(None, cx);
        let arguments = json!({ "key": key, "with_links": true });
        self.change("delete_item", arguments, cx).detach();
    }

    fn delete_selected(&mut self, _: &DeleteItem, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.selected.clone() {
            self.ask_to_delete(key, cx);
        }
    }

    fn import_markdown(&mut self, _: &ImportMarkdown, _: &mut Window, cx: &mut Context<Self>) {
        let stage = match self.page {
            Page::Document(stage) => stage,
            Page::Vee | Page::Table | Page::Diagram(_) => Stage::SystemRequirements,
        };
        let folder = self.design.read(cx).project_folder(cx);
        let chosen = choose_file(folder.as_deref(), "Import", cx);
        cx.spawn(async move |this, cx| {
            let read = async {
                let Some(path) = chosen.await?? else {
                    return Ok(None);
                };
                let text = cx.background_spawn(async move {
                    let text = std::fs::read_to_string(&path);
                    text.with_context(|| format!("could not read {}", path.display()))
                });
                anyhow::Ok(Some(text.await?))
            };
            let text = read.await;
            this.update(cx, |this, cx| match text {
                Ok(Some(text)) => this.import(stage, text, cx),
                Ok(None) => {}
                Err(error) => this
                    .design
                    .update(cx, |design, cx| design.show_error(&error, cx)),
            })
        })
        .detach_and_log_err(cx);
    }

    pub(crate) fn import(&mut self, stage: Stage, text: String, cx: &mut Context<Self>) {
        let imported = self.change(
            "import_document",
            json!({ "stage": stage, "text": text }),
            cx,
        );
        self.show_page(Page::Document(stage), cx);
        cx.spawn(async move |this, cx| {
            let Some(reply) = imported.await else {
                return Ok(());
            };
            let notice = match reply["proposed"].as_u64().unwrap_or(0) {
                0 if !stage.is_left() => "The text is in the document.".into(),
                0 => "The text is in the document. It seems to have no requirements.".into(),
                1 => "Found 1 requirement. Accept or reject it at the right.".into(),
                count => format!("Found {count} requirements. Accept or reject them at the right."),
            };
            this.update(cx, |this, cx| {
                this.select(None, cx);
                let design = this.design.clone();
                design.update(cx, |design, cx| design.show_notice(notice, cx));
            })
        })
        .detach_and_log_err(cx);
    }

    fn handle_design_event(&mut self, _: Entity<Design>, _: &DesignEvent, cx: &mut Context<Self>) {
        if !self.design.read(cx).is_ready(cx) {
            self.editing = None;
            self.deleting = None;
        }
    }

    pub(crate) fn show_view(&mut self, view: Arc<SystemView>, cx: &mut Context<Self>) {
        let blocks = view.documents.iter().flat_map(|it| &it.blocks);
        let texts: collections::HashSet<_> = blocks.map(|it| it.text.clone()).collect();
        self.texts.retain(|text, _| texts.contains(text));
        let is_gone = |key: &SharedString| view.item(key).is_none();
        if self.selected.as_ref().is_some_and(is_gone) {
            self.selected = None;
            self.deleting = None;
        }
        if self.level.as_ref().is_some_and(is_gone) {
            self.level = None;
        }
        if let Some(editing) = &mut self.editing {
            editing.target = Self::follow_blocks(editing.target.clone(), &view);
        }
        self.view = Some(view);
        self.diagram.settle();
        self.refresh_rows(cx);
        self.scroll_to_revealed(cx);
    }

    pub(crate) fn render_editor(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(editing) = &self.editing else {
            return div().into_any_element();
        };
        div()
            .debug_selector(|| "typed-text".into())
            .w_full()
            .px_1()
            // The text stays where it was before it was opened.
            .when(self.typed_stage().is_some(), |it| it.ml(px(-9.)))
            .rounded_sm()
            .border_1()
            .border_color(cx.theme().colors().border_focused)
            .capture_action(cx.listener(Self::choose_above))
            .capture_action(cx.listener(Self::choose_below))
            .capture_action(cx.listener(Self::remove_empty))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            // A click in the text must not reach what is around it.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(editing.editor.clone())
            .into_any_element()
    }
}

pub(crate) fn heading_size(level: Option<usize>) -> Rems {
    match level {
        Some(1) => rems(1.6),
        Some(2) | None => rems(1.25),
        _ => rems(1.05),
    }
}

/// The Markdown of a kind of text. Its signs belong to the text of a block.
pub(crate) fn written(kind: BlockKind, text: &str) -> String {
    match kind {
        BlockKind::List => {
            let lines = text.lines().map(|line| {
                let is_item = ["- ", "* ", "+ "]
                    .iter()
                    .any(|it| line.trim_start().starts_with(it));
                match is_item || line.trim().is_empty() {
                    true => line.to_owned(),
                    false => format!("- {line}"),
                }
            });
            lines.collect::<Vec<_>>().join("\n")
        }
        BlockKind::Code if !text.starts_with("```") => format!("```\n{text}\n```"),
        _ => text.into(),
    }
}

impl WorkbenchCanvas for SystemsCanvas {
    type Scene = SystemView;

    const DISCIPLINE: Discipline = DISCIPLINE;
    const NAME: &'static str = "SystemsView";
    const PANEL_TITLE: &'static str = "Details";
    const HAS_ZOOM: bool = false;

    fn new(design: Entity<Design>, focus_handle: FocusHandle, cx: &mut Context<Self>) -> Self {
        let project = design.read(cx).project().clone();
        let events = vec![
            cx.subscribe(&design, Self::handle_design_event),
            cx.subscribe(&project, Self::handle_project_event),
            cx.observe_global::<SettingsStore>(|this, cx| {
                let words = Words::now(cx);
                if this.words != words {
                    this.words = words;
                    // Rows can need another height for other words.
                    this.refresh_rows(cx);
                }
            }),
        ];
        Self {
            focus_handle,
            design,
            view: None,
            page: Page::Vee,
            selected: None,
            level: None,
            editing: None,
            waiting: None,
            deleting: None,
            filter: None,
            rows: ListState::new(0, ListAlignment::Top, OVERDRAW),
            texts: HashMap::default(),
            diagram: DiagramState::default(),
            menu: None,
            revealed: None,
            checking: None,
            words: Words::now(cx),
            _events: events,
        }
    }

    fn read_scene(scene: &[u8]) -> Result<SystemView> {
        Ok(serde_json::from_slice(scene)?)
    }

    fn scene_arguments(_: &DesignDocument) -> Value {
        Value::Null
    }

    fn show_scene(&mut self, view: Arc<SystemView>, cx: &mut Context<Self>) {
        self.show_view(view, cx);
    }

    fn register_actions(canvas: &Entity<Self>, view: Div, window: &Window) -> Div {
        view.on_action(window.listener_for(canvas, Self::import_markdown))
            .on_action(window.listener_for(canvas, Self::export_table))
            .on_action(window.listener_for(canvas, Self::delete_selected))
    }

    fn tools(&self, cx: &Context<Self>) -> Vec<Tool> {
        let page = |label, page: Page| {
            let is_on = match (&self.page, &page) {
                // Also when a part is shown from inside.
                (Page::Diagram(now), Page::Diagram(other)) => now.kind == other.kind,
                (now, other) => now == other,
            };
            let choice = Self::choice(label, cx, move |this: &mut Self, _, cx| {
                this.show_page(page.clone(), cx)
            });
            choice.on(is_on)
        };
        let words = Words::now(cx);
        let diagrams = [DiagramKind::Trace, DiagramKind::Structure].map(|kind| {
            let id = DiagramId { kind, of: None };
            page(words.diagram(kind), Page::Diagram(id))
        });
        let document = |stage: Stage| page(stage.title(), Page::Document(stage));
        let shown = match self.page {
            Page::Document(stage) if !stage.is_left() => stage.title(),
            _ => "Tests",
        };
        vec![
            Tool::Switch {
                id: "vee",
                choices: vec![page("V-Model", Page::Vee)],
            },
            Tool::Separator,
            Tool::Switch {
                id: "documents",
                choices: Stage::PAIRS.map(|(left, _)| document(left)).into(),
            },
            Tool::Menu {
                id: "tests",
                label: shown.into(),
                choices: Stage::PAIRS.map(|(_, right)| document(right)).into(),
            },
            Tool::Separator,
            Tool::Switch {
                id: "table",
                choices: vec![page("Requirements Table", Page::Table)],
            },
            Tool::Separator,
            Tool::Switch {
                id: "diagrams",
                choices: diagrams.into(),
            },
        ]
    }

    fn end_tools(&self, cx: &Context<Self>) -> Vec<Tool> {
        let import = ToolButton::new(
            "import-markdown",
            IconName::FileMarkdown,
            "Import Markdown…",
            ImportMarkdown,
        );
        let has_rows = self
            .view
            .as_ref()
            .is_some_and(|it| !it.requirements().is_empty());
        let export = ToolButton::new(
            "export-table",
            IconName::Download,
            "Save Table as CSV…",
            ExportTable,
        );
        let export = export.unavailable((!has_rows).then_some("There are no requirements yet."));
        let now = Words::now(cx);
        let words = Words::ALL.map(|words| {
            let choose = move |_: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                let fs = <dyn Fs>::global(cx);
                update_settings_file(fs, cx, move |content, _| {
                    let content = content.systems_engineering.get_or_insert_default();
                    content.language = Some(words.0);
                });
            };
            Self::choice(words.name(), cx, choose).on(words == now)
        });
        let words = Tool::Menu {
            id: "language",
            label: format!("Language: {}", now.name()).into(),
            choices: words.into(),
        };
        vec![
            words,
            Tool::Separator,
            Tool::Button(import),
            Tool::Button(export),
        ]
    }

    fn render_panel(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.render_details(cx)
    }

    fn is_typing(&self, _: &App) -> bool {
        self.editing.is_some()
    }

    fn selected_items(&mut self, _: &mut Context<Self>) -> Task<Result<Vec<SelectedItem>>> {
        let selected = self.view.as_ref().zip(self.selected.as_ref());
        let items = selected.and_then(|(view, key)| {
            let item = view.item(key)?;
            Some(SelectedItem {
                name: key.clone(),
                reference: json!({ "key": key }),
                details: json!({
                    "key": key,
                    "kind": item.kind,
                    "stage": item.stage,
                    "title": item.title,
                    "statement": item.statement,
                    "comes_from": view.sources(crate::system_view::LinkKind::Derive, key),
                    "affects": view.affected(key),
                }),
                reading: None,
            })
        });
        Task::ready(Ok(items.into_iter().collect()))
    }

    fn show_item(&mut self, reference: Value, cx: &mut Context<Self>) -> Task<Result<bool>> {
        let key = reference["key"].as_str().unwrap_or_default();
        let exists = self.view.as_ref().is_some_and(|it| it.item(key).is_some());
        if exists {
            self.reveal(key.to_owned().into(), cx);
        }
        Task::ready(Ok(exists))
    }

    fn show_problem(&mut self, _: &Problem, _: &mut Context<Self>) {}
}

impl Render for SystemsCanvas {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.editing.is_some() {
            self.waiting = None;
        }
        let view = self.view.clone();
        if let Some((target, text)) = self.waiting.take_if(|(target, _)| match target {
            // Without its row, an editor would lose the focus and what is typed.
            Target::Field { key, .. } => view.is_some_and(|it| it.item(key).is_some()),
            _ => true,
        }) {
            self.edit(target, &text, window, cx);
        }
        let page = match self.page.clone() {
            Page::Vee => self.render_vee(cx),
            Page::Document(stage) => self.render_document(stage, cx),
            Page::Table => self.render_table(window, cx),
            Page::Diagram(id) => self.render_diagram(&id, cx),
        };
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| window.focus(&this.focus_handle, cx)),
            )
            .child(page)
            .children(self.menu.as_ref().map(|it| it.render()))
    }
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use collections::HashSet;
    use engineering_engine::simulator::{MECHANISMS, SYSTEMS, Simulator};
    use engineering_workbench::{Undo, WorkbenchView};
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use project::{
        Project,
        trusted_worktrees::{self, PathTrust, TrustedWorktrees},
    };
    use workspace::{Item as _, MultiWorkspace, item::SaveOptions};
    use zed_actions::editor::MoveDown;

    use super::*;
    use crate::{
        document::DocumentRow,
        system_view::{LinkKind, Status},
        table::csv,
        vee::Progress,
    };

    const CONCEPT: Stage = Stage::ConceptOfOperations;
    const REQUIREMENTS: Stage = Stage::SystemRequirements;

    struct TestSystem<'a> {
        folder: tempfile::TempDir,
        file: PathBuf,
        project: Entity<Project>,
        view: Entity<WorkbenchView<SystemsCanvas>>,
        canvas: Entity<SystemsCanvas>,
        cx: &'a mut VisualTestContext,
    }

    impl TestSystem<'_> {
        fn wait_until(&mut self, what: &str, is_reached: impl Fn(&SystemView) -> bool) {
            for _ in 0..500 {
                self.cx.run_until_parked();
                let is_reached = self
                    .canvas
                    .read_with(self.cx, |it, _| it.view.as_deref().is_some_and(&is_reached));
                if is_reached {
                    return;
                }
                // The engine is a real process, so the test clock cannot stand in.
                // Changes of files are collected for a while, by that clock.
                self.cx.executor().advance_clock(Duration::from_millis(100));
                std::thread::sleep(Duration::from_millis(20));
            }
            self.canvas.read_with(self.cx, |canvas, cx| {
                let error = canvas.design.read(cx).error();
                panic!("waited in vain until {what}: {error:?} {:#?}", canvas.view);
            });
        }

        fn change(&mut self, command: &str, arguments: Value) {
            self.canvas.update(self.cx, |canvas, cx| {
                canvas.change(command, arguments, cx).detach();
            });
        }

        fn center(&mut self, name: &'static str) -> Point<Pixels> {
            self.cx.run_until_parked();
            let bounds = self.cx.debug_bounds(name);
            bounds.unwrap_or_else(|| panic!("no {name}")).center()
        }

        fn click(&mut self, name: &'static str) {
            let center = self.center(name);
            self.cx.simulate_click(center, Modifiers::default());
            self.cx.run_until_parked();
        }

        fn write(&mut self, text: &str) {
            self.cx.simulate_input(text);
            self.cx.run_until_parked();
        }

        fn enter(&mut self) {
            self.cx.dispatch_action(menu::Confirm);
            self.cx.run_until_parked();
        }

        fn undo(&mut self) {
            let focus = self
                .canvas
                .read_with(self.cx, |it, _| it.focus_handle.clone());
            self.cx.update(|window, cx| window.focus(&focus, cx));
            self.cx.run_until_parked();
            self.cx.dispatch_action(Undo);
        }

        fn show(&mut self, page: Page) {
            self.canvas
                .update(self.cx, |canvas, cx| canvas.show_page(page, cx));
            self.cx.run_until_parked();
        }

        /// The button is only there while the pointer is over its block.
        fn press_add(&mut self, name: &'static str, modifiers: Modifiers) {
            let center = self.center(name);
            self.cx.simulate_mouse_move(center, None, modifiers);
            self.cx.simulate_click(center, modifiers);
            self.cx.run_until_parked();
        }

        fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
            let none = Modifiers::default();
            self.cx.simulate_mouse_move(from, None, none);
            self.cx.simulate_mouse_down(from, MouseButton::Left, none);
            for at in [from + gpui::point(px(10.), px(10.)), to] {
                self.cx.simulate_mouse_move(at, MouseButton::Left, none);
            }
            self.cx.simulate_mouse_up(to, MouseButton::Left, none);
            self.cx.run_until_parked();
        }

        /// The engine has the new item before the editor for it is open.
        fn wait_for_typing(&mut self, text: &str) {
            for _ in 0..500 {
                self.cx.run_until_parked();
                if self.typed().as_deref() == Some(text) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("nothing with {text} is typed: {:?}", self.typed());
        }

        fn typed(&mut self) -> Option<String> {
            self.canvas.read_with(self.cx, |canvas, cx| {
                let editing = canvas.editing.as_ref()?;
                Some(editing.editor.read(cx).text(cx))
            })
        }

        async fn save(&mut self) {
            let project = self.project.clone();
            let saved = self.view.update_in(self.cx, |view, window, cx| {
                view.save(SaveOptions::default(), project, window, cx)
            });
            saved.await.unwrap();
            self.cx.run_until_parked();
        }
    }

    fn texts(view: &SystemView, stage: Stage) -> Vec<String> {
        let blocks = view.document(stage).map_or(&[][..], |it| &it.blocks);
        blocks.iter().map(|it| it.text.to_string()).collect()
    }

    fn use_words(words: settings::SystemWords, cx: &mut VisualTestContext) {
        cx.update(|_, cx| {
            <SettingsStore as gpui::UpdateGlobal>::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    let content = content.systems_engineering.get_or_insert_default();
                    content.language = Some(words);
                });
            });
        });
        cx.run_until_parked();
    }

    fn statement(view: &SystemView, key: &str) -> Option<String> {
        view.item(key).map(|it| it.statement.to_string())
    }

    async fn open_system(cx: &mut TestAppContext) -> Option<TestSystem<'_>> {
        if std::env::var_os("ZEE_SYSTEMS").is_none() {
            eprintln!("skipped: ZEE_SYSTEMS is not set");
            return None;
        }
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            trusted_worktrees::init(Default::default(), cx);
        });
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let file = root.join("bracket.sysml");
        SYSTEMS.create_design(&file).unwrap();
        std::fs::write(root.join(".gitignore"), "*.sysml").unwrap();
        let file_system = fs::RealFs::new(None, cx.executor());
        let project = Project::test_with_worktree_trust(file_system, [root.as_path()], cx).await;
        let path = project.read_with(cx, |project, cx| {
            project.project_path_for_absolute_path(&file, cx).unwrap()
        });
        cx.update(|cx| {
            let store = project.read(cx).worktree_store();
            let trust = TrustedWorktrees::try_get_global(cx).unwrap();
            trust.update(cx, |trust, cx| {
                let worktree = PathTrust::Worktree(path.worktree_id);
                trust.trust(&store, HashSet::from_iter([worktree]), cx);
            });
        });
        let (windows, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        cx.simulate_resize(gpui::size(px(1400.), px(1000.)));
        let workspace = windows.read_with(cx, |windows, _| windows.workspace().clone());
        let view = workspace.update_in(cx, |workspace, window, cx| {
            let view = cx.new(|cx| WorkbenchView::new(project.clone(), file.clone(), path, cx));
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        });
        let canvas = view.read_with(cx, |view, _| view.canvas().clone());
        let mut system = TestSystem {
            folder,
            file,
            project,
            view,
            canvas,
            cx,
        };
        system.wait_until("the system is shown", |_| true);
        system.show(Page::Document(CONCEPT));
        Some(system)
    }

    #[gpui::test]
    async fn test_a_document_and_the_table_edit_the_same_system(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        system.click("start-empty");
        system.write("The board sits in a case.");
        system.enter();
        system.write("/need");
        system.enter();
        system.write("The board stays in place.");
        system.enter();
        system.wait_until("the need is written", |it| {
            statement(it, "N-1").as_deref() == Some("The board stays in place.")
        });
        system.wait_until("both blocks are in the document", |it| {
            texts(it, CONCEPT) == ["The board sits in a case.", "The board stays in place."]
        });
        // Typing goes on in a new block, and leaving it empty adds nothing.
        assert_eq!(system.typed().as_deref(), Some(""));

        system.show(Page::Table);
        assert_eq!(system.typed(), None);
        system.click("table-n-1-statement");
        system.write("The board does not fall out.");
        system.enter();
        system.wait_until("the document has the text of the table", |it| {
            texts(it, CONCEPT).last().map(String::as_str) == Some("The board does not fall out.")
        });
        system.undo();
        system.wait_until("one undo takes back both", |it| {
            statement(it, "N-1").as_deref() == Some("The board stays in place.")
                && texts(it, CONCEPT).last().map(String::as_str)
                    == Some("The board stays in place.")
        });

        // What the table adds is in the document of its stage.
        let create = json!({ "stage": REQUIREMENTS });
        system.change("create_document", create);
        system.click("add-requirement");
        system.wait_until("the requirement is there", |it| it.item("R-1").is_some());
        // The new row is ready to be typed into.
        system.wait_for_typing("New requirement");
        assert!(system.canvas.update_in(system.cx, |canvas, window, cx| {
            let editing = canvas.editing.as_ref().unwrap();
            editing.editor.focus_handle(cx).is_focused(window)
        }));
        system.write("Walls are 2 mm thick.");
        system.enter();
        system.wait_until("the document has the requirement", |it| {
            texts(it, REQUIREMENTS).last().map(String::as_str) == Some("Walls are 2 mm thick.")
        });
        system.save().await;
        let documents = system.file.with_extension("system");
        let written = std::fs::read_dir(&documents).unwrap().count();
        assert!(written >= 2, "{written} files in {documents:?}");
        drop(system.folder);
    }

    #[gpui::test]
    async fn test_a_slash_offers_what_fits_the_stage(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        system.change(
            "add_item",
            json!({ "kind": "need", "statement": "Nothing gets hot." }),
        );
        system.wait_until("the need is there", |it| it.item("N-1").is_some());
        system.show(Page::Document(REQUIREMENTS));
        system.click("start-empty");
        system.write("/");
        assert!(system.cx.debug_bounds("inserts").is_some());
        system.write("hot");
        // An item that exists already is shown, not made again.
        system.enter();
        system.wait_until("the need is shown here too", |it| {
            texts(it, REQUIREMENTS) == ["Nothing gets hot."] && it.items.len() == 1
        });
        system.click("document-end");
        system.write("/head");
        system.cx.dispatch_action(MoveDown);
        system.enter();
        system.write("Limits");
        system.enter();
        system.wait_until("the second kind of heading is there", |it| {
            let blocks = it.document(REQUIREMENTS).map(|it| &it.blocks);
            let last = blocks.and_then(|it| it.last());
            last.is_some_and(|it| it.kind == BlockKind::Heading && it.level == Some(2))
        });
        // A menu that is left does not leave its text behind.
        system.write("/tab");
        system.cx.dispatch_action(menu::Cancel);
        system.cx.run_until_parked();
        assert_eq!(system.typed(), None);
        system.click("document-end");
        system.write("/tab");
        system.click("insert-0");
        system.wait_until("the table is in the document", |it| {
            let blocks = it.document(REQUIREMENTS).map(|it| &it.blocks);
            blocks.and_then(|it| it.last()).map(|it| it.kind) == Some(BlockKind::Table)
        });
        let count = system.canvas.read_with(system.cx, |canvas, _| {
            assert!(
                !canvas
                    .document_rows(REQUIREMENTS)
                    .contains(&DocumentRow::New)
            );
            canvas.document_rows(REQUIREMENTS).len()
        });
        assert_eq!(count, 4);
    }

    #[gpui::test]
    async fn test_blocks_are_dragged_and_edits_follow_them(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        for (index, text) in ["One", "Two", "Three"].into_iter().enumerate() {
            let arguments =
                json!({ "stage": CONCEPT, "index": index, "kind": "paragraph", "text": text });
            system.change("add_block", arguments);
        }
        system.wait_until("three blocks are there", |it| {
            texts(it, CONCEPT) == ["One", "Two", "Three"]
        });
        let (from, to) = (system.center("handle-0"), system.center("block-2"));
        let none = Modifiers::default();
        // The handle is only there while the pointer is over its block.
        system.cx.simulate_mouse_move(from, None, none);
        system.cx.simulate_mouse_down(from, MouseButton::Left, none);
        for at in [from + gpui::point(px(10.), px(10.)), to] {
            system.cx.simulate_mouse_move(at, MouseButton::Left, none);
        }
        system.cx.simulate_mouse_up(to, MouseButton::Left, none);
        system.wait_until("the first block is before the last", |it| {
            texts(it, CONCEPT) == ["Two", "One", "Three"]
        });

        system.click("block-1");
        assert_eq!(system.typed().as_deref(), Some("One"));
        system.write(" more");
        // Somebody else adds a block above the one that is being typed.
        let arguments =
            json!({ "stage": CONCEPT, "index": 0, "kind": "paragraph", "text": "Zero" });
        system.change("add_block", arguments);
        system.wait_until("the other block is there", |it| {
            texts(it, CONCEPT).len() == 4
        });
        assert_eq!(system.typed().as_deref(), Some("One more"));
        system.cx.dispatch_action(menu::Cancel);
        system.wait_until("the text is in the right block", |it| {
            texts(it, CONCEPT) == ["Zero", "Two", "One more", "Three"]
        });
    }

    #[gpui::test]
    async fn test_links_are_made_and_lost_in_the_panel(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        for arguments in [
            json!({ "kind": "need", "statement": "It holds." }),
            json!({ "kind": "requirement", "statement": "Walls, 2 mm.", "parent": "N-1" }),
            json!({ "kind": "part", "title": "bracket" }),
        ] {
            system.change("add_item", arguments);
        }
        let link = json!({ "kind": "satisfy", "from": "bracket", "to": "R-1" });
        system.change("link", link);
        system.wait_until("the link is there", |it| {
            it.sources(LinkKind::Satisfy, "R-1") == ["bracket"]
        });
        system.show(Page::Table);
        system.click("row-R-1");
        system.click("panel-r-1-criterion");
        system.write("A caliper shows it.");
        system.enter();
        system.wait_until("the check is there", |it| {
            it.item("R-1").map(|item| it.status(item)) == Some(Status::NotChecked)
        });
        system.canvas.read_with(system.cx, |canvas, _| {
            let table = csv(canvas.view.as_ref().unwrap());
            assert!(
                table.contains("R-1,\"Walls, 2 mm.\",,N-1,System Requirements"),
                "{table}"
            );
        });

        // The first click only says what would go too.
        system.click("delete-item");
        system.wait_until("the item is still there", |it| it.item("R-1").is_some());
        system.click("confirm-delete");
        system.wait_until("the item and its links are gone", |it| {
            it.item("R-1").is_none() && it.links.is_empty()
        });
        system.undo();
        system.wait_until("one undo brings all of it back", |it| {
            it.item("R-1").is_some() && it.sources(LinkKind::Satisfy, "R-1") == ["bracket"]
        });
    }

    #[gpui::test]
    async fn test_imported_requirements_wait_for_a_decision(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        let notes = "# Bracket\n\n- R-1: Walls are at least 2 mm.\n- R-2: No glue.\n";
        system.canvas.update(system.cx, |canvas, cx| {
            canvas.import(REQUIREMENTS, notes.into(), cx)
        });
        system.wait_until("two requirements are proposed", |it| {
            it.proposals.len() == 2 && it.requirements().is_empty()
        });
        let ids = system.canvas.read_with(system.cx, |canvas, _| {
            let proposals = &canvas.view.as_ref().unwrap().proposals;
            proposals.iter().map(|it| it.id).collect::<Vec<_>>()
        });
        system.click(Box::leak(format!("reject-{}", ids[1]).into_boxed_str()));
        system.wait_until("one is left", |it| it.proposals.len() == 1);
        system.click(Box::leak(format!("accept-{}", ids[0]).into_boxed_str()));
        system.wait_until("the accepted one is a requirement", |it| {
            it.proposals.is_empty() && it.requirements().len() == 1
        });
    }

    #[gpui::test]
    async fn test_a_refused_text_is_not_lost(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        let arguments = json!({ "kind": "requirement", "statement": "It is light." });
        system.change("add_item", arguments);
        system.wait_until("the requirement is there", |it| it.item("R-1").is_some());
        system.show(Page::Table);
        system.click("table-r-1-statement");
        system.canvas.update_in(system.cx, |canvas, window, cx| {
            let editor = canvas.editing.as_ref().unwrap().editor.clone();
            editor.update(cx, |editor, cx| editor.set_text("", window, cx));
        });
        system.enter();
        for _ in 0..200 {
            if system.typed().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
            system.cx.run_until_parked();
        }
        assert_eq!(system.typed().as_deref(), Some(""));
        system.cx.dispatch_action(menu::Cancel);
        system.wait_until("the statement is as before", |it| {
            statement(it, "R-1").as_deref() == Some("It is light.")
        });
    }

    #[gpui::test]
    async fn test_a_diagram_edits_the_same_system(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        for stage in [CONCEPT, REQUIREMENTS] {
            system.change("create_document", json!({ "stage": stage }));
        }
        let need = json!({ "kind": "need", "statement": "The board stays in place." });
        system.change("add_item", need);
        system.wait_until("the need is there", |it| it.item("N-1").is_some());
        system.show(Page::Diagram(DiagramId::TRACE));
        system.click("draw-requirement");
        system.wait_for_typing("New requirement");
        system.write("Walls are 2 mm thick.");
        system.enter();
        system.wait_until("the document has the text of the diagram", |it| {
            texts(it, REQUIREMENTS).last().map(String::as_str) == Some("Walls are 2 mm thick.")
        });

        let (from, to) = (system.center("link-N-1"), system.center("box-R-1"));
        system.drag(from, to);
        system.wait_until("the drawn line is a link", |it| {
            it.sources(LinkKind::Derive, "R-1") == ["N-1"]
        });

        let from = system.center("box-R-1");
        let to = from + gpui::point(px(60.), px(150.));
        system.drag(from, to);
        system.wait_until("the place is kept", |it| it.diagrams.len() == 1);
        let moved = system.center("box-R-1");
        assert!((moved.y - to.y).abs() < px(2.), "{moved:?} is not {to:?}");
        system.undo();
        system.wait_until("the box is back", |it| it.diagrams.is_empty());
        let back = system.center("box-R-1");
        assert!((back.y - from.y).abs() < px(2.), "{back:?} is not {from:?}");

        // A line and the space around the boxes have menus too.
        let (one, other) = (system.center("box-N-1"), system.center("box-R-1"));
        for at in [
            other,
            one + (other - one) / 2.,
            one - gpui::point(px(0.), px(200.)),
        ] {
            system
                .cx
                .simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
            system
                .cx
                .simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
            system.cx.run_until_parked();
            system.canvas.read_with(system.cx, |canvas, _| {
                assert!(canvas.menu.is_some(), "{at:?}")
            });
            system.cx.dispatch_action(menu::Cancel);
            system.cx.run_until_parked();
        }

        // A click without a move only selects.
        system.click("box-R-1");
        system.canvas.read_with(system.cx, |canvas, _| {
            assert_eq!(canvas.selected.as_deref(), Some("R-1"));
            assert!(canvas.view.as_ref().unwrap().diagrams.is_empty());
        });
        system.canvas.update_in(system.cx, |canvas, window, cx| {
            canvas.delete_selected(&DeleteItem, window, cx);
            // Its link goes with it, so this waits for a second click.
            assert_eq!(canvas.deleting.as_deref(), Some("R-1"));
        });
        system.click("confirm-delete");
        system.wait_until("the requirement is gone", |it| {
            it.item("R-1").is_none() && it.links.is_empty()
        });
        system.undo();
        system.wait_until("the requirement is back", |it| it.links.len() == 1);
    }

    #[gpui::test]
    async fn test_a_part_is_opened_to_see_what_is_inside(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        system.show(Page::Diagram(DiagramId::structure(None)));
        system.click("draw-part");
        system.wait_for_typing("part1");
        system.write("housing");
        system.enter();
        system.wait_until("the part has its name", |it| it.item("housing").is_some());
        for (title, parent) in [("lid", "housing"), ("screw", "housing.lid")] {
            let part = json!({ "kind": "part", "title": title, "parent": parent });
            system.change("add_item", part);
        }
        system.wait_until("all parts are there", |it| {
            it.item("housing.lid.screw").is_some()
        });
        system.cx.run_until_parked();
        assert!(system.cx.debug_bounds("box-housing.lid").is_some());
        assert!(system.cx.debug_bounds("box-housing.lid.screw").is_none());

        // An item that the diagram does not have opens the one that has it.
        system.canvas.update(system.cx, |canvas, cx| {
            canvas.reveal("housing.lid.screw".into(), cx)
        });
        system.cx.run_until_parked();
        assert!(system.cx.debug_bounds("box-housing.lid.screw").is_some());
        system.click("path-1");
        let page = system
            .canvas
            .read_with(system.cx, |canvas, _| canvas.page.clone());
        let housing = DiagramId::structure(Some("housing".into()));
        assert_eq!(page, Page::Diagram(housing));

        // A document shows the same diagram, and opens it.
        let block = json!({
            "stage": CONCEPT, "index": 0, "kind": "diagram", "text": "structure housing",
        });
        system.change("add_block", block);
        system.wait_until("the block is there", |it| texts(it, CONCEPT).len() == 1);
        system.show(Page::Document(CONCEPT));
        system.click("diagram-block-0");
        let shown = system
            .canvas
            .read_with(system.cx, |canvas, _| canvas.page.clone());
        assert_eq!(shown, page);
    }

    #[gpui::test]
    async fn test_a_button_adds_blocks_between_others(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        for (index, text) in ["One", "Two"].into_iter().enumerate() {
            let arguments =
                json!({ "stage": CONCEPT, "index": index, "kind": "paragraph", "text": text });
            system.change("add_block", arguments);
        }
        system.wait_until("two blocks are there", |it| texts(it, CONCEPT).len() == 2);
        system.press_add("add-0", Modifiers::default());
        system.write("Between");
        // The text before it is taken over first, which moves the last block.
        system.press_add("add-1", Modifiers::default());
        system.write("Last");
        system.click("document-end");
        system.write("End");
        system.cx.dispatch_action(menu::Cancel);
        system.wait_until("all blocks are in order", |it| {
            texts(it, CONCEPT) == ["One", "Between", "Two", "Last", "End"]
        });
        system.press_add("add-0", Modifiers::alt());
        system.write("First");
        system.cx.dispatch_action(menu::Cancel);
        system.wait_until("the option key adds above", |it| {
            texts(it, CONCEPT).first().map(String::as_str) == Some("First")
        });
    }

    fn modal_is_open(system: &mut TestSystem) -> bool {
        for _ in 0..500 {
            system.cx.run_until_parked();
            if system.cx.debug_bounds("link-choices").is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[gpui::test]
    async fn test_a_requirement_is_checked_in_a_design(cx: &mut TestAppContext) {
        if std::env::var_os("ZEE_MECHANISM").is_none() {
            return;
        }
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        system.cx.update(|_, cx| {
            engineering_workbench::register_discipline(DISCIPLINE, None, cx);
            let mechanisms = Discipline {
                kind: workspace::WorkbenchKind::MechanismSimulation,
                engine_for: |file, _| {
                    let simulator = Simulator::locate(&MECHANISMS, file.to_path_buf());
                    Ok((Arc::new(simulator), file.to_path_buf()))
                },
                reads_extension: |extension| extension == "mechanism",
            };
            engineering_workbench::register_discipline(mechanisms, None, cx);
        });
        let need = json!({ "kind": "need", "statement": "It reaches the lid." });
        system.change("add_item", need);
        let reach = json!({
            "kind": "requirement",
            "statement": "The arm shall be at least 40 mm long.",
            "parent": "N-1",
        });
        system.change("add_item", reach);
        system.wait_until("the requirement is there", |it| it.item("R-1").is_some());

        let arm = system.file.with_file_name("arm.mechanism");
        MECHANISMS.create_design(&arm).unwrap();
        let project = system.project.clone();
        let path = async |cx: &mut VisualTestContext| {
            for _ in 0..500 {
                cx.run_until_parked();
                let path = project.read_with(cx, |project, cx| {
                    let path = project.project_path_for_absolute_path(&arm, cx)?;
                    project.entry_for_path(&path, cx).map(|_| path)
                });
                if let Some(path) = path {
                    return path;
                }
                cx.executor().advance_clock(Duration::from_millis(100));
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("the project does not see the mechanism");
        };
        let path = path(system.cx).await;
        let opened = system.cx.update(|_, cx| {
            let project = system.project.clone();
            cx.spawn(async move |cx| {
                engineering_workbench::open_in_background(&project, path, cx).await
            })
        });
        let session = opened.await.unwrap();
        let run = async |command: &str, arguments: Value, cx: &mut VisualTestContext| {
            let ran = session.update(cx, |session, cx| session.run(command, arguments, cx));
            ran.await.unwrap()
        };
        let parts = json!({
            "joints": [{ "name": "A", "at": [0, 0] }, { "name": "B", "at": [50, 0] }],
            "links": [{ "name": "Arm", "joints": ["A", "B"] }],
        });
        run("add_parts", parts, system.cx).await;
        let save = async |cx: &mut VisualTestContext| {
            let mode = engineering_engine::SaveMode::Unfinished;
            let saved = session.update(cx, |session, cx| session.save(mode, cx));
            saved.await.unwrap();
        };
        save(system.cx).await;
        let read = json!({ "item": "Arm" });
        let details = run("read_mechanism", read.clone(), system.cx).await;
        let numbers = engineering_workbench::numbers_in(&details);
        let (length, _) = numbers.iter().find(|(_, value)| *value == 50.).unwrap();
        let length = length.trim_start_matches('/').replace(['/', '_'], " ");

        let workspace = system
            .cx
            .update(|window, cx| workspace::Workspace::for_window(window, cx).unwrap());
        let target = engineering_workbench::LinkTarget {
            abs_path: arm.clone(),
            name: "Arm".into(),
            reference: Some(read.clone()),
            reading: Some((
                session.clone(),
                engineering_workbench::Reading {
                    command: "read_mechanism",
                    arguments: read,
                },
            )),
        };
        workspace.update_in(system.cx, |workspace, window, cx| {
            (crate::link::KEEPER.link)(target, workspace, window, cx);
        });
        assert!(modal_is_open(&mut system));
        system.write("R-1");
        system.enter();
        assert!(modal_is_open(&mut system));
        system.write(&length);
        system.enter();
        system.wait_until("the design is linked", |it| {
            it.designs_of("R-1").any(|it| it.measure.is_some())
        });
        let status = |it: &SystemView, key: &str| it.status(it.item(key).unwrap());
        system.wait_until("a limit is missing", |it| {
            status(it, "R-1") == Status::NoCheck
        });
        system.click("panel-r-1-atleast(0)");
        system.write("40 mm");
        system.enter();
        system.wait_until("it can be checked", |it| {
            status(it, "R-1") == Status::NotChecked && it.is_measured("R-1")
        });
        system.click("check-item");
        system.wait_until("it passes", |it| {
            status(it, "R-1") == Status::Passed && status(it, "N-1") == Status::Passed
        });

        let shorter = json!({ "items": [{ "item": "Arm", "values": { "Length": 30 } }] });
        run("change_items", shorter, system.cx).await;
        system.click("check-item");
        let error = loop {
            system.cx.run_until_parked();
            let design = system
                .canvas
                .read_with(system.cx, |it, _| it.design.clone());
            let notice = design.read_with(system.cx, |it, _| it.notice_text().map(str::to_owned));
            if let Some(notice) = notice {
                break notice;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(error.contains("Save arm.mechanism first"), "{error}");
        save(system.cx).await;
        system.wait_until("the change of the design is noticed", |it| {
            status(it, "R-1") == Status::OutOfDate && status(it, "N-1") == Status::OutOfDate
        });
        system.click("check-item");
        system.wait_until("it fails", |it| {
            let result = it.result_of("R-1").unwrap();
            status(it, "R-1") == Status::Failed && result.note.contains("not at least 40")
        });

        // A review asks for the same without a tab, and keeps no result.
        let mut check = |name: &'static str| {
            let canvas = system.canvas.clone();
            system.cx.update(|_, cx| {
                let design = canvas.read(cx).design.read(cx);
                let (project, path) = (design.project().clone(), design.project_path().clone());
                (crate::link::KEEPER.check)(project, path, name.into(), cx)
            })
        };
        let (passed, note) = check("R-1").await.unwrap().unwrap();
        assert!(!passed && note.contains("not at least 40"), "{note}");
        assert_eq!(check("N-1").await.unwrap(), None);
    }

    #[gpui::test]
    async fn test_a_whole_file_is_linked(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        let requirement = json!({ "kind": "requirement", "statement": "It shall start." });
        system.change("add_item", requirement);
        system.wait_until("the requirement is there", |it| it.item("R-1").is_some());
        let code = system.file.with_file_name("start.rs");
        std::fs::write(&code, "fn start() {}").unwrap();
        let project = system.project.clone();
        let can_link = |file: &std::path::Path, cx: &mut VisualTestContext| {
            project.read_with(cx, |project, cx| {
                engineering_workbench::can_link_file(file, project, cx)
            })
        };
        system.cx.update(|_, cx| crate::link::KEEPER.register(cx));
        assert!(can_link(&code, system.cx));
        assert!(!can_link(&system.file.clone(), system.cx));

        let workspace = system
            .cx
            .update(|window, cx| workspace::Workspace::for_window(window, cx).unwrap());
        let target = engineering_workbench::LinkTarget {
            abs_path: code.clone(),
            name: "start.rs".into(),
            reference: None,
            reading: None,
        };
        system.cx.update(|_, cx| {
            engineering_workbench::register_discipline(DISCIPLINE, None, cx);
        });
        workspace.update_in(system.cx, |workspace, window, cx| {
            (crate::link::KEEPER.link)(target, workspace, window, cx);
        });
        assert!(modal_is_open(&mut system));
        system.enter();
        system.wait_until("the file is linked", |it| {
            it.designs_of("R-1").any(|it| it.reference.is_none())
        });
        let status = |it: &SystemView| it.status(it.item("R-1").unwrap());
        let passed = json!({
            "item": "R-1", "passed": true, "note": "Read it.", "by": "A", "at": "today",
        });
        system.change("record_result", passed);
        system.wait_until("it passes", |it| status(it) == Status::Passed);
        std::fs::write(&code, "fn start() { stop() }").unwrap();
        system.wait_until("the change is noticed", |it| {
            status(it) == Status::OutOfDate
        });
    }

    #[gpui::test]
    async fn test_a_person_validates_a_stage(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        system.click("start-empty");
        system.write("The board sits in a case.");
        system.enter();
        system.wait_until("the text is there", |it| texts(it, CONCEPT).len() == 1);
        let changes = |it: &SystemView| {
            let validation = it.validation_of(CONCEPT)?;
            Some(
                validation
                    .changes
                    .iter()
                    .map(|it| it.to_string())
                    .collect::<Vec<_>>(),
            )
        };
        system.click("validate");
        system.wait_until("it is validated", |it| changes(it) == Some(Vec::new()));
        let need = json!({ "kind": "need", "statement": "It is quiet." });
        system.change("add_item", need);
        system.wait_until("it needs another look", |it| {
            changes(it).is_some_and(|it| it.contains(&"N-1 is new".to_owned()))
        });
        system.click("validate");
        system.wait_until("it is validated again", |it| {
            changes(it) == Some(Vec::new())
        });
        system.click("validate");
        system.wait_until("it is withdrawn", |it| changes(it).is_none());
    }

    /// A board in a case, with a requirement for each level.
    fn add_controller(system: &mut TestSystem) {
        for (command, arguments) in [
            ("add_item", json!({ "kind": "part", "title": "case" })),
            (
                "add_item",
                json!({ "kind": "part", "title": "rail", "parent": "case" }),
            ),
            ("add_item", json!({ "kind": "part", "title": "board" })),
            (
                "add_item",
                json!({ "kind": "need", "statement": "It is safe to touch." }),
            ),
            (
                "add_item",
                json!({ "kind": "requirement", "statement": "It is closed.", "parent": "N-1" }),
            ),
            (
                "add_item",
                json!({
                    "kind": "requirement", "statement": "The rail is 2 mm thick.",
                    "parent": "R-1", "about": "case.rail",
                }),
            ),
            (
                "link",
                json!({ "kind": "satisfy", "from": "case.rail", "to": "R-2" }),
            ),
            (
                "set_check",
                json!({ "key": "R-2", "criterion": "A caliper shows it." }),
            ),
        ] {
            system.change(command, arguments);
        }
        system.wait_until("the controller is there", |it| {
            it.check_of("R-2").is_some() && it.items.len() == 7
        });
    }

    #[gpui::test]
    async fn test_the_v_shows_how_far_each_stage_is(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        add_controller(&mut system);
        system.show(Page::Vee);
        let progress = |system: &mut TestSystem, stage| {
            system.canvas.read_with(system.cx, |canvas, _| {
                let view = canvas.view.as_ref().unwrap();
                let progress = Progress::new(view, stage, canvas.level.as_deref());
                (progress.needs + progress.requirements, progress.done)
            })
        };
        assert_eq!(progress(&mut system, CONCEPT), (1, 1));
        assert_eq!(progress(&mut system, REQUIREMENTS), (2, 2));
        assert_eq!(progress(&mut system, Stage::ComponentTests), (1, 0));
        assert_eq!(progress(&mut system, Stage::SystemVerification), (1, 0));
        let passed = json!({
            "item": "R-2", "passed": true, "note": "", "by": "A", "at": "today",
        });
        system.change("record_result", passed);
        system.wait_until("it passes", |it| it.result_of("R-2").is_some());
        assert_eq!(progress(&mut system, Stage::ComponentTests), (1, 1));

        // Only the board has nothing that asks for it, and the hint leads there.
        system.click("gap-board");
        let (page, selected) = system.canvas.read_with(system.cx, |canvas, _| {
            (canvas.page.clone(), canvas.selected.clone())
        });
        assert_eq!(page, Page::Diagram(DiagramId::structure(None)));
        assert_eq!(selected.as_deref(), Some("board"));

        system.show(Page::Vee);
        let rows = |system: &mut TestSystem| {
            let canvas = &system.canvas;
            canvas.read_with(system.cx, |canvas, cx| {
                let rows = canvas.table_rows(cx).into_iter();
                rows.map(|it| it.key.to_string()).collect::<Vec<_>>()
            })
        };
        let set_level = |system: &mut TestSystem, level: &str| {
            system.canvas.update(system.cx, |canvas, cx| {
                canvas.set_level(Some(level.to_owned().into()), cx)
            });
            system.cx.run_until_parked();
        };
        set_level(&mut system, "case");
        assert_eq!(rows(&mut system), ["N-1", "R-2"]);
        assert_eq!(progress(&mut system, Stage::SystemVerification), (0, 0));
        assert!(system.cx.debug_bounds("gap-board").is_none());
        set_level(&mut system, "board");
        assert!(rows(&mut system).is_empty());

        // What is added at a level is about it, and stays visible.
        system.show(Page::Table);
        system.click("add-requirement");
        system.wait_for_typing("New requirement");
        assert_eq!(rows(&mut system), ["R-3"]);
        system.cx.dispatch_action(menu::Cancel);
        system.canvas.read_with(system.cx, |canvas, _| {
            let item = canvas.view.as_ref().unwrap().item("R-3").unwrap();
            assert_eq!(item.about.as_deref(), Some("board"));
        });
        system.show(Page::Vee);
        system.click("stage-componenttests");
        let page = system
            .canvas
            .read_with(system.cx, |canvas, _| canvas.page.clone());
        assert_eq!(page, Page::Document(Stage::ComponentTests));
        assert!(system.cx.debug_bounds("start-template").is_some());
    }

    #[gpui::test]
    async fn test_a_line_between_ports_is_an_interface(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        for title in ["board", "case"] {
            system.change("add_item", json!({ "kind": "part", "title": title }));
        }
        system.wait_until("both parts are there", |it| it.items.len() == 2);
        system.show(Page::Diagram(DiagramId::structure(None)));
        for (part, port) in [("box-board", "edge"), ("box-case", "slot")] {
            let corner = system.cx.debug_bounds(part).unwrap().origin;
            let inside = corner + gpui::point(px(30.), px(10.));
            system.cx.simulate_click(inside, Modifiers::default());
            system.click("add-port");
            system.wait_for_typing("port1");
            system.write(port);
            system.enter();
            let key = format!("{}.{port}", &part[4..]);
            system.wait_until("the port has its name", |it| it.item(&key).is_some());
        }
        let (from, to) = (
            system.center("port-board.edge"),
            system.center("port-case.slot"),
        );
        system.drag(from, to);
        system.wait_until("the line is an interface", |it| {
            it.ends("board to case")
                .is_some_and(|(from, to)| from == "board.edge" && to == "case.slot")
        });
        let requirement = json!({
            "kind": "requirement", "statement": "It slides in.", "about": "board to case",
        });
        system.change("add_item", requirement);
        system.wait_until("the requirement is there", |it| it.item("R-1").is_some());
        system.canvas.read_with(system.cx, |canvas, _| {
            let view = canvas.view.as_ref().unwrap();
            let item = view.item("R-1").unwrap();
            assert_eq!(view.tested_at(item), Some(Stage::Integration));
            assert!(view.is_at_level(item, Some("case")));
            let losses = view.losses("case");
            assert!(losses.contains(&"board to case".into()), "{losses:?}");
        });
        system.undo();
        system.undo();
        system.wait_until("the ports are still there", |it| {
            it.links.is_empty() && it.item("case.slot").is_some()
        });
    }

    #[gpui::test]
    async fn test_a_section_says_what_requirements_are_about(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        system.change("add_item", json!({ "kind": "part", "title": "case" }));
        let text = json!({
            "stage": REQUIREMENTS, "index": 0, "kind": "paragraph", "text": "All of it.",
        });
        system.change("add_block", text);
        system.wait_until("the text is there", |it| texts(it, REQUIREMENTS).len() == 1);
        system.show(Page::Document(REQUIREMENTS));
        system.click("document-end");
        system.write("/heading for case");
        system.enter();
        system.wait_until("the heading is there", |it| {
            let blocks = &it.document(REQUIREMENTS).unwrap().blocks;
            blocks.last().unwrap().part.as_deref() == Some("case")
        });
        system.click("document-end");
        system.write("/requirement");
        system.enter();
        system.write("It is closed.");
        system.enter();
        let about = |it: &SystemView| it.item("R-1").map(|it| it.about.clone());
        system.wait_until("the requirement is about the part", |it| {
            about(it) == Some(Some("case".into()))
        });
        system.cx.dispatch_action(menu::Cancel);

        for (answer, expected) in [("Cancel", Some("case")), ("Move", None)] {
            let (from, to) = (system.center("handle-2"), system.center("block-0"));
            system.drag(from, to);
            for _ in 0..500 {
                system.cx.run_until_parked();
                if system.cx.has_pending_prompt() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            system.canvas.read_with(system.cx, |canvas, _| {
                let view = canvas.view.as_ref().unwrap();
                assert_eq!(about(view), Some(Some("case".into())));
            });
            system.cx.simulate_prompt_answer(answer);
            system.wait_until("the answer is followed", |it| {
                about(it) == Some(expected.map(Into::into))
            });
        }
        system.wait_until("the block is at its new place", |it| {
            texts(it, REQUIREMENTS).first().map(String::as_str) == Some("It is closed.")
        });
    }

    #[gpui::test]
    async fn test_other_words_change_nothing_but_the_screen(cx: &mut TestAppContext) {
        let Some(mut system) = open_system(cx).await else {
            return;
        };
        for item in [
            json!({ "kind": "need", "statement": "It holds." }),
            json!({ "kind": "requirement", "statement": "Walls.", "parent": "N-1" }),
            json!({ "kind": "part", "title": "bracket" }),
        ] {
            system.change("add_item", item);
        }
        system.wait_until("all is there", |it| it.items.len() == 3);
        system.change("create_document", json!({ "stage": CONCEPT }));
        system.wait_until("the document is there", |it| it.document(CONCEPT).is_some());
        system.save().await;
        let files = |system: &TestSystem| {
            let folder = system.file.with_extension("system");
            let mut files = vec![system.file.clone()];
            files.extend(
                std::fs::read_dir(folder)
                    .unwrap()
                    .map(|it| it.unwrap().path()),
            );
            files.sort();
            let read = files
                .into_iter()
                .map(|it| (std::fs::read(&it).unwrap(), it));
            read.collect::<Vec<_>>()
        };
        let before = files(&system);
        let revision = |system: &mut TestSystem| {
            let canvas = &system.canvas;
            canvas.read_with(system.cx, |it, cx| it.design.read(cx).document(cx).cloned())
        };
        let document = format!("{:?}", revision(&mut system));
        let table = system
            .canvas
            .read_with(system.cx, |it, _| csv(it.view.as_ref().unwrap()));
        let pages = [
            Page::Vee,
            Page::Document(CONCEPT),
            Page::Document(Stage::Integration),
            Page::Table,
            Page::Diagram(DiagramId::TRACE),
            Page::Diagram(DiagramId::structure(None)),
        ];
        for words in Words::ALL.into_iter().rev() {
            use_words(words.0, system.cx);
            for page in &pages {
                system.show(page.clone());
            }
            let is_shown = system
                .canvas
                .read_with(system.cx, |it, _| it.words == words);
            assert!(is_shown, "{words:?}");
            let now = system
                .canvas
                .read_with(system.cx, |it, _| csv(it.view.as_ref().unwrap()));
            assert_eq!(now, table);
        }
        assert_eq!(files(&system), before);
        assert_eq!(format!("{:?}", revision(&mut system)), document);

        // Whatever the words are, the ones of the others find the same.
        system.show(Page::Document(Stage::SystemArchitecture));
        system.canvas.update_in(system.cx, |canvas, window, cx| {
            let text = NewBlock::Text(BlockKind::Paragraph, None);
            canvas.start_block(Stage::SystemArchitecture, 0, text, window, cx);
        });
        system.write("/block");
        system.enter();
        system.write("lid");
        system.enter();
        system.wait_until("the part is there", |it| it.item("lid").is_some());
    }
}
