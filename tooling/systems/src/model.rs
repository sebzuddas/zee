//! Reads a system model from its SysML v2 text, and writes changes into that
//! text. Everything that a change does not concern keeps its bytes.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

use serde::{Deserialize, Serialize};
use simulator_kit::Result;
use sysml_model::{ElementId, ElementKind, Value};
use sysml_semantics::Workspace;
use sysml_syntax::{Dialect, SyntaxKind, SyntaxNode, quote};

const MODEL_FILE: &str = "model.sysml";
const INDENT: &str = "    ";
const DERIVATION_IMPORT: &str = "private import RequirementDerivation::*;";
pub const CHECKS_PACKAGE: &str = "Verification";

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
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

    pub fn package(self) -> &'static str {
        match self {
            Self::ConceptOfOperations => "ConceptOfOperations",
            Self::SystemRequirements => "SystemRequirements",
            Self::SystemArchitecture => "SystemArchitecture",
            Self::DetailedDesign => "DetailedDesign",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Need,
    Requirement,
    Part,
    Check,
}

impl Kind {
    /// What the short names of this kind begin with. Parts go by their names.
    pub fn letter(self) -> Option<char> {
        match self {
            Self::Need => Some('N'),
            Self::Requirement => Some('R'),
            Self::Check => Some('V'),
            Self::Part => None,
        }
    }

    pub fn is_requirement(self) -> bool {
        matches!(self, Self::Need | Self::Requirement)
    }
}

/// The ways to verify that SysML v2 and NASA share.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Test,
    Analysis,
    Inspection,
    Demonstration,
}

impl Method {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Test, "test"),
        (Self::Analysis, "analyze"),
        (Self::Inspection, "inspect"),
        (Self::Demonstration, "demo"),
    ];

    fn word(self) -> &'static str {
        let found = Self::ALL.iter().find(|(method, _)| *method == self);
        found.map_or("test", |(_, word)| word)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// From a need or requirement to one that follows from it.
    Derive,
    /// From a part to the requirement that it fulfils.
    Satisfy,
    /// From a check to the requirement that it is about.
    Verify,
    /// Between two parts.
    Connect,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Item {
    /// The short name, or the path of names for what has none.
    pub key: String,
    pub kind: Kind,
    pub stage: Option<Stage>,
    pub title: Option<String>,
    pub statement: String,
    /// The part that this one belongs to.
    pub parent: Option<String>,
    pub method: Option<Method>,
    #[serde(skip)]
    place: Place,
    /// How other parts of the text name it.
    #[serde(skip)]
    reference: String,
}

/// Where the parts of a declaration are in the text.
#[derive(Clone, Debug, Default, PartialEq)]
struct Place {
    whole: Range<usize>,
    name: Option<Range<usize>>,
    /// The braces with what is between them, or the semicolon.
    body: Range<usize>,
    /// The comment with the documentation.
    statement: Option<Range<usize>>,
    /// What says how a check is done.
    method: Option<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Link {
    pub kind: LinkKind,
    pub from: String,
    pub to: String,
    #[serde(skip)]
    whole: Range<usize>,
}

#[derive(Clone, Debug)]
struct Package {
    name: String,
    whole: Range<usize>,
    body: Range<usize>,
}

/// What a text says, without the text.
#[derive(Clone, Debug, Default)]
pub struct Model {
    pub items: Vec<Item>,
    pub links: Vec<Link>,
    /// What is wrong with the text, by line.
    pub errors: Vec<String>,
    /// The outermost package first, then those in it.
    packages: Vec<Package>,
}

enum Question {
    Read(String),
    Rename {
        text: String,
        key: String,
        name: String,
    },
}

enum Answer {
    Model(Model),
    Text(Result<String>),
}

/// A need or a requirement that is not in the text yet.
pub struct NewRequirement {
    pub key: String,
    pub stage: Stage,
    pub title: Option<String>,
    pub statement: String,
    /// What it follows from.
    pub origin: Option<String>,
}

impl NewRequirement {
    fn reference(&self) -> String {
        format!("{}::{}", self.stage.package(), quote(&self.key))
    }
}

/// Reads models on a thread of its own. Most of the time goes into the standard
/// library, which is the same for each model, so the thread loads it for the next
/// question while nothing waits.
pub struct Engine {
    questions: mpsc::Sender<Question>,
    answers: mpsc::Receiver<Answer>,
}

impl Engine {
    pub fn start(library: &Path) -> Result<Self> {
        let library = read_library(library)?;
        let (questions, asked) = mpsc::channel();
        let (reply, answers) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let workspace = with_library(&library);
                let Ok(question) = asked.recv() else {
                    return;
                };
                let answer = match question {
                    Question::Read(text) => Answer::Model(read_model(workspace, &text)),
                    Question::Rename { text, key, name } => {
                        Answer::Text(renamed(workspace, &text, &key, &name))
                    }
                };
                if reply.send(answer).is_err() {
                    return;
                }
            }
        });
        Ok(Self { questions, answers })
    }

    fn ask(&self, question: Question) -> Result<Answer> {
        let gone = "SysML stopped working. Close the model and open it again.";
        self.questions.send(question).map_err(|_| gone)?;
        self.answers.recv().map_err(|_| gone.into())
    }

    pub fn read(&self, text: &str) -> Result<Model> {
        match self.ask(Question::Read(text.into()))? {
            Answer::Model(model) => Ok(model),
            Answer::Text(_) => Err("SysML gave a wrong answer.".into()),
        }
    }

    /// Gives a part another name everywhere.
    pub fn rename(&self, text: &str, key: &str, name: &str) -> Result<String> {
        match self.ask(Question::Rename {
            text: text.into(),
            key: key.into(),
            name: name.into(),
        })? {
            Answer::Text(text) => text,
            Answer::Model(_) => Err("SysML gave a wrong answer.".into()),
        }
    }
}

