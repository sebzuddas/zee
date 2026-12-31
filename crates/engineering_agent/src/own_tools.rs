//! The tools that a project brings in its folder `zee-tools`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use engineering_engine::own_tool::REQUIRED_TOOLS;

use crate::tool_folder::{Permission, ToolFolder};

const FOLDER: &str = "zee-tools";

#[derive(Clone)]
pub(crate) struct OwnTool {
    pub description: ToolFolder,
    pub folder: PathBuf,
    pub program: PathBuf,
}

#[derive(Default)]
pub(crate) struct OwnTools {
    pub tools: Vec<OwnTool>,
    /// Why a tool cannot be used, for the agent that makes it.
    pub problems: Vec<String>,
}

/// Reads the tools in the top folders of a project. A tool cannot take the name
/// or the files of another one.
pub(crate) fn read(
    folders: &[PathBuf],
    built_in: &[ToolFolder],
    has_workbench: impl Fn(&str) -> bool,
) -> OwnTools {
    let mut found = OwnTools::default();
    for folder in folders {
        let folder = folder.join(FOLDER);
        let mut tools: Vec<_> = match folder.read_dir() {
            Ok(entries) => entries.flatten().map(|entry| entry.path()).collect(),
            Err(_) => continue,
        };
        tools.retain(|tool| tool.join("tool.toml").is_file());
        tools.sort();
        for folder in tools {
            let tool = read_tool(&folder).and_then(|tool| {
                let ToolFolder {
                    title, extensions, ..
                } = &tool.description;
                let others = found.tools.iter().map(|other| &other.description);
                for other in built_in.iter().chain(others) {
                    ensure!(
                        !other.title.eq_ignore_ascii_case(title)
                            && !other.engine.eq_ignore_ascii_case(title),
                        "another tool has the title {title}"
                    );
                    let taken = extensions.iter().find(|it| other.extensions.contains(it));
                    ensure!(taken.is_none(), "{} opens its files already", other.title);
                }
                let taken = extensions.iter().find(|it| has_workbench(it));
                ensure!(taken.is_none(), "a workbench opens its files already");
                Ok(tool)
            });
            match tool {
                Ok(tool) => found.tools.push(tool),
                Err(error) => {
                    let name = folder.file_name().unwrap_or_default().to_string_lossy();
                    let problem = format!("{FOLDER}/{name} cannot be used: {error:#}");
                    found.problems.push(problem);
                }
            }
        }
    }
    found
}

fn read_tool(folder: &Path) -> Result<OwnTool> {
    let text = |name: &str| {
        std::fs::read_to_string(folder.join(name)).with_context(|| format!("could not read {name}"))
    };
    let mut description: ToolFolder = toml::from_str(&text("tool.toml")?)?;
    description.skill = text("SKILL.md")?;
    let program = description.program.clone();
    let program = program.context("tool.toml names no program")?;
    ensure!(!description.title.trim().is_empty(), "the title is empty");
    ensure!(!description.extensions.is_empty(), "it opens no files");
    description.engine = description.title.clone();
    // Whatever the description says, saving asks and undoing has its own tool.
    let refused = description.commands.entry(Permission::Refused).or_default();
    refused.extend(REQUIRED_TOOLS.map(str::to_owned));
    Ok(OwnTool {
        description,
        folder: folder.to_path_buf(),
        program,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_own_tools_do_not_replace_others() {
        let project = tempfile::tempdir().unwrap();
        let add = |name: &str, title: &str, extension: &str| {
            let folder = project.path().join(FOLDER).join(name);
            std::fs::create_dir_all(&folder).unwrap();
            let description = format!(
                "title = '{title}'\nprogram = 'run'\nextensions = ['{extension}']\npurpose = ''\n\
                 [commands]\nedit = ['save', 'add']"
            );
            std::fs::write(folder.join("tool.toml"), description).unwrap();
            std::fs::write(folder.join("SKILL.md"), "").unwrap();
        };
        add("a", "Counter", "count");
        add("b", "counter", "other");
        add("c", "SolidCraft", "other");
        add("d", "Parts", "sc");
        add("e", "Wings", "wing");
        let built_in = ToolFolder::built_in().unwrap();
        let folders = [project.path().to_path_buf()];
        let found = read(&folders, &built_in, |extension| extension == "wing");
        assert_eq!(found.tools.len(), 1);
        assert_eq!(found.problems.len(), 4, "{:?}", found.problems);
        let counter = &found.tools[0].description;
        assert_eq!(counter.permission("save", false), Some(Permission::Refused));
        assert_eq!(counter.permission("add", false), Some(Permission::Edit));
    }
}
