use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use fs::Fs;
use gpui::{App, Global};
use settings::{
    AllowedSaves, HeldDecision, RegisterSetting, Settings, SettingsContent, UndoLabelContent,
    update_settings_file,
};

pub use settings::UndoLabelContent as UndoLabel;

/// What a person lets agents do. Read it with `get_global` only: the settings of
/// a project come with its files, so they must not give permissions.
#[derive(Clone, Debug, RegisterSetting)]
pub struct AgentRules {
    allowed_saves: Vec<AllowedSaves>,
    undo_labels: BTreeMap<String, UndoLabelContent>,
    allowed_tools: BTreeMap<String, String>,
    parallel_jobs: usize,
    parallel_tasks: usize,
    held_decisions: Vec<HeldDecision>,
}

impl Settings for AgentRules {
    fn from_settings(content: &SettingsContent) -> Self {
        let content = content.engineering_agents.clone().unwrap_or_default();
        Self {
            allowed_saves: content.allowed_saves.unwrap_or_default(),
            undo_labels: content.undo_labels.unwrap_or_default(),
            allowed_tools: content.allowed_tools.unwrap_or_default(),
            held_decisions: content.held_decisions.unwrap_or_default(),
            parallel_jobs: content.parallel_jobs.map_or(1, |jobs| jobs.get() as usize),
            parallel_tasks: content
                .parallel_tasks
                .map_or(1, |tasks| tasks.get() as usize),
        }
    }
}

/// Folders that were made for the tasks of agents, and the project of each. What an
/// agent does there reaches the project only after a person reviewed it.
#[derive(Default)]
pub struct TaskFolders(pub BTreeMap<PathBuf, PathBuf>);

impl Global for TaskFolders {}

impl TaskFolders {
    /// Whether agents save and export here without asking.
    pub fn contain(project: &Path, cx: &App) -> bool {
        let folders = cx.try_global::<Self>();
        folders.is_some_and(|it| it.0.contains_key(project))
    }

    /// The project that a file or folder is a copy of, where its rules are kept.
    pub fn original(path: &Path, cx: &App) -> PathBuf {
        let folders = cx.try_global::<Self>().into_iter().flat_map(|it| &it.0);
        let mut originals = folders.filter_map(|(folder, project)| {
            let inside = path.strip_prefix(folder).ok()?;
            Some(match inside.as_os_str().is_empty() {
                true => project.clone(),
                false => project.join(inside),
            })
        });
        originals.next().unwrap_or_else(|| path.to_path_buf())
    }
}

impl AgentRules {
    /// Whether an agent can save and export files of these types in a project
    /// without asking.
    pub fn allows_saves(&self, project: &Path, file_types: &BTreeSet<String>) -> bool {
        let is_allowed = |file_type: &String| {
            self.allowed_saves.iter().any(|allowed| {
                let allowed_type = allowed.file_type.as_ref();
                Path::new(&allowed.project) == project
                    && allowed_type.is_none_or(|allowed| allowed.eq_ignore_ascii_case(file_type))
            })
        };
        !file_types.is_empty() && file_types.iter().all(is_allowed)
    }

    /// Whether the person allowed the program of a tool, as it is now, to run.
    pub fn allows_tool(&self, folder: &Path, fingerprint: &str) -> bool {
        let allowed = self.allowed_tools.get(&*folder.to_string_lossy());
        allowed.is_some_and(|allowed| allowed == fingerprint)
    }

    /// How many tasks agents work on at once.
    pub fn parallel_tasks(&self) -> usize {
        self.parallel_tasks
    }

    pub fn parallel_jobs(&self) -> usize {
        self.parallel_jobs
    }

    /// The decisions that agents have to keep to in a project.
    pub fn held_decisions(&self, project: &Path) -> impl Iterator<Item = &HeldDecision> {
        let held = self.held_decisions.iter();
        held.filter(move |held| Path::new(&held.project) == project)
    }

    pub fn undo_label(&self, file: &Path) -> Option<UndoLabel> {
        self.undo_labels.get(&*file.to_string_lossy()).copied()
    }
}

/// Remembers that agents save and export without asking: files of some types, or
/// all of them.
pub fn allow_saves(
    project: &Path,
    file_types: Option<BTreeSet<String>>,
    fs: Arc<dyn Fs>,
    cx: &App,
) {
    let project = project.to_string_lossy().into_owned();
    update_settings_file(fs, cx, move |content, _| {
        let content = content.engineering_agents.get_or_insert_default();
        let allowed = content.allowed_saves.get_or_insert_default();
        let file_types = match file_types {
            Some(file_types) => file_types.into_iter().map(Some).collect(),
            None => vec![None],
        };
        for file_type in file_types {
            let saves = AllowedSaves {
                project: project.clone(),
                file_type,
            };
            if !allowed.contains(&saves) {
                allowed.push(saves);
            }
        }
    });
}

/// Remembers that the program of a tool can run until something in its folder
/// changes.
pub fn allow_tool(folder: &Path, fingerprint: String, fs: Arc<dyn Fs>, cx: &App) {
    let folder = folder.to_string_lossy().into_owned();
    update_settings_file(fs, cx, move |content, _| {
        let content = content.engineering_agents.get_or_insert_default();
        let allowed = content.allowed_tools.get_or_insert_default();
        allowed.insert(folder, fingerprint);
    });
}

/// Holds a decision, also instead of an older one with its name.
pub fn hold_decision(decision: HeldDecision, fs: Arc<dyn Fs>, cx: &App) {
    update_settings_file(fs, cx, move |content, _| {
        let content = content.engineering_agents.get_or_insert_default();
        let held = content.held_decisions.get_or_insert_default();
        held.retain(|held| held.project != decision.project || held.name != decision.name);
        held.push(decision);
    });
}

pub fn release_decision(project: &Path, name: String, fs: Arc<dyn Fs>, cx: &App) {
    let project = project.to_string_lossy().into_owned();
    update_settings_file(fs, cx, move |content, _| {
        let content = content.engineering_agents.get_or_insert_default();
        let held = content.held_decisions.get_or_insert_default();
        held.retain(|held| held.project != project || held.name != name);
    });
}

pub fn set_undo_label(file: &Path, label: Option<UndoLabel>, fs: Arc<dyn Fs>, cx: &App) {
    let file = file.to_string_lossy().into_owned();
    update_settings_file(fs, cx, move |content, _| {
        let content = content.engineering_agents.get_or_insert_default();
        let labels = content.undo_labels.get_or_insert_default();
        match label {
            Some(label) => labels.insert(file, label),
            None => labels.remove(&file),
        };
    });
}