fn read_library(folder: &Path) -> Result<Vec<(String, String)>> {
    fn collect(folder: &Path, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(folder)? {
            let path = entry?.path();
            if path.is_dir() {
                collect(&path, found)?;
            } else if path
                .extension()
                .is_some_and(|it| it == "sysml" || it == "kerml")
            {
                found.push(path);
            }
        }
        Ok(())
    }
    let missing = |error| {
        format!(
            "could not read the standard library of SysML in {}: {error}",
            folder.display()
        )
    };
    let mut files = Vec::new();
    collect(folder, &mut files).map_err(missing)?;
    files.sort();
    let files = files.into_iter().map(|path| {
        let text = std::fs::read_to_string(&path).map_err(missing)?;
        Ok((path.to_string_lossy().into_owned(), text))
    });
    files.collect()
}

fn with_library(library: &[(String, String)]) -> Workspace {
    let mut workspace = Workspace::new();
    for (name, text) in library {
        workspace.add_file(name.clone(), text);
    }
    workspace
}

fn bytes(range: sysml_syntax::TextRange) -> Range<usize> {
    range.start().into()..range.end().into()
}

/// Statements are one paragraph, so that they fit in a table and a document.
pub fn one_paragraph(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Reader<'a> {
    workspace: &'a Workspace,
    syntax: SyntaxNode,
    keys: HashMap<ElementId, String>,
    /// The names that are written in the file, in order, with what they stand for.
    written: Vec<(sysml_syntax::TextRange, ElementId)>,
}

impl<'w> Reader<'w> {
    fn new(workspace: &'w Workspace, file: usize) -> Self {
        let written = workspace.references().iter().filter(|it| it.file == file);
        let mut written: Vec<_> = written.map(|it| (it.range, it.target)).collect();
        written.sort_by_key(|(range, _)| (range.end(), range.start()));
        Self {
            workspace,
            syntax: workspace.file_parse(file).syntax(),
            keys: HashMap::new(),
            written,
        }
    }
}

