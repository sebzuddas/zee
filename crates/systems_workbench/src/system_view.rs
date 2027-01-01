//! What the engine sends: the model, its documents, and what waits for a decision.

use std::path::PathBuf;

use collections::HashSet;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use settings::Measure;
use ui::SharedString;

use crate::{diagram::SavedDiagram, words::Words};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    ConceptOfOperations,
    SystemRequirements,
    SystemArchitecture,
    DetailedDesign,
    ComponentTests,
    Integration,
    SystemVerification,
    Validation,
}

impl Stage {
    /// Down the left side of the V, and up the right one.
    pub const ALL: [Self; 8] = [
        Self::ConceptOfOperations,
        Self::SystemRequirements,
        Self::SystemArchitecture,
        Self::DetailedDesign,
        Self::ComponentTests,
        Self::Integration,
        Self::SystemVerification,
        Self::Validation,
    ];

    /// Each stage that says what to build, with the one that says how that is tested.
    pub const PAIRS: [(Self, Self); 4] = [
        (Self::ConceptOfOperations, Self::Validation),
        (Self::SystemRequirements, Self::SystemVerification),
        (Self::SystemArchitecture, Self::Integration),
        (Self::DetailedDesign, Self::ComponentTests),
    ];

    pub fn is_left(self) -> bool {
        Self::PAIRS.iter().any(|(left, _)| *left == self)
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::ConceptOfOperations => "Concept of Operations",
            Self::SystemRequirements => "System Requirements",
            Self::SystemArchitecture => "System Architecture",
            Self::DetailedDesign => "Detailed Design",
            Self::ComponentTests => "Component Tests",
            Self::Integration => "Integration",
            Self::SystemVerification => "System Verification",
            Self::Validation => "Validation",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Need,
    Requirement,
    Part,
    /// Where a part can be connected.
    Port,
    /// What joins two ports.
    Interface,
    Check,
}

impl ItemKind {
    /// As it is called in files and commands. See `Words` for the screen.
    pub fn name(self) -> &'static str {
        match self {
            Self::Need => "need",
            Self::Requirement => "requirement",
            Self::Part => "part",
            Self::Port => "port",
            Self::Interface => "interface",
            Self::Check => "check",
        }
    }

    /// Whether requirements can be about it, and it can fulfil them.
    pub fn is_built(self) -> bool {
        matches!(self, Self::Part | Self::Interface)
    }

    /// Whether it has blocks in documents.
    pub fn is_documented(self) -> bool {
        matches!(self, Self::Need | Self::Requirement | Self::Part)
    }

