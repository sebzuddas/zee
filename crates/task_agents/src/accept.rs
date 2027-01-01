//! Takes the work of an agent into the files of the person, once they agree.

use std::{cell::RefCell, path::Path, rc::Rc};

use anyhow::{Context as _, Result, bail, ensure};
use collections::HashSet;
use engineering_workbench::{
    BackgroundDesigns, RequirementKeeper, has_workbench, open_in_background,
};
use gpui::{App, AsyncWindowContext, Entity, Global, PromptLevel};
use project_tasks::{Run, Task, TaskRuns, TaskStore, open_project};
use workspace::{MultiWorkspace, WorkbenchKind, Workspace};

use crate::{
    TaskKey, close, forget,
    git_work::{Git, Keep, Preview},
    go_on, listed, reopen, store_of, workspace_of,
};

/// The work that goes into a project now. A second click must not start it again.
#[derive(Default)]
struct Accepting(Rc<RefCell<HashSet<TaskKey>>>);

impl Global for Accepting {}

struct AcceptingGuard {
    all: Rc<RefCell<HashSet<TaskKey>>>,
    key: TaskKey,
}

impl Drop for AcceptingGuard {
    fn drop(&mut self) {
        self.all.borrow_mut().remove(&self.key);
    }
}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(Accepting::default());
}

/// What accepting work would do, and what stands in its way.
#[derive(Clone, Debug)]
pub(crate) struct Look {
    pub git: Git,
    pub preview: Preview,
    /// What only the person can solve.
    obstacle: Option<String>,
    /// Changes of the person in the same files that are not committed.
    uncommitted: Vec<String>,
    /// Files of which only one version can stay.
    choose: Vec<String>,
    /// Texts that were changed in the same place.
    combine: Vec<String>,
}

impl Look {
    /// What the person should know before they accept.
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::from_iter(self.obstacle.clone());
        if !self.uncommitted.is_empty() {
            let files = self.uncommitted.join(", ");
            warnings.push(format!(
                "You have changes that are not committed in {files}."
            ));
        }
        if !self.choose.is_empty() {
            let files = self.choose.join(", ");
            warnings.push(format!(
                "You and the agent both changed {files}. Zee asks which version to keep."
            ));
        }
        if !self.combine.is_empty() {
            let files = self.combine.join(", ");
            warnings.push(format!(
                "You and the agent changed the same lines in {files}. The agent can combine \
                 them."
            ));
        }
        warnings
    }
}

/// A design that cannot be put together from the lines of two versions.
pub(crate) fn is_drawn(file: &str) -> bool {
    let extension = Path::new(file).extension().and_then(|it| it.to_str());
    let kinds = [WorkbenchKind::MechanicalCad, WorkbenchKind::ElectricalCad];
    extension.is_some() && kinds.iter().any(|it| it.accepts_extension(extension))
}

/// The files with changes in a window that are not on the disk.
fn unsaved(workspace: &Entity<Workspace>, root: &Path, git: &Git, cx: &mut App) -> Vec<String> {
    let designs = BackgroundDesigns::global(cx);
    let project = workspace.read(cx).project().clone();
    let items = workspace.read(cx).items(cx);
    let items = items.filter(|it| it.is_dirty(cx));
    let paths = items.filter_map(|it| it.project_path(cx));
    let mut paths: Vec<_> = paths.collect();
    for design in designs.read(cx).of_project(&project, cx) {
        let design = design.read(cx);
        let session = design.session();
        if session.is_some_and(|it| it.read(cx).has_unsaved_changes()) {
            paths.push(design.project_path().clone());
        }
    }
    let project = project.read(cx);
    let paths = paths.iter().filter_map(|it| project.absolute_path(it, cx));
    let mut names: Vec<_> = paths.filter_map(|it| git.name_of(&it, root)).collect();
    names.sort();
    names.dedup();
    names
}