impl Reader<'_> {
    fn declared<'a>(&'a self, element: ElementId, property: &str) -> Option<&'a str> {
        let value = self.workspace.model().maybe(element, property)?;
        value.as_str().filter(|name| !name.is_empty())
    }

    fn node(&self, element: ElementId) -> Option<SyntaxNode> {
        let (whole, _) = self.workspace.element_ranges(element)?;
        let covering = self.syntax.covering_element(whole);
        let covering = covering.as_node().cloned().or_else(|| covering.parent())?;
        let same = covering
            .ancestors()
            .take_while(|node| node.text_range() == whole);
        same.filter(|node| node.kind() != SyntaxKind::SOURCE_FILE)
            .last()
    }

    fn owners(&self, element: ElementId) -> impl Iterator<Item = ElementId> {
        let model = self.workspace.model();
        std::iter::successors(model.owner(element), |it| model.owner(*it))
    }

    fn stage(&self, element: ElementId) -> Option<Stage> {
        self.owners(element).find_map(|owner| {
            let name = self.declared(owner, "declaredName")?;
            Stage::ALL.into_iter().find(|it| it.package() == name)
        })
    }

    fn kind(&self, element: ElementId) -> Option<Kind> {
        use ElementKind as K;
        let model = self.workspace.model();
        let kind = model.kind(element);
        let is_any = |kinds: &[K]| kinds.iter().any(|it| kind.is_a(*it));
        let has_name = self.declared(element, "declaredShortName").is_some()
            || self.declared(element, "declaredName").is_some();
        if !has_name {
            return None;
        }
        if is_any(&[
            K::SatisfyRequirementUsage,
            K::ViewpointDefinition,
            K::ViewpointUsage,
        ]) {
            return None;
        }
        // The objective of a check is a requirement for SysML, but not for people.
        let role = sysml_model::membership_kind(model, element);
        if is_any(&[K::RequirementDefinition, K::RequirementUsage]) {
            let is_inner = matches!(
                role,
                K::ObjectiveMembership | K::RequirementVerificationMembership
            );
            let is_need = self.stage(element) == Some(Stage::ConceptOfOperations);
            return match (is_inner, is_need) {
                (true, _) => None,
                (false, true) => Some(Kind::Need),
                (false, false) => Some(Kind::Requirement),
            };
        }
        if is_any(&[K::VerificationCaseDefinition, K::VerificationCaseUsage]) {
            return Some(Kind::Check);
        }
        // A connection is a part for SysML.
        let is_link = is_any(&[K::ConnectionDefinition, K::ConnectionUsage]);
        let is_part = is_any(&[K::PartDefinition, K::PartUsage]);
        let is_named_thing =
            is_part && !is_link && !matches!(role, K::ActorMembership | K::StakeholderMembership);
        is_named_thing.then_some(Kind::Part)
    }

    /// The names that lead to an element from inside the outermost package. What
    /// belongs to a usage is reached with a dot.
    fn reference(&self, element: ElementId) -> String {
        let model = self.workspace.model();
        let mut path: Vec<_> = std::iter::once(element)
            .chain(self.owners(element))
            .filter_map(|it| {
                let short = self.declared(it, "declaredShortName");
                let name = short.or_else(|| self.declared(it, "declaredName"))?;
                Some((quote(name), model.kind(it).is_a(ElementKind::Feature)))
            })
            .collect();
        if path.len() > 1 {
            path.pop();
        }
        let mut text = String::new();
        let mut is_in_usage = false;
        for (name, is_usage) in path.into_iter().rev() {
            if !text.is_empty() {
                text += if is_in_usage { "." } else { "::" };
            }
            text += &name;
            is_in_usage = is_usage;
        }
        text
    }

    /// Parts are known by their names without the packages around them.
    fn key(&self, element: ElementId, kind: Kind) -> String {
        if let Some(name) = self.declared(element, "declaredShortName") {
            return name.into();
        }
        let model = self.workspace.model();
        let mut names = vec![self.declared(element, "declaredName").unwrap_or_default()];
        if kind == Kind::Part {
            let owners = self.owners(element);
            let owners = owners.take_while(|it| !model.kind(*it).is_a(ElementKind::Package));
            names.extend(owners.filter_map(|it| self.declared(it, "declaredName")));
        }
        names.reverse();
        names.join(".")
    }

    fn place(&self, element: ElementId) -> Place {
        let Some(node) = self.node(element) else {
            return Place::default();
        };
        let whole = bytes(node.text_range());
        let body = node.children().find(|it| it.kind() == SyntaxKind::BODY);
        let part = |kind: SyntaxKind| {
            let mut parts = body.iter().flat_map(|body| body.children());
            parts.find(|it| it.kind() == kind)
        };
        let statement = part(SyntaxKind::DOCUMENTATION).and_then(|it| {
            let mut tokens = it.children_with_tokens();
            let comment = tokens.find(|it| it.kind() == SyntaxKind::COMMENT_BODY)?;
            Some(bytes(comment.text_range()))
        });
        let method = body.iter().flat_map(|body| body.children()).find(|it| {
            let text = it.text().to_string();
            text.starts_with('@') && text.contains("VerificationMethod")
        });
        let name = node.children().find(|it| it.kind() == SyntaxKind::NAME);
        Place {
            name: name.map(|it| bytes(it.text_range())),
            body: body.map_or(whole.end..whole.end, |it| bytes(it.text_range())),
            statement,
            method: method.map(|it| bytes(it.text_range())),
            whole,
        }
    }

    /// The last name that is written in a part of the text, by what it stands for.
    fn target(&self, within: &SyntaxNode) -> Option<&String> {
        let within = within.text_range();
        let end = self
            .written
            .partition_point(|(range, _)| range.end() <= within.end());
        let written = self.written.iter().take(end).rev();
        let mut written = written.take_while(|(range, _)| range.end() >= within.start());
        written.find_map(|(range, target)| {
            within
                .contains_range(*range)
                .then(|| self.keys.get(target))
                .flatten()
        })
    }

    fn links(&self, element: ElementId, links: &mut Vec<Link>) {
        let model = self.workspace.model();
        let kind = model.kind(element);
        let key_of = |property: &str| {
            let id = model.maybe(element, property).and_then(Value::as_id)?;
            self.keys.get(&id)
        };
        let Some(node) = self.node(element) else {
            return;
        };
        let mut add = |kind, from: Option<&String>, to: Option<&String>, whole: &SyntaxNode| {
            if let (Some(from), Some(to)) = (from, to) {
                links.push(Link {
                    kind,
                    from: from.clone(),
                    to: to.clone(),
                    whole: bytes(whole.text_range()),
                });
            }
        };
        if kind.is_a(ElementKind::SatisfyRequirementUsage) {
            if !model.flag(element, "isNegated") {
                let requirement = key_of("satisfiedRequirement");
                add(
                    LinkKind::Satisfy,
                    key_of("satisfyingFeature"),
                    requirement,
                    &node,
                );
            }
        } else if self.keys.contains_key(&element) && self.kind(element) == Some(Kind::Check) {
            let has_word = |node: &SyntaxNode| {
                let mut tokens = node.children_with_tokens();
                tokens.any(|it| it.kind() == SyntaxKind::VERIFY_KW)
            };
            for verified in node.descendants().filter(has_word) {
                let requirement = self.target(&verified);
                add(
                    LinkKind::Verify,
                    self.keys.get(&element),
                    requirement,
                    &verified,
                );
            }
        } else if kind.is_a(ElementKind::ConnectionUsage) {
            let marked = |mark: &str| {
                let ends = node.descendants().skip(1);
                ends.filter(|it| prefix_of(it).is_some_and(|name| name == mark))
                    .collect::<Vec<_>>()
            };
            let origins: Vec<_> = marked("original")
                .iter()
                .filter_map(|it| self.target(it))
                .collect();
            if !origins.is_empty() {
                for derived in marked("derive") {
                    for origin in &origins {
                        add(
                            LinkKind::Derive,
                            Some(*origin),
                            self.target(&derived),
                            &node,
                        );
                    }
                }
            } else if let Some(&[from, to]) = model
                .maybe(element, "relatedFeature")
                .and_then(Value::as_ids)
            {
                let (from, to) = (self.keys.get(&from), self.keys.get(&to));
                add(LinkKind::Connect, from, to, &node);
            }
        }
    }
}

