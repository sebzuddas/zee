//! `TODO` and `FIXME` in the comments of source code. The comment is the source: an
//! item is there for as long as its comment is.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use collections::BTreeMap;
use fs::Fs;
use language::{Language, LanguageRegistry, with_parser};
use regex::Regex;
use worktree::Snapshot;

/// Longer files are data, or were made by a program.
const MOST_BYTES: u64 = 1024 * 1024;
/// Folders with the code of others that version control often keeps.
const FOREIGN_FOLDERS: [&str; 6] = [
    "node_modules",
    "vendor",
    "vendored",
    "third_party",
    "third-party",
    "external",
];

static WORDS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\b(?:TODO|FIXME)\b(?:\(([A-Za-z]+-\d+(?:\.\d+)*)\b)?").ok());

#[derive(Clone, Debug, PartialEq)]
pub struct CodeComment {
    pub abs_path: PathBuf,
    /// From the folder of the project.
    pub file: Arc<str>,
    /// Counted from 0.
    pub row: u32,
    /// From the word to the end of the comment on this line.
    pub text: String,
    /// The full task that was made from it.
    pub task: Option<String>,
}

impl CodeComment {
    /// What there is to do, without the word.
    pub fn title(&self) -> String {
        let text = self
            .text
            .trim_start_matches(|it: char| it.is_ascii_uppercase());
        let text = match text.strip_prefix('(') {
            Some(rest) => rest.split_once(')').map_or(rest, |(_, rest)| rest),
            None => text,
        };
        match text.trim_start_matches([':', '!', '-', ' ']).trim() {
            "" => self.text.clone(),
            title => title.into(),
        }
    }
}

/// The comments of a project, by their files.
pub type Comments = BTreeMap<PathBuf, Vec<CodeComment>>;

/// The files of a project that can have comments of its own.
pub fn source_files(snapshot: &Snapshot) -> Vec<(PathBuf, Arc<str>)> {
    // A folder that git ignores can be the whole project.
    let is_all_ignored = snapshot.root_entry().is_some_and(|it| it.is_ignored);
    let files = snapshot.files(is_all_ignored, 0);
    let files = files.filter(|it| {
        let is_foreign = it
            .path
            .components()
            .any(|part| FOREIGN_FOLDERS.contains(&part));
        !is_foreign && !it.is_external && it.size <= MOST_BYTES
    });
    files
        .map(|it| {
            let file = it.path.as_unix_str();
            (snapshot.absolutize(&it.path), Arc::from(file))
        })
        .collect()
}

/// The comments of one file. Nothing if it is not source code.
pub async fn read_file(
    fs: &Arc<dyn Fs>,
    languages: &Arc<LanguageRegistry>,
    abs_path: &Path,
    file: &Arc<str>,
) -> Vec<CodeComment> {
    // Most files have no known language or none of the words.
    if languages.language_for_file_path(abs_path).is_none() {
        return Vec::new();
    }
    let Ok(text) = fs.load(abs_path).await else {
        return Vec::new();
    };
    if !WORDS.as_ref().is_some_and(|it| it.is_match(&text)) {
        return Vec::new();
    }
    match languages.load_language_for_file_path(abs_path).await {
        Ok(language) => in_text(&text, &language, abs_path, file),
        Err(error) => {
            log::debug!("no comments of {}: {error:#}", abs_path.display());
            Vec::new()
        }
    }
}

fn in_text(text: &str, language: &Language, abs_path: &Path, file: &Arc<str>) -> Vec<CodeComment> {
    let (Some(words), Some(grammar)) = (WORDS.as_ref(), language.grammar()) else {
        return Vec::new();
    };
    let tree = with_parser(|parser| {
        parser.set_language(&grammar.ts_language).ok()?;
        parser.parse(text, None)
    });
    let Some(tree) = tree else {
        return Vec::new();
    };
    let mut comments: Vec<CodeComment> = Vec::new();
    for found in words.captures_iter(text) {
        let Some(word) = found.get(0) else {
            continue;
        };
        let node = tree
            .root_node()
            .descendant_for_byte_range(word.start(), word.start() + 1);
        let mut node = node;
        // The text of a comment can be a node inside of it.
        while let Some(inner) = node
            && !inner.kind().contains("comment")
        {
            node = inner.parent();
        }
        let Some(comment) = node else {
            continue;
        };
        let row = text.get(..word.start()).unwrap_or_default();
        let row = row.matches('\n').count() as u32;
        // Two words in one line are one thing to do.
        if comments.last().is_some_and(|it| it.row == row) {
            continue;
        }
        let rest = text
            .get(word.start()..comment.end_byte())
            .unwrap_or_default();
        let line = rest.lines().next().unwrap_or_default().trim_end();
        let line = ["*/", "-->"]
            .iter()
            .fold(line, |line, end| line.strip_suffix(end).unwrap_or(line));
        comments.push(CodeComment {
            abs_path: abs_path.into(),
            file: file.clone(),
            row,
            text: line.trim_end().into(),
            task: found.get(1).map(|it| it.as_str().to_uppercase()),
        });
    }
    comments
}

/// A line with the name of a task behind the word of its comment.
pub fn with_task(line: &str, comment: &CodeComment, task: &str) -> Option<String> {
    let start = line.find(&comment.text)?;
    let word = if comment.text.starts_with("TODO") {
        "TODO"
    } else {
        "FIXME"
    };
    let (before, rest) = line.split_at(start + word.len());
    Some(match rest.strip_prefix('(') {
        // Some write who it is for there.
        Some(rest) => format!("{before}({task}, {rest}"),
        None => format!("{before}({task}){rest}"),
    })
}

#[cfg(test)]
mod tests {
    use language::rust_lang;

    use super::*;

    fn comments(text: &str) -> Vec<CodeComment> {
        in_text(
            text,
            &rust_lang(),
            Path::new("/a/main.rs"),
            &"main.rs".into(),
        )
    }

    #[test]
    fn test_only_comments_count() {
        let text = r#"
// TODO: handle a missing sensor
fn start() { // FIXME(sam): slow
    let todo = "TODO: not this"; /* TODO later */
    // todo in small letters, and TODOS, are only words
    /* a long one
       TODO(TASK-12): in the middle, and TODO again
    */
    TODO();
}
/// TODO in the documentation
struct A;
"#;
        let found = comments(text);
        let found: Vec<_> = found
            .iter()
            .map(|it| (it.row, it.title(), it.task.as_deref()))
            .collect();
        assert_eq!(
            found,
            [
                (1, "handle a missing sensor".into(), None),
                (2, "slow".into(), None),
                (3, "later".into(), None),
                (6, "in the middle, and TODO again".into(), Some("TASK-12")),
                (10, "in the documentation".into(), None),
            ]
        );
    }

    #[test]
    fn test_the_name_of_a_task_goes_behind_the_word() {
        for (line, now) in [
            ("    // TODO: fix it", "    // TODO(TASK-3): fix it"),
            ("// FIXME(sam): slow", "// FIXME(TASK-3, sam): slow"),
            ("/* TODO */", "/* TODO(TASK-3) */"),
        ] {
            let comment = comments(line).remove(0);
            let named = with_task(line, &comment, "TASK-3").unwrap();
            assert_eq!(named, now);
            assert_eq!(comments(&named)[0].task.as_deref(), Some("TASK-3"));
        }
    }
}
