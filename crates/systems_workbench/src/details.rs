//! The panel: what waits for a decision, and everything about the selected item.

use engineering_workbench::{MenuChoice, choice_menu};
use serde_json::{Value, json};
use ui::{Divider, Tooltip, prelude::*};

use crate::{
    system_view::{Item, ItemKind, LinkKind, Proposal, Stage, SystemView},
    systems_canvas::{Field, Place, SystemsCanvas},
    words::Words,
};

pub(crate) fn small(text: impl Into<SharedString>) -> Label {
    Label::new(text).size(LabelSize::Small)
}

pub(crate) fn section(title: impl Into<SharedString>) -> Div {
    v_flex()
        .w_full()
        .gap_0p5()
        .child(small(title).color(Color::Muted))
}

impl SystemsCanvas {
    pub(crate) fn render_details(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(view) = self.view.clone() else {
            return div().into_any_element();
        };
        let errors = view.errors.iter().cloned();
        let selected = self.selected.as_ref().and_then(|it| view.item(it));
        let item = match selected {
            Some(item) => self.render_item(item, &view, cx),
            None => small(Words::now(cx).nothing_selected())
                .color(Color::Muted)
                .into_any_element(),
        };
        v_flex()
            .w_full()
            .gap_3()
            .children(errors.map(|it| small(it).color(Color::Error)))
            .children(self.render_proposals(&view.proposals, cx))
            .child(item)
            .into_any_element()
    }

    fn decide(&self, command: &'static str, ids: Vec<u32>, cx: &mut Context<Self>) {
        self.change(command, json!({ "ids": ids }), cx).detach();
    }

    fn render_proposals(
        &self,
        proposals: &[Proposal],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if proposals.is_empty() {
            return None;
        }
        let button = |id: String, label: &'static str, command: &'static str, ids: Vec<u32>| {
            let selector = id.clone();
            let button = Button::new(SharedString::from(id), label)
                .style(ButtonStyle::Outlined)
                .label_size(LabelSize::Small)
                .on_click(cx.listener(move |this, _, _, cx| this.decide(command, ids.clone(), cx)));
            div().debug_selector(move || selector).child(button)
        };
        let border = cx.theme().colors().border;
        let words = Words::now(cx);
        let cards = proposals.iter().map(|it| {
            let from = match it.why.is_empty() {
                true => it.by.clone(),
                false => format!("{}: {}", it.by, it.why).into(),
            };
            v_flex()
                .w_full()
                .p_2()
                .gap_1()
                .rounded_sm()
                .border_1()
                .border_color(border)
                .child(small(it.description(words)))
                .children(it.source.clone().map(|source| {
                    Label::new(format!("“{}”", source.text))
                        .size(LabelSize::XSmall)
                        .italic()
                }))
                .child(Label::new(from).size(LabelSize::XSmall).color(Color::Muted))
                .child(
                    h_flex()
                        .gap_1()
                        .child(button(
                            format!("accept-{}", it.id),
                            "Accept",
                            "accept",
                            vec![it.id],
                        ))
                        .child(button(
                            format!("reject-{}", it.id),
                            "Reject",
                            "reject",
                            vec![it.id],
                        )),
                )
        });
        let all: Vec<_> = proposals.iter().map(|it| it.id).collect();
        let cards: Vec<_> = cards.collect();
        let title = format!("Waiting for You ({})", proposals.len());
        Some(
            v_flex()
                .w_full()
                .gap_1()
                .child(Label::new(title))
                .children((all.len() > 1).then(|| {
                    h_flex()
                        .gap_1()
                        .child(button(
                            "accept-all".into(),
                            "Accept All",
                            "accept",
                            all.clone(),
                        ))
                        .child(button("reject-all".into(), "Reject All", "reject", all))
                }))
                .children(cards)
                .child(Divider::horizontal())
                .into_any_element(),
        )
    }