/// The word after the `#` before a declaration.
fn prefix_of(node: &SyntaxNode) -> Option<String> {
    let mut children = node.children();
    let prefix = children.find(|it| it.kind() == SyntaxKind::PREFIX_METADATA)?;
    let text = prefix.text().to_string();
    let name = text.trim_start_matches('#').trim();
    Some(name.rsplit("::").next().unwrap_or(name).into())
}

fn line_of(text: &str, offset: usize) -> usize {
    sysml_syntax::line_col(text, offset).0
}

fn read_model(mut workspace: Workspace, text: &str) -> Model {
    let file = workspace.add_file(MODEL_FILE, text);
    workspace.resolve_files(&[file]);
    let elements = workspace.file_elements(file).to_vec();
    let parse = workspace.file_parse(file);
    let mut errors: Vec<_> = parse
        .errors()
        .iter()
        .map(|it| {
            let line = line_of(text, it.range.start().into());
            format!("Line {line}: {}", it.message)
        })
        .collect();
    errors.extend(
        workspace
            .unresolved()
            .iter()
            .filter(|it| it.file == file)
            .map(|it| {
                let line = line_of(text, it.range.start().into());
                format!("Line {line}: nothing is named {}.", it.name)
            }),
    );
    let mut reader = Reader::new(&workspace, file);
    let known: Vec<_> = elements
        .iter()
        .filter_map(|it| Some((*it, reader.kind(*it)?)))
        .collect();
    let keys = known.iter().map(|(it, kind)| (*it, reader.key(*it, *kind)));
    reader.keys = keys.collect();
    let items = known.iter().map(|(element, kind)| {
        let place = reader.place(*element);
        let method = place.method.clone().and_then(|range| {
            let written = text.get(range)?;
            let word = written.rsplit("::").next()?;
            let word = word.trim_end_matches(|it: char| !it.is_alphabetic());
            Method::ALL.into_iter().find(|(_, it)| *it == word)
        });
        let parent = (*kind == Kind::Part)
            .then(|| reader.owners(*element).find_map(|it| reader.keys.get(&it)))
            .flatten();
        Item {
            key: reader.key(*element, *kind),
            kind: *kind,
            stage: reader.stage(*element),
            title: reader.declared(*element, "declaredName").map(String::from),
            statement: one_paragraph(&workspace.documentation_of(*element).unwrap_or_default()),
            parent: parent.cloned(),
            method: method.map(|(method, _)| method),
            place,
            reference: reader.reference(*element),
        }
    });
    let items: Vec<_> = items.collect();
    let mut links = Vec::new();
    for element in &elements {
        reader.links(*element, &mut links);
    }
    let packages = elements.iter().filter_map(|it| {
        let model = workspace.model();
        if !model.kind(*it).is_a(ElementKind::Package) {
            return None;
        }
        let Place { whole, body, .. } = reader.place(*it);
        let name = reader.declared(*it, "declaredName")?.into();
        Some(Package { name, whole, body })
    });
    let mut packages: Vec<_> = packages.collect();
    packages.sort_by_key(|it| it.whole.start);
    let mut seen = HashSet::new();
    for item in &items {
        if !seen.insert(&item.key) {
            errors.push(format!("Two items are named {}.", item.key));
        }
    }
    Model {
        items,
        links,
        errors,
        packages,
    }
}

