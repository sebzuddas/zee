//! The tasks of a project: its task files, and the comments in its code. Other
//! programs can change the files at any time, so every change reads its file first.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use collections::{BTreeMap, HashMap, HashSet};
use engineering_engine::EngineSession;
use engineering_workbench::run_in_background;
use fs::{Fs, RemoveOptions};
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EntityId, Global, Subscription, Task as Job,
    WeakEntity,
};
use language::Point;
use project::{Project, ProjectPath, WorktreeId};
use serde_json::json;
use time::{OffsetDateTime, macros::format_description};
use worktree::PathChange;

use crate::{
    comments::{self, CodeComment, Comments},
    task_file::{self, Task},
};

const STATUSES: [&str; 4] = ["To Do", "In Progress", "In Review", "Done"];
const FOLDERS: [&str; 2] = ["backlog", ".backlog"];
const ROOT_CONFIG: &str = "backlog.config.yml";
/// Files that change together are read once.
const WATCH_LATENCY: Duration = Duration::from_millis(150);
/// How many source files are read at once.
const READERS: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct StoredTask {
    pub task: Task,
    pub path: PathBuf,
    text: Arc<str>,
}

/// How a project keeps its tasks.
#[derive(Clone, Debug, PartialEq)]
struct Config {
    folder: PathBuf,
    statuses: Vec<String>,
    prefix: String,
    /// The first task writes it.
    is_missing: bool,
}

/// One step to undo.
enum Change {
    /// The files with what was and what is in them. Nothing if there is no file.
    Files(Vec<FileChange>, Option<NamedComment>),
    /// The work breakdown structure has its own history.
    Breakdown(Entity<EngineSession>, PathBuf),
}

#[derive(Clone)]
struct FileChange {
    path: PathBuf,
    before: Option<Arc<str>>,
    after: Option<Arc<str>>,
}

#[derive(Clone)]
struct NamedComment {
    path: PathBuf,
    row: u32,
    before: String,
    after: String,
}

struct Loaded {
    config: Config,
    tasks: Vec<StoredTask>,
    problems: Vec<String>,
}

pub struct TaskStore {
    project: WeakEntity<Project>,
    fs: Arc<dyn Fs>,
    worktree: Option<WorktreeId>,
    root: PathBuf,
    config: Config,
    tasks: Vec<StoredTask>,
    /// Files that cannot be read as tasks, and why.
    problems: Vec<String>,
    comments: Comments,
    are_comments_read: bool,
    undo: Vec<Change>,
    redo: Vec<Change>,
    /// Changes of files happen one after another.
    queue: Arc<futures::lock::Mutex<()>>,
    watched: Option<PathBuf>,
    _watch: Job<()>,
    _load: Job<()>,
    _read_comments: Job<()>,
    _project_events: Subscription,
}

#[derive(Default)]
struct Stores(HashMap<EntityId, WeakEntity<TaskStore>>);

impl Global for Stores {}

fn now() -> String {
    let format = format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z");
    // The format has nothing that can be missing in a time.
    OffsetDateTime::now_utc().format(format).unwrap_or_default()
}

/// The number of a task, such as 12 in TASK-12 and in TASK-12.1.
fn number(id: &str) -> Option<u32> {
    id.rsplit_once('-')?.1.split('.').next()?.parse().ok()
}

/// Tasks in the order of their numbers.
pub fn id_order(id: &str) -> Vec<u32> {
    let numbers = id.rsplit_once('-').map_or("", |(_, it)| it).split('.');
    numbers.map(|it| it.parse().unwrap_or(u32::MAX)).collect()
}

fn read_config(text: &str, folder: PathBuf) -> Config {
    let fields: serde_yaml::Value = serde_yaml::from_str(text).unwrap_or_default();
    let statuses = fields.get("statuses").and_then(|it| it.as_sequence());
    let statuses: Vec<_> = statuses
        .into_iter()
        .flatten()
        .filter_map(|it| it.as_str().map(str::to_owned))
        .collect();
    let prefix = fields.get("task_prefix").and_then(|it| it.as_str());
    Config {
        folder,
        statuses: match statuses.is_empty() {
            // What Backlog.md takes without a setting.
            true => vec!["To Do".into(), "In Progress".into(), "Done".into()],
            false => statuses,
        },
        prefix: prefix.unwrap_or("task").to_uppercase(),
        is_missing: false,
    }
}