pub(crate) async fn look(
    source: &Entity<Workspace>,
    windows: &Entity<MultiWorkspace>,
    store: &Entity<TaskStore>,
    run: &Run,
    cx: &mut AsyncWindowContext,
) -> Result<Look> {
    let is_in_turn = cx.update(|_, cx| {
        let runs = TaskRuns::global(cx).read(cx);
        let run = runs.run(&run.root, &run.task);
        run.map(|it| it.is_in_turn)
    })?;
    let is_in_turn = is_in_turn.context("This work is not there any more.")?;
    ensure!(!is_in_turn, "The agent still works on this.");
    let git = Git::of(&run.root).await?;
    let git = git.context("The project is not under version control any more.")?;
    let theirs = Git::of(&run.checkout).await?;
    let theirs = theirs.context("The folder of this task is gone.")?;
    let (title, tasks_folder) = store.read_with(cx, |store, _| {
        let task = store.task(&run.task);
        let title = task.map(|it| it.task.title.clone()).unwrap_or_default();
        (title, store.tasks_folder())
    });
    let (mine, in_copy) = cx.update(|_, cx| {
        let copy = workspace_of(windows, &run.folder, cx);
        let copy = copy.map(|it| unsaved(&it, &run.folder, &git, cx));
        (unsaved(source, &run.root, &git, cx), copy)
    })?;
    // The person can have changed something there too.
    let message = format!("{}: {title}", run.task);
    theirs.commit_for_agent(&message, &tasks_folder).await?;
    ensure!(
        !theirs.is_merging().await?,
        "The agent has to combine both versions first. Let it continue."
    );

    let preview = git.preview(&run.branch).await?;
    let is_changed = |it: &String| preview.files.iter().any(|(name, _)| name == it);
    let all_uncommitted = git.uncommitted(&tasks_folder).await?;
    let mut uncommitted: Vec<_> = all_uncommitted.into_iter().filter(&is_changed).collect();
    let mine: Vec<_> = mine.into_iter().filter(&is_changed).collect();
    let in_copy = in_copy.unwrap_or_default();
    let branch = git.branch().await?;
    let mut obstacle = None;
    if branch != run.base_branch {
        let wanted = run.base_branch.as_deref().unwrap_or("a commit");
        obstacle = Some(format!(
            "The work on {} started from {wanted}, but {} is checked out in the project now. \
             Switch back to {wanted} first.",
            run.task,
            branch.as_deref().unwrap_or("something else")
        ));
    } else if git.is_merging().await? {
        obstacle = Some("You have a merge that is not finished. Finish it first.".into());
    } else if !in_copy.is_empty() {
        let files = in_copy.join(", ");
        obstacle = Some(format!(
            "{files} has changes in the folder of {} that are not saved. Save them there, or \
             let the agent continue.",
            run.task
        ));
    } else if !mine.is_empty() {
        obstacle = Some(format!("Save your changes to {} first.", mine.join(", ")));
    } else {
        // Git would write over files that it ignores without a word.
        for (file, change) in &preview.files {
            let is_new = *change == crate::git_work::Change::Added;
            if is_new
                && !preview.shared.contains(file)
                && !uncommitted.contains(file)
                && smol::fs::symlink_metadata(git.top.join(file)).await.is_ok()
            {
                obstacle = Some(format!(
                    "The project has another {file} already, which is not under version \
                     control. Move it away first."
                ));
            }
        }
        let staged = git.staged().await?;
        let staged: Vec<_> = staged
            .into_iter()
            .filter(|it| !uncommitted.contains(it))
            .collect();
        if obstacle.is_none() && !staged.is_empty() {
            obstacle = Some(format!(
                "You have staged changes in {}. Commit or unstage them first.",
                staged.join(", ")
            ));
        }
    }
    uncommitted.sort();

    let (mut choose, mut combine) = (Vec::new(), Vec::new());
    for file in &preview.conflicts {
        let ours = git.read("HEAD", file).await?;
        let theirs = git.read(&run.branch, file).await?;
        let is_text = [&ours, &theirs]
            .iter()
            .all(|it| it.as_ref().is_some_and(|it| !it.contains(&0)));
        match is_text && !is_drawn(file) {
            true => combine.push(file.clone()),
            false => choose.push(file.clone()),
        }
    }
    Ok(Look {
        git,
        preview,
        obstacle,
        uncommitted,
        choose,
        combine,
    })
}

/// What a check of the requirement of a task says about the work. None if there is
/// nothing to measure.
pub(crate) async fn check_requirement(
    copy: &Entity<Workspace>,
    task: &Task,
    run: &Run,
    cx: &mut AsyncWindowContext,
) -> Result<Option<(bool, String)>> {
    let context = &task.context;
    let (Some(requirement), Some(system)) = (&context.requirement, &context.system) else {
        return Ok(None);
    };
    let checked = cx.update(|_, cx| {
        let keeper = RequirementKeeper::get(cx)?;
        let project = copy.read(cx).project().clone();
        let file = run.folder.join(system);
        let path = project.read(cx).project_path_for_absolute_path(&file, cx)?;
        Some((keeper.check)(
            project,
            path,
            requirement.clone().into(),
            cx,
        ))
    })?;
    match checked {
        Some(checked) => checked.await,
        None => bail!("{system} is not in the folder of this task."),
    }
}

