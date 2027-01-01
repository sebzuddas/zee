//! An open system: its files with one history, and what can be asked of it.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use simulator_kit::{Command, Problem, Result, read, write};

use crate::{
    breakdown::Breakdown,
    draft::{Draft, PROPOSABLE, Proposal, read_diagrams},
    evidence::{DesignFiles, Evidence, LinkName},
    files::{Disk, Files, fingerprint, read_file, remove, write_whole},
    model::{Engine, Kind, LinkKind, Model, Stage},
    page::{self, Block, BlockKind},
};

const RECOVERY_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct Version {
    files: Files,
    model: Model,
}

pub struct System {
    engine: Engine,
    name: String,
    disk: Disk,
    recovery: PathBuf,
    now: Version,
    saved: Files,
    undo: Vec<Version>,
    redo: Vec<Version>,
    revision: u64,
    copied_revision: u64,
    copied_at: Option<Instant>,
    has_recovery: bool,
    designs: DesignFiles,
}

/// A copy in a document that says something else than the model.
#[derive(Debug, PartialEq, Serialize)]
struct Conflict {
    stage: Stage,
    index: usize,
    key: String,
    document: String,
    /// Nothing if the model has no such item.
    model: Option<String>,
}

#[derive(Deserialize)]
struct Flag {
    is_on: bool,
}

#[derive(Deserialize)]
struct Keyed {
    key: String,
}

#[derive(Deserialize)]
struct Staged {
    stage: Stage,
}

#[derive(Deserialize)]
struct AddBlock {
    stage: Stage,
    index: Option<usize>,
    kind: BlockKind,
    level: Option<usize>,
    #[serde(default)]
    text: String,
    /// Shows this item of the model.
    item: Option<String>,
    /// Makes a heading for the requirements of this part.
    part: Option<String>,
}

#[derive(Deserialize)]
struct SetBlock {
    stage: Stage,
    index: usize,
    was: Option<String>,
    kind: BlockKind,
    level: Option<usize>,
    text: String,
}

#[derive(Deserialize)]
struct WriteBlock {
    stage: Stage,
    index: Option<usize>,
    #[serde(default)]
    replaces: Option<String>,
    kind: Option<BlockKind>,
    level: Option<usize>,
    text: String,
}

#[derive(Deserialize)]
struct TurnIntoItem {
    stage: Stage,
    index: usize,
    was: Option<String>,
    kind: Kind,
}

#[derive(Deserialize)]
struct MoveBlock {
    stage: Stage,
    from: usize,
    to: usize,
    /// Whether it may change what a requirement is about.
    #[serde(default)]
    with_about: bool,
}

#[derive(Deserialize)]
struct PlacedBlock {
    stage: Stage,
    index: usize,
    was: Option<String>,
}

#[derive(Deserialize)]
struct ResolveCopy {
    stage: Stage,
    index: usize,
    take_document: bool,
}

#[derive(Deserialize)]
struct Import {
    stage: Stage,
    text: String,
    #[serde(default = "person")]
    by: String,
}

fn person() -> String {
    "Import".into()
}

#[derive(Deserialize)]
struct Propose {
    #[serde(default = "agent")]
    by: String,
    #[serde(default)]
    why: String,
    changes: Vec<ProposedChange>,
}

fn agent() -> String {
    "Agent".into()
}

#[derive(Deserialize)]
struct ProposedChange {
    command: String,
    arguments: Value,
}

#[derive(Deserialize)]
struct Ids {
    ids: Vec<u32>,
}

impl System {
    pub fn open(path: PathBuf, recovery_folder: &Path, library: &Path) -> Result<Self> {
        let engine = Engine::start(library)?;
        let recovery = recovery_folder.join(format!("{:016x}.json", fingerprint(&path)));
        let name = path
            .file_stem()
            .and_then(|it| it.to_str())
            .unwrap_or("System");
        let name = name.to_owned();
        let mut disk = Disk::new(path);
        let files = disk.read()?;
        let model = engine.read(&files.model)?;
        Ok(Self {
            engine,
            name,
            disk,
            has_recovery: recovery.is_file(),
            recovery,
            saved: files.clone(),
            now: Version { files, model },
            undo: Vec::new(),
            redo: Vec::new(),
            revision: 1,
            copied_revision: 1,
            copied_at: None,
            designs: DesignFiles::default(),
        })
    }

