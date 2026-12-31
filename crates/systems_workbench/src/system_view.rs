//! What the engine sends: the model, its documents, and what waits for a decision.

use collections::HashSet;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ui::SharedString;

use crate::diagram::SavedDiagram;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    ConceptOfOperations,
    SystemRequirements,
    SystemArchitecture,
    DetailedDesign,
}

impl Stage {
    pub const ALL: [Self; 4] = [
        Self::ConceptOfOperations,
        Self::SystemRequirements,
        Self::SystemArchitecture,
        Self::DetailedDesign,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::ConceptOfOperations => "Concept of Operations",
            Self::SystemRequirements => "System Requirements",
            Self::SystemArchitecture => "System Architecture",
            Self::DetailedDesign => "Detailed Design",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Need,
    Requirement,
    Part,
    Check,
}

impl ItemKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Need => "Need",
            Self::Requirement => "Requirement",
            Self::Part => "Part",
            Self::Check => "Check",
        }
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
    /// The part that this part is inside of.
    pub parent: Option<SharedString>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Link {
    pub kind: LinkKind,
    pub from: SharedString,
    pub to: SharedString,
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
    pub fn description(&self) -> String {
        let text = |name: &str| self.arguments[name].as_str().unwrap_or_default();
        let key = text("key");
        match self.command.as_str() {
            "add_item" => {
                let kind = match text("kind") {
                    "need" => "need",
                    "part" => "part",
                    _ => "requirement",
                };
                let parent = match text("parent") {
                    "" => String::new(),
                    parent => format!(" (from {parent})"),
                };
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
                format!("Check {key} by {}", how.join(": "))
            }
            "delete_item" => format!("Delete {key}"),
            "link" => format!("Link {} to {}", text("from"), text("to")),
            "unlink" => format!("Remove the link from {} to {}", text("from"), text("to")),
            other => other.into(),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct SystemView {
    pub items: Vec<Item>,
    pub links: Vec<Link>,
    pub documents: Vec<Document>,
    pub conflicts: Vec<Conflict>,
    pub proposals: Vec<Proposal>,
    pub diagrams: Vec<SavedDiagram>,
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

    /// What is linked to an item, and what is inside a part. It goes when the item
    /// goes.
    pub fn losses(&self, key: &str) -> Vec<SharedString> {
        let links = self.links.iter().filter_map(|it| match () {
            () if it.from == key => Some(it.to.clone()),
            () if it.to == key => Some(it.from.clone()),
            () => None,
        });
        let inside = format!("{key}.");
        let parts = self.items.iter().map(|it| it.key.clone());
        let parts = parts.filter(|it| it.starts_with(&inside));
        let mut losses = Vec::new();
        for key in links.chain(parts) {
            if !losses.contains(&key) {
                losses.push(key);
            }
        }
        losses
    }

    pub fn status(&self, item: &Item) -> Status {
        match item.kind {
            ItemKind::Need if self.targets(LinkKind::Derive, &item.key).is_empty() => {
                Status::NoRequirement
            }
            ItemKind::Requirement if self.sources(LinkKind::Satisfy, &item.key).is_empty() => {
                Status::NoDesign
            }
            ItemKind::Requirement if self.check_of(&item.key).is_none() => Status::NoCheck,
            _ => Status::Linked,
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

/// The first thing that is missing between a need and a checked design.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    NoRequirement,
    NoDesign,
    NoCheck,
    Linked,
}

impl Status {
    pub fn title(self) -> &'static str {
        match self {
            Self::NoRequirement => "No Requirement",
            Self::NoDesign => "No Design",
            Self::NoCheck => "No Check",
            Self::Linked => "Linked",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::NoRequirement => "No requirement follows from this need yet.",
            Self::NoDesign => "No part fulfils this requirement yet.",
            Self::NoCheck => "Nothing says how this requirement is checked yet.",
            Self::Linked => "Everything that it needs is linked. Zee cannot run checks yet.",
        }
    }
}