fn renamed(mut workspace: Workspace, text: &str, key: &str, name: &str) -> Result<String> {
    let file = workspace.add_file(MODEL_FILE, text);
    workspace.resolve_files(&[file]);
    let elements = workspace.file_elements(file).to_vec();
    let reader = Reader::new(&workspace, file);
    let element = elements.into_iter().find(|it| {
        let kind = reader.kind(*it);
        kind.is_some_and(|kind| reader.key(*it, kind) == key)
    });
    let element = element.ok_or_else(|| format!("There is no {key}."))?;
    let declared = workspace.declared_at(element);
    let (_, range) = declared.ok_or_else(|| format!("{key} has no name to change."))?;
    let renaming = workspace.prepare_rename(file, range.start(), &quote(name), Dialect::SysML)?;
    let changes = workspace.rename_edits(&renaming, |_, name| Dialect::from_path(name))?;
    let mut changes: Vec<_> = changes
        .into_iter()
        .filter(|(it, _)| *it == file)
        .flat_map(|(_, changes)| changes)
        .collect();
    changes.sort_by_key(|it| std::cmp::Reverse(it.range.start()));
    let mut text = text.to_owned();
    for change in changes {
        text.replace_range(bytes(change.range), &change.new_text);
    }
    Ok(text)
}

/// Where the line of an offset begins, if there is only space before the offset.
fn line_start(text: &str, offset: usize) -> Option<usize> {
    let start = text[..offset].rfind('\n').map_or(0, |it| it + 1);
    text[start..offset].trim().is_empty().then_some(start)
}

fn indent_at(text: &str, offset: usize) -> &str {
    let start = text[..offset].rfind('\n').map_or(0, |it| it + 1);
    let line = &text[start..offset];
    &line[..line.len() - line.trim_start().len()]
}

/// Puts lines before the closing brace of a body. A body that is only a semicolon
/// gets braces.
fn insert_in_body(text: &str, body: &Range<usize>, owner: usize, lines: &str) -> String {
    let indent = indent_at(text, owner);
    let inner = format!("{indent}{INDENT}");
    let lines: String = lines
        .lines()
        .map(|line| format!("{inner}{line}\n"))
        .collect();
    let written = &text[body.clone()];
    if !written.ends_with('}') {
        let before = text[..body.start].trim_end();
        return format!("{before} {{\n{lines}{indent}}}{}", &text[body.end..]);
    }
    let brace = body.end - 1;
    match line_start(text, brace).filter(|start| *start > body.start) {
        Some(start) => format!("{}{lines}{}", &text[..start], &text[start..]),
        None => {
            let before = text[..brace].trim_end();
            format!("{before}\n{lines}{indent}{}", &text[brace..])
        }
    }
}