    fn is_modified(&self) -> bool {
        self.now.files != self.saved
    }

    fn state(&self) -> Value {
        json!({
            "revision": self.revision,
            "undo": self.undo.len(),
            "redo": self.redo.len(),
            "is_modified": self.is_modified(),
            "parts": self.now.model.items.len(),
            "is_changed_on_disk": self.disk.is_changed(),
            "has_recovery": self.has_recovery,
        })
    }

    fn guard(&self) -> Result<()> {
        match self.has_recovery {
            true => Err("Restore or discard the recovered work first.".into()),
            false => Ok(()),
        }
    }

    /// Makes a change as one step to undo. If any of it fails, nothing changes.
    fn change<T>(&mut self, change: impl FnOnce(&mut Draft) -> Result<T>) -> Result<T> {
        self.guard()?;
        let Version { files, model } = self.now.clone();
        let mut draft = Draft::new(files, model, &self.engine, &self.name, self.disk.home());
        let done = change(&mut draft)?;
        let Draft { files, model, .. } = draft;
        if files != self.now.files {
            let before = std::mem::replace(&mut self.now, Version { files, model });
            self.undo.push(before);
            self.redo.clear();
            self.revision += 1;
        }
        Ok(done)
    }

    fn step_back(&mut self, is_undo: bool) -> Result<()> {
        self.guard()?;
        let (from, to) = match is_undo {
            true => (&mut self.undo, &mut self.redo),
            false => (&mut self.redo, &mut self.undo),
        };
        let version = from.pop().ok_or("There is nothing to go back to.")?;
        to.push(std::mem::replace(&mut self.now, version));
        self.revision += 1;
        Ok(())
    }

    fn load(&mut self, files: Files) -> Result<()> {
        let model = self.engine.read(&files.model)?;
        self.now = Version { files, model };
        self.undo.clear();
        self.redo.clear();
        self.revision += 1;
        Ok(())
    }

    fn save(&mut self) -> Result<()> {
        self.guard()?;
        self.disk.write(&self.now.files, &self.saved)?;
        self.saved = self.now.files.clone();
        self.drop_copy()
    }

    fn reopen(&mut self, discard_changes: bool) -> Result<()> {
        if self.is_modified() && !discard_changes {
            return Err("The system has unsaved changes.".into());
        }
        let files = self.disk.read()?;
        self.load(files.clone())?;
        self.saved = files;
        self.drop_copy()
    }

    fn recover(&mut self, restore: bool) -> Result<()> {
        if !self.has_recovery {
            return Err("There is no unsaved work to restore.".into());
        }
        if !restore {
            return self.drop_copy();
        }
        self.load(Files::from_json(&read_file(&self.recovery)?)?)?;
        self.copied_revision = self.revision;
        self.has_recovery = false;
        Ok(())
    }

    fn drop_copy(&mut self) -> Result<()> {
        self.copied_revision = self.revision;
        self.has_recovery = false;
        remove(&self.recovery)
            .map_err(|error| format!("could not remove the unsaved work: {error}"))
    }