    fn render_item(&self, item: &Item, view: &SystemView, cx: &mut Context<Self>) -> AnyElement {
        let words = Words::now(cx);
        let key = &item.key;
        let stage = item.stage.map_or("", Stage::title);
        let is_part = item.kind == ItemKind::Part;
        let title = item.title.clone().unwrap_or_default();
        let field = |field, text: SharedString, hint, cx: &mut Context<Self>| {
            self.render_field(key, field, Place::Panel, text, hint, cx)
        };
        let title = field(Field::Title, title, "Optional", cx);
        let statement = field(Field::Statement, item.statement.clone(), "Empty", cx);
        let mut details = v_flex()
            .debug_selector(|| "item-details".into())
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_2()
                    .child(Label::new(key.clone()).color(Color::Accent))
                    .child(
                        div()
                            .id("item-kind")
                            .tooltip(Tooltip::text(words.about_kind(item.kind)))
                            .child(
                                small(format!("{} · {stage}", words.kind(item.kind)))
                                    .color(Color::Muted),
                            ),
                    ),
            )
            .child(section("Name").child(title))
            .child(section(if is_part { "Description" } else { "Statement" }).child(statement));
        if is_part {
            let open: Vec<_> = self.others(view, |it| it.kind == ItemKind::Requirement);
            details = details.child(self.render_links(
                words.fulfils(),
                "fulfils",
                "Add a requirement first.".into(),
                view.targets(LinkKind::Satisfy, key),
                open,
                |other| (LinkKind::Satisfy, key.clone(), other),
                cx,
            ));
        }
        if item.kind == ItemKind::Requirement {
            let affected = view.affected(key);
            let is_origin = |it: &Item| {
                let is_kind = matches!(it.kind, ItemKind::Need | ItemKind::Requirement);
                // What follows from this one cannot be its origin.
                is_kind && it.key != *key && !affected.contains(&it.key)
            };
            details = details
                .child(self.render_links(
                    words.comes_from(),
                    "origin",
                    "Add a need in the Concept of Operations first.".into(),
                    view.sources(LinkKind::Derive, key),
                    self.others(view, is_origin),
                    |other| (LinkKind::Derive, other, key.clone()),
                    cx,
                ))
                .child(self.render_links(
                    words.fulfilled_by(),
                    "part",
                    words.missing_part(),
                    view.sources(LinkKind::Satisfy, key),
                    self.others(view, |it| it.kind == ItemKind::Part),
                    |other| (LinkKind::Satisfy, other, key.clone()),
                    cx,
                ));
            let criterion = view.check_of(key).map(|it| it.statement.clone());
            let criterion = field(
                Field::Criterion,
                criterion.unwrap_or_default(),
                "What counts as passed?",
                cx,
            );
            details = details.child(
                section(words.checked_by())
                    .child(self.render_method(key, Place::Panel, view, cx))
                    .child(criterion),
            );
        }
        if matches!(item.kind, ItemKind::Part | ItemKind::Requirement) {
            details = details.child(self.render_designs(key, view, cx));
        }
        if item.kind == ItemKind::Requirement {
            details = details.child(self.render_result(key, view, cx));
        }
        let affected = view.affected(key);
        if !is_part && !affected.is_empty() {
            let chips = affected
                .into_iter()
                .map(|it| self.render_chip(it, "affected", cx));
            details = details.child(
                section("A Change Affects").child(h_flex().flex_wrap().gap_1().children(chips)),
            );
        }
        details
            .child(self.render_delete(key, view, cx))
            .into_any_element()
    }

    fn others(&self, view: &SystemView, is_wanted: impl Fn(&Item) -> bool) -> Vec<Item> {
        let items = view.items.iter().filter(|it| is_wanted(it));
        items.cloned().collect()
    }

    /// An item that a click shows.
    fn render_chip(
        &self,
        key: SharedString,
        group: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selector = format!("{group}-{key}");
        let shown = key.clone();
        div()
            .debug_selector({
                let selector = selector.clone();
                move || selector
            })
            .child(
                Button::new(SharedString::from(selector), key)
                    .label_size(LabelSize::Small)
                    .color(Color::Accent)
                    .on_click(cx.listener(move |this, _, _, cx| this.reveal(shown.clone(), cx))),
            )
            .into_any_element()
    }

    /// The items at the other end of a kind of link, with ways to add and remove
    /// them.
    fn render_links(
        &self,
        title: impl Into<SharedString>,
        group: &'static str,
        missing: String,
        linked: Vec<SharedString>,
        candidates: Vec<Item>,
        ends: impl Fn(SharedString) -> (LinkKind, SharedString, SharedString),
        cx: &mut Context<Self>,
    ) -> Div {
        let arguments = |other: SharedString| -> Value {
            let (kind, from, to) = ends(other);
            json!({ "kind": kind, "from": from, "to": to })
        };
        let rows: Vec<_> = linked
            .iter()
            .map(|key| {
                let removed = arguments(key.clone());
                let remove = IconButton::new(
                    SharedString::from(format!("remove-{group}-{key}")),
                    IconName::Close,
                )
                .icon_size(IconSize::XSmall)
                .tooltip(Tooltip::text("Remove This Link"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.change("unlink", removed.clone(), cx).detach();
                }));
                h_flex()
                    .child(self.render_chip(key.clone(), group, cx))
                    .child(remove)
            })
            .collect();
        let candidates = candidates
            .into_iter()
            .filter(|it| !linked.contains(&it.key));
        let choices: Vec<MenuChoice> = candidates
            .map(|it| {
                let label = match it.statement.is_empty() {
                    true => it.key.to_string(),
                    false => format!("{}: {}", it.key, shortened(&it.statement)),
                };
                Self::change_choice(label, "link", arguments(it.key), cx)
            })
            .collect();
        let add = match choices.is_empty() {
            false => choice_menu(format!("link-{group}"), "Link", choices),
            true if rows.is_empty() => small(missing).color(Color::Placeholder).into_any_element(),
            true => div().into_any_element(),
        };
        section(title).children(rows).child(h_flex().child(add))
    }

    fn render_delete(
        &self,
        key: &SharedString,
        view: &SystemView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.deleting.as_ref() != Some(key) {
            let deleted = key.clone();
            let delete = Button::new("delete-item", "Delete")
                .label_size(LabelSize::Small)
                .color(Color::Error)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ask_to_delete(deleted.clone(), cx);
                }));
            let delete = div().debug_selector(|| "delete-item".into()).child(delete);
            return h_flex().child(delete).into_any_element();
        }
        let deleted = key.clone();
        let losses = view.losses(key).join(", ");
        let text = format!("{key} is linked to {losses}. Those links go too. You can undo this.");
        let confirm = Button::new("confirm-delete", "Delete Anyway")
            .style(ButtonStyle::Outlined)
            .label_size(LabelSize::Small)
            .color(Color::Error)
            .on_click(cx.listener(move |this, _, _, cx| this.delete(deleted.clone(), cx)));
        let keep = Button::new("keep-item", "Keep")
            .label_size(LabelSize::Small)
            .on_click(cx.listener(|this, _, _, cx| {
                this.deleting = None;
                cx.notify();
            }));
        v_flex()
            .w_full()
            .gap_1()
            .child(small(text).color(Color::Warning))
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .debug_selector(|| "confirm-delete".into())
                            .child(confirm),
                    )
                    .child(keep),
            )
            .into_any_element()
    }
}

/// Enough of a statement to tell it from others in a menu.
fn shortened(text: &str) -> String {
    const LONGEST: usize = 60;
    match text.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.into(),
    }
}
