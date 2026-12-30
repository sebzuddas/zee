//! A tool that a person or an agent made for a project: a program with an MCP
//! interface over its standard input and output.

use std::{
    fs::File,
    io,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use futures::{FutureExt as _, future::BoxFuture};
use gpui::{BackgroundExecutor, SharedString};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use util::command::new_command;

use crate::{
    Connection, DesignDocument, DesignState, EngineAdapter, OpenedProject, Recovery, SaveMode,
    SaveOutcome, mcp,
};

/// What every such program has to offer. Zee uses these itself, so they are not
/// commands for agents.
pub const REQUIRED_TOOLS: [&str; 5] = ["open", "state", "save", "undo", "redo"];

/// Holds what a compiler makes. Only the program itself counts in there.
const BUILD_FOLDER: &str = "target";
const MOST_FILES: usize = 10_000;
const MOST_BYTES: u64 = 500 * 1024 * 1024;

/// A program as a person allowed it.
#[derive(Clone)]
pub struct OwnTool {
    pub title: SharedString,
    /// The folder of the tool, with everything that belongs to it.
    pub folder: PathBuf,
    /// The path of the program in the folder.
    pub program: PathBuf,
    /// The content of the folder that the person allowed.
    pub fingerprint: String,
    /// The file to open.
    pub design: PathBuf,
}

#[derive(Deserialize)]
struct State {
    revision: u64,
    #[serde(default)]
    undo: usize,
    #[serde(default)]
    redo: usize,
    #[serde(default)]
    is_modified: bool,
    #[serde(default)]
    is_changed_on_disk: bool,
}

/// Tells whether anything in the folder of a tool changed, so that a person can
/// decide again.
pub fn fingerprint(folder: &Path, program: &Path) -> Result<String> {
    let is_inside = program
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    ensure!(
        is_inside && program.components().next().is_some(),
        "The program has to be a file in the folder of the tool."
    );
    let mut files = Vec::new();
    collect(folder, Path::new(""), &mut files)?;
    if !files.iter().any(|file| file == program) {
        let mut place = folder.to_path_buf();
        for component in program.components() {
            place.push(component);
            let kind = place.symlink_metadata();
            let kind = kind.with_context(|| format!("there is no program {}", place.display()))?;
            ensure!(!kind.is_symlink(), "{} is a link.", place.display());
        }
        ensure!(place.is_file(), "{} is not a file.", place.display());
        files.push(program.to_path_buf());
    }
    files.sort();
    let mut hash = Sha256::new();
    let mut bytes = 0;
    for file in files {
        let name = file.to_string_lossy();
        let mut content = File::open(folder.join(&file))?;
        let length = content.metadata()?.len();
        bytes += length;
        ensure!(bytes <= MOST_BYTES, "The folder of the tool is too large.");
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update(length.to_le_bytes());
        io::copy(&mut content, &mut hash)?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn collect(folder: &Path, within: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(folder.join(within))? {
        let entry = entry?;
        let path = within.join(entry.file_name());
        let kind = entry.file_type()?;
        ensure!(
            !kind.is_symlink(),
            "{} is a link. A tool has to be complete in its folder.",
            path.display()
        );
        if kind.is_file() {
            files.push(path);
        } else if kind.is_dir() && path != Path::new(BUILD_FOLDER) {
            collect(folder, &path, files)?;
        }
        ensure!(
            files.len() <= MOST_FILES,
            "The folder of the tool has too many files."
        );
    }
    Ok(())
}

impl OwnTool {
    async fn call(connection: &Connection, tool: &str, arguments: Value) -> Result<String> {
        let reply = mcp::call(connection.requests(), tool, arguments).await?;
        reply.into_result()
    }

    async fn read_state(&self, connection: &Connection) -> Result<DesignState> {
        let state = Self::call(connection, "state", json!({})).await?;
        let state: State = serde_json::from_str(&state)
            .with_context(|| format!("{} gave a state that Zee cannot read", self.title))?;
        let name = self.design.file_name().unwrap_or_default();
        let name = SharedString::new(name.to_string_lossy());
        let kind = self.design.extension().unwrap_or_default();
        Ok(DesignState {
            revision: state.revision,
            undo_depth: state.undo,
            redo_depth: state.redo,
            changed_on_disk: state
                .is_changed_on_disk
                .then(|| name.clone())
                .into_iter()
                .collect(),
            documents: vec![DesignDocument {
                path: name,
                kind: SharedString::new(kind.to_string_lossy()),
                item_count: 0,
                is_modified: state.is_modified,
                pages: Vec::new(),
            }],
            ..DesignState::default()
        })
    }
}

impl EngineAdapter for OwnTool {
    fn name(&self) -> SharedString {
        self.title.clone()
    }

    fn connect(&self, executor: &BackgroundExecutor) -> Result<Connection> {
        // It can have changed since the person decided, also before a restart.
        ensure!(
            fingerprint(&self.folder, &self.program)? == self.fingerprint,
            "{} changed since it was allowed. Open the design again.",
            self.title
        );
        let mut command = new_command(self.folder.join(&self.program));
        command.current_dir(&self.folder);
        Connection::spawn(command, executor)
    }

    fn open<'a>(
        &'a self,
        connection: &'a Connection,
        _: &'a Path,
    ) -> BoxFuture<'a, Result<OpenedProject>> {
        async move {
            mcp::handshake(connection).await?;
            let mut commands = mcp::commands(connection, json!({})).await?;
            for required in REQUIRED_TOOLS {
                ensure!(
                    commands.iter().any(|command| command.name == required),
                    "{} has no tool named {required}.",
                    self.title
                );
            }
            commands.retain(|command| !REQUIRED_TOOLS.contains(&command.name.as_ref()));
            Self::call(connection, "open", json!({ "path": self.design })).await?;
            Ok(OpenedProject {
                commands,
                state: self.read_state(connection).await?,
            })
        }
        .boxed()
    }

    fn state<'a>(&'a self, connection: &'a Connection) -> BoxFuture<'a, Result<DesignState>> {
        self.read_state(connection).boxed()
    }

    fn reopen<'a>(
        &'a self,
        connection: &'a Connection,
        _: &'a Path,
        discard_changes: bool,
    ) -> BoxFuture<'a, Result<()>> {
        async move {
            let state = self.read_state(connection).await?;
            let is_modified = state.documents.iter().any(|document| document.is_modified);
            ensure!(
                discard_changes || !is_modified,
                "The design has unsaved changes."
            );
            Self::call(connection, "open", json!({ "path": self.design })).await?;
            Ok(())
        }
        .boxed()
    }

    fn save<'a>(
        &'a self,
        connection: &'a Connection,
        _: SaveMode,
    ) -> BoxFuture<'a, Result<SaveOutcome>> {
        async move {
            Self::call(connection, "save", json!({})).await?;
            Ok(SaveOutcome::default())
        }
        .boxed()
    }

    /// These programs keep no copies of unsaved work.
    fn recover<'a>(&'a self, _: &'a Connection, _: Recovery) -> BoxFuture<'a, Result<()>> {
        futures::future::ready(Ok(())).boxed()
    }

    fn scene<'a>(&'a self, _: &'a Connection, _: Value) -> BoxFuture<'a, Result<Vec<u8>>> {
        futures::future::ready(Ok(Vec::new())).boxed()
    }

    fn run_raw(
        &self,
        connection: &Connection,
        command: &str,
        arguments: Value,
    ) -> BoxFuture<'static, Result<String>> {
        let reply = mcp::call(connection.requests(), command, arguments);
        async move { reply.await?.into_result() }.boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_notices_every_change_of_a_tool() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let program = Path::new("target/release/tool");
        std::fs::create_dir_all(folder.join("target/release")).unwrap();
        std::fs::write(folder.join(program), "one").unwrap();
        std::fs::write(folder.join("tool.toml"), "a").unwrap();
        let mut seen = vec![fingerprint(folder, program).unwrap()];
        // What else the compiler leaves does not matter.
        std::fs::write(folder.join("target/cache"), "x").unwrap();
        assert_eq!(fingerprint(folder, program).unwrap(), seen[0]);
        for (file, content) in [
            ("target/release/tool", "two"),
            ("tool.toml", "b"),
            ("helper.py", ""),
        ] {
            std::fs::write(folder.join(file), content).unwrap();
            let next = fingerprint(folder, program).unwrap();
            assert!(!seen.contains(&next), "{file}");
            seen.push(next);
        }
        for outside in ["../tool", "/bin/ls", "", "missing"] {
            assert!(
                fingerprint(folder, Path::new(outside)).is_err(),
                "{outside}"
            );
        }
        std::os::unix::fs::symlink("/bin/ls", folder.join("link")).unwrap();
        assert!(fingerprint(folder, program).is_err());
    }
}