    /// Copies unsaved work, so that it outlives a crash. A copy that an earlier
    /// session left stays until a person decides about it.
    pub fn keep_copy(&mut self, is_last: bool) -> Result<()> {
        let is_early = self
            .copied_at
            .is_some_and(|it| it.elapsed() < RECOVERY_INTERVAL);
        let is_needed = self.is_modified() && self.copied_revision != self.revision;
        if self.has_recovery || !is_needed || (is_early && !is_last) {
            return Ok(());
        }
        let text = self.now.files.to_json()?;
        let folder = self.recovery.parent();
        let copied = folder
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| write_whole(&self.recovery, &text));
        self.copied_at = Some(Instant::now());
        self.copied_revision = self.revision;
        copied.map_err(|error| format!("could not copy the unsaved work: {error}"))
    }

    fn pages(&self) -> impl Iterator<Item = (Stage, Vec<Block>)> + '_ {
        let pages = Stage::ALL.into_iter();
        pages.filter_map(|it| Some((it, page::blocks(self.now.files.page(it)?))))
    }

    fn conflicts(&self) -> Vec<Conflict> {
        let mut conflicts = Vec::new();
        for (stage, blocks) in self.pages() {
            for (index, block) in blocks.into_iter().enumerate() {
                let Some(key) = block.item else {
                    continue;
                };
                let item = self.now.model.item(&key).ok();
                let model = item.map(|it| it.statement.clone());
                if model.as_ref() != Some(&block.text) {
                    conflicts.push(Conflict {
                        stage,
                        index,
                        key,
                        document: block.text,
                        model,
                    });
                }
            }
        }
        conflicts
    }

    fn proposals(&self) -> Result<Vec<Proposal>> {
        let Version { files, model } = self.now.clone();
        Draft::new(files, model, &self.engine, &self.name, self.disk.home()).proposals()
    }

    fn document(&self, stage: Stage) -> Value {
        let page = self.now.files.page(stage);
        json!({
            "stage": stage,
            "title": stage.title(),
            "exists": page.is_some(),
            "blocks": page.map(|it| page::blocks(it)).unwrap_or_default(),
        })
    }

    /// Everything that the views show.
    fn evidence(&mut self) -> Result<Value> {
        let Version { files, model } = &self.now;
        let evidence = Evidence::read(files)?;
        Ok(evidence.view(files, model, self.disk.home(), &mut self.designs))
    }

    fn view(&mut self) -> Result<Value> {
        let evidence = self.evidence()?;
        let documents: Vec<_> = Stage::ALL.into_iter().map(|it| self.document(it)).collect();
        Ok(json!({
            "revision": self.revision,
            "name": self.name,
            "items": self.now.model.items,
            "links": self.now.model.links,
            "gaps": self.now.model.gaps(),
            "documents": documents,
            "conflicts": self.conflicts(),
            "proposals": self.proposals()?,
            "evidence": evidence,
            "diagrams": read_diagrams(&self.now.files)?,
            "errors": self.now.model.errors,
        }))
    }

    fn read_model(&mut self) -> Result<Value> {
        let evidence = self.evidence()?;
        Ok(json!({
            "evidence": evidence,
            "items": self.now.model.items,
            "links": self.now.model.links,
            "gaps": self.now.model.gaps(),
            "documents": self.pages().map(|(stage, _)| stage).collect::<Vec<_>>(),
            "proposals": self.proposals()?,
            "errors": self.now.model.errors,
        }))
    }

    /// Follows links from an item. Down is towards what depends on it.
    fn reach(&self, key: &str, is_down: bool) -> Vec<String> {
        let mut seen = HashSet::from([key.to_owned()]);
        let mut found = Vec::new();
        let mut next = vec![key.to_owned()];
        while let Some(key) = next.pop() {
            for link in self.now.model.links_of(&key) {
                // A design or a check depends on the requirement that it is for.
                let (upper, lower) = match link.kind {
                    LinkKind::Derive => (&link.from, &link.to),
                    LinkKind::Satisfy | LinkKind::Verify => (&link.to, &link.from),
                    LinkKind::Connect => continue,
                };
                let (from, to) = if is_down {
                    (upper, lower)
                } else {
                    (lower, upper)
                };
                if *from == key && seen.insert(to.clone()) {
                    found.push(to.clone());
                    next.push(to.clone());
                }
            }
        }
        found
    }

    fn trace(&self, key: &str) -> Result<Value> {
        let item = self.now.model.item(key)?;
        Ok(json!({
            "item": item,
            "comes_from": self.reach(key, false),
            "leads_to": self.reach(key, true),
        }))
    }

    fn problems(&self) -> Vec<Problem> {
        let errors = self.now.model.errors.iter().map(|text| Problem {
            is_error: true,
            text: text.clone(),
        });
        let conflicts = self.conflicts().into_iter().map(|it| Problem {
            is_error: true,
            text: match it.model {
                Some(_) => format!(
                    "The {} says something else about {} than the model.",
                    it.stage.title(),
                    it.key
                ),
                None => format!(
                    "The {} shows {}, which the model does not have.",
                    it.stage.title(),
                    it.key
                ),
            },
        });
        errors.chain(conflicts).collect()
    }

    pub fn answer(&mut self, method: &str, params: Value) -> Result<Value> {
        let key = |key: String| Ok(json!({ "key": key }));
        match method {
            "state" => return Ok(self.state()),
            "commands" => return write(commands()),
            "problems" => return write(self.problems()),
            "view" => return self.view(),
            "read_model" => return self.read_model(),
            "read_document" => return Ok(self.document(read::<Staged>(params)?.stage)),
            "trace" => return self.trace(&read::<Keyed>(params)?.key),
            "breakdown" => {
                let Version { files, model } = &self.now;
                return write(Breakdown::read(files)?.view(model));
            }
            "generate_breakdown" => self.change(|it| {
                it.change_breakdown(|it, model| {
                    it.generate(model);
                    Ok(())
                })
            })?,
            "add_element" => {
                let add = read(params)?;
                let added = self.change(|it| it.change_breakdown(|it, _| it.add(add)));
                return Ok(json!({ "id": added? }));
            }
            "set_element_title" => {
                let set = read(params)?;
                self.change(|it| it.change_breakdown(|it, _| it.set_title(&set)))?;
            }
            "move_element" => {
                let to = read(params)?;
                self.change(|it| it.change_breakdown(|it, _| it.move_to(to)))?;
            }
            "remove_element" => {
                let id = read(params)?;
                self.change(|it| it.change_breakdown(|it, _| it.remove(&id)))?;
            }
            "keep_element" => {
                let id = read(params)?;
                self.change(|it| it.change_breakdown(|it, _| it.keep(&id)))?;
            }
            "save" => self.save()?,
            "reopen" => self.reopen(read::<Flag>(params)?.is_on)?,
            "recover" => self.recover(read::<Flag>(params)?.is_on)?,
            "undo" => self.step_back(true)?,
            "redo" => self.step_back(false)?,
            "add_item" => {
                let add = read(params)?;
                return self.change(|it| it.add_item(&add)).and_then(key);
            }
            "set_statement" => {
                let set = read(params)?;
                self.change(|it| it.set_statement(&set))?;
            }
            "set_title" => {
                let set = read(params)?;
                return self.change(|it| it.set_title(&set)).and_then(key);
            }
            "set_about" => {
                let set = read(params)?;
                self.change(|it| it.set_about(&set))?;
            }
            "add_interface" => {
                let add = read(params)?;
                return self.change(|it| it.add_interface(&add)).and_then(key);
            }
            "set_check" => {
                let set = read(params)?;
                return self.change(|it| it.set_check(&set)).and_then(key);
            }
            "link" => {
                let ends = read(params)?;
                self.change(|it| it.link(&ends))?;
            }
            "unlink" => {
                let ends = read(params)?;
                self.change(|it| it.unlink(&ends))?;
            }
            "move_box" => {
                let to = read(params)?;
                self.change(|it| it.move_box(to))?;
            }
            "arrange" => {
                let arrange = read(params)?;
                self.change(|it| it.arrange(&arrange))?;
            }
            "delete_item" => {
                let delete = read(params)?;
                self.change(|it| it.delete_item(&delete))?;
            }
            "link_design" => {
                let link = read(params)?;
                self.change(|it| it.link_design(link))?;
            }
            "unlink_design" => {
                let link: LinkName = read(params)?;
                self.change(|it| it.change_evidence(|it| it.unlink(&link)))?;
            }
            "set_limits" => {
                let limits = read(params)?;
                self.change(|it| it.change_evidence(|it| it.set_limits(&limits)))?;
            }
            "record_result" => {
                let record = read(params)?;
                let mut designs = std::mem::take(&mut self.designs);
                let recorded = self.change(|it| it.record_result(record, &mut designs));
                self.designs = designs;
                recorded?;
            }
            "validate" => {
                let by = read(params)?;
                self.change(|it| it.validate(by))?;
            }
            "withdraw_validation" => {
                let Staged { stage } = read(params)?;
                self.change(|it| {
                    it.change_evidence(|it| {
                        it.withdraw(stage);
                        Ok(())
                    })
                })?;
            }
            "create_document" => {
                let Staged { stage } = read(params)?;
                self.change(|it| it.create_page(stage))?;
                return Ok(self.document(stage));
            }
            "add_block" => {
                let AddBlock {
                    stage,
                    index,
                    kind,
                    level,
                    text,
                    item,
                    part,
                } = read(params)?;
                if let Some(part) = part {
                    self.change(|it| it.add_part_heading(stage, index, level, &part))?;
                    return Ok(json!({}));
                }
                self.change(|it| match (&item, kind) {
                    (Some(key), _) => it.show_item(stage, index, key),
                    (None, BlockKind::Item) => Err("Which item shall it show?".into()),
                    (None, _) => it.add_block(stage, index, &Block::new(kind, level, &text)),
                })?;
            }
            "set_block" => {
                let SetBlock {
                    stage,
                    index,
                    was,
                    kind,
                    level,
                    text,
                } = read(params)?;
                let block = Block::new(kind, level, &text);
                self.change(|it| it.set_block(stage, index, was.as_deref(), &block))?;
            }
            "write_block" => {
                let block: WriteBlock = read(params)?;
                self.write_block(block)?;
            }
            "turn_into_item" => {
                let turn: TurnIntoItem = read(params)?;
                let was = turn.was.as_deref();
                let added =
                    self.change(|it| it.turn_into_item(turn.stage, turn.index, was, turn.kind));
                return added.and_then(key);
            }
            "move_block" => {
                let MoveBlock {
                    stage,
                    from,
                    to,
                    with_about,
                } = read(params)?;
                let mut asks = None;
                let moved = self.change(|it| {
                    asks = it.move_block(stage, from, to, with_about)?;
                    match &asks {
                        Some(asks) => Err(asks.clone()),
                        None => Ok(()),
                    }
                });
                // Nothing has changed if the person has to decide first.
                return match asks {
                    Some(asks) => Ok(json!({ "asks": asks })),
                    None => moved.map(|()| json!({})),
                };
            }
            "remove_block" => {
                let PlacedBlock { stage, index, was } = read(params)?;
                self.change(|it| it.remove_block(stage, index, was.as_deref()))?;
            }
            "resolve_copy" => {
                let ResolveCopy {
                    stage,
                    index,
                    take_document,
                } = read(params)?;
                self.change(|it| it.resolve_copy(stage, index, take_document))?;
            }
            "import_document" => {
                let Import { stage, text, by } = read(params)?;
                let count = self.change(|it| it.import(stage, &text, &by))?;
                return Ok(json!({ "proposed": count }));
            }
            "propose" => return self.propose(read(params)?),
            "accept" => {
                let Ids { ids } = read(params)?;
                let keys = self.change(|it| it.accept(&ids))?;
                return Ok(json!({ "keys": keys }));
            }
            "reject" => {
                let Ids { ids } = read(params)?;
                self.change(|it| it.reject(&ids))?;
            }
            _ => return Err(format!("{method} is not known.")),
        }
        Ok(json!({}))
    }

    /// For agents: writes text, but no needs or requirements.
    fn write_block(&mut self, block: WriteBlock) -> Result<()> {
        let WriteBlock {
            stage,
            index,
            replaces,
            kind,
            level,
            text,
        } = block;
        let kind = kind.unwrap_or(BlockKind::Paragraph);
        if kind == BlockKind::Item {
            return Err("Needs and requirements are proposed with `propose`.".into());
        }
        let block = Block::new(kind, level, &text);
        self.change(|it| {
            let Some(was) = &replaces else {
                return it.add_block(stage, index, &block);
            };
            let index = index.ok_or("Which block does it replace? Give its `index`.")?;
            let blocks = page::blocks(it.files.page(stage).map_or("", |it| it));
            if blocks.get(index).is_some_and(|it| it.item.is_some()) {
                return Err("Changes of needs and requirements are proposed.".into());
            }
            it.set_block(stage, index, Some(was), &block)
        })
    }

    fn propose(&mut self, Propose { by, why, changes }: Propose) -> Result<Value> {
        if changes.is_empty() {
            return Err("There are no changes.".into());
        }
        let keys = self.change(|it| {
            let mut keys = Vec::new();
            for ProposedChange { command, arguments } in changes {
                keys.push(it.propose(Proposal {
                    id: 0,
                    by: by.clone(),
                    why: why.clone(),
                    command,
                    arguments,
                    was: None,
                    source: None,
                })?);
            }
            Ok(keys)
        })?;
        Ok(json!({
            "names": keys,
            "note": "Proposed. The person accepts or rejects this in Zee.",
        }))
    }
}

