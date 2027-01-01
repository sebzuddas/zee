//! The tasks as cards, with a column for each status.

use gpui::{MouseButton, MouseDownEvent};
use ui::prelude::*;

use crate::{
    task_file::Task,
    tasks_view::{DragPreview, DraggedTask, ElementId, Spot, TasksView, main_file},
};

impl TasksView {
    pub(crate) fn render_board(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let tasks = self.shown_tasks(cx);
        let mut columns = self.store.read(cx).statuses().to_vec();
        // A task can have a status that the settings do not know.
        for task in &tasks {
            if !columns.contains(&task.status) {
                columns.push(task.status.clone());
            }
        }
        let columns = columns.into_iter().enumerate();
        let columns: Vec<_> = columns
            .map(|(index, status)| {
                let tasks = tasks.iter().filter(|it| it.status == status);
                let tasks: Vec<_> = tasks.cloned().collect();
                self.render_column(index, status, &tasks, cx)
            })
            .collect();
        h_flex()
            .id("board")
            .size_full()
            .overflow_x_scroll()
            .items_start()
            .gap_2()
            .p_2()
            .children(columns)
            .into_any_element()
    }

    fn render_column(
        &mut self,
        index: usize,
        status: String,
        tasks: &[Task],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cards: Vec<_> = tasks.iter().map(|it| self.render_card(it, cx)).collect();
        let add = self.render_add(&Spot::Status(status.clone()), index, cx);
        let (selector, dropped) = (status.clone(), status.clone());
        let colors = cx.theme().colors();
        v_flex()
            .id(("column", index))
            .debug_selector(move || format!("column-{selector}"))
            .h_full()
            .flex_1()
            .min_w(rems(13.))
            .gap_2()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(colors.border_variant)
            .bg(colors.panel_background)
            .drag_over::<DraggedTask>(|it, _, _, cx| {
                it.border_color(cx.theme().colors().border_focused)
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedTask, _, cx| {
                let status = dropped.clone();
                this.change(&dragged.id, |it| it.status = status, cx);
            }))
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .child(Label::new(status).single_line())
                    .child(
                        Label::new(tasks.len().to_string())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .child(
                v_flex()
                    .id(("cards", index))
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap_2()
                    .children(cards),
            )
            .child(div().flex_none().child(add))
            .into_any_element()
    }

    fn render_card(&mut self, task: &Task, cx: &mut Context<Self>) -> AnyElement {
        let id = task.id.clone();
        let (clicked, pressed, selector) = (id.clone(), id.clone(), id.clone());
        let element = ElementId::of(&task.context).map(|it| self.element_label(&it));
        let about = element.or_else(|| main_file(task).map(Into::into));
        let facts = self.render_facts(task, cx);
        let colors = cx.theme().colors();
        v_flex()
            .id(SharedString::from(format!("card-{id}")))
            .debug_selector(move || format!("card-{selector}"))
            .flex_none()
            .w_full()
            .p_2()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(match self.selected.as_ref() == Some(&id) {
                true => colors.border_focused,
                false => colors.border,
            })
            .bg(colors.elevated_surface_background)
            .cursor_pointer()
            .hover(|it| it.bg(colors.element_hover))
            .child(Label::new(id).size(LabelSize::XSmall).color(Color::Muted))
            .child(div().w_full().child(Label::new(task.title.clone())))
            .children(about.map(|it| {
                Label::new(it)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .truncate()
            }))
            .when(!facts.is_empty(), |card| {
                card.child(h_flex().flex_wrap().gap_x_2().children(facts))
            })
            .on_drag(Self::dragged(task), |dragged: &DraggedTask, _, _, cx| {
                let title = dragged.title.clone();
                cx.new(|_| DragPreview(title))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.select(&clicked, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    let groups = this.task_choices(&pressed, cx);
                    this.open_menu(groups, event.position, window, cx);
                }),
            )
            .into_any_element()
    }
}