async fn find_config(fs: &dyn Fs, root: &Path) -> Config {
    if let Ok(text) = fs.load(&root.join(ROOT_CONFIG)).await {
        let fields: serde_yaml::Value = serde_yaml::from_str(&text).unwrap_or_default();
        let folder = fields.get("backlog_directory").and_then(|it| it.as_str());
        return read_config(&text, root.join(folder.unwrap_or(FOLDERS[0])));
    }
    for folder in FOLDERS {
        let folder = root.join(folder);
        if let Ok(text) = fs.load(&folder.join("config.yml")).await {
            return read_config(&text, folder);
        }
    }
    Config {
        folder: root.join(FOLDERS[0]),
        statuses: STATUSES.map(Into::into).into(),
        prefix: "TASK".into(),
        is_missing: true,
    }
}

async fn markdown_files(fs: &dyn Fs, folder: &Path) -> Vec<PathBuf> {
    let Ok(mut entries) = fs.read_dir(folder).await else {
        return Vec::new();
    };
    let mut files = Vec::new();
    while let Some(entry) = entries.next().await {
        if let Ok(path) = entry
            && path.extension().is_some_and(|it| it == "md")
        {
            files.push(path);
        }
    }
    files
}

async fn load(fs: &dyn Fs, root: &Path) -> Loaded {
    let config = find_config(fs, root).await;
    let mut tasks = Vec::new();
    let mut problems = Vec::new();
    for path in markdown_files(fs, &config.folder.join("tasks")).await {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let text = match fs.load(&path).await {
            Ok(text) => text,
            Err(error) => {
                problems.push(format!("{name}: {error:#}"));
                continue;
            }
        };
        match task_file::parse(&text) {
            Ok(task) => tasks.push(StoredTask {
                task,
                text: text.into(),
                path,
            }),
            Err(error) => problems.push(format!("{name}: {error:#}")),
        }
    }
    tasks.sort_by_cached_key(|it| (id_order(&it.task.id), it.path.clone()));
    Loaded {
        config,
        tasks,
        problems,
    }
}

/// The wanted task, with what something else changed in other fields since.
fn merged(known: &Task, wanted: &Task, fresh: &Task) -> Option<Task> {
    fn pick<T: Clone + PartialEq>(known: &T, wanted: &T, fresh: &T) -> Option<T> {
        match (wanted == known, fresh == known || fresh == wanted) {
            (true, _) => Some(fresh.clone()),
            (false, true) => Some(wanted.clone()),
            (false, false) => None,
        }
    }
    Some(Task {
        id: pick(&known.id, &wanted.id, &fresh.id)?,
        title: pick(&known.title, &wanted.title, &fresh.title)?,
        status: pick(&known.status, &wanted.status, &fresh.status)?,
        assignees: pick(&known.assignees, &wanted.assignees, &fresh.assignees)?,
        due_date: pick(&known.due_date, &wanted.due_date, &fresh.due_date)?,
        dependencies: pick(
            &known.dependencies,
            &wanted.dependencies,
            &fresh.dependencies,
        )?,
        references: pick(&known.references, &wanted.references, &fresh.references)?,
        description: pick(&known.description, &wanted.description, &fresh.description)?,
        context: pick(&known.context, &wanted.context, &fresh.context)?,
    })
}

async fn current(fs: &dyn Fs, path: &Path) -> Result<Option<String>> {
    match fs.metadata(path).await? {
        Some(_) => Ok(Some(fs.load(path).await?)),
        None => Ok(None),
    }
}