    /// Whether it goes by its name. The others have a letter and a number.
    pub fn is_named(self) -> bool {
        matches!(self, Self::Part | Self::Port | Self::Interface)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Test,
    Analysis,
    Inspection,
    Demonstration,
}

impl Method {
    pub const ALL: [Self; 4] = [
        Self::Test,
        Self::Analysis,
        Self::Inspection,
        Self::Demonstration,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Test => "Test",
            Self::Analysis => "Analysis",
            Self::Inspection => "Inspection",
            Self::Demonstration => "Demonstration",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// From an origin to what follows from it.
    Derive,
    /// From a part to a requirement.
    Satisfy,
    /// From a check to a requirement.
    Verify,
    Connect,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Item {
    pub key: SharedString,
    pub kind: ItemKind,
    pub stage: Option<Stage>,
    pub title: Option<SharedString>,
    pub statement: SharedString,
    pub method: Option<Method>,
    /// The part that this part or port belongs to.
    pub parent: Option<SharedString>,
    /// The part or interface that a requirement is about. Without it, the whole system.
    #[serde(default)]
    pub about: Option<SharedString>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Link {
    pub kind: LinkKind,
    pub from: SharedString,
    pub to: SharedString,
    /// The interface that it is, if it is one.
    #[serde(default)]
    pub interface: Option<SharedString>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum GapKind {
    /// A requirement that follows from nothing.
    NoSource,
    /// A need or requirement that nothing fulfils or follows from.
    Unfulfilled,
    /// A part that no requirement asks for.
    Unasked,
}

impl GapKind {
    pub const ALL: [Self; 3] = [Self::NoSource, Self::Unfulfilled, Self::Unasked];
}

/// Something that may be missing. It is a hint and not an error.
#[derive(Clone, Debug, Deserialize)]
pub struct Gap {
    pub key: SharedString,
    pub kind: GapKind,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Heading,
    Paragraph,
    List,
    Code,
    Item,
    Table,
    Diagram,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Block {
    pub kind: BlockKind,
    pub level: Option<usize>,
    pub text: SharedString,
    pub item: Option<SharedString>,
    /// The part whose requirements are below this heading.
    #[serde(default)]
    pub part: Option<SharedString>,
}

#[derive(Debug, Deserialize)]
pub struct Document {
    pub stage: Stage,
    pub exists: bool,
    pub blocks: Vec<Block>,
}

/// A copy in a document that says something else than the model.
#[derive(Clone, Debug, Deserialize)]
pub struct Conflict {
    pub stage: Stage,
    pub index: usize,
    /// Nothing if the model has no such item.
    pub model: Option<SharedString>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Source {
    pub text: SharedString,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Proposal {
    pub id: u32,
    pub by: SharedString,
    #[serde(default)]
    pub why: SharedString,
    pub command: String,
    pub arguments: Value,
    /// The text that it was read from.
    pub source: Option<Source>,
}

impl Proposal {
    /// What would change, in words.
    pub(crate) fn description(&self, words: Words) -> String {
        let text = |name: &str| self.arguments[name].as_str().unwrap_or_default();
        let key = text("key");
        match self.command.as_str() {
            "add_item" => {
                let kind = words.proposed(text("kind"));
                let parent = match (text("parent"), text("kind")) {
                    ("", _) => String::new(),
                    (parent, "part" | "port") => format!(" (in {parent})"),
                    (parent, _) => format!(" (from {parent})"),
                };
                let about = match text("about") {
                    "" => String::new(),
                    about => format!(" about {about}"),
                };
                let parent = about + &parent;
                match text("statement") {
                    "" => format!("Add {kind} {key}{parent}"),
                    statement => format!("Add {kind} {key}{parent}: {statement}"),
                }
            }
            "set_statement" => format!("Change {key} to: {}", text("statement")),
            "set_title" => format!("Name {key} “{}”", text("title")),
            "set_check" => {
                let how = [text("method"), text("criterion")];
                let how: Vec<_> = how.into_iter().filter(|it| !it.is_empty()).collect();
                format!("{} {key} by {}", words.to_check(), how.join(": "))
            }
            "set_about" => match text("about") {
                "" => format!("Make {key} about the whole system"),
                about => format!("Make {key} about {about}"),
            },
            "add_interface" => format!(
                "Add {} {key} between {} and {}",
                words.proposed("interface"),
                text("from"),
                text("to")
            ),
            "delete_item" => format!("Delete {key}"),
            "link" => format!("Link {} to {}", text("from"), text("to")),
            "unlink" => format!("Remove the link from {} to {}", text("from"), text("to")),
            other => other.into(),
        }
    }
}

/// Something in a design that a requirement or a part is about.
#[derive(Clone, Debug, Deserialize)]
pub struct DesignLink {
    pub item: SharedString,
    pub file: SharedString,
    pub path: PathBuf,
    pub is_missing: bool,
    pub name: SharedString,
    pub reference: Option<String>,
    pub measure: Option<DesignMeasure>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DesignMeasure {
    pub label: SharedString,
    #[serde(flatten)]
    pub measure: Measure,
}

impl DesignMeasure {
    pub fn has_limits(&self) -> bool {
        self.measure.at_least.is_some() || self.measure.at_most.is_some()
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct CheckResult {
    pub item: SharedString,
    pub passed: bool,
    pub note: SharedString,
    pub by: SharedString,
    pub at: SharedString,
    /// What is different since, so that the result does not count any more.
    pub changes: Vec<SharedString>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Validation {
    pub stage: Stage,
    pub by: SharedString,
    pub at: SharedString,
    pub changes: Vec<SharedString>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Evidence {
    pub designs: Vec<DesignLink>,
    pub results: Vec<CheckResult>,
    pub validations: Vec<Validation>,
}

#[derive(Debug, Deserialize)]
pub struct SystemView {
    pub items: Vec<Item>,
    pub links: Vec<Link>,
    #[serde(default)]
    pub gaps: Vec<Gap>,
    pub documents: Vec<Document>,
    pub conflicts: Vec<Conflict>,
    pub proposals: Vec<Proposal>,
    pub diagrams: Vec<SavedDiagram>,
    pub evidence: Evidence,
    pub errors: Vec<SharedString>,
}

impl SystemView {
    pub fn item(&self, key: &str) -> Option<&Item> {
        self.items.iter().find(|it| it.key == key)
    }

    pub fn document(&self, stage: Stage) -> Option<&Document> {
        self.documents.iter().find(|it| it.stage == stage)
    }

    /// Where a link to an item begins.
    pub fn sources(&self, kind: LinkKind, to: &str) -> Vec<SharedString> {
        let links = self.links.iter();
        let links = links.filter(|it| it.kind == kind && it.to == to);
        links.map(|it| it.from.clone()).collect()
    }

    /// Where the links from an item lead.
    pub fn targets(&self, kind: LinkKind, from: &str) -> Vec<SharedString> {
        let links = self.links.iter();
        let links = links.filter(|it| it.kind == kind && it.from == from);
        links.map(|it| it.to.clone()).collect()
    }

    pub fn check_of(&self, key: &str) -> Option<&Item> {
        let checks = self.sources(LinkKind::Verify, key);
        checks.iter().find_map(|it| self.item(it))
    }

    /// Everything that depends on an item, step by step.
    pub fn affected(&self, key: &str) -> Vec<SharedString> {
        let mut seen = HashSet::from_iter([key.to_owned()]);
        let mut found = Vec::new();
        let mut next = vec![key.to_owned()];
        while let Some(key) = next.pop() {
            let mut reached = self.targets(LinkKind::Derive, &key);
            reached.extend(self.sources(LinkKind::Satisfy, &key));
            reached.extend(self.sources(LinkKind::Verify, &key));
            for key in reached {
                if seen.insert(key.to_string()) {
                    next.push(key.to_string());
                    found.push(key);
                }
            }
        }
        found
    }

    pub fn designs_of(&self, key: &str) -> impl Iterator<Item = &DesignLink> {
        self.evidence
            .designs
            .iter()
            .filter(move |it| it.item == key)
    }

    /// Whether Zee can check a requirement by itself.
    pub fn is_measured(&self, key: &str) -> bool {
        let mut measures = self.designs_of(key).filter_map(|it| it.measure.as_ref());
        measures.any(DesignMeasure::has_limits)
    }

    pub fn result_of(&self, key: &str) -> Option<&CheckResult> {
        self.evidence.results.iter().find(|it| it.item == key)
    }

    pub fn validation_of(&self, stage: Stage) -> Option<&Validation> {
        let mut validations = self.evidence.validations.iter();
        validations.find(|it| it.stage == stage)
    }

    /// What is linked to an item, and what is inside a part. It goes when the item
    /// goes.
    pub fn losses(&self, key: &str) -> Vec<SharedString> {
        let is_gone = |it: &str| is_in(it, key);
        let links = self.links.iter().filter_map(|it| {
            let other = match (is_gone(&it.from), is_gone(&it.to)) {
                (true, false) => &it.to,
                (false, true) => &it.from,
                _ => return None,
            };
            Some(it.interface.as_ref().unwrap_or(other).clone())
        });
        let parts = self.items.iter().filter(|it| {
            let is_about = it.about.as_deref().is_some_and(is_gone);
            it.key != key && (is_about || is_gone(&it.key))
        });
        let parts = parts.map(|it| it.key.clone());
        let mut losses = Vec::new();
        let designs = self.designs_of(key);
        let designs = designs.map(|it| format!("{} in {}", it.name, it.file).into());
        for key in links.chain(parts).chain(designs) {
            if !losses.contains(&key) {
                losses.push(key);
            }
        }
        losses
    }

    pub fn status(&self, item: &Item) -> Status {
        let has_own = |key: &str| self.result_of(key).is_some() || self.check_of(key).is_some();
        match item.kind {
            // Somebody can try a need itself, besides what follows from it.
            ItemKind::Need if has_own(&item.key) => self.status_of_result(&item.key),
            ItemKind::Need if self.targets(LinkKind::Derive, &item.key).is_empty() => {
                Status::NoRequirement
            }
            ItemKind::Need => self.status_of_need(&item.key),
            ItemKind::Requirement => self.status_of_requirement(&item.key),
            ItemKind::Part | ItemKind::Port | ItemKind::Interface | ItemKind::Check => {
                Status::Linked
            }
        }
    }

    fn status_of_result(&self, key: &str) -> Status {
        match self.result_of(key) {
            Some(result) if !result.changes.is_empty() => Status::OutOfDate,
            Some(CheckResult { passed: true, .. }) => Status::Passed,
            Some(_) => Status::Failed,
            None => Status::NotChecked,
        }
    }

    fn status_of_requirement(&self, key: &str) -> Status {
        if self.result_of(key).is_some() {
            return self.status_of_result(key);
        }
        let has_design = !self.sources(LinkKind::Satisfy, key).is_empty()
            || self.designs_of(key).next().is_some();
        match () {
            () if !has_design => Status::NoDesign,
            () if self.check_of(key).is_none() && !self.is_measured(key) => Status::NoCheck,
            () => Status::NotChecked,
        }
    }

    /// A need is met when everything that follows from it is.
    fn status_of_need(&self, key: &str) -> Status {
        let requirements = self.affected(key).into_iter().filter(|key| {
            let item = self.item(key);
            item.is_some_and(|it| it.kind == ItemKind::Requirement)
        });
        let statuses: Vec<_> = requirements
            .map(|it| self.status_of_requirement(&it))
            .collect();
        match () {
            () if statuses.contains(&Status::Failed) => Status::Failed,
            () if statuses.contains(&Status::OutOfDate) => Status::OutOfDate,
            () if statuses.iter().all(|it| *it == Status::Passed) => Status::Passed,
            () => Status::NotChecked,
        }
    }

    /// The needs and requirements in the order of the V.
    pub fn requirements(&self) -> Vec<&Item> {
        let items = self.items.iter();
        let is_requirement = |it: &&Item| matches!(it.kind, ItemKind::Need | ItemKind::Requirement);
        let mut items: Vec<_> = items.filter(is_requirement).collect();
        items.sort_by_key(|it| Stage::ALL.iter().position(|stage| Some(*stage) == it.stage));
        items
    }
}

impl SystemView {
    /// The stage that says whether a need or a requirement is met. The engine puts
    /// checks there by the same rule.
    pub fn tested_at(&self, item: &Item) -> Option<Stage> {
        match item.kind {
            ItemKind::Need => Some(Stage::Validation),
            ItemKind::Requirement => {
                let about = item.about.as_ref().and_then(|it| self.item(it));
                Some(match about {
                    None => Stage::SystemVerification,
                    Some(about) => {
                        let mut items = self.items.iter();
                        let has_parts = items.any(|it| {
                            it.kind == ItemKind::Part && it.parent.as_ref() == Some(&about.key)
                        });
                        match about.kind == ItemKind::Interface || has_parts {
                            true => Stage::Integration,
                            false => Stage::ComponentTests,
                        }
                    }
                })
            }
            _ => None,
        }
    }

    /// The needs and requirements that a stage is about: those that it has, or those
    /// that are tested there.
    pub fn requirements_at(&self, stage: Stage) -> Vec<&Item> {
        let mut items = self.requirements();
        items.retain(|it| match stage.is_left() {
            true => it.stage == Some(stage),
            false => self.tested_at(it) == Some(stage),
        });
        items
    }

    /// The two ports that an interface joins.
    pub fn ends(&self, interface: &str) -> Option<(&SharedString, &SharedString)> {
        let mut links = self.links.iter();
        let link = links.find(|it| it.interface.as_deref() == Some(interface))?;
        Some((&link.from, &link.to))
    }

    pub fn gap_of(&self, key: &str, kind: GapKind) -> bool {
        self.gaps.iter().any(|it| it.key == key && it.kind == kind)
    }

    /// Whether an item belongs to a part or to something inside of it. Everything
    /// belongs to the whole system.
    pub fn is_at_level(&self, item: &Item, level: Option<&str>) -> bool {
        let Some(level) = level else {
            return true;
        };
        let is_inside = |key: &str| match self.ends(key) {
            Some((from, to)) => is_in(from, level) || is_in(to, level),
            None => is_in(key, level),
        };
        let is_required = |key: &str| {
            let about = self.item(key).and_then(|it| it.about.as_deref());
            about.is_some_and(is_inside)
                || self
                    .sources(LinkKind::Satisfy, key)
                    .iter()
                    .any(|it| is_inside(it))
        };
        match item.kind {
            ItemKind::Part | ItemKind::Port | ItemKind::Interface => is_inside(&item.key),
            ItemKind::Requirement => is_required(&item.key),
            ItemKind::Need => self.affected(&item.key).iter().any(|it| is_required(it)),
            ItemKind::Check => {
                let checked = self.targets(LinkKind::Verify, &item.key);
                checked.iter().any(|it| is_required(it))
            }
        }
    }
}

/// Whether a key is that of a part or of something inside of it.
pub(crate) fn is_in(key: &str, part: &str) -> bool {
    let rest = key.strip_prefix(part);
    rest.is_some_and(|it| it.is_empty() || it.starts_with('.'))
}

/// How far a need or a requirement is on the way to a checked design.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    NoRequirement,
    NoDesign,
    NoCheck,
    NotChecked,
    OutOfDate,
    Failed,
    Passed,
    Linked,
}

impl Status {
    /// As it is written in files. See `Words` for the screen.
    pub fn title(self) -> &'static str {
        match self {
            Self::NoRequirement => "No Requirement",
            Self::NoDesign => "No Design",
            Self::NoCheck => "No Check",
            Self::NotChecked => "Not Checked",
            Self::OutOfDate => "Out of Date",
            Self::Failed => "Failed",
            Self::Passed => "Passed",
            Self::Linked => "Linked",
        }
    }
}
