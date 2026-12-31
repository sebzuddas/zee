//! Documents as blocks of Markdown. A block that shows an item of the model has a
//! copy of its statement, so that the file can be read without Zee.

use std::ops::Range;

use serde::{Deserialize, Serialize};
use simulator_kit::Result;

use crate::model::{Item, Model, Stage, one_paragraph};

const MARK: &str = "<!-- zee:";
const MARK_END: &str = "-->";
pub const NEW_ITEMS: &str = "New Requirements";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Heading,
    Paragraph,
    List,
    Code,
    /// A need, requirement, part, or check of the model.
    Item,
    /// The requirements of the stage as a table.
    Table,
    Diagram,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Block {
    pub kind: BlockKind,
    /// Of a heading, from 1 to 6.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<usize>,
    /// Without the signs of the kind. Of an item, the copy of its statement.
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    #[serde(skip)]
    range: Range<usize>,
}

impl Block {
    pub fn new(kind: BlockKind, level: Option<usize>, text: &str) -> Self {
        let level = level.unwrap_or(2).clamp(1, 6);
        Self {
            kind,
            level: (kind == BlockKind::Heading).then_some(level),
            text: text.trim().into(),
            item: None,
            range: 0..0,
        }
    }

    pub fn of_item(item: &Item) -> Self {
        Self {
            item: Some(item.key.clone()),
            ..Self::new(BlockKind::Item, None, &item.statement)
        }
    }

    fn markdown(&self) -> String {
        let text = &self.text;
        match self.kind {
            BlockKind::Heading => {
                let signs = "#".repeat(self.level.unwrap_or(2));
                format!("{signs} {}", one_paragraph(text))
            }
            BlockKind::Item => {
                let key = self.item.as_deref().unwrap_or_default();
                let line = format!("**{key}** {}", one_paragraph(text));
                format!("{} {MARK}item {key} {MARK_END}", line.trim_end())
            }
            BlockKind::Table => format!("*Table of requirements* {MARK}table {MARK_END}"),
            BlockKind::Diagram => {
                let mark = format!("diagram {text}");
                format!("*Diagram* {MARK}{} {MARK_END}", mark.trim_end())
            }
            BlockKind::Paragraph | BlockKind::List | BlockKind::Code => text.clone(),
        }
    }
}

fn is_list(line: &str) -> bool {
    let line = line.trim_start();
    let digits = line.trim_start_matches(|it: char| it.is_ascii_digit());
    let is_numbered = digits.len() < line.len() && digits.starts_with(". ");
    is_numbered || ["- ", "* ", "+ "].iter().any(|it| line.starts_with(it))
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|it| *it == b'#').count();
    let text = line.get(level..)?;
    let is_heading = (1..=6).contains(&level) && (text.is_empty() || text.starts_with(' '));
    is_heading.then(|| (level, text.trim()))
}

fn fence(line: &str) -> Option<&str> {
    let line = line.trim_start();
    ["```", "~~~"].into_iter().find(|it| line.starts_with(it))
}

/// The mark at the end of a line, and what is before it.
fn mark(line: &str) -> Option<(&str, &str)> {
    let (text, mark) = line.trim_end().strip_suffix(MARK_END)?.rsplit_once(MARK)?;
    Some((text.trim(), mark.trim()))
}

fn read_line(line: &str) -> Option<Block> {
    if let Some((text, mark)) = mark(line) {
        let block = match mark.split_once(' ') {
            Some(("item", key)) => {
                let name = format!("**{key}**");
                let text = text.strip_prefix(&*name).unwrap_or(text);
                Block {
                    item: Some(key.into()),
                    ..Block::new(BlockKind::Item, None, text)
                }
            }
            // Its text says which kind of diagram it is, and of what.
            Some(("diagram", shown)) => Block::new(BlockKind::Diagram, None, shown),
            None if mark == "table" => Block::new(BlockKind::Table, None, ""),
            None if mark == "diagram" => Block::new(BlockKind::Diagram, None, ""),
            _ => return None,
        };
        return Some(block);
    }
    let (level, text) = heading(line)?;
    Some(Block::new(BlockKind::Heading, Some(level), text))
}

