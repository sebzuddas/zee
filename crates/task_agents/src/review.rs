//! The page where a person looks at the work of an agent, and accepts it or sends it
//! back.

use std::{path::Path, sync::Arc};

use acp_thread::Diff;
use anyhow::{Context as _, Result};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use editor::{
    Editor, EditorMode, HiddenUnstagedDiffHunkRenderer, MinimapVisibility, SizingBehavior,
};
use engineering_agent::{TaskCommand, commands_of_task};
use engineering_workbench::{has_workbench, open_in_background};
use gpui::{
    AppContext as _, AsyncWindowContext, Entity, EventEmitter, FocusHandle, Focusable, Image,
    ImageFormat, ObjectFit, Subscription, Task as Job, WeakEntity, Window, img,
};
use project::Project;
use project_tasks::{Run, RunState, Task, TaskAction, TaskRuns, TaskStore};
use ui::{Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{Item, MultiWorkspace, WorkbenchKind, Workspace, item::ItemEvent};

use crate::{
    accept::{Look, check_requirement, is_drawn, look},
    act,
    git_work::Change,
    reopen,
};

/// A longer text would make the page slow.
const LONGEST_TEXT: usize = 1024 * 1024;
const SHOWN_COMMANDS: usize = 100;

enum Content {
    Loading,
    Text(Entity<Editor>),
    Pictures {
        before: Vec<Drawing>,
        after: Vec<Drawing>,
    },
    Note(SharedString),
}

struct Drawing {
    label: SharedString,
    image: Arc<Image>,
}

struct ChangedFile {
    name: String,
    change: Change,
    content: Content,
}

pub(crate) struct ReviewView {
    run: Run,
    workspace: WeakEntity<Workspace>,
    store: Entity<TaskStore>,
    focus_handle: FocusHandle,
    comment: Entity<Editor>,
    warnings: Vec<String>,
    files: Option<Vec<ChangedFile>>,
    requirement: Option<(bool, SharedString)>,
    commands: Vec<TaskCommand>,
    /// What went wrong when the person wanted something.
    message: Option<SharedString>,
    is_busy: bool,
    _load: Job<()>,
    _action: Job<()>,
    _changes: Subscription,
}

/// Goes to the page about a task, next to the tasks of the project.
pub(crate) fn show(
    source: &Entity<Workspace>,
    run: Run,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    source.update_in(cx, |workspace, window, cx| {
        let open = workspace
            .items_of_type::<ReviewView>(cx)
            .find(|it| it.read(cx).run.task == run.task);
        if let Some(view) = open {
            workspace.reveal_item(&view, window, cx);
            view.update(cx, |view, cx| view.load(window, cx));
            return;
        }
        workspace.show_workbench(WorkbenchKind::Tasks, window, cx);
        let store = TaskStore::for_project(workspace.project(), cx);
        let weak = cx.weak_entity();
        let view = cx.new(|cx| ReviewView::new(run, weak, store, window, cx));
        workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    })
}

impl ReviewView {
    fn new(
        run: Run,
        workspace: WeakEntity<Workspace>,
        store: Entity<TaskStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let comment = cx.new(|cx| {
            let mut editor = Editor::auto_height(2, 8, window, cx);
            editor.set_placeholder_text("What should the agent change?", window, cx);
            editor
        });
        let runs = TaskRuns::global(cx);
        let changes = cx.observe_in(&runs, window, |this, runs, window, cx| {
            let run = runs.read(cx).run(&this.run.root, &this.run.task).cloned();
            let Some(run) = run else {
                // It was accepted or discarded.
                return cx.emit(ItemEvent::CloseItem);
            };
            let is_finished = this.run.is_in_turn && !run.is_in_turn;
            this.run = run;
            if is_finished {
                this.load(window, cx);
            }
            cx.notify();
        });
        let mut this = Self {
            run,
            workspace,
            store,
            focus_handle: cx.focus_handle(),
            comment,
            warnings: Vec::new(),
            files: None,
            requirement: None,
            commands: Vec::new(),
            message: None,
            is_busy: false,
            _load: Job::ready(()),
            _action: Job::ready(()),
            _changes: changes,
        };
        this.load(window, cx);
        this
    }

    fn task(&self, cx: &App) -> Option<Task> {
        let task = self.store.read(cx).task(&self.run.task);
        task.map(|it| it.task.clone())
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.files = None;
        self.warnings.clear();
        self.requirement = None;
        self._load = cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = Self::read(&this, cx).await {
                let shown = this.update(cx, |this, cx| {
                    this.message = Some(format!("{error:#}").into());
                    this.files.get_or_insert_default();
                    cx.notify();
                });
                shown.log_err();
            }
        });
        cx.notify();
    }

    async fn read(this: &WeakEntity<Self>, cx: &mut AsyncWindowContext) -> Result<()> {
        let (run, source, store, task) = this.read_with(cx, |this, cx| {
            let source = this.workspace.upgrade();
            (this.run.clone(), source, this.store.clone(), this.task(cx))
        })?;
        let source = source.context("The project was closed.")?;
        let windows = cx.update(|window, _| window.root::<MultiWorkspace>().flatten())?;
        let windows = windows.context("This window has no workspaces.")?;
        let commands = cx.update(|_, cx| commands_of_task(&run.root, &run.task, cx))?;
        let commands = commands.await.log_err().unwrap_or_default();
        let found = look(&source, &windows, &store, &run, cx).await?;
        let Look { git, preview, .. } = &found;
        let files = preview.files.iter().map(|(name, change)| ChangedFile {
            name: name.clone(),
            change: *change,
            content: Content::Loading,
        });
        let files: Vec<_> = files.collect();
        this.update(cx, |this, cx| {
            this.commands = commands;
            this.warnings = found.warnings();
            this.files = Some(files);
            cx.notify();
        })?;

        let copy = reopen(&source, &windows, &run, cx).await?;
        let of = |it: &Entity<Workspace>, cx: &AsyncWindowContext| {
            it.read_with(cx, |it, _| it.project().clone())
        };
        let (mine, theirs) = (of(&source, cx), of(&copy, cx));
        for (index, (name, change)) in preview.files.iter().enumerate() {
            let content = async {
                let before = git.read(&preview.base, name).await?;
                let after = git.read(&run.branch, name).await?;
                let opens = cx.update(|_, cx| {
                    let extension = Path::new(name).extension().and_then(|it| it.to_str());
                    extension.is_some_and(|it| has_workbench(it, cx))
                })?;
                if is_drawn(name) && opens {
                    let mut pictures = [Vec::new(), Vec::new()];
                    if *change != Change::Added {
                        pictures[0] = draw(&mine, &git.top.join(name), cx).await?;
                    }
                    if *change != Change::Deleted {
                        pictures[1] = draw(&theirs, &run.checkout.join(name), cx).await?;
                    }
                    let [before, after] = pictures;
                    return Ok(Content::Pictures { before, after });
                }
                compare(name, before, after, &mine, cx)
            };
            let content: Result<Content> = content.await;
            let content = content.unwrap_or_else(|error| {
                Content::Note(format!("This cannot be shown here. {error:#}").into())
            });
            this.update(cx, |this, cx| {
                let file = this.files.as_mut().and_then(|it| it.get_mut(index));
                if let Some(file) = file {
                    file.content = content;
                }
                cx.notify();
            })?;
        }

        if let Some(task) = task {
            let checked = check_requirement(&copy, &task, &run, cx).await;
            let checked = match checked {
                Ok(checked) => checked,
                Err(error) => Some((false, format!("It could not be checked. {error:#}"))),
            };
            this.update(cx, |this, cx| {
                this.requirement = checked.map(|(passed, note)| (passed, note.into()));
                cx.notify();
            })?;
        }
        Ok(())
    }

    fn act(&mut self, action: TaskAction, window: &mut Window, cx: &mut Context<Self>) {
        let (workspace, id) = (self.workspace.clone(), self.run.task.clone());
        let is_sent = matches!(action, TaskAction::SendBack(_));
        self.message = None;
        self.is_busy = true;
        // Accepting looks at all tabs, and so at this one.
        self._action = cx.spawn_in(window, async move |this, cx| {
            let acted = workspace.update_in(cx, |workspace, window, cx| {
                act(action, id, workspace, window, cx)
            });
            let acted = match acted {
                Ok(acted) => acted.await,
                Err(closed) => Err(closed),
            };
            let shown = this.update_in(cx, |this, window, cx| {
                this.is_busy = false;
                match acted {
                    Ok(()) if is_sent => this.comment.update(cx, |it, cx| it.clear(window, cx)),
                    Ok(()) => {}
                    Err(error) => this.message = Some(format!("{error:#}").into()),
                }
                cx.notify();
            });
            if let Err(closed) = shown {
                log::debug!("the review closed: {closed}");
            }
        });
        cx.notify();
    }

    fn send_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let comment = self.comment.read(cx).text(cx).trim().to_owned();
        if comment.is_empty() {
            self.message = Some("Write what the agent should change first.".into());
            return cx.notify();
        }
        self.act(TaskAction::SendBack(comment), window, cx);
    }

    fn open_design(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (workspace, run) = (self.workspace.clone(), self.run.clone());
        let file = run.checkout.join(name);
        self._action = cx.spawn_in(window, async move |this, cx| {
            let opened = async {
                let source = workspace.upgrade().context("The project was closed.")?;
                let windows = cx.update(|window, _| window.root::<MultiWorkspace>().flatten())?;
                let windows = windows.context("This window has no workspaces.")?;
                let copy = reopen(&source, &windows, &run, cx).await?;
                windows.update_in(cx, |windows, window, cx| {
                    windows.activate(copy.clone(), None, window, cx);
                    copy.update(cx, |copy, cx| copy.go_to_file(file, window, cx));
                })
            };
            if let Err(error) = opened.await {
                let shown = this.update(cx, |this, cx| {
                    this.message = Some(format!("{error:#}").into());
                    cx.notify();
                });
                shown.log_err();
            }
        });
    }

    fn render_head(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.task(cx).map(|it| it.title).unwrap_or_default();
        let into = self.run.base_branch.as_deref().unwrap_or("the project");
        let origin = format!(
            "{} on {}, goes into {into}",
            self.run.agent.name, self.run.branch
        );
        let is_blocked = self.run.is_in_turn || self.is_busy;
        let accept = Button::new("accept-work", "Accept")
            .style(ButtonStyle::Filled)
            .disabled(is_blocked || self.files.is_none())
            .tooltip(Tooltip::text(
                "Take this work into your files and finish the task",
            ))
            .on_click(cx.listener(|this, _, window, cx| {
                this.act(TaskAction::Accept, window, cx);
            }));
        let conversation = Button::new("show-conversation", "Show Conversation")
            .on_click(cx.listener(|this, _, window, cx| this.act(TaskAction::Show, window, cx)));
        let reload = IconButton::new("reload-review", IconName::RotateCw)
            .icon_size(IconSize::Small)
            .disabled(is_blocked)
            .tooltip(Tooltip::text("Look Again"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.message = None;
                this.load(window, cx);
            }));
        h_flex()
            .w_full()
            .gap_2()
            .items_start()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(Headline::new(format!("{}: {title}", self.run.task)))
                    .child(
                        Label::new(origin)
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    ),
            )
            .child(reload)
            .child(conversation)
            .child(div().debug_selector(|| "accept-work".into()).child(accept))
    }

    fn render_comment(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let send = Button::new("send-back", "Send Back")
            .style(ButtonStyle::Outlined)
            .disabled(self.run.is_in_turn || self.is_busy)
            .tooltip(Tooltip::text(
                "The agent goes on in the same conversation with this comment",
            ))
            .on_click(cx.listener(|this, _, window, cx| this.send_back(window, cx)));
        h_flex()
            .w_full()
            .gap_2()
            .items_end()
            .child(
                div()
                    .debug_selector(|| "review-comment".into())
                    .flex_1()
                    .min_w_0()
                    .p_2()
                    .rounded_sm()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .child(self.comment.clone()),
            )
            .child(div().debug_selector(|| "send-back".into()).child(send))
    }

    fn render_file(
        &self,
        index: usize,
        file: &ChangedFile,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (change, color) = match file.change {
            Change::Added => ("New", Color::Created),
            Change::Changed => ("Changed", Color::Modified),
            Change::Deleted => ("Deleted", Color::Deleted),
        };
        let extension = Path::new(&file.name).extension();
        let extension = extension.and_then(|it| it.to_str());
        let opens = extension.is_some_and(|it| has_workbench(it, cx));
        let label = match opens {
            true => "Open Design",
            false => "Open File",
        };
        let name = file.name.clone();
        let open = Button::new(("open-file", index), label)
            .label_size(LabelSize::Small)
            .tooltip(Tooltip::text("Open the version of the agent in its folder"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_design(&name, window, cx);
            }));
        let border = cx.theme().colors().border_variant;
        let note = |text: SharedString| Label::new(text).color(Color::Muted);
        let content = match &file.content {
            Content::Loading => note("Loading…".into()).into_any_element(),
            Content::Note(text) => note(text.clone()).into_any_element(),
            Content::Text(editor) => div().w_full().child(editor.clone()).into_any_element(),
            Content::Pictures { before, after } => {
                let side = |label: &'static str, pictures: &[Drawing]| {
                    let pictures = pictures.iter().map(|picture| {
                        let label = Label::new(picture.label.clone());
                        v_flex()
                            .w_full()
                            .child(label.size(LabelSize::XSmall).color(Color::Muted))
                            .child(
                                img(picture.image.clone())
                                    .w_full()
                                    .object_fit(ObjectFit::Contain),
                            )
                    });
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
                        .children(pictures)
                };
                h_flex()
                    .debug_selector(move || format!("review-pictures-{index}"))
                    .w_full()
                    .items_start()
                    .gap_2()
                    .when(!before.is_empty(), |it| it.child(side("Now", before)))
                    .when(!after.is_empty(), |it| it.child(side("After", after)))
                    .into_any_element()
            }
        };
        v_flex()
            .debug_selector(move || format!("review-file-{index}"))
            .w_full()
            .flex_none()
            .rounded_sm()
            .border_1()
            .border_color(border)
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .border_b_1()
                    .border_color(border)
                    .child(Label::new(file.name.clone()))
                    .child(Label::new(change).size(LabelSize::Small).color(color))
                    .child(div().flex_1())
                    .when(file.change != Change::Deleted, |it| it.child(open)),
            )
            .child(div().w_full().p_2().child(content))
    }

    fn render_commands(&self) -> Option<impl IntoElement> {
        if self.commands.is_empty() {
            return None;
        }
        let extra = self.commands.len().saturating_sub(SHOWN_COMMANDS);
        let lines = self.commands.iter().skip(extra).map(|it| {
            let design = it.design.file_name().unwrap_or_default().to_string_lossy();
            Label::new(format!("{design}: {}", it.text))
                .size(LabelSize::Small)
                .color(Color::Muted)
                .truncate()
        });
        let heading = match extra {
            0 => "Commands That Changed Designs".to_owned(),
            _ => format!("The Last {SHOWN_COMMANDS} Commands That Changed Designs"),
        };
        Some(
            v_flex()
                .debug_selector(|| "review-commands".into())
                .w_full()
                .gap_0p5()
                .child(Label::new(heading))
                .children(lines),
        )
    }
}