async fn write(fs: &dyn Fs, path: &Path, text: Option<&str>) -> Result<()> {
    match text {
        Some(text) => {
            if let Some(folder) = path.parent() {
                fs.create_dir(folder).await?;
            }
            fs.atomic_write(path.into(), text.into()).await
        }
        None => fs.remove_file(path, RemoveOptions::default()).await,
    }
}

/// Replaces one line of a source file. Unsaved changes of the person stay unsaved.
async fn replace_line(
    project: &Entity<Project>,
    path: &Path,
    row: u32,
    before: &str,
    after: &str,
    cx: &mut AsyncApp,
) -> Result<()> {
    let buffer = project.update(cx, |project, cx| project.open_local_buffer(path, cx));
    let buffer = buffer.await?;
    let was_saved = buffer.update(cx, |buffer, cx| {
        let rows = 0..=buffer.max_point().row;
        let has_line = |row: &u32| {
            let line = Point::new(*row, 0)..Point::new(*row, buffer.line_len(*row));
            buffer.text_for_range(line).collect::<String>() == before
        };
        // Lines above it can have come or gone.
        let row = rows.filter(has_line).min_by_key(|it| it.abs_diff(row));
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let row = row.with_context(|| format!("The comment in {file} has changed."))?;
        let was_saved = !buffer.is_dirty();
        let line = Point::new(row, 0)..Point::new(row, buffer.line_len(row));
        buffer.edit([(line, after)], None, cx);
        anyhow::Ok(was_saved)
    })?;
    if was_saved {
        let saved = project.update(cx, |project, cx| project.save_buffer(buffer, cx));
        saved.await?;
    }
    Ok(())
}

impl TaskStore {
    pub fn for_project(project: &Entity<Project>, cx: &mut App) -> Entity<Self> {
        let id = project.entity_id();
        let known = cx.default_global::<Stores>().0.get(&id);
        if let Some(store) = known.and_then(WeakEntity::upgrade) {
            return store;
        }
        let store = cx.new(|cx| Self::new(project, cx));
        let stores = &mut cx.default_global::<Stores>().0;
        stores.retain(|_, it| it.upgrade().is_some());
        stores.insert(id, store.downgrade());
        store
    }