pub fn blocks(text: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut is_open = false;
    let mut open_fence = None;
    let mut position = 0;
    for line in text.split_inclusive('\n') {
        let start = position;
        position += line.len();
        let end = start + line.trim_end().len();
        if let Some(sign) = open_fence {
            if let Some(block) = blocks.last_mut() {
                block.range.end = end.max(block.range.end);
            }
            if fence(line) == Some(sign) {
                open_fence = None;
                is_open = false;
            }
            continue;
        }
        if line.trim().is_empty() {
            is_open = false;
            continue;
        }
        if let Some(block) = read_line(line) {
            blocks.push(Block {
                range: start..end,
                ..block
            });
            is_open = false;
            continue;
        }
        open_fence = fence(line);
        let kind = match (open_fence, is_list(line)) {
            (Some(_), _) => BlockKind::Code,
            (None, true) => BlockKind::List,
            (None, false) => BlockKind::Paragraph,
        };
        match blocks.last_mut() {
            // The second line of an entry looks like a paragraph.
            Some(block)
                if is_open
                    && open_fence.is_none()
                    && (block.kind == kind || block.kind == BlockKind::List) =>
            {
                block.range.end = end;
            }
            _ => blocks.push(Block {
                range: start..end,
                ..Block::new(kind, None, "")
            }),
        }
        is_open = true;
    }
    for block in &mut blocks {
        if matches!(
            block.kind,
            BlockKind::Paragraph | BlockKind::List | BlockKind::Code
        ) {
            block.text = text[block.range.clone()].into();
        }
    }
    blocks
}

fn block_at(text: &str, index: usize) -> Result<Block> {
    let block = blocks(text).into_iter().nth(index);
    block.ok_or_else(|| format!("The document has no block {index}."))
}

/// Puts a block before the one with this number, or at the end.
pub fn inserted(text: &str, index: Option<usize>, block: &Block) -> String {
    let markdown = block.markdown();
    let next = index.and_then(|index| blocks(text).into_iter().nth(index));
    match next {
        Some(next) => {
            let (before, after) = text.split_at(next.range.start);
            format!("{before}{markdown}\n\n{after}")
        }
        None if text.trim().is_empty() => format!("{markdown}\n"),
        None => format!("{}\n\n{markdown}\n", text.trim_end()),
    }
}

pub fn removed(text: &str, index: usize) -> Result<String> {
    let range = block_at(text, index)?.range;
    let before = &text[..range.start];
    let after = text[range.end..].trim_start_matches(['\n', '\r']);
    Ok(match after.is_empty() {
        true if before.trim().is_empty() => String::new(),
        true => format!("{}\n", before.trim_end()),
        false => format!("{before}{after}"),
    })
}

pub fn replaced(text: &str, index: usize, block: &Block) -> Result<String> {
    let range = block_at(text, index)?.range;
    let mut text = text.to_owned();
    text.replace_range(range, &block.markdown());
    Ok(text)
}

/// Moves a block so that it has another number afterwards.
pub fn moved(text: &str, from: usize, to: usize) -> Result<String> {
    let range = block_at(text, from)?.range;
    let markdown = text[range].to_owned();
    let rest = removed(text, from)?;
    let next = blocks(&rest).into_iter().nth(to);
    Ok(match next {
        Some(next) => {
            let (before, after) = rest.split_at(next.range.start);
            format!("{before}{markdown}\n\n{after}")
        }
        None => format!("{}\n\n{markdown}\n", rest.trim_end()),
    })
}

/// Adds an item at the end: to the items or the empty section there, or else under
/// the heading for new ones.
pub fn with_new_item(text: &str, item: &Item) -> String {
    let all = blocks(text);
    let is_new = |it: &Block| it.kind == BlockKind::Heading && it.text == NEW_ITEMS;
    let block = Block::of_item(item);
    let is_open = |it: &Block| matches!(it.kind, BlockKind::Item | BlockKind::Heading);
    if all.last().is_some_and(is_open) {
        return inserted(text, None, &block);
    }
    let Some(heading) = all.iter().rposition(is_new) else {
        let heading = Block::new(BlockKind::Heading, Some(2), NEW_ITEMS);
        return inserted(&inserted(text, None, &heading), None, &block);
    };
    let rest = all.iter().skip(heading + 1);
    let items = rest.take_while(|it| it.kind == BlockKind::Item).count();
    inserted(text, Some(heading + 1 + items), &block)
}