/// Takes ranges out, with their lines where nothing else is on them.
fn without(text: &str, mut ranges: Vec<Range<usize>>) -> String {
    ranges.sort_by_key(|it| (it.start, std::cmp::Reverse(it.end)));
    let mut kept = String::new();
    let mut position = 0;
    for range in ranges {
        if range.start < position {
            continue;
        }
        let rest = &text[range.end..];
        let line_end = rest.find('\n').map(|it| range.end + it + 1);
        let is_last = |end: &usize| text[range.end..*end].trim().is_empty();
        let whole = line_start(text, range.start)
            .filter(|it| *it >= position)
            .zip(line_end.filter(is_last));
        let (start, end) = whole.unwrap_or((range.start, range.end));
        kept += &text[position..start];
        position = end;
    }
    kept + &text[position..]
}

fn comment(statement: &str) -> Result<String> {
    if statement.contains("*/") {
        return Err("A statement cannot contain */.".into());
    }
    Ok(format!("/* {} */", one_paragraph(statement)))
}

impl Model {
    pub fn item(&self, key: &str) -> Result<&Item> {
        let found = self.items.iter().find(|it| it.key == key);
        found.ok_or_else(|| format!("There is no {key} in the model."))
    }

    pub fn links_of<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a Link> {
        self.links
            .iter()
            .filter(move |it| it.from == key || it.to == key)
    }

    /// The checks of a requirement, in their order.
    pub fn checks_of<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a Item> {
        let checks = self.links_of(key);
        let checks = checks.filter(move |it| it.kind == LinkKind::Verify && it.to == key);
        checks.filter_map(|it| self.item(&it.from).ok())
    }

    fn package(&self, name: &str) -> Option<&Package> {
        self.packages.iter().find(|it| it.name == name)
    }

    /// Puts lines into a package, which is made if there is none.
    fn insert(&self, text: &str, package: &str, lines: &str) -> Result<String> {
        self.insert_all(text, &[(package, lines.to_owned())])
    }

    /// Puts lines into several packages, which are in the order of the V. The places
    /// are those before the change, so it goes from the last one to the first.
    fn insert_all(&self, text: &str, additions: &[(&str, String)]) -> Result<String> {
        let indented =
            |lines: &str| -> String { lines.lines().map(|it| format!("{INDENT}{it}\n")).collect() };
        let new =
            |package: &str, lines: &str| format!("package {package} {{\n{}}}\n", indented(lines));
        // The packages follow the V, however the model was begun.
        let order = |name: &str| {
            let mut stages = Stage::ALL.into_iter();
            stages.position(|it| it.package() == name)
        };
        let later = |package: &str| {
            let wanted = order(package)?;
            let mut packages = self.packages.iter().skip(1);
            let found = packages.find(|it| {
                it.name == CHECKS_PACKAGE || order(&it.name).is_some_and(|it| it > wanted)
            });
            line_start(text, found?.whole.start)
        };
        let is_last = |package: &str| self.package(package).is_none() && later(package).is_none();
        let mut text = text.to_owned();
        let last = additions.iter().filter(|(package, _)| is_last(package));
        let last: String = last.map(|(package, lines)| new(package, lines)).collect();
        if !last.is_empty() {
            let outermost = self.packages.first();
            let outermost = outermost.ok_or("The model has no package to write into.")?;
            text = insert_in_body(&text, &outermost.body, outermost.whole.start, &last);
        }
        for (package, lines) in additions.iter().rev() {
            if let Some(Package { whole, body, .. }) = self.package(package) {
                text = insert_in_body(&text, body, whole.start, lines);
            } else if let Some(start) = later(package) {
                text.insert_str(start, &indented(&new(package, lines)));
            }
        }
        Ok(text)
    }

    /// Adds needs and requirements, each with the link to what it follows from.
    pub fn add_requirements(&self, text: &str, new: &[NewRequirement]) -> Result<String> {
        let mut additions = Vec::new();
        let mut has_origins = false;
        for stage in Stage::ALL {
            let mut lines = String::new();
            for it in new.iter().filter(|it| it.stage == stage) {
                let title = it.title.as_deref();
                let title = title.map_or(String::new(), |it| format!(" {}", quote(it)));
                let key = quote(&it.key);
                let statement = comment(&it.statement)?;
                lines += &format!("requirement <{key}>{title} {{\n{INDENT}doc {statement}\n}}\n");
                let Some(origin) = &it.origin else {
                    continue;
                };
                let origin = match new.iter().find(|it| it.key == *origin) {
                    Some(origin) => origin.reference(),
                    None => {
                        let origin = self.item(origin)?;
                        if !origin.kind.is_requirement() {
                            let key = &origin.key;
                            return Err(format!("{key} is not a need or a requirement."));
                        }
                        origin.reference.clone()
                    }
                };
                has_origins = true;
                lines += &derivation(&origin, &it.reference());
            }
            if !lines.is_empty() {
                additions.push((stage.package(), lines));
            }
        }
        let text = self.insert_all(text, &additions)?;
        Ok(match has_origins {
            true => self.with_derivation_import(text),
            false => text,
        })
    }

