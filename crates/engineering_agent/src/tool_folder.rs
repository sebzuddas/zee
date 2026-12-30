use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context as _, Result};
use assets::Assets;
use gpui::AssetSource as _;
use serde::{Deserialize, Serialize};

const FOLDER: &str = "engineering_tools/";
const DESCRIPTION: &str = "/tool.toml";

/// What a command of a tool can do. When patterns disagree, the first wins.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Permission {
    /// Agents cannot run it.
    Refused,
    /// Goes online, or runs or installs a program.
    Outside,
    /// Writes the design to a new file for other programs.
    Export,
    /// Writes or removes other files.
    Write,
    Read,
    /// Changes only the open design.
    Edit,
}

/// Describes an engineering tool to agents.
#[derive(Clone, Deserialize)]
pub(crate) struct ToolFolder {
    pub title: String,
    /// The name of the engine that opens the files. A tool of a project has none
    /// but its program.
    #[serde(default)]
    pub engine: String,
    pub extensions: Vec<String>,
    /// The types of the files of a new design, if they are not only the first of
    /// the extensions.
    #[serde(default)]
    pub creates: Vec<String>,
    pub purpose: String,
    /// What a person can do with the tool and an agent cannot. Nothing if nobody
    /// has said it, which is not the same as an empty list.
    #[serde(default)]
    pub gaps: Option<Vec<String>>,
    /// The path of the program in the folder of a tool that a project brings.
    #[serde(default)]
    pub program: Option<PathBuf>,
    #[serde(default)]
    pub commands: BTreeMap<Permission, Vec<String>>,
    #[serde(skip)]
    pub skill: String,
}

impl ToolFolder {
    /// The tools that come with Zee.
    pub fn built_in() -> Result<Vec<Self>> {
        let descriptions = Assets.list(FOLDER)?.into_iter();
        descriptions
            .filter_map(|path| Some(path.strip_suffix(DESCRIPTION)?.to_owned()))
            .map(|folder| {
                Self::read(&folder).with_context(|| format!("could not read the tool {folder}"))
            })
            .collect()
    }

    fn read(folder: &str) -> Result<Self> {
        let mut tool: Self = toml::from_str(&text(&format!("{folder}{DESCRIPTION}"))?)?;
        tool.skill = text(&format!("{folder}/SKILL.md"))?;
        Ok(tool)
    }

    /// Nothing for a command that the description does not mention.
    pub fn permission(&self, command: &str, is_read_only: bool) -> Option<Permission> {
        let named = self.commands.iter().find(|(_, patterns)| {
            let mut names = patterns.iter();
            names.any(|name| name == command)
        });
        if let Some((permission, _)) = named {
            return Some(*permission);
        }
        let matching = self.commands.iter().find(|(_, patterns)| {
            let mut patterns = patterns.iter();
            patterns.any(|pattern| matches(pattern, command))
        });
        match matching.map(|(permission, _)| *permission) {
            Some(Permission::Write | Permission::Edit) | None if is_read_only => {
                Some(Permission::Read)
            }
            permission => permission,
        }
    }

    /// Whether the description names a command that the engine does not list.
    pub fn names(&self, command: &str) -> bool {
        let mut names = self.commands.values().flatten();
        names.any(|name| name == command)
    }
}

fn text(path: &str) -> Result<String> {
    let data = Assets.load(path)?.context("the file is missing")?;
    Ok(String::from_utf8(data.into_owned())?)
}

/// Each `*` of the pattern stands for any text.
fn matches(pattern: &str, name: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(mut name) = name.strip_prefix(start) else {
        return false;
    };
    let mut parts: Vec<_> = rest.split('*').collect();
    let end = parts.pop().unwrap_or_default();
    for part in parts {
        let Some((_, after)) = name.split_once(part) else {
            return false;
        };
        name = after;
    }
    name.ends_with(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_matches_patterns() {
        assert!(matches("solid.*", "solid.box"));
        assert!(matches("*.export*", "sketch.export_dxf"));
        assert!(matches("*.list", "joint.list"));
        assert!(!matches("*.list", "joint.list_all"));
        assert!(!matches("solid.*", "solids.box"));
    }

    #[test]
    fn test_every_built_in_tool_says_what_agents_cannot_do() {
        for tool in ToolFolder::built_in().unwrap() {
            assert!(
                tool.gaps.is_some(),
                "{}: list in `gaps` what a person can do and an agent cannot, or leave it empty",
                tool.title
            );
        }
    }

    #[test]
    fn test_commands_that_reach_beyond_the_design_are_not_free() {
        let tools = ToolFolder::built_in().unwrap();
        let permission = |engine: &str, command: &str| {
            let tool = tools.iter().find(|tool| tool.engine == engine).unwrap();
            tool.permission(command, false)
        };
        for (engine, command, expected) in [
            ("SolidCraft", "solid.extrude", Permission::Edit),
            ("SolidCraft", "sketch.export_dxf", Permission::Export),
            ("SolidCraft", "file.trash", Permission::Write),
            ("SolidCraft", "plugin.install", Permission::Outside),
            ("SolidCraft", "batch", Permission::Refused),
            ("SolidCraft", "view.pick", Permission::Read),
            ("Kelvin", "item_move", Permission::Edit),
            ("Kelvin", "board_export_vrml", Permission::Export),
            ("Kelvin", "footprint_import", Permission::Write),
            ("Kelvin", "part_import", Permission::Outside),
            ("Kelvin", "vcs_push", Permission::Outside),
            ("Kelvin", "apply_batch", Permission::Refused),
            ("Kelvin", "execute", Permission::Refused),
        ] {
            assert_eq!(permission(engine, command), Some(expected), "{command}");
        }
        assert_eq!(permission("SolidCraft", "made.up"), None);
    }
}