/// Pictures of a design as it is on the disk.
async fn draw(
    project: &Entity<Project>,
    file: &Path,
    cx: &mut AsyncWindowContext,
) -> Result<Vec<Drawing>> {
    let path = project.read_with(cx, |project, cx| {
        project.project_path_for_absolute_path(file, cx)
    });
    let path = path.context("It is not in this project.")?;
    let session = open_in_background(project, path, cx).await?;
    session.update(cx, |it, cx| it.check_disk(cx)).await?;
    let pictures = session.update(cx, |it, cx| it.pictures(None, None, cx));
    let pictures = pictures.await?.into_iter().map(|picture| {
        let format = ImageFormat::from_mime_type(&picture.mime_type);
        let format = format.context("The picture has a format that Zee does not know.")?;
        let bytes = BASE64_STANDARD.decode(&picture.data)?;
        Ok(Drawing {
            // Engines put lines around the names of views.
            label: picture.label.trim_matches(['-', ' ']).to_owned().into(),
            image: Arc::new(Image::from_bytes(format, bytes)),
        })
    });
    pictures.collect()
}

/// The lines of a text that changed.
fn compare(
    name: &str,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
    project: &Entity<Project>,
    cx: &mut AsyncWindowContext,
) -> Result<Content> {
    let text = |bytes: Option<Vec<u8>>| match bytes {
        None => Some(None),
        Some(bytes) if bytes.len() > LONGEST_TEXT || bytes.contains(&0) => None,
        Some(bytes) => String::from_utf8(bytes).ok().map(Some),
    };
    let (Some(before), Some(after)) = (text(before), text(after)) else {
        let note = "This file is not a text, or too long to compare here.";
        return Ok(Content::Note(note.into()));
    };
    cx.update(|window, cx| {
        let languages = project.read(cx).languages().clone();
        let after = after.unwrap_or_default();
        let diff = cx.new(|_| Diff::finalized(name.to_owned(), before, after, languages));
        let lines = diff.update(cx, |diff, cx| diff.multibuffer(cx));
        let editor = cx.new(|cx| {
            let mode = EditorMode::Full {
                scale_ui_elements_with_buffer_font_size: false,
                show_active_line_background: false,
                sizing_behavior: SizingBehavior::SizeByContent,
            };
            let mut editor = Editor::new(mode, lines, None, window, cx);
            editor.set_show_gutter(false, cx);
            editor.disable_diagnostics(cx);
            editor.disable_expand_excerpt_buttons(cx);
            editor.set_show_vertical_scrollbar(false, cx);
            editor.set_minimap_visibility(MinimapVisibility::Disabled, window, cx);
            editor.set_forbid_vertical_scroll(true);
            editor.set_show_indent_guides(false, cx);
            editor.set_read_only(true);
            editor.set_show_bookmarks(false, cx);
            editor.set_show_breakpoints(false, cx);
            editor.set_show_code_actions(false, cx);
            editor.set_show_git_diff_gutter(false, cx);
            editor.set_expand_all_diff_hunks(cx);
            editor.set_diff_hunk_renderer(Some(Arc::new(HiddenUnstagedDiffHunkRenderer)), cx);
            // The multibuffer does not keep what it was made from.
            editor.register_addon(KeepsDiff(diff));
            editor
        });
        Content::Text(editor)
    })
}

