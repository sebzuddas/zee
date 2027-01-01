//! The needs and requirements as a table, with what is linked to each.

use std::path::Path;

use anyhow::Context as _;
use editor::{Editor, EditorEvent};
use engineering_workbench::choice_menu;
use gpui::{MouseButton, MouseDownEvent, Window, list, prelude::FluentBuilder as _};
use serde_json::json;
use ui::{Tooltip, prelude::*};

use crate::{
    ExportTable,
    system_view::{Item, ItemKind, LinkKind, Method, Stage, Status, SystemView},
    systems_canvas::{Field, Page, Place, SystemsCanvas},
    words::Words,
};

const COLUMNS: [&str; 8] = [
    "Name",
    "Statement",
    "About",
    "From",
    "Stage",
    "Method",
    "Passes If",
    "Status",
];

fn column(name: &str) -> Div {
    let cell = div().px_2().py_1().min_w_0().overflow_hidden();
    match name {
        "Name" => cell.flex_none().w(rems(4.5)),
        "Statement" => cell.flex_grow(3.).flex_basis(px(0.)),
        "About" => cell.flex_none().w(rems(7.)),
        "From" => cell.flex_none().w(rems(5.)),
        "Stage" => cell.flex_none().w(rems(9.)),
        "Method" => cell.flex_none().w(rems(8.)),
        "Passes If" => cell.flex_grow(2.).flex_basis(px(0.)),
        _ => cell.flex_none().w(rems(7.5)),
    }
}

pub(crate) fn status_color(status: Status) -> Color {
    match status {
        Status::Linked | Status::Passed => Color::Success,
        Status::Failed => Color::Error,
        _ => Color::Warning,
    }
}

fn status_label(status: Status, words: Words) -> Label {
    Label::new(words.status(status))
        .size(LabelSize::Small)
        .color(status_color(status))
}

/// The columns that say something about this system.
fn columns(view: Option<&SystemView>) -> impl Iterator<Item = &'static str> {
    let has_about = view.is_some_and(|it| it.items.iter().any(|it| it.about.is_some()));
    COLUMNS
        .into_iter()
        .filter(move |it| *it != "About" || has_about)
}

impl SystemsCanvas {
    pub(crate) fn table_rows(&self, cx: &App) -> Vec<Item> {
        let Some(view) = &self.view else {
            return Vec::new();
        };
        let filter = self.filter.as_ref().map(|it| it.read(cx).text(cx));
        let filter = filter.unwrap_or_default().trim().to_lowercase();
        let words = Words::now(cx);
        let level = self.level.as_deref();
        let rows = view.requirements().into_iter();
        let rows = rows.filter(|it| view.is_at_level(it, level)).filter(|it| {
            let text = format!(
                "{} {} {} {} {}",
                it.key,
                it.title.clone().unwrap_or_default(),
                it.statement,
                it.about.clone().unwrap_or_default(),
                words.status(view.status(it))
            );
            text.to_lowercase().contains(&filter)
        });
        rows.cloned().collect()
    }

