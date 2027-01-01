//! A month to choose a date from.

use std::rc::Rc;

use chrono::{Datelike as _, Days, Local, Months, NaiveDate};
use gpui::{
    Anchor, App, DismissEvent, EventEmitter, FocusHandle, Focusable, KeyDownEvent, SharedString,
    Window,
};
use ui::{PopoverMenu, Tooltip, prelude::*};

const FORMAT: &str = "%Y-%m-%d";
const WEEKS: u64 = 6;

type Choose = Rc<dyn Fn(Option<String>, &mut Window, &mut App)>;

pub(crate) struct Calendar {
    /// The day that Enter takes. Its month is the one on screen.
    day: NaiveDate,
    chosen: Option<NaiveDate>,
    choose: Choose,
    focus_handle: FocusHandle,
}

pub(crate) fn today() -> NaiveDate {
    Local::now().date_naive()
}

/// How a person reads a date. Anything else stays as it is.
pub(crate) fn readable(date: &str) -> SharedString {
    match NaiveDate::parse_from_str(date, FORMAT) {
        Ok(date) => date.format("%-d %b %Y").to_string().into(),
        Err(_) => date.to_owned().into(),
    }
}

/// The days on screen: whole weeks from Monday on, always as many.
fn days_around(day: NaiveDate) -> Vec<NaiveDate> {
    let first = day.with_day(1).unwrap_or(day);
    let before = u64::from(first.weekday().num_days_from_monday());
    let start = first.checked_sub_days(Days::new(before)).unwrap_or(first);
    let days = 0..WEEKS * 7;
    days.filter_map(|it| start.checked_add_days(Days::new(it)))
        .collect()
}

/// A button with the date, which opens a calendar.
pub(crate) fn date_menu(
    id: &'static str,
    date: Option<&str>,
    choose: impl Fn(Option<String>, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = date.map_or_else(|| "No date".into(), readable);
    let chosen = date.and_then(|it| NaiveDate::parse_from_str(it, FORMAT).ok());
    let choose: Choose = Rc::new(choose);
    div()
        .flex_none()
        .debug_selector(move || id.into())
        .child(
            PopoverMenu::new(id)
                .trigger(
                    Button::new((id, 0usize), label)
                        .label_size(LabelSize::Small)
                        .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
                )
                .anchor(Anchor::TopLeft)
                .menu(move |window, cx| {
                    let choose = choose.clone();
                    let calendar = cx.new(|cx| Calendar {
                        day: chosen.unwrap_or_else(today),
                        chosen,
                        choose,
                        focus_handle: cx.focus_handle(),
                    });
                    window.focus(&calendar.focus_handle(cx), cx);
                    Some(calendar)
                }),
        )
        .into_any_element()
}

impl Calendar {
    fn take(&mut self, day: Option<NaiveDate>, window: &mut Window, cx: &mut Context<Self>) {
        let choose = self.choose.clone();
        let day = day.map(|it| it.format(FORMAT).to_string());
        cx.emit(DismissEvent);
        // What is changed may be what shows this calendar.
        window.defer(cx, move |window, cx| choose(day, window, cx));
    }

    fn go(&mut self, day: Option<NaiveDate>, cx: &mut Context<Self>) {
        self.day = day.unwrap_or(self.day);
        cx.notify();
    }

    fn press(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let day = self.day;
        let to = match event.keystroke.key.as_str() {
            "left" => day.checked_sub_days(Days::new(1)),
            "right" => day.checked_add_days(Days::new(1)),
            "up" => day.checked_sub_days(Days::new(7)),
            "down" => day.checked_add_days(Days::new(7)),
            "pageup" => day.checked_sub_months(Months::new(1)),
            "pagedown" => day.checked_add_months(Months::new(1)),
            _ => return,
        };
        cx.stop_propagation();
        self.go(to, cx);
    }

    fn render_day(&self, day: NaiveDate, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let is_chosen = self.chosen == Some(day);
        let color = match day.month() == self.day.month() {
            _ if day == today() => Color::Accent,
            true => Color::Default,
            false => Color::Placeholder,
        };
        h_flex()
            .id(SharedString::from(day.to_string()))
            .debug_selector(move || format!("day-{day}"))
            .size_7()
            .justify_center()
            .rounded_sm()
            .border_1()
            .border_color(match day == self.day {
                true => colors.border_focused,
                false => gpui::transparent_black(),
            })
            .when(is_chosen, |it| it.bg(colors.element_selected))
            .cursor_pointer()
            .hover(|it| it.bg(colors.element_hover))
            .child(
                Label::new(day.day().to_string())
                    .size(LabelSize::Small)
                    .color(color),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.take(Some(day), window, cx)))
            .into_any_element()
    }
}

impl EventEmitter<DismissEvent> for Calendar {}

impl Focusable for Calendar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Calendar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let day = self.day;
        let month = |id: &'static str, icon, label: &'static str, to: Option<NaiveDate>| {
            div().debug_selector(move || id.into()).child(
                IconButton::new(id, icon)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text(label))
                    .on_click(cx.listener(move |this, _, _, cx| this.go(to, cx))),
            )
        };
        let earlier = day.checked_sub_months(Months::new(1));
        let later = day.checked_add_months(Months::new(1));
        let earlier = month(
            "earlier-month",
            IconName::ChevronLeft,
            "Month Before",
            earlier,
        );
        let later = month("later-month", IconName::ChevronRight, "Next Month", later);
        let names = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"].map(|name| {
            h_flex()
                .size_7()
                .justify_center()
                .child(Label::new(name).size(LabelSize::XSmall).color(Color::Muted))
        });
        let days = days_around(day);
        let weeks: Vec<_> = days
            .chunks(7)
            .map(|week| h_flex().children(week.iter().map(|it| self.render_day(*it, cx))))
            .collect();
        v_flex()
            .key_context("Calendar")
            .debug_selector(|| "calendar".into())
            .track_focus(&self.focus_handle)
            .occlude()
            .elevation_2(cx)
            .p_2()
            .gap_1()
            .on_key_down(cx.listener(Self::press))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.take(Some(this.day), window, cx);
            }))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .child(
                h_flex()
                    .justify_between()
                    .child(earlier)
                    .child(Label::new(day.format("%B %Y").to_string()))
                    .child(later),
            )
            .child(h_flex().children(names))
            .children(weeks)
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Button::new("today", "Today")
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.take(Some(today()), window, cx);
                            })),
                    )
                    .when(self.chosen.is_some(), |row| {
                        row.child(
                            div().debug_selector(|| "no-date".into()).child(
                                Button::new("no-date", "No Date")
                                    .label_size(LabelSize::Small)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.take(None, window, cx);
                                    })),
                            ),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_month_has_whole_weeks() {
        for (day, first) in [
            ("2027-03-15", "2027-03-01"),
            ("2027-01-31", "2026-12-28"),
            ("2028-02-29", "2028-01-31"),
        ] {
            let days = days_around(day.parse().unwrap());
            assert_eq!(days.len(), 42);
            assert_eq!(days[0].to_string(), first);
            assert!(days.contains(&day.parse().unwrap()));
        }
    }

    #[test]
    fn test_dates_are_easy_to_read() {
        assert_eq!(readable("2027-03-05"), "5 Mar 2027");
        assert_eq!(readable("soon"), "soon");
    }
}