/// Takes finished work into a project that wants no review. If that is not possible,
/// the work waits for the person, and the task says why.
pub(crate) fn by_itself(root: &Path, task: &str, cx: &mut App) {
    let runs = TaskRuns::global(cx);
    if !runs.read(cx).accepts_by_itself(root) {
        return;
    }
    let Some(run) = runs.read(cx).run(root, task).cloned() else {
        return;
    };
    let Some(((window, source), store)) = open_project(root, cx).zip(store_of(root, cx)) else {
        return;
    };
    // This ends the watcher of the conversation, so it cannot be a part of it.
    cx.spawn(async move |cx| {
        let accepted = window.update(cx, |_, window, cx| {
            let windows = window.root::<MultiWorkspace>().flatten();
            let run = run.clone();
            window.spawn(cx, async move |cx| {
                let windows = windows.context("This window has no workspaces.")?;
                accept(&source, &windows, &store, &run, true, cx).await
            })
        });
        let accepted = match accepted {
            Ok(accepted) => accepted.await,
            Err(closed) => Err(closed),
        };
        if let Err(error) = accepted {
            runs.update(cx, |runs, cx| {
                let why = format!("Not accepted automatically. {error:#}");
                let change = |it: &mut Run| it.problem = Some(why);
                runs.change(&run.root, &run.task, change, cx);
            });
        }
    })
    .detach();
}

