//! The files of a system: the model and, in a folder beside it, its documents and
//! what else Zee keeps about it. All changes are new texts of these files, so that
//! one history covers them.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use simulator_kit::Result;

use crate::model::Stage;

pub const LAYOUT: &str = "layout.toml";
pub const PROPOSALS: &str = "proposals.toml";
pub const RESULTS: &str = "results.toml";
pub const BREAKDOWN: &str = "wbs.toml";

pub fn page_name(stage: Stage) -> &'static str {
    match stage {
        Stage::ConceptOfOperations => "concept-of-operations.md",
        Stage::SystemRequirements => "system-requirements.md",
        Stage::SystemArchitecture => "system-architecture.md",
        Stage::DetailedDesign => "detailed-design.md",
        Stage::ComponentTests => "component-tests.md",
        Stage::Integration => "integration.md",
        Stage::SystemVerification => "system-verification.md",
        Stage::Validation => "validation.md",
    }
}

/// The texts of the files that exist, by their names. The model has no name here.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Files {
    pub model: Arc<str>,
    pub beside: BTreeMap<String, Arc<str>>,
}

impl Files {
    pub fn text(&self, name: &str) -> &str {
        self.beside.get(name).map_or("", |it| it)
    }

    pub fn page(&self, stage: Stage) -> Option<&Arc<str>> {
        self.beside.get(page_name(stage))
    }

    pub fn set(&mut self, name: &str, text: String) {
        self.beside.insert(name.into(), text.into());
    }

    pub fn to_json(&self) -> Result<String> {
        let beside: BTreeMap<_, _> = self.beside.iter().map(|(name, it)| (name, &**it)).collect();
        serde_json::to_string(&(&*self.model, beside)).map_err(|error| error.to_string())
    }

    pub fn from_json(text: &str) -> Result<Self> {
        let (model, beside): (String, BTreeMap<String, String>) = serde_json::from_str(text)
            .map_err(|error| format!("The unsaved work cannot be read: {error}"))?;
        let beside = beside.into_iter();
        Ok(Self {
            model: model.into(),
            beside: beside.map(|(name, it)| (name, it.into())).collect(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    modified: SystemTime,
    size: u64,
}

impl Stamp {
    pub fn of(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        Some(Self {
            modified: metadata.modified().ok()?,
            size: metadata.len(),
        })
    }
}

/// Where the files are, and how they were when they were last read or written.
pub struct Disk {
    model: PathBuf,
    folder: PathBuf,
    stamps: Vec<Option<Stamp>>,
}

impl Disk {
    pub fn new(model: PathBuf) -> Self {
        Self {
            folder: model.with_extension("system"),
            model,
            stamps: Vec::new(),
        }
    }

    fn names() -> impl Iterator<Item = &'static str> {
        let pages = Stage::ALL.into_iter().map(page_name);
        pages.chain([LAYOUT, RESULTS, PROPOSALS, BREAKDOWN])
    }

    fn stamps_now(&self) -> Vec<Option<Stamp>> {
        let beside = Self::names().map(|it| Stamp::of(&self.folder.join(it)));
        std::iter::once(Stamp::of(&self.model))
            .chain(beside)
            .collect()
    }

    /// The folder that the model is in.
    pub fn home(&self) -> &Path {
        self.model.parent().unwrap_or(Path::new("/"))
    }

    pub fn is_changed(&self) -> bool {
        self.stamps != self.stamps_now()
    }

    pub fn read(&mut self) -> Result<Files> {
        let stamps = self.stamps_now();
        let mut files = Files {
            model: read_file(&self.model)?.into(),
            ..Files::default()
        };
        for name in Self::names() {
            let path = self.folder.join(name);
            if path.is_file() {
                files.set(name, read_file(&path)?);
            }
        }
        self.stamps = stamps;
        Ok(files)
    }

    /// Writes what differs from the files as they were saved last.
    pub fn write(&mut self, files: &Files, saved: &Files) -> Result<()> {
        if self.is_changed() {
            let model = self.model.display();
            return Err(format!(
                "{model} or a file that belongs to it was changed by something else."
            ));
        }
        let written = self.write_changed(files, saved);
        // What was written before a failure is not a change by something else.
        self.stamps = self.stamps_now();
        written
    }

    fn write_changed(&self, files: &Files, saved: &Files) -> Result<()> {
        if !files.beside.is_empty() {
            let folder = self.folder.display();
            fs::create_dir_all(&self.folder)
                .map_err(|error| format!("could not create {folder}: {error}"))?;
        }
        for name in Self::names() {
            let path = self.folder.join(name);
            let done = match (files.beside.get(name), saved.beside.get(name)) {
                (Some(text), before) if Some(text) != before => write_whole(&path, text),
                (None, Some(_)) => remove(&path),
                _ => Ok(()),
            };
            done.map_err(|error| format!("could not write {}: {error}", path.display()))?;
        }
        if files.model != saved.model {
            let path = self.model.display();
            write_whole(&self.model, &files.model)
                .map_err(|error| format!("could not write {path}: {error}"))?;
        }
        Ok(())
    }
}

pub fn read_file(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|error| format!("could not read {}: {error}", path.display()))
}

pub fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    fs::write(&partial, text)?;
    fs::rename(&partial, path)
}

/// Removes a file, which can be gone already.
pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// FNV-1a. The hashes of the standard library can differ between versions,
/// after which unsaved work would not be found.
pub fn fingerprint(path: &Path) -> u64 {
    fnv(path.as_os_str().as_encoded_bytes())
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Tells versions of a text or a file apart, also after an update of Zee.
pub fn hash(bytes: &[u8]) -> String {
    format!("{:016x}", fnv(bytes))
}