    fn new(project: &Entity<Project>, cx: &mut Context<Self>) -> Self {
        let _project_events = cx.subscribe(project, |this, _, event, cx| match event {
            project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_) => {
                this.find_root(cx);
            }
            project::Event::WorktreeUpdatedEntries(worktree, entries)
                if Some(*worktree) == this.worktree =>
            {
                let is_task = |path: &str| {
                    path == ROOT_CONFIG || FOLDERS.iter().any(|it| path.starts_with(it))
                };
                if entries.iter().any(|it| is_task(it.0.as_unix_str())) {
                    this.reload(cx);
                }
                let changed = entries
                    .iter()
                    .filter(|it| it.2 != PathChange::Loaded || !this.are_comments_read);
                let changed: Vec<_> = changed.map(|it| it.0.as_unix_str().into()).collect();
                if !changed.is_empty() {
                    this.read_comments(Some(changed), cx);
                }
            }
            _ => {}
        });
        let root = PathBuf::new();
        let mut this = Self {
            project: project.downgrade(),
            fs: project.read(cx).fs().clone(),
            worktree: None,
            config: Config {
                folder: root.join(FOLDERS[0]),
                statuses: STATUSES.map(Into::into).into(),
                prefix: "TASK".into(),
                is_missing: true,
            },
            root,
            tasks: Vec::new(),
            problems: Vec::new(),
            comments: Comments::default(),
            are_comments_read: false,
            undo: Vec::new(),
            redo: Vec::new(),
            queue: Arc::default(),
            watched: None,
            _watch: Job::ready(()),
            _load: Job::ready(()),
            _read_comments: Job::ready(()),
            _project_events,
        };
        this.find_root(cx);
        this
    }

    fn find_root(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.project.upgrade() else {
            return;
        };
        let worktrees: Vec<_> = project.read(cx).visible_worktrees(cx).collect();
        let found = worktrees.iter().map(|it| it.read(cx));
        let mut found = found.filter(|it| it.is_local() && !it.is_single_file());
        let found = found
            .next()
            .map(|it| (it.id(), it.abs_path().to_path_buf()));
        let (worktree, root) = found.unzip();
        if self.worktree == worktree {
            return;
        }
        self.worktree = worktree;
        self.root = root.unwrap_or_default();
        self.undo.clear();
        self.redo.clear();
        self.comments.clear();
        self.are_comments_read = false;
        self.reload(cx);
        self.read_comments(None, cx);
    }

    /// Reads all tasks again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.worktree.is_none() {
            return;
        }
        let (fs, root) = (self.fs.clone(), self.root.clone());
        let loaded = cx.background_spawn(async move { load(fs.as_ref(), &root).await });
        self._load = cx.spawn(async move |this, cx| {
            let loaded = loaded.await;
            let shown = this.update(cx, |this, cx| this.show(loaded, cx));
            if shown.is_err() {
                log::debug!("nobody looks at the tasks any more");
            }
        });
    }

    fn show(&mut self, loaded: Loaded, cx: &mut Context<Self>) {
        let Loaded {
            config,
            tasks,
            problems,
        } = loaded;
        if !config.is_missing && self.watched.as_ref() != Some(&config.folder) {
            self.watch(config.folder.clone(), cx);
        }
        self.config = config;
        self.tasks = tasks;
        self.problems = problems;
        cx.notify();
    }

    /// The project does not watch folders that git ignores.
    fn watch(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let fs = self.fs.clone();
        self.watched = Some(folder.clone());
        self._watch = cx.spawn(async move |this, cx| {
            let (mut events, _watcher) = fs.watch(&folder, WATCH_LATENCY).await;
            while events.next().await.is_some() {
                if this.update(cx, |this, cx| this.reload(cx)).is_err() {
                    return;
                }
            }
        });
    }

    /// Reads the comments of the code, or those of files that changed.
    fn read_comments(&mut self, changed: Option<Vec<Arc<str>>>, cx: &mut Context<Self>) {
        let Some(project) = self.project.upgrade() else {
            return;
        };
        let project = project.read(cx);
        let worktree = self.worktree.and_then(|it| project.worktree_for_id(it, cx));
        let Some(worktree) = worktree else {
            return;
        };
        let snapshot = worktree.read(cx).snapshot();
        let (fs, languages) = (self.fs.clone(), project.languages().clone());
        // A change that comes while all files are read starts that again.
        let changed = changed.filter(|_| self.are_comments_read);
        let changed: Option<HashSet<_>> = changed.map(|it| it.into_iter().collect());
        let earlier = std::mem::replace(&mut self._read_comments, Job::ready(()));
        let is_whole = changed.is_none();
        let pause = cx.background_executor().timer(WATCH_LATENCY * 2);
        let read = cx.background_spawn(async move {
            // A large project comes in many parts, and each starts this again.
            pause.await;
            let root = snapshot.abs_path().clone();
            let files = comments::source_files(&snapshot).into_iter();
            let files =
                files.filter(|(_, file)| changed.as_ref().is_none_or(|it| it.contains(file)));
            let files: Vec<_> = files.collect();
            let read = files.into_iter().map(|(abs_path, file)| {
                let (fs, languages) = (fs.clone(), languages.clone());
                async move {
                    let found = comments::read_file(&fs, &languages, &abs_path, &file).await;
                    (abs_path, found)
                }
            });
            let read = futures::stream::iter(read).buffer_unordered(READERS);
            let read: Vec<_> = read.collect().await;
            let changed = changed.into_iter().flatten();
            let changed: Vec<_> = changed.map(|it| root.join(&*it)).collect();
            (changed, read)
        });
        self._read_comments = cx.spawn(async move |this, cx| {
            if !is_whole {
                earlier.await;
            }
            let (changed, read) = read.await;
            let shown = this.update(cx, |this, cx| {
                if is_whole {
                    this.comments.clear();
                    this.are_comments_read = true;
                }
                // Those that are gone are not among those that were read.
                for path in changed {
                    this.comments.remove(&path);
                }
                let read = read.into_iter().filter(|(_, found)| !found.is_empty());
                this.comments.extend(read);
                cx.notify();
            });
            if shown.is_err() {
                log::debug!("nobody looks at the comments any more");
            }
        });
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder with the files of the tasks, as seen from the project.
    pub fn tasks_folder(&self) -> String {
        self.relative(&self.config.folder)
    }

    /// The status of work that is finished, which is the last one.
    pub fn done_status(&self) -> Option<String> {
        self.config.statuses.last().cloned()
    }

    /// The status with a name, or else the one at its usual place.
    pub fn status_like(&self, name: &str) -> Option<String> {
        let statuses = &self.config.statuses;
        let found = statuses.iter().find(|it| it.eq_ignore_ascii_case(name));
        let place = STATUSES.iter().position(|it| *it == name);
        // A project can have fewer columns. Work that is not reviewed is not done.
        let last = statuses.len().checked_sub(2);
        let usual = place.and_then(|it| statuses.get(it.min(last?)));
        found.or(usual).cloned()
    }

    pub fn has_folder(&self) -> bool {
        self.worktree.is_some()
    }

    pub fn are_comments_read(&self) -> bool {
        self.are_comments_read
    }

    pub fn tasks(&self) -> &[StoredTask] {
        &self.tasks
    }

    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    pub fn statuses(&self) -> &[String] {
        &self.config.statuses
    }

    pub fn task(&self, id: &str) -> Option<&StoredTask> {
        self.tasks
            .iter()
            .find(|it| it.task.id.eq_ignore_ascii_case(id))
    }

    /// Comments that are not a full task yet.
    pub fn open_comments(&self) -> impl Iterator<Item = &CodeComment> {
        let comments = self.comments.values().flatten();
        comments.filter(|it| it.task.as_ref().is_none_or(|it| self.task(it).is_none()))
    }

    /// Where the comment of a task is now.
    pub fn comment_of(&self, id: &str) -> Option<&CodeComment> {
        let mut comments = self.comments.values().flatten();
        comments.find(|it| {
            let task = it.task.as_ref();
            task.is_some_and(|it| it.eq_ignore_ascii_case(id))
        })
    }

    /// The status after which nothing is left to do.
    pub fn is_done(&self, task: &Task) -> bool {
        self.config.statuses.last() == Some(&task.status)
    }

    /// The tasks that have to be done first and are not.
    pub fn blockers(&self, task: &Task) -> Vec<&Task> {
        if self.is_done(task) {
            return Vec::new();
        }
        let before = task.dependencies.iter().filter_map(|it| self.task(it));
        before
            .map(|it| &it.task)
            .filter(|it| !self.is_done(it))
            .collect()
    }

    /// Whether `id` can only be done after `other`, also through others.
    pub fn depends_on(&self, id: &str, other: &str) -> bool {
        let mut seen = HashSet::default();
        let mut next = vec![id.to_uppercase()];
        while let Some(id) = next.pop() {
            if id.eq_ignore_ascii_case(other) {
                return true;
            }
            if seen.insert(id.clone())
                && let Some(task) = self.task(&id)
            {
                let before = task.task.dependencies.iter();
                next.extend(before.map(|it| it.to_uppercase()));
            }
        }
        false
    }

    fn require_sound(&self, task: &Task) -> Result<()> {
        ensure!(!task.title.trim().is_empty(), "The task needs a title.");
        if let Some(date) = &task.due_date {
            require_date(date)?;
        }
        for id in &task.dependencies {
            ensure!(
                task.id.is_empty() || !self.depends_on(id, &task.id),
                "{id} waits for {} already. Two tasks cannot wait for each other.",
                task.id
            );
        }
        Ok(())
    }

    /// Adds a task, and gives its name.
    pub fn add(&mut self, task: Task, cx: &mut Context<Self>) -> Job<Result<String>> {
        self.add_for(task, None, cx)
    }

    /// Makes a full task of a comment, and writes its name into the code.
    pub fn add_from_comment(
        &mut self,
        comment: CodeComment,
        cx: &mut Context<Self>,
    ) -> Job<Result<String>> {
        let mut task = Task {
            title: comment.title(),
            references: vec![comment.file.to_string()],
            ..Task::default()
        };
        task.context.comment = Some(comment.file.to_string());
        self.add_for(task, Some(comment), cx)
    }

    fn add_for(
        &mut self,
        mut task: Task,
        comment: Option<CodeComment>,
        cx: &mut Context<Self>,
    ) -> Job<Result<String>> {
        if let Err(error) = self.require_sound(&task) {
            return Job::ready(Err(error));
        }
        if self.worktree.is_none() {
            let error = anyhow::anyhow!("Tasks need a project with a folder. Open one first.");
            return Job::ready(Err(error));
        }
        let (fs, root) = (self.fs.clone(), self.root.clone());
        let (queue, project) = (self.queue.clone(), self.project.clone());
        cx.spawn(async move |this, cx| {
            let _turn = queue.lock().await;
            let Loaded { config, tasks, .. } = load(fs.as_ref(), &root).await;
            let mut last = tasks.iter().filter_map(|it| number(&it.task.id)).max();
            // The names of old tasks are not used again.
            for folder in ["archive/tasks", "completed", "drafts"] {
                for file in markdown_files(fs.as_ref(), &config.folder.join(folder)).await {
                    let name = file.file_name().unwrap_or_default().to_string_lossy();
                    let id = name.split(' ').next().unwrap_or_default().to_owned();
                    last = last.max(number(id.trim_end_matches(".md")));
                }
            }
            task.id = format!("{}-{}", config.prefix, last.unwrap_or(0) + 1);
            if task.status.is_empty() {
                task.status = config.statuses.first().cloned().unwrap_or_default();
            }
            let mut changes = Vec::new();
            if config.is_missing {
                let name = root.file_name().unwrap_or_default().to_string_lossy();
                let text = format!(
                    "project_name: {}\ndefault_status: {}\nstatuses: {}\nlabels: []\n\
                     date_format: yyyy-mm-dd\nauto_commit: false\nremote_operations: false\n",
                    json!(name),
                    json!(config.statuses.first()),
                    json!(config.statuses),
                );
                changes.push(FileChange {
                    path: config.folder.join("config.yml"),
                    before: None,
                    after: Some(text.into()),
                });
            }
            let name = task_file::file_name(&task.id, &task.title);
            changes.push(FileChange {
                path: config.folder.join("tasks").join(name),
                before: None,
                after: Some(task_file::created(&task, &now())?.into()),
            });
            let mut named = None;
            if let Some(comment) = comment {
                let text = fs.load(&comment.abs_path).await?;
                let lines = text.lines().enumerate();
                let lines = lines.filter(|(_, line)| line.contains(&comment.text));
                let line = lines.min_by_key(|(row, _)| row.abs_diff(comment.row as usize));
                let (row, line) = line.context("The comment has changed. Look at it again.")?;
                let after = comments::with_task(line, &comment, &task.id);
                let after = after.context("The comment has changed. Look at it again.")?;
                let change = NamedComment {
                    path: comment.abs_path.clone(),
                    row: row as u32,
                    before: line.into(),
                    after,
                };
                let project = project.upgrade().context("The project closed.")?;
                change.apply(&project, true, cx).await?;
                named = Some(change);
            }
            for change in &changes {
                write(fs.as_ref(), &change.path, change.after.as_deref()).await?;
            }
            // Undoing the first task leaves the settings.
            changes.retain(|it| it.path.extension().is_some_and(|it| it == "md"));
            let loaded = load(fs.as_ref(), &root).await;
            this.update(cx, |this, cx| {
                this.remember(Change::Files(changes, named));
                this.show(loaded, cx);
            })?;
            Ok(task.id)
        })
    }

    fn remember(&mut self, change: Change) {
        self.undo.push(change);
        self.redo.clear();
    }

    pub fn remember_breakdown(
        &mut self,
        session: Entity<EngineSession>,
        abs_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.remember(Change::Breakdown(session, abs_path));
        cx.notify();
    }

    /// Changes one task. What something else changed since stays, unless it is the same.
    pub fn change(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut Task),
        cx: &mut Context<Self>,
    ) -> Job<Result<()>> {
        let Some(known) = self.task(id) else {
            return Job::ready(Err(anyhow::anyhow!("There is no task {id} any more.")));
        };
        let mut wanted = known.task.clone();
        change(&mut wanted);
        if wanted == known.task {
            return Job::ready(Ok(()));
        }
        self.change_many(vec![(id.to_owned(), wanted)], cx)
    }

    /// Changes tasks as one step to undo.
    pub fn change_many(
        &mut self,
        wanted: Vec<(String, Task)>,
        cx: &mut Context<Self>,
    ) -> Job<Result<()>> {
        let mut edits = Vec::new();
        for (id, wanted) in wanted {
            let Some(known) = self.task(&id).cloned() else {
                return Job::ready(Err(anyhow::anyhow!("There is no task {id} any more.")));
            };
            if let Err(error) = self.require_sound(&wanted) {
                return Job::ready(Err(error));
            }
            edits.push((known, wanted));
        }
        let (fs, root, queue) = (self.fs.clone(), self.root.clone(), self.queue.clone());
        cx.spawn(async move |this, cx| {
            let _turn = queue.lock().await;
            let changed = async {
                let mut changes = Vec::new();
                for (known, wanted) in &edits {
                    let id = &known.task.id;
                    let text = current(fs.as_ref(), &known.path).await?;
                    let text = text.with_context(|| format!("The file of {id} is gone."))?;
                    let fresh = task_file::parse(&text)?;
                    let wanted = merged(&known.task, wanted, &fresh).with_context(|| {
                        format!("{id} was changed by something else. Look at it again.")
                    })?;
                    let after: Arc<str> = task_file::edited(&text, &wanted, &now())?.into();
                    let mut path = known.path.clone();
                    if wanted.title != fresh.title {
                        path.set_file_name(task_file::file_name(id, &wanted.title));
                    }
                    let before = Some(Arc::from(text));
                    if path == known.path {
                        changes.push(FileChange {
                            path,
                            before,
                            after: Some(after),
                        });
                    } else {
                        ensure!(
                            fs.metadata(&path).await?.is_none(),
                            "There is a file with the new name already."
                        );
                        changes.push(FileChange {
                            path,
                            before: None,
                            after: Some(after),
                        });
                        changes.push(FileChange {
                            path: known.path.clone(),
                            before,
                            after: None,
                        });
                    }
                }
                for change in &changes {
                    write(fs.as_ref(), &change.path, change.after.as_deref()).await?;
                }
                anyhow::Ok(changes)
            };
            let changed = changed.await;
            let loaded = load(fs.as_ref(), &root).await;
            this.update(cx, |this, cx| {
                this.show(loaded, cx);
                changed.map(|changes| this.remember(Change::Files(changes, None)))
            })?
        })
    }

    /// Moves a task out of the way. Backlog.md has the same folder for it.
    pub fn archive(&mut self, id: &str, cx: &mut Context<Self>) -> Job<Result<()>> {
        let Some(known) = self.task(id).cloned() else {
            return Job::ready(Err(anyhow::anyhow!("There is no task {id} any more.")));
        };
        let folder = self.config.folder.join("archive").join("tasks");
        let (fs, root, queue) = (self.fs.clone(), self.root.clone(), self.queue.clone());
        cx.spawn(async move |this, cx| {
            let _turn = queue.lock().await;
            let text = current(fs.as_ref(), &known.path).await?;
            let text: Arc<str> = text.context("The file of the task is gone.")?.into();
            let path = folder.join(known.path.file_name().unwrap_or_default());
            ensure!(
                fs.metadata(&path).await?.is_none(),
                "The archive has a file with this name already."
            );
            let changes = vec![
                FileChange {
                    path,
                    before: None,
                    after: Some(text.clone()),
                },
                FileChange {
                    path: known.path,
                    before: Some(text),
                    after: None,
                },
            ];
            for change in &changes {
                write(fs.as_ref(), &change.path, change.after.as_deref()).await?;
            }
            let loaded = load(fs.as_ref(), &root).await;
            this.update(cx, |this, cx| {
                this.remember(Change::Files(changes, None));
                this.show(loaded, cx);
            })
        })
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Takes the last change back, or makes it again.
    pub fn step(&mut self, is_undo: bool, cx: &mut Context<Self>) -> Job<Result<()>> {
        let steps = match is_undo {
            true => &mut self.undo,
            false => &mut self.redo,
        };
        let Some(change) = steps.pop() else {
            return Job::ready(Ok(()));
        };
        let (fs, root, queue) = (self.fs.clone(), self.root.clone(), self.queue.clone());
        let project = self.project.clone();
        cx.spawn(async move |this, cx| {
            let _turn = queue.lock().await;
            let project = project.upgrade().context("The project closed.")?;
            let done = change.step(is_undo, fs.as_ref(), &project, cx).await;
            let loaded = load(fs.as_ref(), &root).await;
            this.update(cx, |this, cx| {
                this.show(loaded, cx);
                // A step that failed once would fail again.
                done?;
                match is_undo {
                    true => this.redo.push(change),
                    false => this.undo.push(change),
                }
                Ok(())
            })?
        })
    }

    /// The files of a task, without web addresses.
    pub fn project_path(&self, file: &str, cx: &App) -> Option<ProjectPath> {
        let project = self.project.upgrade()?;
        let path = self.root.join(file);
        project.read(cx).project_path_for_absolute_path(&path, cx)
    }

    /// How a task names a file.
    pub fn relative(&self, abs_path: &Path) -> String {
        let path = abs_path.strip_prefix(&self.root).unwrap_or(abs_path);
        path.to_string_lossy().into_owned()
    }

    /// Comments by their files, for those who group them.
    pub fn comments_by_file(&self) -> BTreeMap<Arc<str>, Vec<&CodeComment>> {
        let mut files: BTreeMap<_, Vec<_>> = BTreeMap::default();
        for comment in self.open_comments() {
            files.entry(comment.file.clone()).or_default().push(comment);
        }
        files
    }
}

