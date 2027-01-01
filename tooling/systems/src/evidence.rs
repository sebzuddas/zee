//! What speaks for a requirement beside the model: the designs that it is linked to,
//! the results of its checks, and the stages that a person validated.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::{Value, json};
use simulator_kit::Result;

use crate::{
    files::{Files, RESULTS, Stamp, hash},
    model::{Item, LinkKind, Model, Stage},
    page,
};

#[derive(Default, Deserialize, Serialize)]
pub struct Evidence {
    #[serde(default, rename = "design", skip_serializing_if = "Vec::is_empty")]
    pub designs: Vec<DesignLink>,
    #[serde(default, rename = "result", skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<CheckResult>,
    #[serde(default, rename = "validation", skip_serializing_if = "Vec::is_empty")]
    pub validations: Vec<Validation>,
}

/// Something in a design that a requirement or a part is about.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DesignLink {
    pub item: String,
    /// From the folder of the model.
    pub file: String,
    pub name: String,
    /// Lets the workbench of the design find it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measure: Option<Measure>,
}

/// A number that a command reads from a design, and its limits.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Measure {
    #[serde(default)]
    pub label: String,
    pub command: String,
    /// A JSON pointer into the reply.
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_least: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_most: Option<f64>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub arguments: Value,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CheckResult {
    pub item: String,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    pub by: String,
    pub at: String,
    /// What the requirement said, how it was checked, and the designs as they were.
    statement: String,
    checked: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Validation {
    pub stage: Stage,
    pub by: String,
    pub at: String,
    /// The text of the document without its items.
    text: String,
    /// The items of the stage and all that they come from.
    items: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordResult {
    pub item: String,
    pub passed: bool,
    #[serde(default)]
    pub note: String,
    pub by: String,
    pub at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Validate {
    pub stage: Stage,
    pub by: String,
    pub at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkName {
    pub item: String,
    pub file: String,
    pub name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetLimits {
    pub item: String,
    pub file: String,
    pub name: String,
    #[serde(default, deserialize_with = "limit")]
    pub at_least: Option<f64>,
    #[serde(default, deserialize_with = "limit")]
    pub at_most: Option<f64>,
}

/// A person types limits, so anything can come.
fn limit<'de, D: Deserializer<'de>>(limit: D) -> std::result::Result<Option<f64>, D::Error> {
    let limit = Value::deserialize(limit)?;
    match limit.as_f64() {
        None if !limit.is_null() => Err(D::Error::custom("A limit has to be a number.")),
        limit => Ok(limit),
    }
}

/// What the designs contain, read again only after they changed.
#[derive(Default)]
pub struct DesignFiles(HashMap<PathBuf, (Stamp, String)>);

impl DesignFiles {
    /// Nothing if the file cannot be read.
    fn hash(&mut self, path: &Path) -> Option<String> {
        let stamp = Stamp::of(path)?;
        if let Some((known, hash)) = self.0.get(path)
            && *known == stamp
        {
            return Some(hash.clone());
        }
        let hash = hash(&std::fs::read(path).ok()?);
        self.0.insert(path.into(), (stamp, hash.clone()));
        Some(hash)
    }
}

/// TOML has no word for nothing.
pub fn without_nulls(value: &mut Value) {
    match value {
        Value::Object(values) => {
            values.retain(|_, it| !it.is_null());
            values.values_mut().for_each(without_nulls);
        }
        Value::Array(values) => {
            values.retain(|it| !it.is_null());
            values.iter_mut().for_each(without_nulls);
        }
        _ => {}
    }
}

/// A path from a folder, so that a project can move.
fn relative(path: &Path, folder: &Path) -> String {
    if !path.is_absolute() {
        return path.to_string_lossy().into_owned();
    }
    let (mut to, mut from) = (path.components().peekable(), folder.components().peekable());
    while to.peek().is_some() && to.peek() == from.peek() {
        to.next();
        from.next();
    }
    let up = from.map(|_| Component::ParentDir);
    let relative: PathBuf = up.chain(to).collect();
    relative.to_string_lossy().into_owned()
}

fn absolute(file: &str, folder: &Path) -> PathBuf {
    let mut path = folder.to_path_buf();
    for part in Path::new(file).components() {
        match part {
            Component::ParentDir => {
                path.pop();
            }
            part => path.push(part),
        }
    }
    path
}

impl DesignLink {
    pub fn normalized(mut self, folder: &Path) -> Result<Self> {
        self.file = relative(Path::new(&self.file), folder);
        if !absolute(&self.file, folder).is_file() {
            return Err(format!("There is no file {}.", self.file));
        }
        if self.name.trim().is_empty() {
            return Err("The link needs the name of what it leads to.".into());
        }
        if let Some(measure) = &mut self.measure {
            without_nulls(&mut measure.arguments);
            require_limits(measure.at_least, measure.at_most)?;
        }
        Ok(self)
    }

    fn is(&self, item: &str, file: &str, name: &str) -> bool {
        self.item == item && self.file == file && self.name == name
    }
}

fn require_limits(at_least: Option<f64>, at_most: Option<f64>) -> Result<()> {
    let limits = [at_least, at_most];
    if limits.iter().flatten().any(|it| !it.is_finite()) {
        return Err("A limit has to be a number.".into());
    }
    match (at_least, at_most) {
        (Some(least), Some(most)) if least > most => {
            Err("Nothing can be within these limits.".into())
        }
        _ => Ok(()),
    }
}

fn checked(evidence: &Evidence, model: &Model, key: &str) -> String {
    let checks = model.checks_of(key).map(|it| (&it.statement, it.method));
    let checks: Vec<_> = checks.collect();
    let designs = evidence.designs.iter().filter(|it| it.item == key);
    let designs: Vec<_> = designs
        .map(|it| (&it.file, &it.name, &it.measure))
        .collect();
    hash(json!([checks, designs]).to_string().as_bytes())
}

/// What an item follows from, one step up.
fn origins<'a>(model: &'a Model, key: &'a str) -> impl Iterator<Item = &'a String> {
    model.links_of(key).filter_map(move |it| match it.kind {
        LinkKind::Derive if it.to == key => Some(&it.from),
        LinkKind::Satisfy | LinkKind::Verify if it.from == key => Some(&it.to),
        _ => None,
    })
}

fn said(model: &Model, item: &Item) -> String {
    let checks = model.checks_of(&item.key);
    let checks: Vec<_> = checks.map(|it| (&it.statement, it.method)).collect();
    let mut origins: Vec<_> = origins(model, &item.key).collect();
    origins.sort();
    let mut said = vec![json!([
        item.kind,
        item.title,
        item.statement,
        checks,
        origins
    ])];
    // Validations from before there were these stay valid.
    said.extend(item.about.as_ref().map(|it| json!(it)));
    said.extend(item.method.map(|it| json!(it)));
    let said = match said.as_slice() {
        [only] => only.to_string(),
        said => json!(said).to_string(),
    };
    hash(said.as_bytes())
}

/// What a person sees when they validate a stage.
fn seen(
    evidence: &Evidence,
    files: &Files,
    model: &Model,
    stage: Stage,
) -> (String, BTreeMap<String, String>) {
    let blocks = page::blocks(files.page(stage).map_or("", |it| it));
    let text = blocks.iter().filter(|it| it.item.is_none());
    let text: Vec<_> = text.map(|it| it.text.trim()).collect();
    let items = model.items.iter();
    let items = items.filter(|it| it.stage == Some(stage));
    let mut next: Vec<_> = items.map(|it| it.key.clone()).collect();
    let mut items = BTreeMap::new();
    if !stage.is_left() {
        // Whoever validates a stage of checks has also seen how they went.
        for key in &next {
            for result in evidence.results_of(model, key) {
                let name = format!("the result of {}", result.item);
                items.insert(name, result.passed.to_string());
            }
        }
    }
    while let Some(key) = next.pop() {
        let Ok(item) = model.item(&key) else {
            continue;
        };
        if items.insert(key.clone(), said(model, item)).is_none() {
            next.extend(origins(model, &key).cloned());
        }
    }
    (hash(text.join("\n\n").as_bytes()), items)
}

impl Evidence {
    pub fn read(files: &Files) -> Result<Self> {
        toml::from_str(files.text(RESULTS))
            .map_err(|error| format!("{RESULTS} cannot be read: {error}"))
    }

    pub fn write(&self, files: &mut Files) -> Result<()> {
        if self.designs.is_empty() && self.results.is_empty() && self.validations.is_empty() {
            files.beside.remove(RESULTS);
            return Ok(());
        }
        let text = toml::to_string(self).map_err(|error| error.to_string())?;
        files.set(RESULTS, text);
        Ok(())
    }

    /// The results for what a check is about.
    fn results_of<'a>(
        &'a self,
        model: &'a Model,
        check: &'a str,
    ) -> impl Iterator<Item = &'a CheckResult> {
        let verified = model.links_of(check);
        let verified = verified.filter(move |it| it.kind == LinkKind::Verify && it.from == check);
        verified.filter_map(|it| self.results.iter().find(|result| result.item == it.to))
    }

    /// Adds a link, or replaces the one to the same thing.
    pub fn link(&mut self, link: DesignLink) {
        let mut designs = self.designs.iter_mut();
        match designs.find(|it| it.is(&link.item, &link.file, &link.name)) {
            Some(known) => *known = link,
            None => self.designs.push(link),
        }
    }

    pub fn unlink(&mut self, LinkName { item, file, name }: &LinkName) -> Result<()> {
        let count = self.designs.len();
        self.designs.retain(|it| !it.is(item, file, name));
        match self.designs.len() == count {
            true => Err(format!("{item} is not linked to {name} in {file}.")),
            false => Ok(()),
        }
    }

    pub fn set_limits(&mut self, limits: &SetLimits) -> Result<()> {
        let SetLimits {
            item,
            file,
            name,
            at_least,
            at_most,
        } = limits;
        require_limits(*at_least, *at_most)?;
        let mut designs = self.designs.iter_mut();
        let link = designs.find(|it| it.is(item, file, name));
        let link = link.ok_or_else(|| format!("{item} is not linked to {name} in {file}."))?;
        let measure = link.measure.as_mut();
        let measure = measure.ok_or_else(|| format!("{name} has no number to check."))?;
        (measure.at_least, measure.at_most) = (*at_least, *at_most);
        Ok(())
    }

    pub fn record(
        &mut self,
        record: RecordResult,
        model: &Model,
        folder: &Path,
        designs: &mut DesignFiles,
    ) -> Result<()> {
        let item = model.item(&record.item)?;
        if !item.kind.is_requirement() {
            return Err(format!("{} is not a need or a requirement.", record.item));
        }
        let mut files = BTreeMap::new();
        for link in self.designs.iter().filter(|it| it.item == record.item) {
            let hash = designs.hash(&absolute(&link.file, folder));
            let hash = hash.ok_or_else(|| format!("{} cannot be read.", link.file))?;
            files.insert(link.file.clone(), hash);
        }
        let result = CheckResult {
            statement: hash(item.statement.as_bytes()),
            checked: checked(self, model, &record.item),
            files,
            item: record.item,
            passed: record.passed,
            note: record.note,
            by: record.by,
            at: record.at,
        };
        self.results.retain(|it| it.item != result.item);
        self.results.push(result);
        Ok(())
    }

    pub fn validate(&mut self, by: Validate, files: &Files, model: &Model) -> Result<()> {
        let Validate { stage, by, at } = by;
        let (text, items) = seen(self, files, model, stage);
        if files.page(stage).is_none() && items.is_empty() {
            let stage = stage.title();
            return Err(format!("The {stage} has nothing to validate yet."));
        }
        self.withdraw(stage);
        self.validations.push(Validation {
            stage,
            by,
            at,
            text,
            items,
        });
        Ok(())
    }

    pub fn withdraw(&mut self, stage: Stage) {
        self.validations.retain(|it| it.stage != stage);
    }

    pub fn forget(&mut self, keys: &[String]) {
        self.designs.retain(|it| !keys.contains(&it.item));
        self.results.retain(|it| !keys.contains(&it.item));
    }

    pub fn rename(&mut self, renamed: impl Fn(&str) -> String) {
        for link in &mut self.designs {
            link.item = renamed(&link.item);
        }
    }

    /// The links, results, and validations, with what changed since.
    pub fn view(
        &self,
        files: &Files,
        model: &Model,
        folder: &Path,
        hashes: &mut DesignFiles,
    ) -> Value {
        let designs = self.designs.iter().map(|it| {
            let path = absolute(&it.file, folder);
            json!({
                "item": it.item,
                "file": it.file,
                "is_missing": !path.is_file(),
                "path": path,
                "name": it.name,
                "reference": it.reference,
                "measure": it.measure,
            })
        });
        let designs: Vec<_> = designs.collect();
        let results = self.results.iter().map(|it| {
            let mut changes = Vec::new();
            let statement = model.item(&it.item).map(|it| hash(it.statement.as_bytes()));
            if statement.as_ref() != Ok(&it.statement) {
                changes.push("the requirement".to_owned());
            }
            if checked(self, model, &it.item) != it.checked {
                changes.push("how it is checked".to_owned());
            }
            for (file, known) in &it.files {
                if hashes.hash(&absolute(file, folder)).as_ref() != Some(known) {
                    changes.push(file.clone());
                }
            }
            json!({
                "item": it.item,
                "passed": it.passed,
                "note": it.note,
                "by": it.by,
                "at": it.at,
                "changes": changes,
            })
        });
        let results: Vec<_> = results.collect();
        let validations = self.validations.iter().map(|it| {
            let (text, items) = seen(self, files, model, it.stage);
            let mut changes = Vec::new();
            if text != it.text {
                changes.push("the text".to_owned());
            }
            for (key, said) in &items {
                match it.items.get(key) {
                    None => changes.push(format!("{key} is new")),
                    Some(known) if known != said => changes.push(key.clone()),
                    _ => {}
                }
            }
            let gone = it.items.keys().filter(|key| !items.contains_key(*key));
            changes.extend(gone.map(|key| format!("{key} is gone")));
            json!({ "stage": it.stage, "by": it.by, "at": it.at, "changes": changes })
        });
        let validations: Vec<_> = validations.collect();
        json!({ "designs": designs, "results": results, "validations": validations })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paths_are_from_the_folder_of_the_model() {
        let folder = Path::new("/project/system");
        let from = |path: &str| relative(Path::new(path), folder);
        assert_eq!(from("/project/system/a.sc"), "a.sc");
        assert_eq!(from("/project/parts/a.sc"), "../parts/a.sc");
        assert_eq!(from("parts/a.sc"), "parts/a.sc");
        let there = absolute("../parts/a.sc", folder);
        assert_eq!(there, Path::new("/project/parts/a.sc"));
    }
}
