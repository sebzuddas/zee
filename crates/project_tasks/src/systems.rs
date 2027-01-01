//! What the system models of a project say about its work.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use engineering_engine::EngineSession;
use engineering_workbench::{RequirementKeeper, open_in_background};
use gpui::{App, AsyncApp, Entity, SharedString};
use project::{Project, ProjectPath};
use serde::Deserialize;
use serde_json::json;

/// A system model with its work breakdown structure.
#[derive(Clone)]
pub struct System {
    pub path: PathBuf,
    /// How tasks name its file.
    pub file: String,
    pub session: Entity<EngineSession>,
    pub work: Work,
    pub view: View,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Work {
    pub elements: Vec<Element>,
    /// Parts without an element.
    pub missing: Vec<SharedString>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Element {
    pub id: SharedString,
    pub number: SharedString,
    pub depth: usize,
    pub title: SharedString,
    pub parent: Option<SharedString>,
    pub part: Option<SharedString>,
    pub is_gone: bool,
}

impl Element {
    pub fn label(&self) -> SharedString {
        format!("{} {}", self.number, self.title).into()
    }
}

/// What tasks need of a model.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct View {
    pub items: Vec<Item>,
    pub links: Vec<Link>,
    pub evidence: Evidence,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Item {
    pub key: SharedString,
    pub kind: SharedString,
    #[serde(default)]
    pub statement: SharedString,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Link {
    pub kind: SharedString,
    pub from: SharedString,
    pub to: SharedString,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Evidence {
    pub designs: Vec<DesignLink>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DesignLink {
    pub item: SharedString,
    pub path: PathBuf,
    pub name: SharedString,
    /// Missing if the whole file is linked.
    #[serde(default)]
    pub reference: Option<String>,
}

impl System {
    pub fn element(&self, id: &str) -> Option<&Element> {
        self.work.elements.iter().find(|it| it.id == *id)
    }

    pub fn requirements(&self) -> impl Iterator<Item = &Item> {
        let items = self.view.items.iter();
        items.filter(|it| it.kind == "need" || it.kind == "requirement")
    }

    fn element_of(&self, part: &str) -> Option<&Element> {
        let mut elements = self.work.elements.iter();
        elements.find(|it| it.part.as_deref() == Some(part))
    }

    /// The elements that the work on an item of the model is in.
    fn elements_for(&self, item: &str) -> Vec<&Element> {
        if let Some(element) = self.element_of(item) {
            return vec![element];
        }
        let links = self.view.links.iter();
        let parts = links.filter(|it| it.kind == "satisfy" && it.to == *item);
        parts.filter_map(|it| self.element_of(&it.from)).collect()
    }

    /// What in the model a design, or a part of it, is linked to.
    pub fn linked_to(&self, path: &std::path::Path, part: Option<&str>) -> Vec<&SharedString> {
        let of_file = self.view.evidence.designs.iter();
        let of_file: Vec<_> = of_file.filter(|it| it.path == path).collect();
        let Some(part) = part else {
            return of_file.into_iter().map(|it| &it.item).collect();
        };
        let of_part = of_file.iter().filter(|it| it.name == *part);
        let of_part: Vec<_> = of_part.map(|it| &it.item).collect();
        if !of_part.is_empty() {
            return of_part;
        }
        // What another part of the design is linked to says nothing about this one.
        let of_whole = of_file.into_iter().filter(|it| it.reference.is_none());
        of_whole.map(|it| &it.item).collect()
    }

    /// The one element that fits these items, if there is exactly one.
    pub fn only_element(&self, items: &[&SharedString]) -> Option<&Element> {
        let mut found = items.iter().flat_map(|it| self.elements_for(it));
        let first = found.next()?;
        found.all(|it| it == first).then_some(first)
    }

    /// Reads what it says now.
    pub async fn read(mut self, cx: &mut AsyncApp) -> Result<Self> {
        let (work, view) = self.session.update(cx, |session, cx| {
            (
                session.query_as("breakdown", json!({}), cx),
                session.query_as("view", json!({}), cx),
            )
        });
        (self.work, self.view) = (work.await?, view.await?);
        Ok(self)
    }
}

pub fn files(project: &Project, cx: &App) -> Vec<ProjectPath> {
    RequirementKeeper::get(cx).map_or_else(Vec::new, |it| (it.files)(project, cx))
}

pub async fn open(project: &Entity<Project>, cx: &mut AsyncApp) -> Result<Vec<System>> {
    let paths = project.read_with(cx, |project, cx| files(project, cx));
    let mut systems = Vec::new();
    for path in paths {
        let file = path.path.as_unix_str().to_owned();
        let abs_path = project.read_with(cx, |project, cx| project.absolute_path(&path, cx));
        let system = System {
            path: abs_path.context("The system is not in the project.")?,
            file,
            session: open_in_background(project, path, cx).await?,
            work: Work::default(),
            view: View::default(),
        };
        systems.push(system.read(cx).await?);
    }
    Ok(systems)
}
