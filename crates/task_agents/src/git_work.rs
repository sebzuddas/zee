//! What the work of agents needs from git: a branch in a folder of its own, commits of
//! what an agent changed, and nothing that could lose work on the way.
//!
//! Zed could make such folders too, but deletes those that it made when their
//! conversation is archived. A folder with work in it must only go when a person says so.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use util::command::Stdio;

/// Agents can change files in the project, so no program of the project runs while
/// Zee commits for them. Hooks run when a person accepts the work.
const WITHOUT_HOOKS: [&str; 2] = ["-c", "core.hooksPath=/dev/null"];

/// A folder under version control.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Git {
    /// The top folder of the repository.
    pub top: PathBuf,
    /// The project in it, which is the same folder for most.
    pub inside: PathBuf,
}

/// What happened to a file on a branch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Change {
    Added,
    Changed,
    Deleted,
}

/// What a merge of a branch would do, found out without touching any file.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Preview {
    /// The commit that both sides come from.
    pub base: String,
    pub files: Vec<(String, Change)>,
    /// The files that changed on both sides.
    pub shared: Vec<String>,
    /// Those of them that git cannot combine.
    pub conflicts: Vec<String>,
}

/// Whose version of a file to keep that cannot be combined.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Keep {
    Mine,
    Agents,
}

/// A branch with a folder for one task.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Checkout {
    pub branch: String,
    /// What was checked out in the main folder when it was made.
    pub base_branch: Option<String>,
    pub base: String,
    /// The top folder of the new working copy.
    pub top: PathBuf,
    /// The project in it.
    pub folder: PathBuf,
}

