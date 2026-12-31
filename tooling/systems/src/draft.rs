//! A change that is being made: new texts of the files, with the model that they
//! say. Nothing of it counts until the whole change has worked.

use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use simulator_kit::{Result, read};

use crate::{
    evidence::{DesignFiles, DesignLink, Evidence, RecordResult, Validate, without_nulls},
    files::{Files, LAYOUT, PROPOSALS, page_name},
    model::{Engine, Item, Kind, LinkKind, Method, Model, NewRequirement, Stage, one_paragraph},
    page::{self, Block, BlockKind},
};

/// What an agent or an import suggests. It is a command with its arguments, which
/// runs when the person accepts it.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Proposal {
    pub id: u32,
    pub by: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    pub command: String,
    pub arguments: Value,
    /// The statement that was there when the change was proposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
    /// The document that it was found in, and the text there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Source {
    pub stage: Stage,
    pub text: String,
}

#[derive(Default, Deserialize, Serialize)]
struct Proposals {
    #[serde(default)]
    proposal: Vec<Proposal>,
}

#[derive(Default, Deserialize, Serialize)]
struct Layout {
    /// The highest number of each kind of name, so that none is used again.
    #[serde(default)]
    last_names: BTreeMap<String, u32>,
    #[serde(default, rename = "diagram", skip_serializing_if = "Vec::is_empty")]
    diagrams: Vec<Diagram>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagramKind {
    /// Needs, requirements, and parts with their links.
    Trace,
    /// Parts inside parts, and what connects them.
    Structure,
}

/// Where a person put the boxes of a diagram. The others are arranged by Zee.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Diagram {
    pub kind: DiagramKind,
    /// The part that is shown from inside. Without it, the whole system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<String>,
    pub boxes: BTreeMap<String, [f64; 2]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arrange {
    pub kind: DiagramKind,
    pub of: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveBox {
    pub kind: DiagramKind,
    pub of: Option<String>,
    pub key: String,
    /// From the corner of the box or the diagram that it is in.
    pub to: [f64; 2],
}

fn read_layout(files: &Files) -> Result<Layout> {
    toml::from_str(files.text(LAYOUT)).map_err(|error| format!("{LAYOUT} cannot be read: {error}"))
}

pub fn read_diagrams(files: &Files) -> Result<Vec<Diagram>> {
    Ok(read_layout(files)?.diagrams)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddItem {
    pub kind: Kind,
    #[serde(default)]
    pub statement: String,
    pub title: Option<String>,
    pub stage: Option<Stage>,
    /// What a requirement follows from, or the part that a part belongs to.
    pub parent: Option<String>,
    /// Where it goes in the document of its stage.
    pub block: Option<usize>,
    /// Reserved by a proposal.
    pub key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetStatement {
    pub key: String,
    pub statement: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetTitle {
    pub key: String,
    pub title: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetCheck {
    /// A requirement, or a check.
    pub key: String,
    pub method: Option<Method>,
    pub criterion: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkEnds {
    pub kind: LinkKind,
    pub from: String,
    pub to: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteItem {
    pub key: String,
    /// Whether what is linked to it is known, and its links go as well.
    #[serde(default)]
    pub with_links: bool,
}

/// What can be proposed.
pub const PROPOSABLE: [&str; 8] = [
    "add_item",
    "set_statement",
    "set_title",
    "set_check",
    "link",
    "unlink",
    "link_design",
    "delete_item",
];

pub struct Draft<'a> {
    pub files: Files,
    pub model: Model,
    engine: &'a Engine,
    /// Names the model when it has nothing in it yet.
    name: &'a str,
    /// The folder that the model is in.
    folder: &'a Path,
}

/// An item without where it is in the text.
fn said(item: &Item) -> impl PartialEq + '_ {
    let Item {
        key,
        kind,
        stage,
        title,
        statement,
        parent,
        method,
        ..
    } = item;
    (key, *kind, *stage, title, statement, parent, *method)
}

impl<'a> Draft<'a> {
    pub fn new(
        files: Files,
        model: Model,
        engine: &'a Engine,
        name: &'a str,
        folder: &'a Path,
    ) -> Self {
        Self {
            files,
            model,
            engine,
            name,
            folder,
        }
    }

    /// Takes over a new text of the model, if it says what it said before about
    /// everything but these items and is no worse than before.
    fn edit(&mut self, text: String, touched: &[String]) -> Result<()> {
        let model = self.engine.read(&text)?;
        if model.errors.len() > self.model.errors.len() {
            let new = model
                .errors
                .iter()
                .find(|it| !self.model.errors.contains(it));
            let new = new.or(model.errors.last()).cloned().unwrap_or_default();
            return Err(format!("The model would be wrong after this. {new}"));
        }
        let is_other = |key: &String| !touched.contains(key);
        let others = |model: &'_ Model| {
            let items = model.items.iter().filter(|it| is_other(&it.key));
            items.cloned().collect::<Vec<_>>()
        };
        let (before, after) = (others(&self.model), others(&model));
        let is_same = before.len() == after.len()
            && before
                .iter()
                .zip(&after)
                .all(|(it, other)| said(it) == said(other));
        let links = |model: &Model| {
            let links = model.links.iter();
            let links = links.filter(|it| is_other(&it.from) && is_other(&it.to));
            links
                .map(|it| (it.kind, it.from.clone(), it.to.clone()))
                .collect::<Vec<_>>()
        };
        if !is_same || links(&self.model) != links(&model) {
            return Err("This would change other parts of the model too.".into());
        }
        self.take(text, model);
        Ok(())
    }

    fn take(&mut self, text: String, model: Model) {
        self.files.model = text.into();
        self.model = model;
    }

    /// Gives a model that says nothing yet its outermost package.
    fn begin(&mut self) -> Result<()> {
        if !self.files.model.trim().is_empty() {
            return Ok(());
        }
        let name = sysml_syntax::quote(self.name);
        let text = format!("{}package {name} {{\n}}\n", self.files.model);
        self.edit(text, &[])
    }

    fn layout(&self) -> Result<Layout> {
        read_layout(&self.files)
    }

    /// A short name that nothing has or had.
    fn next_name(&mut self, kind: Kind) -> Result<String> {
        let letter = kind.letter().ok_or("Parts need a name.")?;
        let mut layout = self.layout()?;
        let number = |name: &str| -> Option<u32> {
            name.strip_prefix(letter)?.strip_prefix('-')?.parse().ok()
        };
        let known = self.model.items.iter().map(|it| it.key.clone());
        let proposed = self.proposals()?.into_iter().filter_map(|it| {
            let key = it.arguments.get("key")?.as_str()?;
            Some(key.to_owned())
        });
        let shown = Stage::ALL.into_iter().filter_map(|it| self.files.page(it));
        let shown = shown
            .flat_map(|it| page::blocks(it))
            .filter_map(|it| it.item);
        let last = known
            .chain(proposed)
            .chain(shown)
            .filter_map(|it| number(&it))
            .max();
        let stored = layout.last_names.get(&letter.to_string()).copied();
        let next = last.max(stored).unwrap_or(0) + 1;
        layout.last_names.insert(letter.into(), next);
        self.set_layout(&layout)?;
        Ok(format!("{letter}-{next}"))
    }

    fn set_layout(&mut self, layout: &Layout) -> Result<()> {
        let text = toml::to_string(layout).map_err(|error| error.to_string())?;
        self.files.set(LAYOUT, text);
        Ok(())
    }

    pub fn move_box(&mut self, MoveBox { kind, of, key, to }: MoveBox) -> Result<()> {
        self.model.item(&key)?;
        if !to.iter().all(|it| it.is_finite()) {
            return Err("The box needs a place.".into());
        }
        let mut layout = self.layout()?;
        let known = |key: &String| self.model.item(key).is_ok();
        layout
            .diagrams
            .retain(|it| it.of.as_ref().is_none_or(known));
        for diagram in &mut layout.diagrams {
            diagram.boxes.retain(|key, _| known(key));
        }
        let mut diagrams = layout.diagrams.iter_mut();
        let to = to.map(f64::round);
        match diagrams.find(|it| it.kind == kind && it.of == of) {
            Some(diagram) => {
                diagram.boxes.insert(key, to);
            }
            None => layout.diagrams.push(Diagram {
                kind,
                of,
                boxes: BTreeMap::from([(key, to)]),
            }),
        }
        self.set_layout(&layout)
    }

    /// Forgets where a person put the boxes.
    pub fn arrange(&mut self, Arrange { kind, of }: &Arrange) -> Result<()> {
        let mut layout = self.layout()?;
        let count = layout.diagrams.len();
        layout
            .diagrams
            .retain(|it| it.kind != *kind || it.of != *of);
        match layout.diagrams.len() == count {
            true => Ok(()),
            false => self.set_layout(&layout),
        }
    }

    fn rename_in_diagrams(&mut self, renamed: impl Fn(&str) -> String) -> Result<()> {
        let mut layout = self.layout()?;
        if layout.diagrams.is_empty() {
            return Ok(());
        }
        for diagram in &mut layout.diagrams {
            diagram.of = diagram.of.as_deref().map(&renamed);
            let boxes = std::mem::take(&mut diagram.boxes).into_iter();
            diagram.boxes = boxes.map(|(key, place)| (renamed(&key), place)).collect();
        }
        self.set_layout(&layout)
    }

    fn free_name(&mut self, kind: Kind, wanted: Option<&str>) -> Result<String> {
        match wanted {
            Some(key) if self.model.item(key).is_ok() => {
                Err(format!("The model has {key} already."))
            }
            Some(key) => Ok(key.into()),
            None => self.next_name(kind),
        }
    }

    fn change_page(
        &mut self,
        stage: Stage,
        change: impl FnOnce(&str) -> Result<String>,
    ) -> Result<()> {
        let page = self.files.page(stage).cloned();
        let missing = || format!("There is no document for the {} yet.", stage.title());
        let text = change(&page.ok_or_else(missing)?)?;
        self.files.set(page_name(stage), text);
        Ok(())
    }

    fn change_pages(&mut self, change: impl Fn(&str) -> Result<String>) -> Result<()> {
        for stage in Stage::ALL {
            if self.files.page(stage).is_some() {
                self.change_page(stage, &change)?;
            }
        }
        Ok(())
    }

    /// The stage of a new item, if its kind can be there.
    fn stage_for(add: &AddItem) -> Result<Stage> {
        let usual = match add.kind {
            Kind::Need => Stage::ConceptOfOperations,
            Kind::Requirement => Stage::SystemRequirements,
            Kind::Part => Stage::SystemArchitecture,
            Kind::Check => return Err("A check is added with `set_check`.".into()),
        };
        let stage = add.stage.unwrap_or(usual);
        let is_first = stage == Stage::ConceptOfOperations;
        match add.kind {
            Kind::Need if !is_first => Err("Needs belong to the concept of operations.".into()),
            Kind::Requirement if is_first => {
                Err("The concept of operations has needs. Requirements come after it.".into())
            }
            Kind::Part if stage < Stage::SystemArchitecture => {
                Err("Parts belong to the system architecture or the detailed design.".into())
            }
            _ => Ok(stage),
        }
    }

    /// Adds needs and requirements as one change of the text.
    fn add_requirements(&mut self, adds: &[AddItem]) -> Result<Vec<String>> {
        self.begin()?;
        let mut keys = Vec::new();
        let mut new = Vec::new();
        for add in adds {
            if one_paragraph(&add.statement).is_empty() {
                return Err("A need or a requirement needs a statement.".into());
            }
            let key = self.free_name(add.kind, add.key.as_deref())?;
            if keys.contains(&key) {
                return Err(format!("{key} is there twice."));
            }
            let title = add.title.clone().filter(|it| !it.trim().is_empty());
            new.push(NewRequirement {
                key: key.clone(),
                stage: Self::stage_for(add)?,
                title,
                statement: add.statement.clone(),
                origin: add.parent.clone(),
            });
            keys.push(key);
        }
        let text = self.model.add_requirements(&self.files.model, &new)?;
        self.edit(text, &keys)?;
        for (add, key) in adds.iter().zip(&keys) {
            self.show_new(key, add.block)?;
        }
        Ok(keys)
    }

    /// Puts a new item into the document of its stage, if there is one.
    fn show_new(&mut self, key: &str, block: Option<usize>) -> Result<()> {
        let item = self.model.item(key)?.clone();
        let Some(stage) = item.stage else {
            return Ok(());
        };
        if block.is_some() {
            self.start_page(stage, Some(key));
        }
        match (self.files.page(stage).is_some(), block) {
            (false, _) => Ok(()),
            (true, Some(index)) => self.change_page(stage, |text| {
                Ok(page::inserted(text, Some(index), &Block::of_item(&item)))
            }),
            (true, None) => self.change_page(stage, |text| Ok(page::with_new_item(text, &item))),
        }
    }

    pub fn add_item(&mut self, add: &AddItem) -> Result<String> {
        if add.kind.is_requirement() {
            let keys = self.add_requirements(std::slice::from_ref(add))?;
            return keys.into_iter().next().ok_or("Nothing was added.".into());
        }
        let stage = Self::stage_for(add)?;
        self.begin()?;
        let name = add.title.as_deref().unwrap_or_default().trim();
        if name.is_empty() {
            return Err("A part needs a name, as its `title`.".into());
        }
        let key = match &add.parent {
            Some(parent) => format!("{parent}.{name}"),
            None => name.into(),
        };
        let key = self.free_name(Kind::Part, Some(&key))?;
        let parent = add.parent.as_deref();
        let text = &self.files.model;
        let text = self
            .model
            .add_part(text, stage, parent, name, &add.statement)?;
        self.edit(text, std::slice::from_ref(&key))?;
        self.show_new(&key, add.block)?;
        Ok(key)
    }

    pub fn set_statement(&mut self, SetStatement { key, statement }: &SetStatement) -> Result<()> {
        let item = self.model.item(key)?;
        if item.kind.is_requirement() && one_paragraph(statement).is_empty() {
            return Err("A need or a requirement needs a statement.".into());
        }
        if item.statement != one_paragraph(statement) {
            let text = self
                .model
                .set_statement(&self.files.model, key, statement)?;
            self.edit(text, std::slice::from_ref(key))?;
        }
        let item = self.model.item(key)?.clone();
        self.change_pages(|text| Ok(page::with_statement(text, &item)))
    }

    /// Changes the title of a requirement, or the name of a part everywhere.
    pub fn set_title(&mut self, SetTitle { key, title }: &SetTitle) -> Result<String> {
        let title = title.trim();
        if title.is_empty() {
            return Err("The title is empty.".into());
        }
        if self.model.item(key)?.kind != Kind::Part {
            let text = self.model.set_title(&self.files.model, key, title)?;
            self.edit(text, std::slice::from_ref(key))?;
            return Ok(key.clone());
        }
        let new = match key.rsplit_once('.') {
            Some((parent, _)) => format!("{parent}.{title}"),
            None => title.into(),
        };
        if new == *key {
            return Ok(new);
        }
        self.free_name(Kind::Part, Some(&new))?;
        let text = self.engine.rename(&self.files.model, key, title)?;
        let model = self.engine.read(&text)?;
        // What is inside the part gets another path as well.
        let renamed = |it: &str| match it.strip_prefix(key.as_str()) {
            Some("") => new.clone(),
            Some(rest) if rest.starts_with('.') => format!("{new}{rest}"),
            _ => it.into(),
        };
        let expected = self.model.items.iter().map(|it| renamed(&it.key));
        let is_same = expected.eq(model.items.iter().map(|it| it.key.clone()));
        if !is_same
            || model.errors.len() > self.model.errors.len()
            || model.links.len() != self.model.links.len()
        {
            return Err("This name would change other parts of the model too.".into());
        }
        let keys: Vec<_> = self.model.items.iter().map(|it| it.key.clone()).collect();
        self.take(text, model);
        for key in keys {
            let new = renamed(&key);
            if new != key {
                self.change_pages(|text| page::with_key(text, &key, &new))?;
                self.change_pages(|text| Ok(page::with_diagrams_of(text, &key, &new)))?;
            }
        }
        self.change_evidence(|it| {
            it.rename(renamed);
            Ok(())
        })?;
        self.rename_in_diagrams(renamed)?;
        Ok(new)
    }

    pub fn set_check(&mut self, set: &SetCheck) -> Result<String> {
        let item = self.model.item(&set.key)?;
        let check = match item.kind {
            Kind::Check => Some(item.key.clone()),
            Kind::Part => return Err(format!("{} is a part, not a requirement.", set.key)),
            _ => self
                .model
                .checks_of(&set.key)
                .next()
                .map(|it| it.key.clone()),
        };
        let Some(check) = check else {
            let key = self.next_name(Kind::Check)?;
            let method = set.method.unwrap_or(Method::Inspection);
            let criterion = set.criterion.as_deref().unwrap_or_default();
            let text = &self.files.model;
            let text = self
                .model
                .add_check(text, &key, &set.key, method, criterion)?;
            self.edit(text, std::slice::from_ref(&key))?;
            return Ok(key);
        };
        if let Some(method) = set.method {
            let text = self.model.set_method(&self.files.model, &check, method)?;
            self.edit(text, std::slice::from_ref(&check))?;
        }
        if let Some(criterion) = &set.criterion {
            self.set_statement(&SetStatement {
                key: check.clone(),
                statement: criterion.clone(),
            })?;
        }
        Ok(check)
    }

    pub fn link(&mut self, LinkEnds { kind, from, to }: &LinkEnds) -> Result<()> {
        let text = self.model.link(&self.files.model, *kind, from, to)?;
        self.edit(text, &[from.clone(), to.clone()])?;
        let is_there = |it: &crate::model::Link| (it.kind, &it.from, &it.to) == (*kind, from, to);
        match self.model.links.iter().any(is_there) {
            true => Ok(()),
            false => Err(format!(
                "SysML does not see a link between {from} and {to}."
            )),
        }
    }

    pub fn unlink(&mut self, LinkEnds { kind, from, to }: &LinkEnds) -> Result<()> {
        let text = self.model.unlink(&self.files.model, *kind, from, to)?;
        self.edit(text, &[from.clone(), to.clone()])
    }

    pub fn delete_item(&mut self, DeleteItem { key, with_links }: &DeleteItem) -> Result<()> {
        let gone = self.model.goes_with(key)?;
        let links = self.model.links.iter();
        let designs = Evidence::read(&self.files)?.designs.into_iter();
        let designs = designs.filter(|it| gone.contains(&it.item));
        let links: Vec<_> = links
            .filter(|it| gone.contains(&it.from) || gone.contains(&it.to))
            .map(|it| format!("{} and {}", it.from, it.to))
            .chain(designs.map(|it| format!("{} and {} in {}", it.item, it.name, it.file)))
            .collect();
        let others: Vec<_> = gone.iter().filter(|it| *it != key).cloned().collect();
        if !with_links && !(links.is_empty() && others.is_empty()) {
            let mut losses = Vec::new();
            if !links.is_empty() {
                losses.push(format!("the links between {}", links.join(", ")));
            }
            if !others.is_empty() {
                losses.push(others.join(", "));
            }
            let losses = losses.join(" and ");
            return Err(format!("Deleting {key} also deletes {losses}."));
        }
        let text = self.model.delete(&self.files.model, &gone)?;
        self.edit(text, &gone)?;
        self.change_evidence(|it| {
            it.forget(&gone);
            Ok(())
        })?;
        self.change_pages(|text| page::without_items(text, &gone))
    }

    pub fn change_evidence(
        &mut self,
        change: impl FnOnce(&mut Evidence) -> Result<()>,
    ) -> Result<()> {
        let mut evidence = Evidence::read(&self.files)?;
        change(&mut evidence)?;
        evidence.write(&mut self.files)
    }

    pub fn link_design(&mut self, link: DesignLink) -> Result<()> {
        if self.model.item(&link.item)?.kind == Kind::Check {
            return Err(format!("{} is a check. Link its requirement.", link.item));
        }
        let link = link.normalized(self.folder)?;
        self.change_evidence(|it| {
            it.link(link);
            Ok(())
        })
    }

    pub fn record_result(&mut self, record: RecordResult, designs: &mut DesignFiles) -> Result<()> {
        let mut evidence = Evidence::read(&self.files)?;
        evidence.record(record, &self.model, self.folder, designs)?;
        evidence.write(&mut self.files)
    }

    pub fn validate(&mut self, by: Validate) -> Result<()> {
        let mut evidence = Evidence::read(&self.files)?;
        evidence.validate(by, &self.files, &self.model)?;
        evidence.write(&mut self.files)
    }

    pub fn create_page(&mut self, stage: Stage) -> Result<()> {
        if self.files.page(stage).is_some() {
            return Err(format!(
                "There is a document for the {} already.",
                stage.title()
            ));
        }
        self.begin()?;
        let text = page::template(stage, &self.model);
        self.files.set(page_name(stage), text);
        Ok(())
    }

    fn block(&self, stage: Stage, index: usize, was: Option<&str>) -> Result<Block> {
        let text = self.files.page(stage).map_or("", |it| it);
        let block = page::blocks(text).into_iter().nth(index);
        let block = block.ok_or_else(|| format!("The document has no block {index}."))?;
        if was.is_some_and(|it| it.trim() != block.text.trim()) {
            return Err("The document has changed since. Read it again.".into());
        }
        Ok(block)
    }

    /// Starts a document without a template. What the model has for its stage already is
    /// in it, except for an item that is about to be added.
    fn start_page(&mut self, stage: Stage, except: Option<&str>) {
        if self.files.page(stage).is_some() {
            return;
        }
        let items = self.model.items.iter();
        let items = items.filter(|it| it.stage == Some(stage) && it.kind != Kind::Check);
        let items = items.filter(|it| Some(it.key.as_str()) != except);
        let text = items.fold(String::new(), |text, it| {
            page::inserted(&text, None, &Block::of_item(it))
        });
        self.files.set(page_name(stage), text);
    }

    pub fn add_block(&mut self, stage: Stage, index: Option<usize>, block: &Block) -> Result<()> {
        self.start_page(stage, None);
        self.change_page(stage, |text| Ok(page::inserted(text, index, block)))
    }

    /// Shows an item of the model in a document.
    pub fn show_item(&mut self, stage: Stage, index: Option<usize>, key: &str) -> Result<()> {
        let block = Block::of_item(self.model.item(key)?);
        self.add_block(stage, index, &block)
    }

    /// Changes the text of a block, and its kind. The text of an item changes the
    /// model.
    pub fn set_block(
        &mut self,
        stage: Stage,
        index: usize,
        was: Option<&str>,
        new: &Block,
    ) -> Result<()> {
        let block = self.block(stage, index, was)?;
        if let Some(key) = block.item {
            if new.kind != BlockKind::Item {
                return Err(format!("{key} is in the model. Remove the block instead."));
            }
            let statement = new.text.clone();
            return self.set_statement(&SetStatement { key, statement });
        }
        if new.kind == BlockKind::Item {
            return Err("Use `turn_into_item` for that.".into());
        }
        self.change_page(stage, |text| page::replaced(text, index, new))
    }

    /// Makes an item from the text of a block and shows it in its place.
    pub fn turn_into_item(
        &mut self,
        stage: Stage,
        index: usize,
        was: Option<&str>,
        kind: Kind,
    ) -> Result<String> {
        let block = self.block(stage, index, was)?;
        let signs = ['-', '*', '+', ' '];
        let statement = block.text.trim_start_matches(signs).to_owned();
        self.change_page(stage, |text| page::removed(text, index))?;
        self.add_item(&AddItem {
            kind,
            statement,
            title: None,
            stage: Some(stage),
            parent: None,
            block: Some(index),
            key: None,
        })
    }

    pub fn move_block(&mut self, stage: Stage, from: usize, to: usize) -> Result<()> {
        self.change_page(stage, |text| page::moved(text, from, to))
    }

    pub fn remove_block(&mut self, stage: Stage, index: usize, was: Option<&str>) -> Result<()> {
        self.block(stage, index, was)?;
        self.change_page(stage, |text| page::removed(text, index))
    }

    /// Decides between the copy of a statement in a document and the model.
    pub fn resolve_copy(&mut self, stage: Stage, index: usize, take_document: bool) -> Result<()> {
        let block = self.block(stage, index, None)?;
        let key = block.item.ok_or("This block shows nothing of the model.")?;
        let statement = match (take_document, self.model.item(&key)) {
            (true, _) => block.text,
            (false, Ok(item)) => item.statement.clone(),
            (false, Err(_)) => return self.change_page(stage, |text| page::removed(text, index)),
        };
        self.set_statement(&SetStatement { key, statement })
    }

    pub fn proposals(&self) -> Result<Vec<Proposal>> {
        let proposals: Proposals = toml::from_str(self.files.text(PROPOSALS))
            .map_err(|error| format!("{PROPOSALS} cannot be read: {error}"))?;
        Ok(proposals.proposal)
    }

    fn set_proposals(&mut self, proposal: Vec<Proposal>) -> Result<()> {
        if proposal.is_empty() {
            self.files.beside.remove(PROPOSALS);
            return Ok(());
        }
        let text = toml::to_string(&Proposals { proposal }).map_err(|error| error.to_string())?;
        self.files.set(PROPOSALS, text);
        Ok(())
    }

    /// Keeps a change for the person to decide about. Gives the name that a new
    /// item will have, so that other proposals can refer to it.
    pub fn propose(&mut self, mut proposal: Proposal) -> Result<Option<String>> {
        let Proposal {
            command, arguments, ..
        } = &proposal;
        if !PROPOSABLE.contains(&command.as_str()) {
            let known = PROPOSABLE.join(", ");
            return Err(format!("{command} cannot be proposed. These can: {known}."));
        }
        let mut proposals = self.proposals()?;
        let is_known = |key: &str| {
            let is_proposed = |it: &Proposal| {
                it.command == "add_item" && it.arguments.get("key") == Some(&Value::from(key))
            };
            match self.model.item(key).is_ok() || proposals.iter().any(is_proposed) {
                true => Ok(()),
                false => Err(format!("There is no {key} in the model or the proposals.")),
            }
        };
        let mut reserved = None;
        match command.as_str() {
            "add_item" => {
                let mut add: AddItem = read(arguments.clone())?;
                Self::stage_for(&add)?;
                if let Some(parent) = &add.parent {
                    is_known(parent)?;
                }
                if add.kind.is_requirement() && one_paragraph(&add.statement).is_empty() {
                    return Err("A need or a requirement needs a statement.".into());
                }
                let key = match (add.kind, &add.title, &add.parent) {
                    (Kind::Part, None, _) => {
                        return Err("A part needs a name, as its `title`.".into());
                    }
                    (Kind::Part, Some(name), Some(parent)) => format!("{parent}.{name}"),
                    (Kind::Part, Some(name), None) => name.clone(),
                    _ => {
                        let wanted = add.key.take().filter(|it| is_known(it).is_err());
                        self.free_name(add.kind, wanted.as_deref())?
                    }
                };
                proposal.arguments["key"] = key.clone().into();
                reserved = Some(key);
            }
            "set_statement" => {
                let SetStatement { key, .. } = read(arguments.clone())?;
                is_known(&key)?;
                proposal.was = self.model.item(&key).ok().map(|it| it.statement.clone());
            }
            "set_title" => is_known(&read::<SetTitle>(arguments.clone())?.key)?,
            "set_check" => is_known(&read::<SetCheck>(arguments.clone())?.key)?,
            "link_design" => {
                let link: DesignLink = read(arguments.clone())?;
                is_known(&link.item)?;
                link.normalized(self.folder)?;
            }
            "delete_item" => is_known(&read::<DeleteItem>(arguments.clone())?.key)?,
            _ => {
                let LinkEnds { from, to, .. } = read(arguments.clone())?;
                is_known(&from)?;
                is_known(&to)?;
            }
        }
        proposal.id = proposals.iter().map(|it| it.id).max().unwrap_or(0) + 1;
        without_nulls(&mut proposal.arguments);
        proposals.push(proposal);
        self.set_proposals(proposals)?;
        Ok(reserved)
    }

    pub fn reject(&mut self, ids: &[u32]) -> Result<()> {
        let mut proposals = self.proposals()?;
        if let Some(missing) = ids
            .iter()
            .find(|id| proposals.iter().all(|it| it.id != **id))
        {
            return Err(format!("There is no proposal {missing}."));
        }
        proposals.retain(|it| !ids.contains(&it.id));
        self.set_proposals(proposals)
    }

    /// Makes proposed changes, in the order in which they were proposed.
    pub fn accept(&mut self, ids: &[u32]) -> Result<Vec<String>> {
        let chosen = self.proposals()?.into_iter();
        let chosen: Vec<_> = chosen.filter(|it| ids.contains(&it.id)).collect();
        self.reject(ids)?;
        let mut changed = Vec::new();
        let mut rest = chosen.as_slice();
        while let Some(first) = rest.first() {
            // Reading the model again for each of many new requirements is slow.
            let adds = rest.iter().map_while(|it| {
                let is_add = it.command == "add_item";
                let add: AddItem = is_add.then(|| read(it.arguments.clone()).ok()).flatten()?;
                add.kind.is_requirement().then_some(add)
            });
            let adds: Vec<_> = adds.collect();
            if adds.is_empty() {
                let key = self.accept_one(first);
                changed.push(key.map_err(|error| format!("Proposal {}: {error}", first.id))?);
                rest = &rest[1..];
                continue;
            }
            let keys = self.add_requirements(&adds)?;
            let (added, others) = rest.split_at(adds.len());
            for (proposal, key) in added.iter().zip(&keys) {
                if let Some(source) = &proposal.source {
                    self.replace_source(source, key)?;
                }
            }
            changed.extend(keys);
            rest = others;
        }
        Ok(changed)
    }

    fn accept_one(&mut self, proposal: &Proposal) -> Result<String> {
        let arguments = proposal.arguments.clone();
        Ok(match proposal.command.as_str() {
            "add_item" => self.add_item(&read(arguments)?)?,
            "set_statement" => {
                let set: SetStatement = read(arguments)?;
                let now = &self.model.item(&set.key)?.statement;
                if proposal.was.as_ref().is_some_and(|it| it != now) {
                    return Err(format!("{} has changed since this was proposed.", set.key));
                }
                self.set_statement(&set)?;
                set.key
            }
            "set_title" => self.set_title(&read(arguments)?)?,
            "set_check" => self.set_check(&read(arguments)?)?,
            "link" => {
                let ends: LinkEnds = read(arguments)?;
                self.link(&ends)?;
                ends.to
            }
            "unlink" => {
                let ends: LinkEnds = read(arguments)?;
                self.unlink(&ends)?;
                ends.to
            }
            "link_design" => {
                let link: DesignLink = read(arguments)?;
                let key = link.item.clone();
                self.link_design(link)?;
                key
            }
            "delete_item" => {
                let delete: DeleteItem = read(arguments)?;
                self.delete_item(&delete)?;
                delete.key
            }
            other => return Err(format!("{other} cannot be proposed.")),
        })
    }

    /// Shows an accepted requirement where its sentence was, if that is all that
    /// the block says.
    fn replace_source(&mut self, source: &Source, key: &str) -> Result<()> {
        let item = self.model.item(key)?.clone();
        let Some(text) = self.files.page(source.stage).cloned() else {
            return Ok(());
        };
        let blocks = page::blocks(&text);
        let is_source = |it: &Block| it.item.is_none() && it.text.trim() == source.text.trim();
        let Some(index) = blocks.iter().position(is_source) else {
            return Ok(());
        };
        let is_whole = page::is_only(&source.text, &item.statement);
        if !is_whole {
            return Ok(());
        }
        // It was put with the new ones when it was added.
        if item.stage == Some(source.stage) {
            self.change_page(source.stage, |text| {
                page::without_items(text, std::slice::from_ref(&item.key))
            })?;
        }
        self.change_page(source.stage, |text| {
            let text = page::replaced(text, index, &Block::of_item(&item))?;
            page::without_empty_section(&text)
        })
    }

    /// Adds a document, and proposes the requirements that it seems to have.
    pub fn import(&mut self, stage: Stage, text: &str, by: &str) -> Result<usize> {
        let new = page::blocks(text);
        if new.is_empty() {
            return Err("The text is empty.".into());
        }
        let page = self.files.page(stage).cloned();
        let page = page.filter(|it| !it.trim().is_empty());
        let text = text.trim();
        let whole = match page {
            Some(page) => format!("{}\n\n{text}\n", page.trim_end()),
            None => format!("{text}\n"),
        };
        self.files.set(page_name(stage), whole);
        let found = page::find_requirements(text);
        let count = found.len();
        for page::Found {
            key,
            statement,
            index,
        } in found
        {
            let is_need = match &key {
                Some(key) => key.starts_with('N'),
                None => stage == Stage::ConceptOfOperations,
            };
            let source = new.get(index).map(|it| it.text.clone()).unwrap_or_default();
            let mut arguments = serde_json::json!({
                "kind": if is_need { Kind::Need } else { Kind::Requirement },
                "statement": statement,
            });
            // A requirement can be found in a document of an earlier stage.
            if !is_need && stage > Stage::SystemRequirements {
                arguments["stage"] = serde_json::to_value(stage).map_err(|it| it.to_string())?;
            }
            if let Some(key) = key {
                arguments["key"] = key.into();
            }
            self.propose(Proposal {
                id: 0,
                by: by.into(),
                why: "Found in the text.".into(),
                command: "add_item".into(),
                arguments,
                was: None,
                source: Some(Source {
                    stage,
                    text: source,
                }),
            })?;
        }
        Ok(count)
    }
}
