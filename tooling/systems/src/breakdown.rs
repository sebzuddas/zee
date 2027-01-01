//! The work breakdown structure: the work of the project in pieces. It is made from
//! the parts, but a person can arrange it in another way, so it is kept by itself.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use simulator_kit::Result;

use crate::{
    files::{BREAKDOWN, Files},
    model::{Kind, Model},
};

/// Work that is not a part. The structure has to cover all of the work.
const BEFORE_PARTS: [&str; 2] = ["Project Management", "Systems Engineering"];
const AFTER_PARTS: [&str; 2] = ["Integration", "Testing"];

#[derive(Default, Deserialize, Serialize)]
pub struct Breakdown {
    /// The highest number of a name, so that none is used again.
    #[serde(default)]
    last: u32,
    /// Elements with the same parent are in their order.
    #[serde(default, rename = "element", skip_serializing_if = "Vec::is_empty")]
    elements: Vec<Element>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Element {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    /// Without it, the element is called like its part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    part: Option<String>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct ShownElement {
    id: String,
    number: String,
    depth: usize,
    title: String,
    parent: Option<String>,
    part: Option<String>,
    /// The model does not have the part any more.
    is_gone: bool,
}

#[derive(Serialize)]
pub struct ShownBreakdown {
    /// Each element is before what is below it.
    elements: Vec<ShownElement>,
    /// Parts without an element, if there is a structure.
    missing: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddElement {
    title: String,
    parent: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ElementId {
    id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetElementTitle {
    id: String,
    title: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveElement {
    id: String,
    parent: Option<String>,
    /// Its place among the other elements below the parent. Without it, the last one.
    index: Option<usize>,
}

fn last_name(part: &str) -> &str {
    part.rsplit_once('.').map_or(part, |(_, name)| name)
}

fn required(title: &str) -> Result<String> {
    match title.trim() {
        "" => Err("The element needs a title.".into()),
        title => Ok(title.into()),
    }
}

impl Element {
    fn title(&self) -> &str {
        let part = self.part.as_deref().map(last_name);
        self.title.as_deref().or(part).unwrap_or(&self.id)
    }
}

impl Breakdown {
    pub fn read(files: &Files) -> Result<Self> {
        toml::from_str(files.text(BREAKDOWN))
            .map_err(|error| format!("{BREAKDOWN} cannot be read: {error}"))
    }

    pub fn write(&self, files: &mut Files) -> Result<()> {
        if self.last == 0 {
            files.beside.remove(BREAKDOWN);
            return Ok(());
        }
        let text = toml::to_string(self).map_err(|error| error.to_string())?;
        files.set(BREAKDOWN, text);
        Ok(())
    }

    fn element(&mut self, id: &str) -> Result<&mut Element> {
        let found = self.elements.iter_mut().find(|it| it.id == id);
        found.ok_or_else(|| format!("There is no element {id}."))
    }

    fn push(&mut self, title: Option<&str>, parent: Option<String>, part: Option<&str>) -> String {
        self.last += 1;
        let id = format!("wbs-{}", self.last);
        self.elements.push(Element {
            id: id.clone(),
            parent,
            title: title.map(Into::into),
            part: part.map(Into::into),
        });
        id
    }

    fn of_part(&self, part: &str) -> Option<&Element> {
        let mut elements = self.elements.iter();
        elements.find(|it| it.part.as_deref() == Some(part))
    }

    fn missing(&self, model: &Model) -> Vec<String> {
        let parts = model.items.iter().filter(|it| it.kind == Kind::Part);
        let missing = parts.filter(|it| self.of_part(&it.key).is_none());
        missing.map(|it| it.key.clone()).collect()
    }

    /// Adds an element for each part that has none, below the one of its parent. The
    /// first time, also for the work that is not a part.
    pub fn generate(&mut self, model: &Model) {
        let is_new = self.elements.is_empty();
        if is_new {
            for title in BEFORE_PARTS {
                self.push(Some(title), None, None);
            }
        }
        // A part is after the one that it belongs to only if the text says so.
        let mut missing = self.missing(model);
        missing.sort_by_key(|it| it.matches('.').count());
        for key in missing {
            let parent = model.item(&key).ok().and_then(|it| it.parent.as_ref());
            let parent = parent.and_then(|it| self.of_part(it));
            let parent = parent.map(|it| it.id.clone());
            self.push(None, parent, Some(&key));
        }
        if is_new {
            for title in AFTER_PARTS {
                self.push(Some(title), None, None);
            }
        }
    }

    pub fn add(&mut self, add: AddElement) -> Result<String> {
        let title = required(&add.title)?;
        if let Some(parent) = &add.parent {
            self.element(parent)?;
        }
        Ok(self.push(Some(&title), add.parent, None))
    }

    pub fn set_title(&mut self, set: &SetElementTitle) -> Result<()> {
        let title = required(&set.title)?;
        let element = self.element(&set.id)?;
        let is_of_part = element.part.as_deref().map(last_name) == Some(&title);
        element.title = (!is_of_part).then_some(title);
        Ok(())
    }

    pub fn move_to(&mut self, to: MoveElement) -> Result<()> {
        let mut above = to.parent.clone();
        while let Some(id) = above {
            if id == to.id {
                return Err("An element cannot be below itself.".into());
            }
            above = self.element(&id)?.parent.clone();
        }
        let position = self.elements.iter().position(|it| it.id == to.id);
        let position = position.ok_or_else(|| format!("There is no element {}.", to.id))?;
        let mut element = self.elements.remove(position);
        element.parent = to.parent;
        let siblings = self.elements.iter().enumerate();
        let mut siblings = siblings.filter(|(_, it)| it.parent == element.parent);
        let next = to.index.and_then(|index| siblings.nth(index));
        let position = next.map_or(self.elements.len(), |(position, _)| position);
        self.elements.insert(position, element);
        Ok(())
    }

    /// Removes an element. What is below it moves up to its place.
    pub fn remove(&mut self, ElementId { id }: &ElementId) -> Result<()> {
        let parent = self.element(id)?.parent.clone();
        let mut below = Vec::new();
        self.elements.retain(|it| {
            if it.parent.as_ref() == Some(id) {
                below.push(it.clone());
            }
            it.parent.as_ref() != Some(id)
        });
        for element in &mut below {
            element.parent.clone_from(&parent);
        }
        let position = self.elements.iter().position(|it| it.id == *id);
        if let Some(position) = position {
            self.elements.splice(position..=position, below);
        }
        Ok(())
    }

    /// Keeps an element as work of its own after its part is gone.
    pub fn keep(&mut self, ElementId { id }: &ElementId) -> Result<()> {
        let element = self.element(id)?;
        element.title = Some(element.title().into());
        element.part = None;
        Ok(())
    }

    pub fn rename(&mut self, renamed: impl Fn(&str) -> String) {
        for element in &mut self.elements {
            element.part = element.part.as_deref().map(&renamed);
        }
    }

    pub fn view(&self, model: &Model) -> ShownBreakdown {
        let mut elements = Vec::new();
        let mut seen = HashSet::new();
        self.show_below(None, "", 0, model, &mut seen, &mut elements);
        ShownBreakdown {
            missing: match self.elements.is_empty() {
                true => Vec::new(),
                false => self.missing(model),
            },
            elements,
        }
    }

    fn show_below<'a>(
        &'a self,
        parent: Option<&str>,
        number: &str,
        depth: usize,
        model: &Model,
        seen: &mut HashSet<&'a str>,
        shown: &mut Vec<ShownElement>,
    ) {
        let is_known = |id: &str| self.elements.iter().any(|it| it.id == id);
        let elements = self.elements.iter().filter(|it| {
            // A file that was merged can name a parent that is not there.
            let above = it.parent.as_deref().filter(|it| is_known(it));
            above == parent
        });
        for (index, element) in elements.enumerate() {
            if !seen.insert(&element.id) {
                continue;
            }
            let number = match number {
                "" => (index + 1).to_string(),
                above => format!("{above}.{}", index + 1),
            };
            let part = element.part.as_deref();
            let is_gone = part.is_some_and(|it| model.item(it).is_err());
            shown.push(ShownElement {
                id: element.id.clone(),
                number: number.clone(),
                depth,
                title: element.title().into(),
                parent: parent.map(Into::into),
                part: element.part.clone(),
                is_gone,
            });
            self.show_below(Some(&element.id), &number, depth + 1, model, seen, shown);
        }
    }
}