/// Brings the copies of a statement up to date.
pub fn with_statement(text: &str, item: &Item) -> String {
    let mut text = text.to_owned();
    for block in blocks(&text).into_iter().rev() {
        if block.item.as_ref() == Some(&item.key) && block.text != item.statement {
            text.replace_range(block.range, &Block::of_item(item).markdown());
        }
    }
    text
}

pub fn without_items(text: &str, keys: &[String]) -> Result<String> {
    let mut text = text.to_owned();
    for (index, block) in blocks(&text).into_iter().enumerate().rev() {
        if block.item.is_some_and(|it| keys.contains(&it)) {
            text = removed(&text, index)?;
        }
    }
    Ok(text)
}

/// Gives an item its new name.
pub fn with_key(text: &str, key: &str, new: &str) -> Result<String> {
    let mut text = text.to_owned();
    for (index, mut block) in blocks(&text).into_iter().enumerate() {
        if block.item.as_deref() == Some(key) {
            block.item = Some(new.into());
            text = replaced(&text, index, &block)?;
        }
    }
    Ok(text)
}

/// Whether a block says only this statement, with or without a name before it.
pub fn is_only(text: &str, statement: &str) -> bool {
    let named = named_statement(text).map(|(_, statement)| statement);
    let plain = one_paragraph(text.trim_start_matches(['-', '*', '+', ' ']));
    !text.trim().contains('\n') && named.unwrap_or(plain) == statement
}

/// Drops the heading for new items when nothing is left below it.
pub fn without_empty_section(text: &str) -> Result<String> {
    let all = blocks(text);
    let is_new = |it: &Block| it.kind == BlockKind::Heading && it.text == NEW_ITEMS;
    match all.iter().rposition(is_new) {
        Some(index) if index + 1 == all.len() => removed(text, index),
        _ => Ok(text.into()),
    }
}

/// The sections follow the NASA Systems Engineering Handbook, which is free to use, in
/// shorter form: appendix S for the concept of operations, section 4.2 for the kinds of
/// requirements, 4.3 for the architecture, and 4.4 for the design. Where the items of
/// the model go is last, because new ones are added at the end.
pub fn template(stage: Stage, model: &Model) -> String {
    let sections: &[(&str, &str)] = match stage {
        Stage::ConceptOfOperations => &[
            (
                "Introduction",
                "Why is the system needed, what does it cover, and what is outside of it? Which assumptions and constraints are given?",
            ),
            (
                "Documents",
                "Which standards and documents apply, and which help to understand this one?",
            ),
            (
                "Envisioned System",
                "What are its key elements, as functions and not as solutions? What does it connect to, and which modes and capabilities does it have?",
            ),
            (
                "Physical Environment",
                "Where does it have to work, be stored, and be moved, also when conditions are not normal?",
            ),
            (
                "Support Environment",
                "Who maintains, repairs, and updates it, and how?",
            ),
            (
                "Operational Scenarios",
                "What happens step by step in normal use? What happens when something fails or somebody makes a mistake?",
            ),
            (
                "Impact Considerations",
                "What does it change for the environment, for people, and for organizations?",
            ),
            (
                "Risks and Potential Issues",
                "What could go wrong in development, in use, and at the end of its life?",
            ),
            ("Needs, Goals, and Objectives", ""),
        ],
        Stage::SystemRequirements => &[
            (
                "Scope",
                "Which system do these requirements cover, and what is outside of it?",
            ),
            (
                "Functional Requirements",
                "What does the system have to do?",
            ),
            (
                "Performance Requirements",
                "How well does it have to do each function? Give a value, a unit, and a tolerance.",
            ),
            (
                "Interface Requirements",
                "What does it have to fit, connect to, or exchange with other systems and people?",
            ),
            (
                "Crosscutting Requirements",
                "What applies to all of it: environment, safety, human factors, reliability, and standards for design and construction?",
            ),
            (
                "Constraints",
                "Which limits are fixed and cannot be traded against others?",
            ),
            ("Requirements", ""),
        ],
        Stage::SystemArchitecture => &[
            (
                "Overview",
                "How is the system divided, and why in this way?",
            ),
            (
                "Functions and Behavior",
                "Which functions follow from the requirements, in which order do they run, and which part has each?",
            ),
            (
                "Interfaces",
                "What passes between the parts, and to the outside?",
            ),
            (
                "Alternatives and Decisions",
                "Which other architectures were compared, by which criteria, and why was this one chosen?",
            ),
            (
                "Derived Requirements",
                "Which requirements follow from this architecture and were not asked for before?",
            ),
            ("Parts", ""),
        ],
        Stage::DetailedDesign => &[
            ("Overview", "Which designs does the system consist of?"),
            (
                "Specifications",
                "What is needed to make each part: materials, dimensions, tolerances, and workmanship?",
            ),
            ("Interfaces", "How do the parts fit and connect in detail?"),
            (
                "Analyses",
                "Which calculations and simulations show that the design meets its requirements?",
            ),
            (
                "Verification and Validation",
                "How is each requirement checked, and how do its users confirm that it is what they need?",
            ),
            (
                "Operation and Logistics",
                "How is it handled, transported, stored, used, and maintained?",
            ),
            ("Parts", ""),
        ],
    };
    let mut text = inserted(
        "",
        None,
        &Block::new(BlockKind::Heading, Some(1), stage.title()),
    );
    for (title, hint) in sections {
        text = inserted(&text, None, &Block::new(BlockKind::Heading, Some(2), title));
        if !hint.is_empty() {
            let hint = format!("*{hint}*");
            text = inserted(&text, None, &Block::new(BlockKind::Paragraph, None, &hint));
        }
    }
    for item in model.items.iter().filter(|it| it.stage == Some(stage)) {
        text = inserted(&text, None, &Block::of_item(item));
    }
    text
}