    fn filter_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.filter.is_none() {
            let editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Filter by name, text, or status", window, cx);
                editor
            });
            let events = cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) && this.page == Page::Table {
                    this.refresh_rows(cx);
                }
            });
            self.keep(events);
            self.filter = Some(editor);
        }
        div()
            .debug_selector(|| "filter".into())
            .w(rems(20.))
            .px_2()
            .py_0p5()
            .rounded_sm()
            .border_1()
            .border_color(cx.theme().colors().border)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(self.filter.clone())
            .into_any_element()
    }

    pub(crate) fn render_table(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let filter = self.filter_editor(window, cx);
        let words = Words::now(cx);
        let add =
            |id: &'static str, label: &'static str, kind: &'static str, text: &'static str| {
                let button = Button::new(id, label)
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .start_icon(Icon::new(IconName::Plus).size(IconSize::XSmall))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.add_row(kind, text, cx);
                    }));
                div().debug_selector(move || id.into()).child(button)
            };
        let bar = h_flex()
            .flex_none()
            .w_full()
            .p_2()
            .gap_2()
            .child(filter)
            .children(self.render_level(cx))
            .child(add(
                "add-need",
                words.kind(ItemKind::Need),
                "need",
                "New need",
            ))
            .child(add(
                "add-requirement",
                words.kind(ItemKind::Requirement),
                "requirement",
                "New requirement",
            ))
            .children(self.view.as_ref().and_then(|view| {
                let measured = view.requirements().into_iter();
                let measured = measured.filter(|it| view.is_measured(&it.key));
                let keys: Vec<_> = measured.map(|it| it.key.clone()).collect();
                let label = format!("{} All", words.to_check());
                (!keys.is_empty()).then(|| self.render_check("check-all", label, keys, cx))
            }));
        let border = cx.theme().colors().border;
        let header = columns(self.view.as_deref()).map(|name| {
            column(name).child(Label::new(name).size(LabelSize::Small).color(Color::Muted))
        });
        let header = h_flex()
            .flex_none()
            .w_full()
            .border_b_1()
            .border_color(border)
            .children(header);
        let rows = self.table_rows(cx);
        let body = if rows.is_empty() {
            let hint = match self
                .view
                .as_ref()
                .is_some_and(|it| it.requirements().is_empty())
            {
                true => "Add a need or a requirement here, or write it in a document.",
                false => "Nothing matches the filter and the level.",
            };
            let hint = Label::new(hint).color(Color::Muted);
            div().p_4().child(hint).into_any_element()
        } else {
            list(
                self.rows.clone(),
                cx.processor(|this, index: usize, _, cx| {
                    let row = this.table_rows(cx).into_iter().nth(index);
                    match (row, this.view.clone()) {
                        (Some(item), Some(view)) => this.render_row(&item, &view, cx),
                        _ => div().into_any_element(),
                    }
                }),
            )
            .flex_1()
            .w_full()
            .into_any_element()
        };
        v_flex()
            .size_full()
            .child(bar)
            .child(header)
            .child(body)
            .into_any_element()
    }

    fn add_row(&mut self, kind: &'static str, text: &'static str, cx: &mut Context<Self>) {
        let mut arguments = json!({ "kind": kind, "statement": text });
        if kind == "requirement" && self.level.is_some() {
            arguments["about"] = json!(self.level);
        }
        let added = self.change("add_item", arguments, cx);
        cx.spawn(async move |this, cx| {
            let Some(reply) = added.await else {
                return Ok(());
            };
            let key = SharedString::from(reply["key"].as_str().unwrap_or_default().to_owned());
            this.update(cx, |this, cx| this.edit_row(key, text, cx))
        })
        .detach_and_log_err(cx);
    }

    fn render_row(&self, item: &Item, view: &SystemView, cx: &mut Context<Self>) -> AnyElement {
        let key = item.key.clone();
        let is_selected = self.selected.as_ref() == Some(&key);
        let small = |text: SharedString| Label::new(text).size(LabelSize::Small);
        let origins = view.sources(LinkKind::Derive, &key).join(", ");
        let criterion = view.check_of(&key).map(|it| it.statement.clone());
        let status = view.status(item);
        let words = Words::now(cx);
        let cells = [
            small(key.clone()).color(Color::Accent).into_any_element(),
            self.render_field(
                &key,
                Field::Statement,
                Place::Table,
                item.statement.clone(),
                "Statement",
                cx,
            ),
            small(item.about.clone().unwrap_or_default()).into_any_element(),
            small(origins.into()).into_any_element(),
            small(item.stage.map_or("", Stage::title).into())
                .color(Color::Muted)
                .into_any_element(),
            self.render_method(&key, Place::Table, view, cx),
            self.render_field(
                &key,
                Field::Criterion,
                Place::Table,
                criterion.unwrap_or_default(),
                "",
                cx,
            ),
            div()
                .id("status")
                .tooltip(Tooltip::text(words.about_status(status)))
                .child(status_label(status, words))
                .into_any_element(),
        ];
        let colors = cx.theme().colors();
        let (selected, hover) = (colors.element_selected, colors.element_hover);
        let (selector, menu_key) = (format!("row-{key}"), key.clone());
        h_flex()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .w_full()
            .items_start()
            .border_b_1()
            .border_color(colors.border_variant)
            .hover(|row| row.bg(hover))
            .when(is_selected, |row| row.bg(selected))
            .on_click(cx.listener(move |this, _, _, cx| this.select(Some(key.clone()), cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.select(Some(menu_key.clone()), cx);
                    let groups = vec![this.item_choices(&menu_key, cx)];
                    this.open_menu(groups, event.position, window, cx);
                }),
            )
            .children(
                COLUMNS
                    .into_iter()
                    .zip(cells)
                    .filter(|(name, _)| columns(Some(view)).any(|it| it == *name))
                    .map(|(name, cell)| column(name).child(cell)),
            )
            .into_any_element()
    }

    pub(crate) fn render_method(
        &self,
        key: &SharedString,
        place: Place,
        view: &SystemView,
        cx: &Context<Self>,
    ) -> AnyElement {
        let method = view.check_of(key).and_then(|it| it.method);
        let choices = Method::ALL.map(|it| {
            let arguments = json!({ "key": key, "method": it });
            Self::change_choice(it.title(), "set_check", arguments, cx).on(method == Some(it))
        });
        let id = format!("{place:?}-{key}-method").to_lowercase();
        choice_menu(id, method.map_or("Choose", Method::title), choices.into())
    }

    /// The requirements of one stage inside its document, or what it tests.
    pub(crate) fn render_stage_table(&self, stage: Stage, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = self.view.clone() else {
            return div().into_any_element();
        };
        let border = cx.theme().colors().border;
        let words = Words::now(cx);
        let rows = view.requirements_at(stage).into_iter().map(|item| {
            let key = item.key.clone();
            let small = |text: SharedString| Label::new(text).size(LabelSize::Small);
            h_flex()
                .id(SharedString::from(format!("stage-row-{key}")))
                .w_full()
                .items_start()
                .border_b_1()
                .border_color(border)
                .on_click(cx.listener({
                    let key = key.clone();
                    move |this, _, _, cx| this.select(Some(key.clone()), cx)
                }))
                .child(column("Name").child(small(key.clone()).color(Color::Accent)))
                .child(column("Statement").child(small(item.statement.clone())))
                .when(!stage.is_left(), |row| {
                    let check = view.check_of(&key);
                    let method = check.and_then(|it| it.method).map_or("", Method::title);
                    let criterion = check.map(|it| it.statement.clone()).unwrap_or_default();
                    row.child(column("Method").child(small(method.into())))
                        .child(column("Passes If").child(small(criterion)))
                })
                .child(column("Status").child(status_label(view.status(item), words)))
        });
        let rows: Vec<_> = rows.collect();
        let is_empty = rows.is_empty();
        v_flex()
            .w_full()
            .border_t_1()
            .border_color(border)
            .children(rows)
            .when(is_empty, |table| {
                let hint = match stage.is_left() {
                    true => "This stage has no needs or requirements yet.",
                    false => "There is nothing to test at this stage yet.",
                };
                table.child(Label::new(hint).size(LabelSize::Small).color(Color::Muted))
            })
            .into_any_element()
    }

    pub(crate) fn export_table(&mut self, _: &ExportTable, _: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &self.view else {
            return;
        };
        let table = csv(view);
        let source = self.design.read(cx).abs_path().clone();
        let folder = source.parent().unwrap_or(Path::new("/"));
        let name = source.file_stem().unwrap_or_default().to_string_lossy();
        let chosen = cx.prompt_for_new_path(folder, Some(&format!("{name}-requirements.csv")));
        cx.spawn(async move |this, cx| {
            let saved = async {
                if let Some(path) = chosen.await?? {
                    let write = cx.background_spawn(async move {
                        let written = std::fs::write(&path, table);
                        written.with_context(|| format!("could not write {}", path.display()))
                    });
                    write.await?;
                }
                anyhow::Ok(())
            };
            if let Err(error) = saved.await {
                this.update(cx, |this, cx| {
                    let design = this.design.clone();
                    design.update(cx, |design, cx| design.show_error(&error, cx));
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }
}

pub(crate) fn csv(view: &SystemView) -> String {
    let quoted = |text: &str| match text.contains([',', '"', '\n']) {
        true => format!("\"{}\"", text.replace('"', "\"\"")),
        false => text.to_owned(),
    };
    let rows = view.requirements().into_iter().map(|item| {
        let check = view.check_of(&item.key);
        let cells = [
            item.key.to_string(),
            item.statement.to_string(),
            item.about.clone().unwrap_or_default().to_string(),
            view.sources(LinkKind::Derive, &item.key).join(" "),
            item.stage.map_or("", Stage::title).into(),
            check
                .and_then(|it| it.method)
                .map_or("", Method::title)
                .into(),
            check.map(|it| it.statement.to_string()).unwrap_or_default(),
            view.status(item).title().into(),
        ];
        cells.map(|it| quoted(&it)).join(",")
    });
    let lines: Vec<_> = std::iter::once(COLUMNS.join(",")).chain(rows).collect();
    lines.join("\n") + "\n"
}