async fn output(
    folder: &Path,
    arguments: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<std::process::Output> {
    let mut command = util::command::new_command("git");
    command
        .arg("-C")
        .arg(folder)
        .args(arguments)
        // Nobody can answer a question of git here.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    command.output().await.context("Git did not start.")
}

pub(crate) async fn run(
    folder: &Path,
    arguments: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<String> {
    let output = output(folder, arguments).await?;
    if !output.status.success() {
        let problem = String::from_utf8_lossy(&output.stderr);
        let problem = match problem.trim() {
            "" => String::from_utf8_lossy(&output.stdout).trim().to_owned(),
            problem => problem.to_owned(),
        };
        bail!("Git said: {problem}");
    }
    String::from_utf8(output.stdout).context("Git gave a text that cannot be read.")
}

/// Whether a question that git answers with its exit code is true.
async fn is_so(folder: &Path, arguments: &[&str]) -> Result<bool> {
    let output = output(folder, arguments).await?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!(
            "Git said: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

/// A name for a branch that says what it is about, such as
/// `task-12-print-the-bracket`.
pub(crate) fn branch_name(id: &str, title: &str) -> String {
    let text = format!("{id} {title}").to_lowercase();
    let words = text.split(|it: char| !it.is_ascii_alphanumeric());
    let mut name = String::new();
    for word in words.filter(|it| !it.is_empty()) {
        if !name.is_empty() && name.len() + word.len() > 48 {
            break;
        }
        if !name.is_empty() {
            name.push('-');
        }
        name.push_str(word);
    }
    name
}

/// What keeps the folder of the tasks and backups of engines out of a command.
fn without_own_files(tasks: &str) -> Vec<String> {
    vec![
        "--".into(),
        ".".into(),
        format!(":(exclude){tasks}"),
        ":(exclude,glob)**/*.bak".into(),
    ]
}

impl Git {
    /// The repository that a project is in. None if it is in none, or if the one around
    /// it ignores the project.
    pub async fn of(project: &Path) -> Result<Option<Self>> {
        let found = output(project, ["rev-parse", "--show-toplevel"]).await?;
        if !found.status.success() {
            return Ok(None);
        }
        let top = String::from_utf8(found.stdout)?;
        let top = PathBuf::from(top.trim_end_matches('\n'));
        let project = smol::fs::canonicalize(project).await?;
        let inside = project.strip_prefix(&top);
        let inside = inside.context("The project is outside its repository.")?;
        if !inside.as_os_str().is_empty() {
            let inside = inside.to_string_lossy();
            if is_so(&top, &["check-ignore", "--quiet", "--", &inside]).await? {
                return Ok(None);
            }
        }
        Ok(Some(Self {
            inside: inside.to_path_buf(),
            top,
        }))
    }

    /// Puts a project under version control, with all that is in it.
    pub async fn create(project: &Path) -> Result<Self> {
        run(project, ["init", "--quiet"]).await?;
        run(project, ["add", "--all"]).await?;
        let message = "Start version control";
        run(
            project,
            ["commit", "--quiet", "--allow-empty", "-m", message],
        )
        .await?;
        let created = Self::of(project).await?;
        created.context("Git did not keep the project.")
    }

    fn folder(&self) -> PathBuf {
        self.project_in(&self.top)
    }

    fn project_in(&self, top: &Path) -> PathBuf {
        // Joining nothing would add a slash, and so make another path of it.
        match self.inside.as_os_str().is_empty() {
            true => top.to_path_buf(),
            false => top.join(&self.inside),
        }
    }

    pub async fn head(&self) -> Result<Option<String>> {
        let head = ["rev-parse", "--verify", "--quiet", "HEAD"];
        let found = output(&self.top, head).await?;
        if !found.status.success() {
            return Ok(None);
        }
        Ok(Some(String::from_utf8(found.stdout)?.trim().to_owned()))
    }

    pub async fn branch(&self) -> Result<Option<String>> {
        let branch = run(&self.top, ["branch", "--show-current"]).await?;
        let branch = branch.trim();
        Ok((!branch.is_empty()).then(|| branch.to_owned()))
    }

    /// The files of the project that are not committed as they are now.
    pub async fn uncommitted(&self, tasks: &str) -> Result<Vec<String>> {
        let mut arguments: Vec<String> = [
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ]
        .map(Into::into)
        .into();
        arguments.extend(without_own_files(tasks));
        let status = run(&self.folder(), arguments).await?;
        let files = status.split_terminator('\0').filter_map(|it| it.get(3..));
        Ok(files.map(Into::into).collect())
    }

    /// Says how some files are now, to find out later whether they changed.
    pub async fn state_of(&self, files: &[String]) -> String {
        let mut state = String::new();
        for file in files {
            // A file that was deleted has no time.
            let metadata = smol::fs::metadata(self.top.join(file)).await.ok();
            let time = metadata.and_then(|it| Some((it.modified().ok()?, it.len())));
            let time = time.and_then(|(time, length)| {
                let time = time.duration_since(std::time::UNIX_EPOCH).ok()?;
                Some((time.as_millis(), length))
            });
            state += &format!("{file}: {time:?}\n");
        }
        state
    }

    /// Commits all that changed in the project. False if nothing did.
    async fn commit_with(&self, options: &[&str], message: &str, tasks: &str) -> Result<bool> {
        let folder = self.folder();
        if self.uncommitted(tasks).await?.is_empty() {
            return Ok(false);
        }
        let paths = without_own_files(tasks);
        let add = ["add", "--all"].map(String::from);
        let is_merging = self.is_merging().await?;
        if is_merging {
            self.ensure_combined().await?;
        }
        run(&folder, add.into_iter().chain(paths.clone())).await?;
        let commit = options.iter().copied();
        let commit = commit.chain(["commit", "--quiet", "-m", message]);
        let commit = commit.map(String::from);
        if is_merging {
            // Git commits a merge only as a whole.
            run(&folder, commit).await?;
            return Ok(true);
        }
        // With the paths, what the person has prepared elsewhere stays as it is.
        run(&folder, commit.chain(paths)).await?;
        Ok(true)
    }

    /// Commits for the person, with the hooks of the project.
    pub async fn commit(&self, message: &str, tasks: &str) -> Result<bool> {
        self.commit_with(&[], message, tasks).await
    }

    /// Commits for an agent.
    pub async fn commit_for_agent(&self, message: &str, tasks: &str) -> Result<bool> {
        self.commit_with(&WITHOUT_HOOKS, message, tasks).await
    }

    /// Makes a branch and a folder for it from what is committed.
    pub async fn check_out(&self, name: &str, folders: &Path) -> Result<Checkout> {
        let base = self.head().await?;
        let base = base.context("Nothing is committed in this project yet.")?;
        let base_branch = self.branch().await?;
        let project = self.top.file_name().context("The project has no name.")?;
        let mut branch = name.to_owned();
        let mut number = 1;
        let top = loop {
            let top = folders.join(&branch).join(project);
            let reference = format!("refs/heads/{branch}");
            let known = ["show-ref", "--verify", "--quiet", &reference];
            let is_known = is_so(&self.top, &known).await?;
            if !is_known && smol::fs::metadata(&top).await.is_err() {
                break top;
            }
            number += 1;
            branch = format!("{name}-{number}");
        };
        if let Some(parent) = top.parent() {
            smol::fs::create_dir_all(parent).await?;
        }
        let mut add: Vec<&OsStr> = WITHOUT_HOOKS.map(OsStr::new).into();
        add.extend(["worktree", "add", "--quiet", "-b", &branch].map(OsStr::new));
        add.extend([top.as_os_str(), OsStr::new(&base)]);
        run(&self.top, add).await?;
        let folder = self.project_in(&top);
        if smol::fs::metadata(&folder).await.is_err() {
            self.remove(&top, &branch).await?;
            bail!("Nothing of this project is committed yet.");
        }
        Ok(Checkout {
            branch,
            base_branch,
            base,
            top,
            folder,
        })
    }

    /// Removes the folder and the branch of a task, with all that is in them.
    pub async fn remove(&self, top: &Path, branch: &str) -> Result<()> {
        if smol::fs::metadata(top).await.is_ok() {
            let remove = ["worktree", "remove", "--force"].map(OsStr::new);
            run(&self.top, remove.into_iter().chain([top.as_os_str()])).await?;
        }
        run(&self.top, ["worktree", "prune"]).await?;
        let reference = format!("refs/heads/{branch}");
        let known = ["show-ref", "--verify", "--quiet", &reference];
        if is_so(&self.top, &known).await? {
            run(&self.top, ["branch", "--quiet", "-D", branch]).await?;
        }
        if let Some(parent) = top.parent() {
            // Only goes if it is empty.
            if let Err(error) = smol::fs::remove_dir(parent).await {
                log::debug!("{} stays: {error}", parent.display());
            }
        }
        Ok(())
    }

    pub async fn is_merging(&self) -> Result<bool> {
        let merging = ["rev-parse", "--verify", "--quiet", "MERGE_HEAD"];
        Ok(output(&self.top, merging).await?.status.success())
    }

    /// Fails if a file still has the marks of git around both of its versions.
    async fn ensure_combined(&self) -> Result<()> {
        let unmerged = ["diff", "--name-only", "-z", "--diff-filter=U"];
        let unmerged = run(&self.top, unmerged).await?;
        for file in unmerged.split_terminator('\0') {
            let text = smol::fs::read(self.top.join(file))
                .await
                .unwrap_or_default();
            let mut lines = text.split(|it| *it == b'\n');
            if lines.any(|line| line.starts_with(b"<<<<<<< ")) {
                bail!("{file} still has both versions in it.");
            }
        }
        Ok(())
    }

    /// The names that a command lists with `-z`.
    async fn names(&self, arguments: &[&str]) -> Result<Vec<String>> {
        let names = run(&self.top, arguments).await?;
        Ok(names.split_terminator('\0').map(String::from).collect())
    }

    /// What merging a branch into what is checked out here would do.
    pub async fn preview(&self, branch: &str) -> Result<Preview> {
        let base = run(&self.top, ["merge-base", "HEAD", branch]).await?;
        let base = base.trim().to_owned();
        let differ = ["diff", "--name-status", "-z", "--no-renames", &base, branch];
        let listed = self.names(&differ).await?;
        let files = listed.chunks_exact(2).filter_map(|pair| {
            let [status, name] = pair else { return None };
            let change = match status.as_str() {
                "A" => Change::Added,
                "D" => Change::Deleted,
                _ => Change::Changed,
            };
            Some((name.clone(), change))
        });
        let files: Vec<_> = files.collect();
        let here = ["diff", "--name-only", "-z", "--no-renames", &base, "HEAD"];
        let here = self.names(&here).await?;
        let shared = files.iter().map(|(name, _)| name);
        let shared = shared.filter(|name| here.contains(name)).cloned().collect();
        let merge = [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
        ];
        let merged = output(&self.top, merge.into_iter().chain(["HEAD", branch])).await?;
        let conflicts = match merged.status.code() {
            Some(0) => Vec::new(),
            Some(1) => {
                let listed = String::from_utf8(merged.stdout)?;
                // The first is the tree that git made.
                let names = listed.split_terminator('\0').skip(1);
                let mut names: Vec<_> = names.map(String::from).collect();
                names.dedup();
                names
            }
            _ => bail!(
                "Git said: {}",
                String::from_utf8_lossy(&merged.stderr).trim()
            ),
        };
        Ok(Preview {
            base,
            files,
            shared,
            conflicts,
        })
    }

    /// What the person prepared for their next commit. Git merges nothing before that.
    pub async fn staged(&self) -> Result<Vec<String>> {
        self.names(&["diff", "--cached", "--name-only", "-z"]).await
    }

    /// The name that git has for a file of the project.
    pub fn name_of(&self, file: &Path, project: &Path) -> Option<String> {
        let inside = file.strip_prefix(project).ok()?;
        Some(self.inside.join(inside).to_string_lossy().into_owned())
    }

    /// A file as it is in a commit. None if it is not there.
    pub async fn read(&self, commit: &str, file: &str) -> Result<Option<Vec<u8>>> {
        let object = format!("{commit}:{file}");
        let known = output(&self.top, ["cat-file", "-e", &object]).await?;
        if !known.status.success() {
            return Ok(None);
        }
        let read = output(&self.top, ["cat-file", "blob", &object]).await?;
        anyhow::ensure!(read.status.success(), "Git could not read {file}.");
        Ok(Some(read.stdout))
    }

    /// Merges a branch. Afterwards nothing is half done, even if it fails.
    pub async fn merge(&self, branch: &str, message: &str, with_hooks: bool) -> Result<()> {
        let mut merge: Vec<&str> = match with_hooks {
            true => Vec::new(),
            false => WITHOUT_HOOKS.into(),
        };
        merge.extend(["merge", "--quiet", "--no-ff", "-m", message, branch]);
        let merged = run(&self.top, merge).await;
        if merged.is_err() && self.is_merging().await? {
            run(&self.top, ["merge", "--abort"]).await?;
        }
        merged.map(|_| ())
    }

    /// Brings another commit into this folder of an agent, where nobody else works.
    /// True if it could be committed. Otherwise some files have both versions in them,
    /// and the agent has to combine those.
    pub async fn bring_in(
        &self,
        commit: &str,
        message: &str,
        keep: &[(String, Keep)],
    ) -> Result<bool> {
        let mut merge: Vec<&str> = WITHOUT_HOOKS.into();
        merge.extend(["merge", "--quiet", "--no-ff", "--no-commit", commit]);
        let merged = output(&self.top, merge).await?;
        if !self.is_merging().await? {
            anyhow::ensure!(
                merged.status.success(),
                "Git said: {}",
                String::from_utf8_lossy(&merged.stderr).trim()
            );
            return Ok(true);
        }
        for (file, keep) in keep {
            let commit = match keep {
                Keep::Mine => commit,
                Keep::Agents => "HEAD",
            };
            match self.read(commit, file).await? {
                Some(_) => run(&self.top, ["checkout", "--quiet", commit, "--", file]).await?,
                // That side deleted it.
                None => run(&self.top, ["rm", "--quiet", "--force", "--", file]).await?,
            };
        }
        let unmerged = ["diff", "--name-only", "-z", "--diff-filter=U"];
        if !self.names(&unmerged).await?.is_empty() {
            return Ok(false);
        }
        let mut finish: Vec<&str> = WITHOUT_HOOKS.into();
        finish.extend(["commit", "--quiet", "-m", message]);
        run(&self.top, finish).await?;
        Ok(true)
    }

    /// The files that differ from a commit, committed or not.
    pub async fn changed_since(&self, base: &str, tasks: &str) -> Result<Vec<String>> {
        let mut arguments: Vec<String> = ["diff", "--name-only", "-z", "--no-renames", base]
            .map(Into::into)
            .into();
        arguments.extend(without_own_files(tasks));
        let committed = run(&self.folder(), arguments).await?;
        let committed = committed.split_terminator('\0').map(String::from);
        let mut files: Vec<_> = committed.chain(self.uncommitted(tasks).await?).collect();
        files.sort();
        files.dedup();
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TASKS: &str = "backlog";

    struct Folder {
        _folder: tempfile::TempDir,
        project: PathBuf,
        folders: PathBuf,
    }

    async fn project() -> (Folder, Git) {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let project = root.join("bracket");
        std::fs::create_dir_all(project.join("backlog")).unwrap();
        std::fs::write(project.join("a.txt"), "one\n").unwrap();
        run(&project, ["init", "--quiet", "-b", "main"])
            .await
            .unwrap();
        for (name, value) in [("user.name", "Test"), ("user.email", "test@example.com")] {
            run(&project, ["config", name, value]).await.unwrap();
        }
        run(&project, ["add", "--all"]).await.unwrap();
        run(&project, ["commit", "--quiet", "-m", "Start"])
            .await
            .unwrap();
        let git = Git::of(&project).await.unwrap().unwrap();
        let folder = Folder {
            _folder: folder,
            project,
            folders: root.join("worktrees"),
        };
        (folder, git)
    }

    #[test]
    fn names_say_what_a_branch_is_about() {
        let name = branch_name("TASK-12", "Print the bracket!");
        assert_eq!(name, "task-12-print-the-bracket");
        assert_eq!(
            branch_name("TASK-12.1", "Größe/Höhe"),
            "task-12-1-gr-e-h-he"
        );
        let long = branch_name("TASK-1", &"word ".repeat(40));
        assert!(long.len() <= 48 && !long.ends_with('-'), "{long}");
        assert_eq!(branch_name("TASK-3", "修理"), "task-3");
    }

    #[test]
    fn finds_the_repository_of_a_project() {
        smol::block_on(async {
            let (folder, git) = project().await;
            assert_eq!(git.top, folder.project);
            assert_eq!(git.inside, Path::new(""));

            let part = folder.project.join("part");
            let ignored = folder.project.join("target/demo");
            std::fs::create_dir_all(&part).unwrap();
            std::fs::create_dir_all(&ignored).unwrap();
            std::fs::write(folder.project.join(".gitignore"), "target\n").unwrap();
            let found = Git::of(&part).await.unwrap().unwrap();
            assert_eq!(found.inside, Path::new("part"));
            assert_eq!(Git::of(&ignored).await.unwrap(), None);
            let outside = folder.project.parent().unwrap();
            assert_eq!(Git::of(outside).await.unwrap(), None);
        });
    }

    #[test]
    fn commits_only_what_belongs_to_the_work() {
        smol::block_on(async {
            let (folder, git) = project().await;
            let write = |name: &str, text: &str| {
                std::fs::write(folder.project.join(name), text).unwrap();
            };
            assert!(!git.commit_for_agent("Nothing", TASKS).await.unwrap());
            write("a.txt", "two\n");
            write("new part.sc", "new");
            write("new part.sc.bak", "old");
            write("backlog/task-1.md", "a task");
            // What the person prepared stays prepared.
            run(&folder.project, ["add", "backlog"]).await.unwrap();
            let files = git.uncommitted(TASKS).await.unwrap();
            assert_eq!(files, ["a.txt", "new part.sc"]);

            assert!(git.commit("Work", TASKS).await.unwrap());
            assert!(git.uncommitted(TASKS).await.unwrap().is_empty());
            let status = run(&folder.project, ["status", "--porcelain"]);
            let status = status.await.unwrap();
            assert_eq!(status, "A  backlog/task-1.md\n?? \"new part.sc.bak\"\n");

            std::fs::remove_file(folder.project.join("a.txt")).unwrap();
            assert!(git.commit_for_agent("Remove", TASKS).await.unwrap());
            let files = run(&folder.project, ["ls-tree", "--name-only", "HEAD"]);
            assert_eq!(files.await.unwrap(), "new part.sc\n");
        });
    }

    #[test]
    fn a_task_gets_a_folder_that_leaves_the_main_one_alone() {
        smol::block_on(async {
            let (folder, git) = project().await;
            let first = git.check_out("task-1", &folder.folders).await.unwrap();
            assert_eq!(first.branch, "task-1");
            assert_eq!(first.base_branch.as_deref(), Some("main"));
            let second = git.check_out("task-1", &folder.folders).await.unwrap();
            assert_eq!(second.branch, "task-1-2");

            let own = Git::of(&first.folder).await.unwrap().unwrap();
            std::fs::write(first.folder.join("a.txt"), "changed\n").unwrap();
            own.commit_for_agent("TASK-1", TASKS).await.unwrap();
            std::fs::write(first.folder.join("b.txt"), "later\n").unwrap();
            let changed = own.changed_since(&first.base, TASKS).await.unwrap();
            assert_eq!(changed, ["a.txt", "b.txt"]);
            let text = std::fs::read_to_string(folder.project.join("a.txt"));
            assert_eq!(text.unwrap(), "one\n");

            git.remove(&first.top, &first.branch).await.unwrap();
            assert!(!first.top.exists() && !folder.folders.join("task-1").exists());
            assert!(second.top.exists());
            let branches = run(&folder.project, ["branch", "--format=%(refname:short)"]);
            assert_eq!(branches.await.unwrap(), "main\ntask-1-2\n");
            // A folder that someone else removed is not a problem.
            std::fs::remove_dir_all(&second.top).unwrap();
            git.remove(&second.top, &second.branch).await.unwrap();
        });
    }

    #[test]
    fn hooks_of_the_project_do_not_run_for_an_agent() {
        smol::block_on(async {
            use std::os::unix::fs::PermissionsExt as _;
            let (folder, git) = project().await;
            let hooks = folder.project.join("hooks");
            std::fs::create_dir(&hooks).unwrap();
            for name in ["pre-commit", "post-commit", "post-checkout"] {
                let hook = hooks.join(name);
                let text = "#!/bin/sh\ntouch \"$(git rev-parse --show-toplevel)/ran\"\nexit 1\n";
                std::fs::write(&hook, text).unwrap();
                let permissions = std::fs::Permissions::from_mode(0o755);
                std::fs::set_permissions(&hook, permissions).unwrap();
            }
            run(&folder.project, ["config", "core.hooksPath", "hooks"])
                .await
                .unwrap();
            assert!(git.commit_for_agent("Hooks", TASKS).await.unwrap());
            let made = git.check_out("task-1", &folder.folders).await.unwrap();
            assert!(!folder.project.join("ran").exists() && !made.top.join("ran").exists());

            std::fs::write(folder.project.join("a.txt"), "two\n").unwrap();
            git.commit("Refused", TASKS).await.unwrap_err();
            assert!(folder.project.join("ran").exists());
        });
    }

    #[test]
    fn a_project_without_commits_says_so() {
        smol::block_on(async {
            let folder = tempfile::tempdir().unwrap();
            let root = folder.path().canonicalize().unwrap();
            let project = root.join("new");
            std::fs::create_dir(&project).unwrap();
            run(&project, ["init", "--quiet"]).await.unwrap();
            let git = Git::of(&project).await.unwrap().unwrap();
            assert_eq!(git.head().await.unwrap(), None);
            let error = git.check_out("task-1", &root.join("worktrees")).await;
            let error = error.unwrap_err().to_string();
            assert_eq!(error, "Nothing is committed in this project yet.");
        });
    }

    /// A task that changed `a.txt`, and the folder of its agent.
    async fn work(folder: &Folder, git: &Git) -> (Checkout, Git) {
        let checkout = git.check_out("task-1", &folder.folders).await.unwrap();
        let agents = Git::of(&checkout.folder).await.unwrap().unwrap();
        (checkout, agents)
    }

    #[test]
    fn merges_in_one_commit_without_touching_other_work() {
        smol::block_on(async {
            let (folder, git) = project().await;
            let (checkout, agents) = work(&folder, &git).await;
            std::fs::write(checkout.folder.join("a.txt"), "by the agent\n").unwrap();
            std::fs::write(checkout.folder.join("new.sc"), [0, 1, 2]).unwrap();
            agents.commit_for_agent("Work", TASKS).await.unwrap();
            std::fs::write(folder.project.join("b.txt"), "mine\n").unwrap();
            git.commit("Mine", TASKS).await.unwrap();
            std::fs::write(folder.project.join("b.txt"), "not ready\n").unwrap();

            let preview = git.preview("task-1").await.unwrap();
            let files = [
                ("a.txt".to_owned(), Change::Changed),
                ("new.sc".to_owned(), Change::Added),
            ];
            assert_eq!(preview.files, files);
            assert!(preview.shared.is_empty() && preview.conflicts.is_empty());
            let old = git.read(&preview.base, "a.txt").await.unwrap();
            assert_eq!(old.as_deref(), Some("one\n".as_bytes()));
            assert_eq!(git.read(&preview.base, "new.sc").await.unwrap(), None);

            git.merge("task-1", "TASK-1: Work", true).await.unwrap();
            let read = |name: &str| std::fs::read_to_string(folder.project.join(name)).unwrap();
            assert_eq!(read("a.txt"), "by the agent\n");
            assert_eq!(read("b.txt"), "not ready\n");
            let log = ["log", "--first-parent", "--format=%s", "-2"];
            let log = run(&folder.project, log).await.unwrap();
            assert_eq!(log, "TASK-1: Work\nMine\n");
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_merge_that_a_hook_refuses_leaves_nothing_behind() {
        use std::os::unix::fs::PermissionsExt as _;

        smol::block_on(async {
            let (folder, git) = project().await;
            let (checkout, agents) = work(&folder, &git).await;
            std::fs::write(checkout.folder.join("a.txt"), "by the agent\n").unwrap();
            agents.commit_for_agent("Work", TASKS).await.unwrap();
            let hook = folder.project.join(".git/hooks/pre-merge-commit");
            std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
            std::fs::write(&hook, "#!/bin/sh\necho no good >&2\nexit 1\n").unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

            let refused = git.merge("task-1", "Work", true).await.unwrap_err();
            assert!(refused.to_string().contains("no good"), "{refused}");
            assert!(git.uncommitted(TASKS).await.unwrap().is_empty());
            let text = std::fs::read_to_string(folder.project.join("a.txt")).unwrap();
            assert_eq!(text, "one\n");
            git.merge("task-1", "Work", false).await.unwrap();
        });
    }

    #[test]
    fn both_versions_are_combined_in_the_folder_of_the_agent() {
        smol::block_on(async {
            let (folder, git) = project().await;
            std::fs::write(folder.project.join("part.sc"), [0, 1]).unwrap();
            git.commit("Part", TASKS).await.unwrap();
            let (checkout, agents) = work(&folder, &git).await;
            std::fs::write(checkout.folder.join("a.txt"), "by the agent\n").unwrap();
            std::fs::write(checkout.folder.join("part.sc"), [0, 2]).unwrap();
            agents.commit_for_agent("Work", TASKS).await.unwrap();
            std::fs::write(folder.project.join("a.txt"), "mine\n").unwrap();
            std::fs::write(folder.project.join("part.sc"), [0, 3]).unwrap();
            git.commit("Mine", TASKS).await.unwrap();

            let preview = git.preview("task-1").await.unwrap();
            assert_eq!(preview.conflicts, ["a.txt", "part.sc"]);
            assert_eq!(preview.shared, ["a.txt", "part.sc"]);
            // Nothing of it is left half done here.
            git.merge("task-1", "Work", true).await.unwrap_err();
            assert!(git.uncommitted(TASKS).await.unwrap().is_empty());

            let head = git.head().await.unwrap().unwrap();
            let keep = [("part.sc".to_owned(), Keep::Mine)];
            assert!(!agents.bring_in(&head, "Combine", &keep).await.unwrap());
            let refused = agents.commit_for_agent("Combine", TASKS).await;
            let refused = refused.unwrap_err().to_string();
            assert_eq!(refused, "a.txt still has both versions in it.");
            std::fs::write(checkout.folder.join("a.txt"), "both\n").unwrap();
            assert!(agents.commit_for_agent("Combine", TASKS).await.unwrap());

            let preview = git.preview("task-1").await.unwrap();
            assert!(preview.conflicts.is_empty());
            assert_eq!(preview.files, [("a.txt".to_owned(), Change::Changed)]);
            git.merge("task-1", "Work", true).await.unwrap();
            assert_eq!(
                std::fs::read(folder.project.join("part.sc")).unwrap(),
                [0, 3]
            );
        });
    }
}