/// A requirement that a document seems to have, with its name if it has one.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub key: Option<String>,
    pub statement: String,
    /// The block that it is in.
    pub index: usize,
}

/// A heading or an entry such as `R-1: The wall is 3 mm thick`.
fn named_statement(line: &str) -> Option<(String, String)> {
    let line = line.trim_start_matches(['#', '-', '*', '+', ' ']);
    let (name, statement) = line.split_once(':')?;
    let name = name.trim().trim_matches('*');
    let (letters, number) = name.split_once('-')?;
    let is_name = matches!(letters, "R" | "N")
        && !number.is_empty()
        && number.bytes().all(|it| it.is_ascii_digit());
    let statement = one_paragraph(statement.trim_start_matches('*'));
    (is_name && !statement.is_empty()).then(|| (name.into(), statement))
}

/// The sentences that say what something shall or must do.
fn demands(text: &str) -> impl Iterator<Item = String> {
    let text = one_paragraph(text.trim_start_matches(['-', '*', '+', ' ']));
    let mut sentences = Vec::new();
    let mut start = 0;
    for (index, _) in text.match_indices(['.', '!', '?']) {
        let rest = &text[index + 1..];
        // A decimal point and an abbreviation do not end a sentence.
        let starts_new = rest.trim_start().starts_with(|it: char| !it.is_lowercase());
        if rest.is_empty() || (rest.starts_with(' ') && starts_new) {
            sentences.push(text[start..=index].trim().to_owned());
            start = index + 1;
        }
    }
    sentences.push(text[start..].trim().to_owned());
    sentences.into_iter().filter(|sentence| {
        let mut words = sentence.split(|it: char| !it.is_alphanumeric());
        words.any(|word| ["shall", "must"].contains(&word.to_lowercase().as_str()))
    })
}

pub fn find_requirements(text: &str) -> Vec<Found> {
    let mut found = Vec::new();
    for (index, block) in blocks(text).into_iter().enumerate() {
        match block.kind {
            BlockKind::Heading | BlockKind::Paragraph | BlockKind::List => {}
            _ => continue,
        }
        for line in block.text.lines() {
            match named_statement(line) {
                Some((key, statement)) => found.push(Found {
                    key: Some(key),
                    statement,
                    index,
                }),
                None if block.kind == BlockKind::List => {
                    found.extend(demands(line).map(|statement| Found {
                        key: None,
                        statement,
                        index,
                    }));
                }
                None => {}
            }
        }
        let is_named = found.iter().any(|it| it.index == index);
        if block.kind == BlockKind::Paragraph && !is_named {
            found.extend(demands(&block.text).map(|statement| Found {
                key: None,
                statement,
                index,
            }));
        }
    }
    found
}

/// The text of a document after a part that its diagrams are about got another name.
pub fn with_diagrams_of(text: &str, old: &str, new: &str) -> String {
    let of = |key: &str| format!("{MARK}diagram structure {key} {MARK_END}");
    text.replace(&of(old), &of(new))
}