/// What agents can ask. A person decides about needs, requirements, and links, so
/// agents can only propose those.
fn commands() -> Vec<Command> {
    let stages: Vec<_> = Stage::ALL.into_iter().map(|it| json!(it)).collect();
    let stage = json!({ "type": "string", "enum": stages });
    let index = json!({ "type": "integer", "description": "As `read_document` counts, from 0." });
    vec![
        Command::new(
            "read_model",
            "Read the Model",
            "Gives all needs (N-), requirements (R-), parts, ports, interfaces, and checks (V-), \
             the links between them, the documents that exist, and what is proposed. `about` is \
             the part or interface that a requirement is about; without it, that is the whole \
             system. The `stage` of a check follows from that. `gaps` has hints at what may be \
             missing: requirements with `no_source`, needs and requirements that are \
             `unfulfilled`, and parts that are `unasked` for. `evidence` has the designs that \
             items are linked to, the results of checks, and the stages that the person validated. \
             `changes` in it says what is different since, so that the result does not count any \
             more.",
            json!({}),
            &[],
        )
        .read_only(),
        Command::new(
            "read_document",
            "Read a Document",
            "Gives the blocks of the document of a stage, in order.",
            json!({ "stage": stage }),
            &["stage"],
        )
        .read_only(),
        Command::new(
            "trace",
            "Trace an Item",
            "Gives everything that an item comes from, up to the needs, and everything that \
             depends on it.",
            json!({ "key": { "type": "string", "description": "For example R-2." } }),
            &["key"],
        )
        .read_only(),
        Command::new(
            "create_document",
            "Create a Document",
            "Starts the document of a stage from a template with questions to answer.",
            json!({ "stage": stage }),
            &["stage"],
        ),
        Command::new(
            "write_block",
            "Write a Block",
            "Adds a block of text to a document, or replaces one. Needs and requirements are \
             proposed with `propose` instead.",
            json!({
                "stage": stage,
                "index": index,
                "replaces": {
                    "type": "string",
                    "description": "The text of the block at `index` now. Without it, the block \
                                    is added before `index`, or at the end.",
                },
                "kind": { "type": "string", "enum": ["heading", "paragraph", "list", "code"] },
                "level": { "type": "integer", "description": "Of a heading." },
                "text": { "type": "string" },
            }),
            &["stage", "text"],
        ),
        Command::new(
            "propose",
            "Propose Changes",
            "Proposes changes of needs, requirements, parts, ports, interfaces, checks, and links. The person \
             accepts or rejects them. New items get their names at once, so that later changes \
             can refer to them. Links are `derive` from an origin to what follows from it, \
             `satisfy` from a part or interface to a requirement, and `verify` from a check to a requirement.",
            json!({
                "by": { "type": "string", "description": "Your name, for example Codex." },
                "why": { "type": "string" },
                "changes": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "command": { "type": "string", "enum": PROPOSABLE },
                            "arguments": {
                                "type": "object",
                                "description": "add_item: kind (need, requirement, part, \
                                                port), statement, title, stage, parent, and \
                                                about (the part or interface that a requirement \
                                                is about). add_interface: from and to (two \
                                                ports), title, statement. set_about: key, about \
                                                (nothing for the whole system). set_statement: \
                                                key, statement. set_title: key, title. set_check: \
                                                key, method (test, analysis, inspection, \
                                                demonstration), criterion. link and unlink: kind, \
                                                from, to. link_design: item, file (from the \
                                                folder of the model), name, and to check a number \
                                                of the design, measure with label, command, \
                                                arguments, value (a JSON pointer into the \
                                                reply), at_least, at_most. delete_item: key, \
                                                with_links.",
                            },
                        },
                        "required": ["command", "arguments"],
                    },
                },
            }),
            &["changes"],
        ),
    ]
}