struct KeepsDiff(#[allow(dead_code)] Entity<Diff>);

impl editor::Addon for KeepsDiff {
    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl EventEmitter<ItemEvent> for ReviewView {}

impl Focusable for ReviewView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for ReviewView {
    type Event = ItemEvent;

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Diff))
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        format!("Review {}", self.run.task).into()
    }

    fn to_item_events(event: &Self::Event, emit: &mut dyn FnMut(ItemEvent)) {
        emit(*event)
    }
}

impl Render for ReviewView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut warnings: Vec<SharedString> = self.message.clone().into_iter().collect();
        if self.run.is_in_turn {
            warnings.push("The agent works on this now.".into());
        } else if self.run.state != RunState::Ready {
            warnings.push("The agent did not say that it is done.".into());
        }
        let problem = self.run.problem.clone().map(SharedString::from);
        let others = self.warnings.iter().map(SharedString::from);
        for warning in problem.into_iter().chain(others) {
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
        let warnings = warnings.into_iter().enumerate().map(|(index, text)| {
            h_flex()
                .debug_selector(move || format!("review-warning-{index}"))
                .w_full()
                .px_2()
                .py_1()
                .gap_2()
                .rounded_sm()
                .bg(cx.theme().status().warning_background)
                .child(
                    Icon::new(IconName::Warning)
                        .size(IconSize::Small)
                        .color(Color::Warning),
                )
                .child(div().flex_1().min_w_0().child(Label::new(text)))
        });
        let warnings: Vec<_> = warnings.collect();
        let requirement = self.requirement.clone().map(|(passed, note)| {
            let (icon, color) = match passed {
                true => (IconName::Check, Color::Success),
                false => (IconName::Close, Color::Error),
            };
            let name = self.task(cx).and_then(|it| it.context.requirement);
            h_flex()
                .debug_selector(|| "review-requirement".into())
                .gap_2()
                .child(Icon::new(icon).size(IconSize::Small).color(color))
                .child(Label::new(format!("{}: {note}", name.unwrap_or_default())))
        });
        let empty = match &self.files {
            None => Some("Looking at the work…"),
            Some(files) if files.is_empty() && self.message.is_none() => {
                Some("The agent changed no files.")
            }
            Some(_) => None,
        };
        let files = self.files.iter().flatten().enumerate();
        let files: Vec<_> = files
            .map(|(index, file)| self.render_file(index, file, cx).into_any_element())
            .collect();
        v_flex()
            .id("review")
            .debug_selector(|| "review".into())
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .bg(cx.theme().colors().editor_background)
            .p_4()
            .gap_3()
            .child(self.render_head(cx))
            .children(warnings)
            .children(self.run.summary.clone().map(Label::new))
            .children(requirement)
            .child(self.render_comment(cx))
            .children(empty.map(|it| Label::new(it).color(Color::Muted)))
            .children(files)
            .children(self.render_commands())
    }
}