    pub fn add_part(
        &self,
        text: &str,
        stage: Stage,
        parent: Option<&str>,
        name: &str,
        statement: &str,
    ) -> Result<String> {
        let lines = match statement.trim() {
            "" => format!("part {};", quote(name)),
            _ => format!(
                "part {} {{\n{INDENT}doc {}\n}}",
                quote(name),
                comment(statement)?
            ),
        };
        let Some(parent) = parent else {
            return self.insert(text, stage.package(), &lines);
        };
        let Place { whole, body, .. } = &self.item(parent)?.place;
        Ok(insert_in_body(text, body, whole.start, &lines))
    }

    pub fn add_check(
        &self,
        text: &str,
        key: &str,
        requirement: &str,
        method: Method,
        criterion: &str,
    ) -> Result<String> {
        let requirement = &self.item(requirement)?.reference;
        let criterion = match criterion.trim() {
            "" => String::new(),
            _ => format!("{INDENT}doc {}\n", comment(criterion)?),
        };
        let lines = format!(
            "verification <{}> {{\n{criterion}{INDENT}objective {{\n\
             {INDENT}{INDENT}verify {requirement};\n{INDENT}}}\n{INDENT}{}\n}}",
            quote(key),
            written_method(method)
        );
        self.insert(text, CHECKS_PACKAGE, &lines)
    }

    pub fn set_method(&self, text: &str, key: &str, method: Method) -> Result<String> {
        let place = &self.item(key)?.place;
        let mut text = text.to_owned();
        match &place.method {
            Some(range) => text.replace_range(range.clone(), &written_method(method)),
            None => {
                let lines = written_method(method);
                text = insert_in_body(&text, &place.body, place.whole.start, &lines);
            }
        }
        Ok(text)
    }

    pub fn set_statement(&self, text: &str, key: &str, statement: &str) -> Result<String> {
        let place = &self.item(key)?.place;
        let statement = comment(statement)?;
        let mut text = text.to_owned();
        match &place.statement {
            Some(range) => text.replace_range(range.clone(), &statement),
            None => {
                let lines = format!("doc {statement}");
                text = insert_in_body(&text, &place.body, place.whole.start, &lines);
            }
        }
        Ok(text)
    }

    /// Requirements are named by their short names elsewhere, so that only the
    /// declaration has the title.
    pub fn set_title(&self, text: &str, key: &str, title: &str) -> Result<String> {
        let place = &self.item(key)?.place;
        if let Some(range) = &place.name {
            let mut text = text.to_owned();
            text.replace_range(range.clone(), &quote(title));
            return Ok(text);
        }
        let head = &text[place.whole.start..place.body.start];
        let at = place.whole.start + head.trim_end().len();
        Ok(format!("{} {}{}", &text[..at], quote(title), &text[at..]))
    }

