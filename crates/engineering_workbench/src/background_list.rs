//! What agents do without a tab: a button in the status bar with a list.

use gpui::{
    DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Subscription, WeakEntity, actions,
};
use project::Project;
use ui::{Indicator, PopoverMenu, Tooltip, prelude::*};
use workspace::{
    HideStatusItem, StatusItemView, Workspace, item::ItemHandle, notifications::NotifyTaskExt as _,
};

use crate::{BackgroundDesigns, Design, JobStatus, Jobs, show};

actions!(
    engineering_workbench,
    [
        /// Shows what agents did with the designs of this project.
        OpenAgentActivity
    ]
);

/// Shows while there are jobs or designs without a tab.
pub struct BackgroundButton {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    _changes: [Subscription; 2],
}

struct ListedJob {
    id: u64,
    title: SharedString,
    state: String,
    can_stop: bool,
}

fn jobs_of(project: &Entity<Project>, cx: &mut App) -> Vec<ListedJob> {
    let jobs = Jobs::global(cx);
    let jobs = jobs.read(cx).iter();
    let jobs = jobs.filter(|job| job.is_of(project) && !job.status.is_finished());
    jobs.map(|job| ListedJob {
        id: job.id,
        title: format!("{} on {}", job.title, job.design).into(),
        state: match job.status {
            JobStatus::Waiting => "Waiting".into(),
            JobStatus::Stopping => "Stopping after this step".into(),
            _ => format!("{} of {} steps done", job.steps_done, job.steps),
        },
        can_stop: job.status != JobStatus::Stopping,
    })
    .collect()
}

fn designs_of(project: &Entity<Project>, cx: &mut App) -> Vec<Entity<Design>> {
    let designs = BackgroundDesigns::global(cx);
    designs.read(cx).of_project(project, cx)
}

fn observe<T: 'static>(cx: &mut Context<T>) -> [Subscription; 2] {
    let (jobs, designs) = (Jobs::global(cx), BackgroundDesigns::global(cx));
    [
        cx.observe(&jobs, |_, _, cx| cx.notify()),
        cx.observe(&designs, |_, _, cx| cx.notify()),
    ]
}

impl BackgroundButton {
    pub fn new(workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        Self {
            workspace: workspace.weak_handle(),
            project: workspace.project().clone(),
            _changes: observe(cx),
        }
    }
}

impl Render for BackgroundButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_jobs = !jobs_of(&self.project, cx).is_empty();
        if !has_jobs && designs_of(&self.project, cx).is_empty() {
            return div().hidden();
        }
        let (workspace, project) = (self.workspace.clone(), self.project.clone());
        div().debug_selector(|| "background-button".into()).child(
            PopoverMenu::new("background-list")
                .menu(move |_, cx| {
                    let (workspace, project) = (workspace.clone(), project.clone());
                    Some(cx.new(|cx| BackgroundList {
                        workspace,
                        project,
                        focus_handle: cx.focus_handle(),
                        _changes: observe(cx),
                    }))
                })
                .anchor(gpui::Anchor::BottomRight)
                .trigger_with_tooltip(
                    IconButton::new("background-button", IconName::ListTodo)
                        .icon_size(IconSize::Small)
                        .aria_label("Background Work")
                        .when(has_jobs, |button| {
                            button.indicator(Indicator::dot().color(Color::Info))
                        })
                        .indicator_border_color(Some(cx.theme().colors().status_bar_background)),
                    Tooltip::text("Background Work of Agents"),
                ),
        )
    }
}

impl StatusItemView for BackgroundButton {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        // It only shows while there is something that the person cannot see
        // anywhere else.
        None
    }
}

struct BackgroundList {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    focus_handle: FocusHandle,
    _changes: [Subscription; 2],
}

impl EventEmitter<DismissEvent> for BackgroundList {}

impl Focusable for BackgroundList {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn row(title: SharedString, state: String, button: Option<AnyElement>) -> impl IntoElement {
    h_flex()
        .justify_between()
        .gap_4()
        .child(
            v_flex()
                .min_w_0()
                .child(Label::new(title).truncate())
                .child(Label::new(state).size(LabelSize::Small).color(Color::Muted)),
        )
        .children(button)
}

impl Render for BackgroundList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let jobs = jobs_of(&self.project, cx).into_iter().map(|job| {
            let id = job.id;
            let button = job.can_stop.then(|| {
                let stop = IconButton::new(("stop-job", id as usize), IconName::Stop)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Stop"))
                    .on_click(move |_, _, cx| {
                        let stopped = Jobs::global(cx).update(cx, |jobs, cx| jobs.stop(id, cx));
                        if let Err(error) = stopped {
                            log::info!("job {id} was not stopped: {error}");
                        }
                    });
                div()
                    .debug_selector(|| format!("stop-job-{id}"))
                    .child(stop)
                    .into_any_element()
            });
            row(job.title, job.state, button)
        });
        let jobs: Vec<_> = jobs.collect();
        let designs = designs_of(&self.project, cx).into_iter().enumerate();
        let designs: Vec<_> = designs
            .map(|(index, design)| {
                let state = match design.read(cx).is_dirty(cx) {
                    true => "Unsaved changes",
                    false => "No unsaved changes",
                };
                let title = design.read(cx).project_path().path.as_unix_str().to_owned();
                let can_show = design.read(cx).kind().is_some();
                let button = IconButton::new(("show-design", index), IconName::ArrowUpRight)
                    .icon_size(IconSize::Small)
                    .tooltip(Tooltip::text("Show in a Tab"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let (workspace, design) = (this.workspace.clone(), design.clone());
                        let shown = window.spawn(cx, {
                            let workspace = workspace.clone();
                            async move |cx| show(&workspace, &design, cx).await
                        });
                        shown.detach_and_notify_err(workspace, window, cx);
                        cx.emit(DismissEvent);
                    }));
                let button = can_show.then(|| button.into_any_element());
                row(title.into(), state.into(), button)
            })
            .collect();
        let section =
            |title: &'static str| Label::new(title).size(LabelSize::Small).color(Color::Muted);
        v_flex()
            .id("background-list")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .elevation_2(cx)
            .w(rems(22.))
            .max_h(rems(28.))
            .overflow_y_scroll()
            .p_2()
            .gap_2()
            .when(jobs.is_empty() && designs.is_empty(), |list| {
                list.child(section("Nothing runs in the background."))
            })
            .when(!jobs.is_empty(), |list| {
                list.child(section("Jobs")).children(jobs)
            })
            .when(!designs.is_empty(), |list| {
                list.child(section("Open without a Tab")).children(designs)
            })
            .child(
                Button::new("agent-activity", "What Agents Did")
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|_, _, window, cx| {
                        cx.emit(DismissEvent);
                        window.dispatch_action(Box::new(OpenAgentActivity), cx);
                    })),
            )
    }
}