pub fn require_date(date: &str) -> Result<()> {
    let format = format_description!("[year]-[month]-[day]");
    if date.len() != 10 || time::Date::parse(date, format).is_err() {
        bail!("Write the date as year-month-day, such as 2027-03-15.");
    }
    Ok(())
}

impl NamedComment {
    async fn apply(
        &self,
        project: &Entity<Project>,
        is_forward: bool,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let (from, to) = match is_forward {
            true => (&self.before, &self.after),
            false => (&self.after, &self.before),
        };
        replace_line(project, &self.path, self.row, from, to, cx).await
    }
}

impl Change {
    async fn step(
        &self,
        is_undo: bool,
        fs: &dyn Fs,
        project: &Entity<Project>,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let (files, comment) = match self {
            Self::Files(files, comment) => (files, comment),
            Self::Breakdown(session, abs_path) => {
                let command = if is_undo { "undo" } else { "redo" };
                run_in_background(project, session, abs_path, command, json!({}), cx).await?;
                return Ok(());
            }
        };
        let sides = |it: &FileChange| match is_undo {
            true => (it.after.clone(), it.before.clone()),
            false => (it.before.clone(), it.after.clone()),
        };
        for change in files {
            let now = current(fs, &change.path).await?;
            ensure!(
                now.as_deref() == sides(change).0.as_deref(),
                "{} has changed since, so this step cannot be taken back.",
                change
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            );
        }
        if let Some(comment) = comment {
            comment.apply(project, !is_undo, cx).await?;
        }
        for change in files {
            write(fs, &change.path, sides(change).1.as_deref()).await?;
        }
        Ok(())
    }
}