/// Merges the work on a task and finishes the task. Asks the person what only they
/// can decide, except when nobody is there.
pub(crate) async fn accept(
    source: &Entity<Workspace>,
    windows: &Entity<MultiWorkspace>,
    store: &Entity<TaskStore>,
    run: &Run,
    is_by_itself: bool,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let key = (run.root.clone(), run.task.clone());
    let all = cx.update(|_, cx| cx.global::<Accepting>().0.clone())?;
    ensure!(
        all.borrow_mut().insert(key.clone()),
        "This work is being accepted already."
    );
    let _guard = AcceptingGuard { all, key };

    let tasks_folder = store.read_with(cx, |store, _| store.tasks_folder());
    let mut look_now = look(source, windows, store, run, cx).await?;
    if let Some(obstacle) = look_now.obstacle {
        bail!(obstacle);
    }
    if is_by_itself {
        if let Some(warning) = look_now.warnings().into_iter().next() {
            bail!(warning);
        }
        let shown = windows.read_with(cx, |windows, cx| {
            let project = windows.workspace().read(cx).project().read(cx);
            let folder = project.visible_worktrees(cx).next();
            folder.is_some_and(|it| it.read(cx).abs_path().starts_with(&run.checkout))
        });
        ensure!(!shown, "You were looking at the folder of the agent.");
    }
    if !look_now.uncommitted.is_empty() {
        let files = look_now.git.uncommitted(&tasks_folder).await?;
        let question = "You have changes in the same files that are not committed.";
        let detail = format!(
            "Zee can commit your work first, so that nothing is lost. That commits:\n\n{}",
            listed(&files)
        );
        let answers = ["Commit Them First", "Cancel"];
        if ask(question, &detail, &answers, cx).await? != Some(0) {
            return Ok(());
        }
        let message = format!("Work before {} is accepted", run.task);
        look_now.git.commit(&message, &tasks_folder).await?;
        look_now = look(source, windows, store, run, cx).await?;
        if let Some(obstacle) = look_now.obstacle {
            bail!(obstacle);
        }
        ensure!(
            look_now.uncommitted.is_empty(),
            "These files changed again: {}",
            look_now.uncommitted.join(", ")
        );
    }

    let mut keep = Vec::new();
    for file in &look_now.choose {
        let question = format!("You and the agent both changed {file}.");
        let detail = "Only one version can stay. The other one is still in the history of git.";
        let answers = ["Use the Agent's Version", "Keep Mine", "Cancel"];
        keep.push(match ask(&question, detail, &answers, cx).await? {
            Some(0) => (file.clone(), Keep::Agents),
            Some(1) => (file.clone(), Keep::Mine),
            _ => return Ok(()),
        });
    }
    if !look_now.combine.is_empty() {
        let question = "You and the agent changed the same lines.";
        let detail = format!(
            "The agent can combine both versions in its own folder. You review the result \
             before it reaches your files.\n\n{}",
            listed(&look_now.combine)
        );
        if ask(question, &detail, &["Ask the Agent", "Cancel"], cx).await? != Some(0) {
            return Ok(());
        }
    }
    let designs = look_now.preview.shared.iter().filter(|file| {
        let is_chosen = look_now.choose.contains(file);
        let extension = Path::new(file.as_str()).extension();
        let extension = extension.and_then(|it| it.to_str());
        let opens = extension.map(|it| cx.update(|_, cx| has_workbench(it, cx)));
        !is_chosen && matches!(opens, Some(Ok(true)))
    });
    let designs: Vec<_> = designs.cloned().collect();
    if !look_now.preview.conflicts.is_empty() || !designs.is_empty() {
        // What comes of it is made and looked at in the folder of the agent first.
        let theirs = Git::of(&run.checkout).await?;
        let theirs = theirs.context("The folder of this task is gone.")?;
        let head = look_now
            .git
            .head()
            .await?
            .context("Nothing is committed.")?;
        let message = format!("Bring the latest work into {}", run.task);
        let is_combined = theirs.bring_in(&head, &message, &keep).await?;
        cx.update(|_, cx| {
            TaskRuns::global(cx).update(cx, |runs, cx| {
                runs.change(&run.root, &run.task, |it| it.base = head, cx);
            });
        })?;
        if !is_combined {
            let message = format!(
                "The project changed while you worked. These files have both versions in them \
                 now, with the marks of git around them: {}. Combine them so that the changes \
                 of both sides work, remove the marks, and call `finish_task` again.",
                look_now.combine.join(", ")
            );
            return go_on(source, windows, store, run, message, cx).await;
        }
        let copy = reopen(source, windows, run, cx).await?;
        for file in &designs {
            opens(&copy, &theirs, file, cx).await.with_context(|| {
                format!("{file} does not open with the changes of both sides. Send it back.")
            })?;
        }
    }

    let task = store.read_with(cx, |store, _| {
        let task = store.task(&run.task).context("This task is gone.")?;
        anyhow::Ok(task.task.clone())
    })?;
    if is_by_itself {
        let copy = reopen(source, windows, run, cx).await?;
        let checked = check_requirement(&copy, &task, run, cx).await;
        let checked = checked.context("Its requirement could not be checked.")?;
        if let Some((false, note)) = checked {
            bail!("The check of its requirement failed: {note}");
        }
    }
    let git = &look_now.git;
    if !look_now.preview.files.is_empty() {
        let mut message = format!("{}: {}", run.task, task.title);
        if let Some(summary) = &run.summary {
            message += &format!("\n\n{summary}");
        }
        message += &format!("\n\nDone by {} and accepted in Zee.", run.agent.name);
        // Nobody has looked at it, so no program that the agent could have changed runs.
        git.merge(&run.branch, &message, !is_by_itself).await?;
    }
    ensure!(
        git.preview(&run.branch).await?.files.is_empty(),
        "The agent changed something meanwhile. Review it again."
    );
    let changed = store.update(cx, |store, cx| {
        let status = store.done_status();
        store.change(
            &run.task,
            |it| {
                it.status = status.unwrap_or_else(|| it.status.clone());
                it.context.branch = None;
            },
            cx,
        )
    });
    changed.await?;
    if !close(windows, run, cx).await? {
        return Ok(());
    }
    git.remove(&run.checkout, &run.branch).await?;
    forget(run, cx)
}

async fn ask(
    question: &str,
    detail: &str,
    answers: &[&str],
    cx: &mut AsyncWindowContext,
) -> Result<Option<usize>> {
    let answer = cx.update(|window, cx| {
        window.prompt(PromptLevel::Info, question, Some(detail), answers, cx)
    })?;
    Ok(answer.await.ok())
}

/// Lets the engine of a design say whether it can still read it.
async fn opens(
    copy: &Entity<Workspace>,
    git: &Git,
    file: &str,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let project = copy.read_with(cx, |copy, _| copy.project().clone());
    let path = project.read_with(cx, |project, cx| {
        project.project_path_for_absolute_path(&git.top.join(file), cx)
    });
    let Some(path) = path else {
        return Ok(());
    };
    let session = open_in_background(&project, path, cx).await?;
    session.update(cx, |it, cx| it.check_disk(cx)).await
}