    pub fn link(&self, text: &str, kind: LinkKind, from: &str, to: &str) -> Result<String> {
        let (source, target) = (self.item(from)?, self.item(to)?);
        let fits = match kind {
            LinkKind::Derive => source.kind.is_requirement() && target.kind.is_requirement(),
            LinkKind::Satisfy => source.kind == Kind::Part && target.kind.is_requirement(),
            LinkKind::Verify => source.kind == Kind::Check && target.kind.is_requirement(),
            LinkKind::Connect => source.kind == Kind::Part && target.kind == Kind::Part,
        };
        if !fits || from == to {
            return Err(format!("{from} and {to} cannot be linked in this way."));
        }
        let is_there = |it: &Link| (it.kind, &*it.from, &*it.to) == (kind, from, to);
        if self.links.iter().any(is_there) {
            return Err(format!("{from} and {to} are linked already."));
        }
        let (source_name, target_name) = (&source.reference, &target.reference);
        let architecture = Stage::SystemArchitecture;
        match kind {
            LinkKind::Derive => {
                if self.reaches(to, from) {
                    return Err(format!("{from} follows from {to} already."));
                }
                let stage = target.stage.unwrap_or(Stage::SystemRequirements);
                let lines = derivation(source_name, target_name);
                let text = self.insert(text, stage.package(), &lines)?;
                Ok(self.with_derivation_import(text))
            }
            LinkKind::Satisfy => {
                let stage = source.stage.unwrap_or(architecture);
                let lines = format!("satisfy {target_name} by {source_name};");
                self.insert(text, stage.package(), &lines)
            }
            LinkKind::Connect => {
                let stage = source.stage.unwrap_or(architecture);
                let lines = format!("connect {source_name} to {target_name};");
                self.insert(text, stage.package(), &lines)
            }
            LinkKind::Verify => {
                let place = &source.place;
                let lines = format!("objective {{\n{INDENT}verify {target_name};\n}}");
                let verified = self.links_of(from).find(|it| it.kind == LinkKind::Verify);
                Ok(match verified {
                    Some(link) => {
                        let indent = indent_at(text, link.whole.start);
                        let (before, after) = text.split_at(link.whole.end);
                        format!("{before}\n{indent}verify {target_name};{after}")
                    }
                    None => insert_in_body(text, &place.body, place.whole.start, &lines),
                })
            }
        }
    }

    /// Whether one requirement follows from another, over any number of steps.
    fn reaches(&self, from: &str, to: &str) -> bool {
        let mut open = vec![from];
        let mut seen = Vec::new();
        while let Some(key) = open.pop() {
            if key == to {
                return true;
            }
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            let next = self.links.iter();
            let next = next.filter(|it| it.kind == LinkKind::Derive && it.from == key);
            open.extend(next.map(|it| &*it.to));
        }
        false
    }

    fn with_derivation_import(&self, text: String) -> String {
        let outermost = self.packages.first();
        let brace = outermost
            .map(|it| it.body.start)
            .filter(|_| !text.contains("import RequirementDerivation::"))
            .filter(|at| text[*at..].starts_with('{'));
        match brace {
            Some(brace) => {
                let (before, after) = text.split_at(brace + 1);
                format!("{before}\n{INDENT}{DERIVATION_IMPORT}{after}")
            }
            None => text,
        }
    }

    pub fn unlink(&self, text: &str, kind: LinkKind, from: &str, to: &str) -> Result<String> {
        let found = self.links.iter();
        let mut found = found.filter(|it| (it.kind, &*it.from, &*it.to) == (kind, from, to));
        let link = found.next();
        let link = link.ok_or_else(|| format!("{from} and {to} are not linked in this way."))?;
        let shares = |it: &&Link| it.whole == link.whole;
        if self.links.iter().filter(shares).count() > 1 {
            return Err("This link joins more than two items. Change it in the text.".into());
        }
        Ok(without(text, vec![link.whole.clone()]))
    }

    /// Everything that goes with an item: what is inside it, and checks that would
    /// be about nothing.
    pub fn goes_with(&self, key: &str) -> Result<Vec<String>> {
        let whole = &self.item(key)?.place.whole;
        let is_inside =
            |it: &&Item| it.place.whole.start >= whole.start && it.place.whole.end <= whole.end;
        let mut gone: Vec<_> = self
            .items
            .iter()
            .filter(is_inside)
            .map(|it| it.key.clone())
            .collect();
        for check in self.items.iter().filter(|it| it.kind == Kind::Check) {
            let mut verified = self
                .links_of(&check.key)
                .filter(|it| it.kind == LinkKind::Verify)
                .peekable();
            if verified.peek().is_some()
                && verified.all(|it| gone.contains(&it.to))
                && !gone.contains(&check.key)
            {
                gone.push(check.key.clone());
            }
        }
        Ok(gone)
    }

    pub fn delete(&self, text: &str, keys: &[String]) -> Result<String> {
        let mut ranges = Vec::new();
        for key in keys {
            ranges.push(self.item(key)?.place.whole.clone());
            ranges.extend(self.links_of(key).map(|it| it.whole.clone()));
        }
        Ok(without(text, ranges))
    }
}

fn derivation(origin: &str, derived: &str) -> String {
    format!(
        "#derivation connection {{\n{INDENT}end #original ::> {origin};\n\
         {INDENT}end #derive ::> {derived};\n}}\n"
    )
}

fn written_method(method: Method) -> String {
    format!(
        "@VerificationCases::VerificationMethod {{ kind = \
         VerificationCases::VerificationMethodKind::{}; }}",
        method.word()
    )
}
