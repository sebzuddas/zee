//! Diagrams of the system: how needs, requirements, and parts follow from each other,
//! and what is inside a part. Boxes and lines are the items and links of the model, so
//! every edit here is the same command as in a document or in the table.

use std::{cell::Cell, rc::Rc};

use collections::HashMap;
use engineering_workbench::MenuChoice;
use gpui::{
    Bounds, FontWeight, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathBuilder, PinchEvent, Pixels, Point, ScrollDelta, ScrollEvent, Size, Window, canvas, point,
    prelude::FluentBuilder as _, size,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ui::{Tooltip, prelude::*};

use crate::{
    system_view::{Item, ItemKind, LinkKind, Status, SystemView, is_in},
    systems_canvas::{Field, Page, Place, SystemsCanvas, Target},
    table::status_color,
    words::{LineStyle, Words},
};

const BOX: [f32; 2] = [210., 78.];
/// Between the columns of a trace, where the lines are.
const COLUMN_GAP: f32 = 110.;
const ROW_GAP: f32 = 22.;
/// Around what is inside of a part, and below its name.
const INSET: f32 = 18.;
const NAME_HEIGHT: f32 = 34.;
/// Parts further inside are shown when their part is opened.
const SHOWN_LEVELS: usize = 2;
const MARGIN: f32 = 40.;
const LARGEST_SCALE: f32 = 2.5;
const SMALLEST_SCALE: f32 = 0.1;
/// One line of a mouse wheel.
const WHEEL_LINE: Pixels = px(20.);
/// The distance over which scrolling zooms by e.
const SCROLL_PER_ZOOM: f32 = 200.;
/// How close to a line a click has to be.
const REACH: f32 = 7.;
/// The side of the square that is a port.
const PORT: f32 = 12.;
/// A press that moves less than this is a click.
const STILL: f32 = 4.;
const CURVE_STEPS: usize = 24;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DiagramKind {
    /// Needs, requirements, and parts from left to right.
    Trace,
    /// Parts inside parts.
    Structure,
}

/// Which diagram: its kind, and the part that it shows from inside.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DiagramId {
    pub kind: DiagramKind,
    pub of: Option<SharedString>,
}

impl DiagramId {
    pub const TRACE: Self = Self {
        kind: DiagramKind::Trace,
        of: None,
    };

    pub fn structure(of: Option<SharedString>) -> Self {
        Self {
            kind: DiagramKind::Structure,
            of,
        }
    }

    /// The diagram that has an item, and where a part can be moved.
    pub fn showing(item: &Item, view: &SystemView) -> Self {
        let around = |key: &str| key.rsplit_once('.').map(|(around, _)| around.to_owned());
        match item.kind {
            ItemKind::Part => Self::structure(item.parent.clone()),
            // A port is at the edge of its part.
            ItemKind::Port => {
                let part = item.parent.as_deref().and_then(around);
                Self::structure(part.map(Into::into))
            }
            ItemKind::Interface => {
                let ends = view.ends(&item.key);
                let shared = ends.and_then(|(from, to)| {
                    let parts = std::iter::successors(around(from), |it| around(it));
                    parts.skip(1).find(|part| is_in(to, part))
                });
                Self::structure(shared.map(Into::into))
            }
            _ => Self::TRACE,
        }
    }

    /// As it is written in a document.
    pub fn read(text: &str) -> Self {
        match text.split_once(' ') {
            Some(("structure", of)) => Self::structure(Some(of.trim().to_owned().into())),
            None if text == "structure" => Self::structure(None),
            _ => Self::TRACE,
        }
    }

    pub fn written(&self) -> String {
        match (self.kind, &self.of) {
            (DiagramKind::Trace, _) => "trace".into(),
            (DiagramKind::Structure, None) => "structure".into(),
            (DiagramKind::Structure, Some(of)) => format!("structure {of}"),
        }
    }

    pub fn title(&self, words: Words) -> String {
        words.diagram_of(self.kind, self.of.as_ref())
    }
}

/// Where a person put the boxes of a diagram.
#[derive(Debug, Deserialize)]
pub struct SavedDiagram {
    pub(crate) kind: DiagramKind,
    pub(crate) of: Option<SharedString>,
    pub(crate) boxes: HashMap<SharedString, [f32; 2]>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlacedBox {
    pub key: SharedString,
    pub at: [f32; 2],
    pub size: [f32; 2],
    /// Whether other boxes are drawn inside.
    pub is_open: bool,
    /// The parts inside that are not drawn.
    pub hidden: usize,
    /// The corner that a saved place counts from.
    pub origin: [f32; 2],
}

impl PlacedBox {
    fn contains(&self, at: [f32; 2]) -> bool {
        (0..2).all(|it| at[it] >= self.at[it] && at[it] <= self.at[it] + self.size[it])
    }

    fn middle(&self) -> [f32; 2] {
        [
            self.at[0] + self.size[0] / 2.,
            self.at[1] + self.size[1] / 2.,
        ]
    }
}

/// A port at the edge of the box of its part.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlacedPort {
    pub key: SharedString,
    /// Its middle.
    at: [f32; 2],
    /// The way out of the box.
    out: [f32; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Line {
    pub kind: LinkKind,
    pub from: SharedString,
    pub to: SharedString,
    pub interface: Option<SharedString>,
    /// From one box to the other, with the two points that bend it.
    curve: [[f32; 2]; 4],
}

impl Line {
    fn position(&self, share: f32) -> [f32; 2] {
        let rest = 1. - share;
        let weights = [
            rest * rest * rest,
            3. * rest * rest * share,
            3. * rest * share * share,
            share * share * share,
        ];
        let axis = |it: usize| {
            let points = self.curve.iter().zip(weights);
            points.map(|(at, weight)| at[it] * weight).sum()
        };
        [axis(0), axis(1)]
    }

    fn distance(&self, at: [f32; 2]) -> f32 {
        let steps = (0..=CURVE_STEPS).map(|it| self.position(it as f32 / CURVE_STEPS as f32));
        let points: Vec<_> = steps.collect();
        let pairs = points.windows(2).filter_map(|it| match it {
            [from, to] => Some(distance_to_segment(at, *from, *to)),
            _ => None,
        });
        pairs.fold(f32::MAX, f32::min)
    }
}

fn distance_to_segment(at: [f32; 2], from: [f32; 2], to: [f32; 2]) -> f32 {
    let along = [to[0] - from[0], to[1] - from[1]];
    let offset = [at[0] - from[0], at[1] - from[1]];
    let length = along[0] * along[0] + along[1] * along[1];
    let share = match length > 0. {
        true => ((offset[0] * along[0] + offset[1] * along[1]) / length).clamp(0., 1.),
        false => 0.,
    };
    (offset[0] - along[0] * share).hypot(offset[1] - along[1] * share)
}

#[derive(Debug, Default)]
pub(crate) struct Arranged {
    /// A box comes before what is inside of it.
    pub boxes: Vec<PlacedBox>,
    pub ports: Vec<PlacedPort>,
    pub lines: Vec<Line>,
    /// Whether parts are shown without the parts around them.
    is_flat: bool,
}

impl Arranged {
    pub fn new(view: &SystemView, id: &DiagramId, moved: Option<(&str, [f32; 2])>) -> Self {
        let saved = view.diagrams.iter();
        let mut saved = saved.filter(|it| it.kind == id.kind && it.of == id.of);
        let saved = saved.next();
        let place = |key: &str, origin: [f32; 2]| match moved {
            Some((moved, at)) if moved == key => Some([at[0] - origin[0], at[1] - origin[1]]),
            _ => saved.and_then(|it| it.boxes.get(key).copied()),
        };
        let boxes = match id.kind {
            DiagramKind::Trace => trace(view, &place),
            DiagramKind::Structure => {
                let mut boxes = Vec::new();
                inside(view, id.of.as_ref(), [0., 0.], 0, &place, &mut boxes);
                boxes
            }
        };
        let ports = match id.kind {
            DiagramKind::Trace => Vec::new(),
            DiagramKind::Structure => ports(view, &boxes),
        };
        let lines = lines(view, id.kind, &boxes, &ports);
        let is_flat = id.kind == DiagramKind::Trace;
        Self {
            boxes,
            ports,
            lines,
            is_flat,
        }
    }

    fn port(&self, key: &str) -> Option<&PlacedPort> {
        self.ports.iter().find(|it| it.key == key)
    }

    fn port_at(&self, at: [f32; 2], reach: f32) -> Option<&PlacedPort> {
        let reach = reach.max(PORT / 2.);
        let is_near = |it: &&PlacedPort| (0..2).all(|axis| (it.at[axis] - at[axis]).abs() <= reach);
        self.ports.iter().rev().find(is_near)
    }

    /// Whether an item is drawn, as a box, a port, or a line.
    fn has(&self, key: &str) -> bool {
        let mut lines = self.lines.iter();
        self.get(key).is_some()
            || self.port(key).is_some()
            || lines.any(|it| it.interface.as_deref() == Some(key))
    }

    pub fn get(&self, key: &str) -> Option<&PlacedBox> {
        self.boxes.iter().find(|it| it.key == key)
    }

    /// The innermost box at a place.
    fn at(&self, at: [f32; 2]) -> Option<&PlacedBox> {
        self.boxes.iter().rev().find(|it| it.contains(at))
    }

    fn line_at(&self, at: [f32; 2], reach: f32) -> Option<&Line> {
        let lines = self.lines.iter().map(|it| (it.distance(at), it));
        let near = lines.filter(|(distance, _)| *distance <= reach);
        near.min_by(|(one, _), (other, _)| one.total_cmp(other))
            .map(|(_, line)| line)
    }

    /// The smallest and the largest corner.
    fn extent(&self) -> Option<[[f32; 2]; 2]> {
        let corners = self
            .boxes
            .iter()
            .map(|it| [it.at, [it.at[0] + it.size[0], it.at[1] + it.size[1]]]);
        corners.reduce(|[low, high], [from, to]| {
            [
                [low[0].min(from[0]), low[1].min(from[1])],
                [high[0].max(to[0]), high[1].max(to[1])],
            ]
        })
    }
}

type SavedPlace<'a> = dyn Fn(&str, [f32; 2]) -> Option<[f32; 2]> + 'a;

/// Needs at the left, then each requirement after those that it follows from, then the
/// parts. Each box is as close to what leads to it as the ones above allow.
fn trace(view: &SystemView, place: &SavedPlace) -> Vec<PlacedBox> {
    let items: Vec<_> = view
        .items
        .iter()
        .filter(|it| match it.kind {
            ItemKind::Check | ItemKind::Port => false,
            // Others are in the structure and would only be in the way here.
            ItemKind::Interface => !view.targets(LinkKind::Satisfy, &it.key).is_empty(),
            _ => true,
        })
        .collect();
    let mut columns: HashMap<&str, usize> = items
        .iter()
        .map(|it| (it.key.as_ref(), usize::from(it.kind != ItemKind::Need)))
        .collect();
    // Each round moves the requirements by one step at most, so this ends also when they
    // follow from each other in a circle.
    for _ in 0..items.len() {
        let mut is_settled = true;
        for link in view.links.iter().filter(|it| it.kind == LinkKind::Derive) {
            let from = columns.get(link.from.as_ref()).copied().unwrap_or(0);
            if let Some(to) = columns.get_mut(link.to.as_ref())
                && *to <= from
                && from < items.len()
            {
                *to = from + 1;
                is_settled = false;
            }
        }
        if is_settled {
            break;
        }
    }
    let is_part = |it: &&&Item| it.kind.is_built();
    let requirements = items.iter().filter(|it| !is_part(it));
    let last = requirements
        .filter_map(|it| columns.get(it.key.as_ref()))
        .max();
    let part_column = last.map_or(0, |it| it + 1);
    for part in items.iter().filter(is_part) {
        columns.insert(part.key.as_ref(), part_column);
    }
    let mut boxes: Vec<PlacedBox> = Vec::new();
    for column in 0..=part_column {
        let here = items
            .iter()
            .filter(|it| columns.get(it.key.as_ref()) == Some(&column));
        let mut here: Vec<_> = here
            .map(|it| {
                let ends = view.links.iter().filter_map(|link| match () {
                    () if link.from == it.key => Some(&link.to),
                    () if link.to == it.key => Some(&link.from),
                    () => None,
                });
                let places: Vec<f32> = ends
                    .filter_map(|end| boxes.iter().find(|it| it.key == *end))
                    .map(|it| it.at[1])
                    .collect();
                let wanted =
                    (!places.is_empty()).then(|| places.iter().sum::<f32>() / places.len() as f32);
                (wanted, it)
            })
            .collect();
        here.sort_by(|(one, _), (other, _)| {
            one.unwrap_or(f32::MAX)
                .total_cmp(&other.unwrap_or(f32::MAX))
        });
        let x = column as f32 * (BOX[0] + COLUMN_GAP);
        let mut free = 0f32;
        for (wanted, item) in here {
            let at = [x, free.max(wanted.unwrap_or(free))];
            free = at[1] + BOX[1] + ROW_GAP;
            boxes.push(PlacedBox {
                key: item.key.clone(),
                at: place(&item.key, [0., 0.]).unwrap_or(at),
                size: BOX,
                is_open: false,
                hidden: 0,
                origin: [0., 0.],
            });
        }
    }
    boxes
}

/// The parts inside a part, in rows. Gives the size that they need.
fn inside(
    view: &SystemView,
    of: Option<&SharedString>,
    origin: [f32; 2],
    level: usize,
    place: &SavedPlace,
    boxes: &mut Vec<PlacedBox>,
) -> [f32; 2] {
    let children = |of: Option<&SharedString>| {
        let parts = view.items.iter().filter(|it| it.kind == ItemKind::Part);
        let of = of.cloned();
        parts.filter(move |it| it.parent == of)
    };
    let parts: Vec<_> = children(of).collect();
    let per_row = (parts.len() as f32).sqrt().ceil().max(1.) as usize;
    let (mut next, mut row_height) = ([0f32, 0f32], 0f32);
    let mut needed = [0f32, 0f32];
    for (index, part) in parts.iter().enumerate() {
        if index > 0 && index % per_row == 0 {
            next = [0., next[1] + row_height + ROW_GAP * 2.];
            row_height = 0.;
        }
        let mut at = place(&part.key, origin).unwrap_or(next);
        if level > 0 {
            // What is inside of a part stays inside.
            at = at.map(|it| it.max(0.));
        }
        let corner = [origin[0] + at[0], origin[1] + at[1]];
        let count = children(Some(&part.key)).count();
        let is_open = count > 0 && level + 1 < SHOWN_LEVELS;
        let position = boxes.len();
        boxes.push(PlacedBox {
            key: part.key.clone(),
            at: corner,
            size: BOX,
            is_open,
            hidden: if is_open { 0 } else { count },
            origin,
        });
        if is_open {
            let origin = [corner[0] + INSET, corner[1] + NAME_HEIGHT + INSET];
            let content = inside(view, Some(&part.key), origin, level + 1, place, boxes);
            if let Some(it) = boxes.get_mut(position) {
                it.size = [
                    BOX[0].max(content[0] + 2. * INSET),
                    BOX[1].max(content[1] + NAME_HEIGHT + 2. * INSET),
                ];
            }
        }
        let size = boxes.get(position).map_or(BOX, |it| it.size);
        needed = [
            needed[0].max(at[0] + size[0]),
            needed[1].max(at[1] + size[1]),
        ];
        next[0] += size[0] + COLUMN_GAP / 1.5;
        row_height = row_height.max(size[1]);
    }
    needed
}

type BoxesByKey<'a> = HashMap<&'a str, &'a PlacedBox>;

/// The box of a part or port. One that is not drawn is inside one that is.
fn box_around<'a>(boxes: &BoxesByKey<'a>, key: &str) -> Option<&'a PlacedBox> {
    let mut key = key;
    loop {
        if let Some(found) = boxes.get(key) {
            return Some(*found);
        }
        key = key.rsplit_once('.')?.0;
    }
}

/// The ports of all boxes, each at the side that faces what it is joined to.
fn ports(view: &SystemView, boxes: &[PlacedBox]) -> Vec<PlacedPort> {
    let by_key: BoxesByKey = boxes.iter().map(|it| (it.key.as_ref(), it)).collect();
    let mut placed = Vec::new();
    for owner in boxes {
        let mut sides: [Vec<(f32, &SharedString)>; 4] = Default::default();
        let ports = view.items.iter().filter(|it| it.kind == ItemKind::Port);
        for port in ports.filter(|it| it.parent.as_ref() == Some(&owner.key)) {
            let mut others = view.links.iter().filter_map(|it| match () {
                () if it.kind != LinkKind::Connect => None,
                () if it.from == port.key => box_around(&by_key, &it.to),
                () if it.to == port.key => box_around(&by_key, &it.from),
                () => None,
            });
            let other = others.find(|it| it.key != owner.key);
            let (side, along) = match other {
                Some(other) => {
                    let axis = facing(owner, other);
                    let is_after = other.middle()[axis] >= owner.middle()[axis];
                    (axis * 2 + usize::from(is_after), other.middle()[1 - axis])
                }
                // At the left, away from the handle that links the whole part.
                None => (0, f32::MAX),
            };
            if let Some(side) = sides.get_mut(side) {
                side.push((along, &port.key));
            }
        }
        for (side, mut ports) in sides.into_iter().enumerate() {
            ports.sort_by(|(one, _), (other, _)| one.total_cmp(other));
            let (axis, is_after) = (side / 2, side % 2 == 1);
            let count = ports.len() as f32 + 1.;
            for (index, (_, key)) in ports.into_iter().enumerate() {
                let mut at = owner.at;
                let mut out = [0., 0.];
                out[axis] = if is_after { 1. } else { -1. };
                at[axis] += if is_after { owner.size[axis] } else { 0. };
                at[1 - axis] += owner.size[1 - axis] * (index as f32 + 1.) / count;
                placed.push(PlacedPort {
                    key: key.clone(),
                    at,
                    out,
                });
            }
        }
    }
    placed
}

fn lines(
    view: &SystemView,
    kind: DiagramKind,
    boxes: &[PlacedBox],
    ports: &[PlacedPort],
) -> Vec<Line> {
    let by_key: BoxesByKey = boxes.iter().map(|it| (it.key.as_ref(), it)).collect();
    let port = |key: &str| ports.iter().find(|it| it.key == key);
    let links = view.links.iter().filter(|it| match kind {
        DiagramKind::Trace => matches!(it.kind, LinkKind::Derive | LinkKind::Satisfy),
        DiagramKind::Structure => it.kind == LinkKind::Connect,
    });
    let lines = links.filter_map(|link| {
        let (from, to) = (
            box_around(&by_key, &link.from)?,
            box_around(&by_key, &link.to)?,
        );
        let curve = (from.key != to.key).then(|| curve(from, to))?;
        let curve = joined(curve, port(&link.from), port(&link.to));
        Some(Line {
            kind: link.kind,
            from: link.from.clone(),
            to: link.to.clone(),
            interface: link.interface.clone(),
            curve,
        })
    });
    lines.collect()
}

/// Moves the ends of a line between two boxes to their ports.
fn joined(
    curve: [[f32; 2]; 4],
    from: Option<&PlacedPort>,
    to: Option<&PlacedPort>,
) -> [[f32; 2]; 4] {
    let [mut start, mut first, mut second, mut end] = curve;
    let bent = |port: &PlacedPort, other: [f32; 2]| {
        let distance = (other[0] - port.at[0]).hypot(other[1] - port.at[1]);
        let bend = (distance / 2.).max(20.);
        [
            port.at[0] + port.out[0] * bend,
            port.at[1] + port.out[1] * bend,
        ]
    };
    start = from.map_or(start, |it| it.at);
    end = to.map_or(end, |it| it.at);
    first = from.map_or(first, |it| bent(it, end));
    second = to.map_or(second, |it| bent(it, start));
    [start, first, second, end]
}

/// The axis along which two boxes are apart.
fn facing(from: &PlacedBox, to: &PlacedBox) -> usize {
    let gap = |axis: usize| {
        let one = to.at[axis] - (from.at[axis] + from.size[axis]);
        let other = from.at[axis] - (to.at[axis] + to.size[axis]);
        one.max(other)
    };
    usize::from(gap(1) > gap(0))
}

/// Between the sides of two boxes that face each other.
fn curve(from: &PlacedBox, to: &PlacedBox) -> [[f32; 2]; 4] {
    let (start, end) = (from.middle(), to.middle());
    let axis = facing(from, to);
    let sign = if end[axis] >= start[axis] { 1. } else { -1. };
    let (mut from_side, mut to_side) = (start, end);
    from_side[axis] += sign * from.size[axis] / 2.;
    to_side[axis] -= sign * to.size[axis] / 2.;
    let bend = ((to_side[axis] - from_side[axis]).abs() / 2.).max(20.);
    let (mut first, mut second) = (from_side, to_side);
    first[axis] += sign * bend;
    second[axis] -= sign * bend;
    [from_side, first, second, to_side]
}

/// What a line that a person draws from one box to another means.
pub(crate) fn meaning(
    from: &Item,
    to: &Item,
    words: Words,
) -> Result<(LinkKind, SharedString, SharedString), String> {
    use ItemKind::{Interface, Need, Part, Port, Requirement};
    let (one, other) = (from.key.clone(), to.key.clone());
    match (from.kind, to.kind) {
        (Need | Requirement, Requirement) => Ok((LinkKind::Derive, one, other)),
        (Requirement, Need) => Ok((LinkKind::Derive, other, one)),
        (Part | Interface, Requirement) => Ok((LinkKind::Satisfy, one, other)),
        (Requirement, Part | Interface) => Ok((LinkKind::Satisfy, other, one)),
        (Part, Part) | (Port, Port) => Ok((LinkKind::Connect, one, other)),
        (Port, Part) | (Part, Port) => Err("Drag from a port to another port to join them.".into()),
        (Need, Part | Interface) | (Part | Interface, Need) => Err(words.needs_requirement()),
        (Need, Need) => {
            Err("Needs do not follow from each other. Link them to requirements.".into())
        }
        _ => Err("These two cannot be linked.".into()),
    }
}

#[derive(Clone, Copy, Debug)]
struct Camera {
    /// Where the corner of the diagram is in the view.
    offset: [f32; 2],
    scale: f32,
}

impl Camera {
    fn fitting(extent: Option<[[f32; 2]; 2]>, view: Size<Pixels>) -> Self {
        let Some([low, high]) = extent else {
            return Self {
                offset: [MARGIN, MARGIN],
                scale: 1.,
            };
        };
        let view = [f32::from(view.width), f32::from(view.height)];
        let share = |it: usize| (view[it] - 2. * MARGIN) / (high[it] - low[it]).max(1.);
        let scale = share(0).min(share(1)).clamp(SMALLEST_SCALE, 1.);
        let offset = |it: usize| view[it] / 2. - (low[it] + high[it]) / 2. * scale;
        Self {
            offset: [offset(0), offset(1)],
            scale,
        }
    }

    fn zoom(&mut self, factor: f32, around: [f32; 2]) {
        let scale = (self.scale * factor).clamp(SMALLEST_SCALE, LARGEST_SCALE);
        let change = scale / self.scale;
        for (offset, around) in self.offset.iter_mut().zip(around) {
            *offset = around - (around - *offset) * change;
        }
        self.scale = scale;
    }

    fn shown(&self, at: [f32; 2]) -> Point<Pixels> {
        point(
            px(self.offset[0] + at[0] * self.scale),
            px(self.offset[1] + at[1] * self.scale),
        )
    }
}

#[derive(Debug)]
enum Drag {
    View(Point<Pixels>),
    Box {
        key: SharedString,
        /// Where in the box it is held.
        held: [f32; 2],
        pressed: Point<Pixels>,
        at: Option<[f32; 2]>,
    },
    Link {
        from: SharedString,
        to: [f32; 2],
    },
}

/// What belongs to the view of a diagram and not to the system.
#[derive(Default)]
pub(crate) struct DiagramState {
    camera: Option<Camera>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    drag: Option<Drag>,
    /// A box that was let go, until the engine has its new place.
    dropped: Option<(SharedString, [f32; 2])>,
}

impl DiagramState {
    pub fn fit(&mut self) {
        self.camera = None;
        self.drag = None;
        self.dropped = None;
    }

    pub fn settle(&mut self) {
        self.dropped = None;
    }
}

impl SystemsCanvas {
    fn arranged(&self, id: &DiagramId) -> Arranged {
        let Some(view) = &self.view else {
            return Arranged::default();
        };
        let moved = match &self.diagram.drag {
            Some(Drag::Box {
                key, at: Some(at), ..
            }) => Some((key.as_ref(), *at)),
            _ => {
                let dropped = self.diagram.dropped.as_ref();
                dropped.map(|(key, at)| (key.as_ref(), *at))
            }
        };
        Arranged::new(view, id, moved)
    }

    fn camera(&self, arranged: &Arranged) -> Camera {
        let size = self.diagram.bounds.get().size;
        self.diagram
            .camera
            .unwrap_or_else(|| Camera::fitting(arranged.extent(), size))
    }

    fn shown_diagram(&self) -> Option<DiagramId> {
        match &self.page {
            Page::Diagram(id) => Some(id.clone()),
            _ => None,
        }
    }

    /// A place in the diagram under a place in the window.
    fn place_at(&self, at: Point<Pixels>, camera: &Camera) -> [f32; 2] {
        let at = at - self.diagram.bounds.get().origin;
        [
            (f32::from(at.x) - camera.offset[0]) / camera.scale,
            (f32::from(at.y) - camera.offset[1]) / camera.scale,
        ]
    }

    /// Moves the view until a box is in it. Says whether the diagram has it.
    pub(crate) fn reveal_box(&mut self, id: &DiagramId, key: &str) -> bool {
        let arranged = self.arranged(id);
        let Some(shown) = arranged.get(key) else {
            return arranged.has(key);
        };
        let size = self.diagram.bounds.get().size;
        if let Some(camera) = &mut self.diagram.camera {
            let low = camera.shown(shown.at);
            let high = camera.shown([shown.at[0] + shown.size[0], shown.at[1] + shown.size[1]]);
            let is_visible =
                low.x >= px(0.) && low.y >= px(0.) && high.x <= size.width && high.y <= size.height;
            if !is_visible {
                let middle = shown.middle();
                camera.offset = [
                    f32::from(size.width) / 2. - middle[0] * camera.scale,
                    f32::from(size.height) / 2. - middle[1] * camera.scale,
                ];
            }
        }
        true
    }

    fn change_camera(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Camera)) {
        let Some(id) = self.shown_diagram() else {
            return;
        };
        let mut camera = self.camera(&self.arranged(&id));
        change(&mut camera);
        self.diagram.camera = Some(camera);
        cx.stop_propagation();
        cx.notify();
    }

    fn handle_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(WHEEL_LINE);
        let is_wheel = matches!(event.delta, ScrollDelta::Lines(_));
        let around = event.position - self.diagram.bounds.get().origin;
        // As on the board, a trackpad pans and a wheel zooms.
        let is_zoom = is_wheel || event.modifiers.platform || event.modifiers.control;
        self.change_camera(cx, |camera| {
            if is_zoom {
                let factor = (f32::from(delta.y) / SCROLL_PER_ZOOM).exp();
                camera.zoom(factor, [around.x.into(), around.y.into()]);
            } else {
                camera.offset[0] += f32::from(delta.x);
                camera.offset[1] += f32::from(delta.y);
            }
        });
    }

    fn handle_pinch(&mut self, event: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        let around = event.position - self.diagram.bounds.get().origin;
        self.change_camera(cx, |camera| {
            camera.zoom(1. + event.delta, [around.x.into(), around.y.into()])
        });
    }

    fn handle_press(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.shown_diagram() else {
            return;
        };
        window.focus(&self.focus_handle, cx);
        self.commit(cx);
        cx.stop_propagation();
        let arranged = self.arranged(&id);
        let camera = self.camera(&arranged);
        // From now on the view stays, also when the diagram gets larger.
        self.diagram.camera = Some(camera);
        if event.button == MouseButton::Middle {
            self.diagram.drag = Some(Drag::View(event.position));
            return;
        }
        let at = self.place_at(event.position, &camera);
        if let Some(port) = arranged.port_at(at, REACH / camera.scale) {
            let key = port.key.clone();
            self.select(Some(key.clone()), cx);
            if event.click_count == 2 {
                self.edit_box(&key, window, cx);
            } else {
                self.diagram.drag = Some(Drag::Link { from: key, to: at });
            }
            return cx.notify();
        }
        let pressed = arranged.at(at);
        // A box that holds others is behind the lines between them.
        if pressed.is_none_or(|it| it.is_open)
            && let Some(line) = arranged.line_at(at, REACH / camera.scale)
            && line.interface.is_some()
        {
            self.select(line.interface.clone(), cx);
            return;
        }
        self.select(pressed.map(|it| it.key.clone()), cx);
        self.diagram.drag = Some(match pressed {
            Some(pressed) => Drag::Box {
                key: pressed.key.clone(),
                held: [at[0] - pressed.at[0], at[1] - pressed.at[1]],
                pressed: event.position,
                at: None,
            },
            None => Drag::View(event.position),
        });
        if event.click_count == 2
            && let Some(pressed) = pressed
        {
            self.diagram.drag = None;
            self.edit_box(&pressed.key.clone(), window, cx);
        }
        cx.notify();
    }

    fn edit_box(&mut self, key: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.view.as_ref().and_then(|it| it.item(key)).cloned() else {
            return;
        };
        let (field, text) = match item.kind {
            it if it.is_named() => (Field::Title, item.title.unwrap_or_default()),
            _ => (Field::Statement, item.statement),
        };
        let target = Target::Field {
            key: item.key,
            field,
            place: Place::Diagram,
        };
        self.edit(target, &text, window, cx);
    }

    fn start_link(&mut self, from: SharedString, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(id) = self.shown_diagram() else {
            return;
        };
        self.commit(cx);
        let camera = self.camera(&self.arranged(&id));
        self.diagram.camera = Some(camera);
        let to = self.place_at(event.position, &camera);
        self.diagram.drag = Some(Drag::Link { from, to });
        cx.stop_propagation();
        cx.notify();
    }

    fn handle_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let (Some(camera), Some(mut drag)) = (self.diagram.camera, self.diagram.drag.take()) else {
            return;
        };
        if event.pressed_button.is_none() {
            // The button was let go outside of the window.
            return cx.notify();
        }
        let place = self.place_at(event.position, &camera);
        match &mut drag {
            Drag::View(last) => {
                let delta = event.position - *last;
                *last = event.position;
                if let Some(camera) = &mut self.diagram.camera {
                    camera.offset[0] += f32::from(delta.x);
                    camera.offset[1] += f32::from(delta.y);
                }
            }
            Drag::Box {
                held, pressed, at, ..
            } => {
                let delta = event.position - *pressed;
                let is_moved = f32::from(delta.x).hypot(f32::from(delta.y)) > STILL;
                if is_moved || at.is_some() {
                    *at = Some([place[0] - held[0], place[1] - held[1]]);
                }
            }
            Drag::Link { to, .. } => *to = place,
        }
        self.diagram.drag = Some(drag);
        cx.notify();
    }

    fn handle_release(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.shown_diagram() else {
            return;
        };
        let arranged = self.arranged(&id);
        match self.diagram.drag.take() {
            Some(Drag::Box {
                key, at: Some(at), ..
            }) => self.drop_box(&id, &arranged, key, at, cx),
            Some(Drag::Link { from, to }) => {
                let reach = self.diagram.camera.map_or(REACH, |it| REACH / it.scale);
                let port = arranged.port_at(to, reach).map(|it| it.key.clone());
                let target = port.or_else(|| arranged.at(to).map(|it| it.key.clone()));
                if let Some(to) = target.filter(|it| *it != from) {
                    self.link_boxes(&from, &to, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn drop_box(
        &mut self,
        id: &DiagramId,
        arranged: &Arranged,
        key: SharedString,
        at: [f32; 2],
        cx: &mut Context<Self>,
    ) {
        let origin = arranged.get(&key).map_or([0., 0.], |it| it.origin);
        let arguments = json!({
            "kind": id.kind,
            "of": id.of,
            "key": key,
            "to": [at[0] - origin[0], at[1] - origin[1]],
        });
        self.diagram.dropped = Some((key, at));
        let moved = self.change("move_box", arguments, cx);
        cx.spawn(async move |this, cx| {
            if moved.await.is_none() {
                this.update(cx, |this, cx| {
                    this.diagram.dropped = None;
                    cx.notify();
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(crate) fn link_boxes(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let ends = self
            .view
            .as_ref()
            .and_then(|it| it.item(from).zip(it.item(to)));
        let Some((from, to)) = ends else {
            return;
        };
        let words = Words::now(cx);
        let are_ports = from.kind == ItemKind::Port && to.kind == ItemKind::Port;
        // A port is only pressed to select it, or to join it to another one.
        let is_own = (from.kind == ItemKind::Port && from.parent.as_ref() == Some(&to.key))
            || (to.kind == ItemKind::Port && to.parent.as_ref() == Some(&from.key));
        if is_own {
            return;
        }
        match meaning(from, to, words) {
            Ok((_, from, to)) if are_ports => {
                let added = self.change("add_interface", json!({ "from": from, "to": to }), cx);
                cx.spawn(async move |this, cx| {
                    let Some(reply) = added.await else {
                        return Ok(());
                    };
                    let key = reply["key"].as_str().unwrap_or_default().to_owned();
                    this.update(cx, |this, cx| this.reveal(key.into(), cx))
                })
                .detach_and_log_err(cx);
            }
            Ok((LinkKind::Connect, ..)) if self.page == Page::Diagram(DiagramId::TRACE) => {
                let design = self.design.clone();
                let reason = words.connect_elsewhere();
                design.update(cx, |design, cx| design.show_notice(reason, cx));
            }
            Ok((kind, from, to)) => {
                let arguments = json!({ "kind": kind, "from": from, "to": to });
                self.change("link", arguments, cx).detach();
            }
            Err(reason) => {
                let design = self.design.clone();
                design.update(cx, |design, cx| design.show_notice(reason, cx));
            }
        }
    }

    fn handle_right_press(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.shown_diagram() else {
            return;
        };
        let arranged = self.arranged(&id);
        let camera = self.camera(&arranged);
        let at = self.place_at(event.position, &camera);
        if let Some(port) = arranged.port_at(at, REACH / camera.scale) {
            let key = port.key.clone();
            self.select(Some(key.clone()), cx);
            let groups = vec![
                vec![self.edit_choice(&key, cx)],
                self.item_choices(&key, cx),
            ];
            return self.open_menu(groups, event.position, window, cx);
        }
        let line = arranged.line_at(at, REACH / camera.scale);
        // A box that holds others is behind the lines between them.
        let pressed = arranged.at(at).filter(|it| line.is_none() || !it.is_open);
        let groups = if let Some(pressed) = pressed {
            self.select(Some(pressed.key.clone()), cx);
            self.box_choices(pressed, cx)
        } else if let Some(interface) = line.and_then(|it| it.interface.clone()) {
            self.select(Some(interface.clone()), cx);
            vec![self.item_choices(&interface, cx)]
        } else if let Some(line) = line {
            let arguments = json!({ "kind": line.kind, "from": line.from, "to": line.to });
            let label = format!("Remove the Link from {} to {}", line.from, line.to);
            vec![vec![Self::change_choice(label, "unlink", arguments, cx)]]
        } else {
            let arrange = json!({ "kind": id.kind, "of": id.of });
            let has_moved = self.view.as_ref().is_some_and(|it| {
                let mut saved = it.diagrams.iter();
                saved.any(|it| it.kind == id.kind && it.of == id.of)
            });
            let reason = (!has_moved).then_some("No box has been moved.");
            let arrange = Self::change_choice("Arrange Again", "arrange", arrange, cx);
            vec![self.add_choices(&id, cx), vec![arrange.unavailable(reason)]]
        };
        self.open_menu(groups, event.position, window, cx);
    }

    fn edit_choice(&self, key: &SharedString, cx: &Context<Self>) -> MenuChoice {
        let edited = key.clone();
        Self::choice("Edit", cx, move |this, window, cx| {
            this.edit_box(&edited, window, cx)
        })
    }

    fn box_choices(&self, pressed: &PlacedBox, cx: &Context<Self>) -> Vec<Vec<MenuChoice>> {
        let key = pressed.key.clone();
        let item = self.view.as_ref().and_then(|it| it.item(&key));
        let mut own = vec![self.edit_choice(&key, cx)];
        if item.is_some_and(|it| it.kind == ItemKind::Part) {
            let (opened, parent, owner) = (key.clone(), key.clone(), key.clone());
            let part = Words::now(cx).kind(ItemKind::Part);
            own.push(Self::choice(
                "Show What Is Inside",
                cx,
                move |this, _, cx| {
                    this.show_page(
                        Page::Diagram(DiagramId::structure(Some(opened.clone()))),
                        cx,
                    )
                },
            ));
            own.push(Self::choice(
                format!("Add {part} Inside"),
                cx,
                move |this, _, cx| this.add_box(ItemKind::Part, Some(parent.clone()), cx),
            ));
            if matches!(&self.page, Page::Diagram(it) if it.kind == DiagramKind::Structure) {
                own.push(Self::choice("Add Port", cx, move |this, _, cx| {
                    this.add_box(ItemKind::Port, Some(owner.clone()), cx)
                }));
            }
        }
        vec![own, self.item_choices(&key, cx)]
    }

    fn add_choices(&self, id: &DiagramId, cx: &Context<Self>) -> Vec<MenuChoice> {
        let kinds: &[ItemKind] = match id.kind {
            DiagramKind::Trace => &[ItemKind::Need, ItemKind::Requirement, ItemKind::Part],
            DiagramKind::Structure => &[ItemKind::Part],
        };
        let of = id.of.clone();
        let words = Words::now(cx);
        let choice = |kind: &ItemKind| {
            let (kind, of) = (*kind, of.clone());
            Self::choice(
                format!("Add {}", words.kind(kind)),
                cx,
                move |this, _, cx| this.add_box(kind, of.clone(), cx),
            )
        };
        kinds.iter().map(choice).collect()
    }

    pub(crate) fn add_box(
        &mut self,
        kind: ItemKind,
        parent: Option<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let text = match kind {
            ItemKind::Part => self.free_name("part", parent.as_deref()),
            ItemKind::Port => self.free_name("port", parent.as_deref()),
            ItemKind::Need => "New need".into(),
            _ => "New requirement".into(),
        };
        let mut arguments = json!({ "kind": kind });
        let field = match kind.is_named() {
            true => Field::Title,
            false => Field::Statement,
        };
        let name = if field == Field::Title {
            "title"
        } else {
            "statement"
        };
        arguments[name] = Value::from(text.clone());
        if let Some(parent) = parent {
            arguments["parent"] = parent.as_ref().into();
        }
        self.add_and_edit(arguments, field, text, cx);
    }

    fn free_name(&self, word: &str, parent: Option<&str>) -> String {
        let is_free = |name: &str| {
            let key = match parent {
                Some(parent) => format!("{parent}.{name}"),
                None => name.to_owned(),
            };
            self.view.as_ref().is_none_or(|it| it.item(&key).is_none())
        };
        // The word alone means something else in SysML.
        let mut names = (1..).map(|it| format!("{word}{it}"));
        names.find(|it| is_free(it)).unwrap_or_default()
    }

    /// The parts from the whole system to the one that is shown.
    fn render_path(&self, id: &DiagramId, cx: &mut Context<Self>) -> AnyElement {
        let mut path = vec![(SharedString::from("System"), None)];
        let of = id.of.as_ref().map_or("", |it| it.as_ref());
        for (end, _) in of
            .match_indices('.')
            .chain((!of.is_empty()).then_some((of.len(), "")))
        {
            let key = of.get(..end).unwrap_or_default();
            let name = key.rsplit_once('.').map_or(key, |(_, name)| name);
            path.push((
                name.to_owned().into(),
                Some(SharedString::from(key.to_owned())),
            ));
        }
        let last = path.len() - 1;
        let steps = path.into_iter().enumerate().map(|(index, (name, of))| {
            let step = Button::new(("path", index), name)
                .label_size(LabelSize::Small)
                .disabled(index == last)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.show_page(Page::Diagram(DiagramId::structure(of.clone())), cx)
                }));
            h_flex()
                .when(index > 0, |it| {
                    it.child(Label::new("›").color(Color::Muted).size(LabelSize::Small))
                })
                .child(
                    div()
                        .debug_selector(move || format!("path-{index}"))
                        .child(step),
                )
        });
        h_flex().children(steps).into_any_element()
    }

    pub(crate) fn render_diagram(&mut self, id: &DiagramId, cx: &mut Context<Self>) -> AnyElement {
        let words = Words::now(cx);
        let arranged = self.arranged(id);
        let camera = self.camera(&arranged);
        let kinds: &[ItemKind] = match id.kind {
            DiagramKind::Trace => &[ItemKind::Need, ItemKind::Requirement, ItemKind::Part],
            DiagramKind::Structure => &[ItemKind::Part],
        };
        let adds = kinds.iter().map(|kind| {
            let (kind, of) = (*kind, id.of.clone());
            let selector = format!("draw-{}", kind.name());
            let button = Button::new(SharedString::from(selector.clone()), words.kind(kind))
                .style(ButtonStyle::Outlined)
                .label_size(LabelSize::Small)
                .start_icon(Icon::new(IconName::Plus).size(IconSize::XSmall))
                .on_click(cx.listener(move |this, _, _, cx| this.add_box(kind, of.clone(), cx)));
            div().debug_selector(move || selector).child(button)
        });
        let adds: Vec<_> = adds.collect();
        let fit = IconButton::new("fit-diagram", IconName::Maximize)
            .icon_size(IconSize::Small)
            .tooltip(Tooltip::text("Show Everything"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.diagram.fit();
                cx.notify();
            }));
        let path = (id.kind == DiagramKind::Structure).then(|| self.render_path(id, cx));
        let bar = h_flex()
            .flex_none()
            .w_full()
            .p_2()
            .gap_2()
            .children(adds)
            .children(path)
            .child(div().flex_1())
            .child(render_legend(id.kind, words, cx))
            .child(
                div()
                    .id("about-diagram")
                    .tooltip(Tooltip::text(words.about_diagram(id.kind)))
                    .child(
                        Icon::new(IconName::Info)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    ),
            )
            .child(fit);
        let drawn = match &self.diagram.drag {
            Some(Drag::Link { from, to }) if arranged.port(from).is_some() => {
                let port = arranged.port(from);
                port.map(|it| joined([it.at, it.at, *to, *to], Some(it), None))
            }
            Some(Drag::Link { from, to }) => arranged.get(from).map(|it| {
                let end = PlacedBox {
                    key: SharedString::default(),
                    at: *to,
                    size: [0., 0.],
                    is_open: false,
                    hidden: 0,
                    origin: [0., 0.],
                };
                curve(it, &end)
            }),
            _ => None,
        };
        let is_empty = arranged.boxes.is_empty();
        let bounds = self.diagram.bounds.clone();
        let this = cx.entity().downgrade();
        let measured = canvas(
            move |now, _, cx| {
                if bounds.replace(now) != now {
                    // The view is fitted to its size, which is only known from here on.
                    cx.defer(move |cx| {
                        if let Err(error) = this.update(cx, |_, cx| cx.notify()) {
                            log::debug!("the diagram closed before it was measured: {error}");
                        }
                    });
                }
            },
            |_, _, _, _| {},
        );
        let mut area = div()
            .id("diagram")
            .debug_selector(|| "diagram".into())
            .relative()
            .flex_1()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Right, cx.listener(Self::handle_right_press))
            .on_mouse_move(cx.listener(Self::handle_move))
            .on_scroll(cx.listener(Self::handle_scroll))
            .on_pinch(cx.listener(Self::handle_pinch));
        for button in [MouseButton::Left, MouseButton::Middle] {
            area = area
                .on_mouse_down(button, cx.listener(Self::handle_press))
                .on_mouse_up(button, cx.listener(Self::handle_release))
                .on_mouse_up_out(button, cx.listener(Self::handle_release));
        }
        let hint = is_empty.then(|| {
            let hint = words.empty_diagram(id.kind);
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(Label::new(hint).color(Color::Muted))
        });
        let area = area
            .child(measured.absolute().size_full())
            .children(self.render_boxes(&arranged, camera, true, true, cx))
            .child(self.render_lines(&arranged, camera, drawn, cx))
            .children(self.render_boxes(&arranged, camera, false, true, cx))
            .children(self.render_ports(&arranged, camera, true, cx))
            .children(hint);
        v_flex()
            .size_full()
            .child(bar)
            .child(area)
            .into_any_element()
    }

    /// A diagram in a document: to look at, and to open with a click.
    pub(crate) fn render_diagram_block(
        &self,
        index: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const WIDTH: f32 = 660.;
        const TALLEST: f32 = 420.;
        let id = DiagramId::read(text);
        let Some(view) = self.view.clone() else {
            return div().into_any_element();
        };
        let arranged = Arranged::new(&view, &id, None);
        let title = Label::new(id.title(Words::now(cx)))
            .size(LabelSize::Small)
            .color(Color::Muted);
        let content = match arranged.extent() {
            Some([low, high]) => {
                let height = |scale: f32| (high[1] - low[1]) * scale + 2. * MARGIN;
                let scale = ((WIDTH - 2. * MARGIN) / (high[0] - low[0]).max(1.)).min(1.);
                let height = height(scale).min(TALLEST);
                let camera = Camera::fitting(arranged.extent(), size(px(WIDTH), px(height)));
                div()
                    .relative()
                    .w_full()
                    .h(px(height))
                    .overflow_hidden()
                    .children(self.render_boxes(&arranged, camera, true, false, cx))
                    .child(self.render_lines(&arranged, camera, None, cx))
                    .children(self.render_boxes(&arranged, camera, false, false, cx))
                    .children(self.render_ports(&arranged, camera, false, cx))
            }
            None => div().p_4().child(
                Label::new("Nothing to show yet. Click to open the diagram.").color(Color::Muted),
            ),
        };
        v_flex()
            .id(("diagram-block", index))
            .debug_selector(move || format!("diagram-block-{index}"))
            .w_full()
            .p_2()
            .rounded_sm()
            .border_1()
            .border_color(cx.theme().colors().border)
            .cursor_pointer()
            .tooltip(Tooltip::text("Open This Diagram"))
            .on_click(
                cx.listener(move |this, _, _, cx| this.show_page(Page::Diagram(id.clone()), cx)),
            )
            .child(title)
            .child(content)
            .into_any_element()
    }

    fn render_lines(
        &self,
        arranged: &Arranged,
        camera: Camera,
        drawn: Option<[[f32; 2]; 4]>,
        cx: &App,
    ) -> AnyElement {
        let selected = self.selected.clone();
        let accent = cx.theme().colors().border_focused;
        let words = Words::now(cx);
        let mut curves: Vec<_> = arranged
            .lines
            .iter()
            .map(|it| {
                let is_selected = selected.as_ref().is_some_and(|key| {
                    it.from == *key || it.to == *key || it.interface.as_ref() == Some(key)
                });
                let width = if is_selected { 2.5 } else { 1.5 };
                // Connections have no direction.
                let has_arrow = it.kind != LinkKind::Connect;
                let style = words.line(it.kind);
                (it.curve, line_color(it.kind, cx), width, has_arrow, style)
            })
            .collect();
        let plain = LineStyle {
            is_dashed: false,
            points_back: false,
        };
        curves.extend(drawn.map(|it| (it, accent, 2., true, plain)));
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                for (curve, color, width, has_arrow, style) in curves {
                    let [from, first, second, to] =
                        curve.map(|it| bounds.origin + camera.shown(it));
                    let mut line = PathBuilder::stroke(px(width));
                    if style.is_dashed {
                        line = line.dash_array(&[px(6.), px(4.)]);
                    }
                    line.move_to(from);
                    line.cubic_bezier_to(to, first, second);
                    if let Ok(line) = line.build() {
                        window.paint_path(line, color);
                    }
                    if has_arrow {
                        let (before, tip) = match style.points_back {
                            true => (first, from),
                            false => (second, to),
                        };
                        paint_arrow(before, tip, camera.scale, color, window);
                    }
                }
            },
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    fn render_ports(
        &self,
        arranged: &Arranged,
        camera: Camera,
        is_active: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        /// Room for the name of a port.
        const NAME: [f32; 2] = [90., 15.];
        let scaled = |it: f32| px(it * camera.scale);
        let mut shown = Vec::new();
        for port in &arranged.ports {
            let key = port.key.clone();
            let item = self.view.as_ref().and_then(|it| it.item(&key));
            let Some(item) = item else {
                continue;
            };
            let is_edited = is_active && self.is_editing_field(&key, Field::Title, Place::Diagram);
            let is_selected = is_active && self.selected.as_ref() == Some(&key);
            let colors = cx.theme().colors();
            let color = match is_selected {
                true => colors.border_focused,
                false => colors.text_accent,
            };
            let (background, muted) = (colors.editor_background, colors.text_muted);
            let corner = camera.shown(port.at.map(|it| it - PORT / 2.));
            let selector = format!("port-{key}");
            shown.push(
                div()
                    .when(is_active, |it| it.debug_selector(move || selector))
                    .absolute()
                    .left(corner.x)
                    .top(corner.y)
                    .size(scaled(PORT))
                    .border_1()
                    .border_color(color)
                    .bg(if is_selected { color } else { background })
                    .into_any_element(),
            );
            // Above its line, which leaves from the middle.
            let left = match port.out[0] < 0. {
                true => port.at[0] - PORT - NAME[0],
                false => port.at[0] + PORT,
            };
            let top = match port.out[1] < 0. {
                true => port.at[1] - PORT - NAME[1],
                false => port.at[1] + port.out[1] * PORT - port.out[0].abs() * (NAME[1] + 1.),
            };
            let corner = camera.shown([left, top]);
            let name = div().absolute().left(corner.x).top(corner.y);
            shown.push(if is_edited {
                name.w(px(160.))
                    .bg(background)
                    .child(self.render_editor(cx))
                    .into_any_element()
            } else {
                name.w(scaled(NAME[0]))
                    .text_size(scaled(11.))
                    .line_height(scaled(NAME[1]))
                    .text_color(muted)
                    .truncate()
                    .when(port.out[0] < 0., |it| it.text_right())
                    .child(item.title.clone().unwrap_or(key))
                    .into_any_element()
            });
        }
        shown
    }

    /// The open boxes lie behind the lines, and the others before them.
    fn render_boxes(
        &self,
        arranged: &Arranged,
        camera: Camera,
        is_open: bool,

        is_active: bool,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(view) = self.view.clone() else {
            return Vec::new();
        };
        let visible = self.diagram.bounds.get().size;
        let mut boxes = Vec::new();
        for placed in arranged.boxes.iter().filter(|it| it.is_open == is_open) {
            let Some(item) = view.item(&placed.key) else {
                continue;
            };
            let corner = camera.shown(placed.at);
            let extent = placed.size.map(|it| px(it * camera.scale));
            let is_visible = corner.x + extent[0] > px(0.)
                && corner.y + extent[1] > px(0.)
                && corner.x < visible.width
                && corner.y < visible.height;
            if is_active && !is_visible {
                continue;
            }
            // Ports can be where the handle would be.
            let has_ports = arranged.ports.iter().any(|it| {
                it.out[0] > 0. && it.key.rsplit_once('.').map(|(it, _)| it) == Some(&placed.key)
            });
            boxes.push(self.render_box(
                placed,
                has_ports,
                item,
                &view,
                camera,
                arranged.is_flat,
                is_active,
                cx,
            ));
        }
        boxes
    }

    fn render_box(
        &self,
        placed: &PlacedBox,
        has_ports: bool,
        item: &Item,
        view: &SystemView,
        camera: Camera,
        is_flat: bool,
        is_active: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let words = Words::now(cx);
        let scale = camera.scale;
        let scaled = |it: f32| px(it * scale);
        let key = placed.key.clone();
        let is_part = item.kind.is_named();
        let field = if is_part {
            Field::Title
        } else {
            Field::Statement
        };
        let is_edited = is_active && self.is_editing_field(&key, field, Place::Diagram);
        let colors = cx.theme().colors();
        let is_selected = is_active && self.selected.as_ref() == Some(&key);
        let border = match is_selected {
            true => colors.border_focused,
            false => colors.border,
        };
        let background = match placed.is_open {
            true => colors.editor_background,
            false => colors.elevated_surface_background,
        };
        let (muted, plain, accent) = (colors.text_muted, colors.text, colors.text_accent);
        let status = view.status(item);
        let name = match is_part {
            true => item.title.clone().unwrap_or_else(|| key.clone()),
            false => key.clone(),
        };
        let corner = camera.shown(placed.at);
        let group = SharedString::from(format!("box-{key}"));
        let details = match placed.hidden {
            0 => match item.parent.as_ref().filter(|_| is_flat) {
                Some(parent) => format!("Inside {parent}").into(),
                None => item.statement.clone(),
            },
            count => words.inside(count).into(),
        };
        let content = if is_edited {
            // The editor does not get smaller with the diagram.
            div()
                .w(scaled(placed.size[0] - 16.).max(px(200.)))
                .bg(cx.theme().colors().editor_background)
                .child(self.render_editor(cx))
                .into_any_element()
        } else {
            v_flex()
                .size_full()
                .overflow_hidden()
                .child(
                    h_flex()
                        .gap(scaled(6.))
                        .children(
                            words
                                .keyword(item.kind)
                                .map(|it| div().text_size(scaled(11.)).text_color(muted).child(it)),
                        )
                        .child(
                            div()
                                .text_size(scaled(if is_part { 14. } else { 12. }))
                                .text_color(if is_part { plain } else { accent })
                                .when(is_part, |it| it.font_weight(FontWeight::SEMIBOLD))
                                .child(name),
                        )
                        .when(!is_part && status != Status::Linked, |it| {
                            it.child(
                                div()
                                    .text_size(scaled(11.))
                                    .text_color(status_color(status).color(cx))
                                    .child(words.status(status)),
                            )
                        }),
                )
                .when(!placed.is_open, |it| {
                    it.child(
                        div()
                            .text_size(scaled(13.))
                            .line_height(scaled(18.))
                            .text_color(if is_part { muted } else { plain })
                            .line_clamp(2)
                            .child(details),
                    )
                })
                .into_any_element()
        };
        let selector = format!("box-{key}");
        let mut shown = div()
            .id(SharedString::from(selector.clone()))
            .when(is_active, |it| it.debug_selector(move || selector))
            .group(group.clone())
            .absolute()
            .left(corner.x)
            .top(corner.y)
            .w(scaled(placed.size[0]))
            .h(scaled(placed.size[1]))
            .p(scaled(8.))
            .rounded(scaled(words.corner()))
            .border_1()
            .border_color(border)
            .bg(background)
            .child(content);
        if is_active && !is_edited {
            let handle_selector = format!("link-{key}");
            shown = shown.cursor_grab().child(
                div()
                    .id("link")
                    .debug_selector(move || handle_selector)
                    .absolute()
                    .right(px(-7.))
                    .top(match has_ports {
                        true => px(-7.),
                        false => scaled(placed.size[1] / 2.) - px(7.),
                    })
                    .size(px(14.))
                    .rounded_full()
                    .border_2()
                    .border_color(border)
                    .bg(accent)
                    .cursor_crosshair()
                    .visible_on_hover(group)
                    .tooltip(Tooltip::text("Drag to Link"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event, _, cx| {
                            this.start_link(key.clone(), event, cx)
                        }),
                    ),
            );
        }
        shown.into_any_element()
    }
}

fn line_color(kind: LinkKind, cx: &App) -> Hsla {
    let theme = cx.theme();
    match kind {
        LinkKind::Derive => theme.colors().text_muted,
        LinkKind::Satisfy => theme.status().success,
        LinkKind::Connect => theme.colors().text_accent,
        LinkKind::Verify => theme.status().info,
    }
}

fn render_legend(kind: DiagramKind, words: Words, cx: &App) -> AnyElement {
    let kinds: &[LinkKind] = match kind {
        DiagramKind::Trace => &[LinkKind::Derive, LinkKind::Satisfy],
        DiagramKind::Structure => &[LinkKind::Connect],
    };
    let entries = kinds.iter().enumerate().map(|(index, kind)| {
        h_flex()
            .id(("legend", index))
            .gap_1()
            .tooltip(Tooltip::text(words.about_link(*kind)))
            .child(div().w_4().h(px(2.)).bg(line_color(*kind, cx)))
            .child(
                Label::new(words.legend(*kind))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
    });
    h_flex().gap_3().children(entries).into_any_element()
}

fn paint_arrow(
    before: Point<Pixels>,
    tip: Point<Pixels>,
    scale: f32,
    color: Hsla,
    window: &mut Window,
) {
    let along = [f32::from(tip.x - before.x), f32::from(tip.y - before.y)];
    let length = along[0].hypot(along[1]);
    if length <= 0. {
        return;
    }
    let along = along.map(|it| it / length * 9. * scale.clamp(0.5, 1.5));
    let base = point(tip.x - px(along[0]), tip.y - px(along[1]));
    let side = point(px(-along[1] / 2.), px(along[0] / 2.));
    let mut arrow = PathBuilder::fill();
    arrow.move_to(tip);
    arrow.line_to(base + side);
    arrow.line_to(base - side);
    arrow.close();
    if let Ok(arrow) = arrow.build() {
        window.paint_path(arrow, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(items: Value, links: Value, diagrams: Value) -> SystemView {
        let items = items.as_array().unwrap().iter().map(|it| {
            let mut item = json!({ "stage": null, "title": null, "statement": "", "method": null });
            let fields = it.as_object().unwrap().clone();
            item.as_object_mut().unwrap().extend(fields);
            item
        });
        let view = json!({
            "items": items.collect::<Vec<_>>(), "links": links, "documents": [],
            "conflicts": [], "proposals": [], "diagrams": diagrams, "errors": [],
            "evidence": { "designs": [], "results": [], "validations": [] },
        });
        serde_json::from_value(view).unwrap()
    }

    fn nested(diagrams: Value) -> SystemView {
        view(
            json!([
                { "key": "case", "kind": "part" },
                { "key": "case.lid", "kind": "part", "parent": "case" },
                { "key": "case.lid.screw", "kind": "part", "parent": "case.lid" },
                { "key": "case.base", "kind": "part", "parent": "case" },
                { "key": "board", "kind": "part" },
            ]),
            json!([{ "kind": "connect", "from": "board", "to": "case.lid.screw" }]),
            diagrams,
        )
    }

    fn is_inside(inner: &PlacedBox, outer: &PlacedBox) -> bool {
        (0..2).all(|it| {
            inner.at[it] >= outer.at[it]
                && inner.at[it] + inner.size[it] <= outer.at[it] + outer.size[it]
        })
    }

    fn overlaps(one: &PlacedBox, other: &PlacedBox) -> bool {
        (0..2).all(|it| {
            one.at[it] < other.at[it] + other.size[it] && other.at[it] < one.at[it] + one.size[it]
        })
    }

    #[test]
    fn test_a_trace_goes_from_needs_to_parts() {
        let view = view(
            json!([
                { "key": "bracket", "kind": "part" },
                { "key": "R-2", "kind": "requirement" },
                { "key": "R-1", "kind": "requirement" },
                { "key": "N-1", "kind": "need" },
                { "key": "R-1-check", "kind": "check" },
            ]),
            json!([
                { "kind": "derive", "from": "N-1", "to": "R-1" },
                { "kind": "derive", "from": "R-1", "to": "R-2" },
                { "kind": "satisfy", "from": "bracket", "to": "R-2" },
                { "kind": "verify", "from": "R-1-check", "to": "R-1" },
            ]),
            json!([]),
        );
        let arranged = Arranged::new(&view, &DiagramId::TRACE, None);
        let x = |key: &str| arranged.get(key).unwrap().at[0];
        assert!(x("N-1") < x("R-1") && x("R-1") < x("R-2") && x("R-2") < x("bracket"));
        assert_eq!(arranged.boxes.len(), 4);
        assert_eq!(arranged.lines.len(), 3);
    }

    #[test]
    fn test_requirements_in_a_circle_are_still_arranged() {
        let view = view(
            json!([
                { "key": "R-1", "kind": "requirement" },
                { "key": "R-2", "kind": "requirement" },
            ]),
            json!([
                { "kind": "derive", "from": "R-1", "to": "R-2" },
                { "kind": "derive", "from": "R-2", "to": "R-1" },
            ]),
            json!([]),
        );
        let arranged = Arranged::new(&view, &DiagramId::TRACE, None);
        assert_eq!(arranged.boxes.len(), 2);
        assert!(!overlaps(&arranged.boxes[0], &arranged.boxes[1]));
    }

    #[test]
    fn test_parts_are_drawn_inside_their_part() {
        let view = nested(json!([]));
        let arranged = Arranged::new(&view, &DiagramId::structure(None), None);
        let get = |key: &str| arranged.get(key).unwrap();
        assert!(
            is_inside(get("case.lid"), get("case")) && is_inside(get("case.base"), get("case"))
        );
        assert!(!overlaps(get("case.lid"), get("case.base")));
        assert!(!overlaps(get("case"), get("board")));
        // What is further inside is counted, and its lines end at the part around it.
        assert_eq!(arranged.get("case.lid.screw"), None);
        assert_eq!(get("case.lid").hidden, 1);
        let [line] = arranged.lines.as_slice() else {
            panic!("{:?}", arranged.lines);
        };
        assert!(get("case.lid").contains(line.curve[3]), "{line:?}");

        let opened = DiagramId::structure(Some("case.lid".into()));
        let opened = Arranged::new(&view, &opened, None);
        assert_eq!(opened.boxes.len(), 1);
        assert_eq!(opened.boxes[0].key, "case.lid.screw");
    }

    #[test]
    fn test_moved_boxes_stay_and_their_part_grows() {
        let saved = json!([
            { "kind": "structure", "of": null, "boxes": { "case.base": [900.0, -50.0] } },
        ]);
        let view = nested(saved);
        let arranged = Arranged::new(&view, &DiagramId::structure(None), None);
        let (base, case) = (
            arranged.get("case.base").unwrap(),
            arranged.get("case").unwrap(),
        );
        assert_eq!(base.at, [base.origin[0] + 900., base.origin[1]]);
        assert!(is_inside(base, case));
        // Another diagram of the same parts has its own places.
        let trace = Arranged::new(&view, &DiagramId::TRACE, None);
        assert!(trace.get("case.base").unwrap().at[0] < 900.);
    }

    #[test]
    fn test_ports_are_at_the_side_of_what_they_join() {
        let view = view(
            json!([
                { "key": "case", "kind": "part" },
                { "key": "case.lid", "kind": "part", "parent": "case" },
                { "key": "case.lid.slot", "kind": "port", "parent": "case.lid" },
                { "key": "board", "kind": "part" },
                { "key": "board.edge", "kind": "port", "parent": "board" },
                { "key": "board.spare", "kind": "port", "parent": "board" },
                { "key": "fit", "kind": "interface" },
            ]),
            json!([{
                "kind": "connect", "from": "board.edge", "to": "case.lid.slot",
                "interface": "fit",
            }]),
            json!([]),
        );
        let id = DiagramId::structure(None);
        let arranged = Arranged::new(&view, &id, None);
        let board = arranged.get("board").unwrap();
        let (edge, slot) = (
            arranged.port("board.edge").unwrap(),
            arranged.port("case.lid.slot").unwrap(),
        );
        assert_eq!(edge.at[0], board.at[0]);
        assert_eq!((edge.out, slot.out), ([-1., 0.], [1., 0.]));
        let [line] = arranged.lines.as_slice() else {
            panic!("{:?}", arranged.lines);
        };
        assert_eq!((line.curve[0], line.curve[3]), (edge.at, slot.at));
        // Two at one side do not cover each other.
        let spare = arranged.port("board.spare").unwrap();
        assert!((spare.at[1] - edge.at[1]).abs() > PORT);
        assert_eq!(arranged.port_at(edge.at, 1.).unwrap().key, "board.edge");

        // A port moves to the other side with its part.
        let moved = Arranged::new(&view, &id, Some(("board", [-900., 0.])));
        assert_eq!(moved.port("board.edge").unwrap().out, [1., 0.]);

        // Ports and what only joins them are not in the trace.
        let trace = Arranged::new(&view, &DiagramId::TRACE, None);
        assert_eq!(trace.boxes.len(), 3);
        assert!(trace.ports.is_empty());
        for (key, of) in [
            ("case.lid.slot", Some("case")),
            ("board.edge", None),
            ("fit", None),
        ] {
            let shown = DiagramId::showing(view.item(key).unwrap(), &view);
            assert_eq!(shown, DiagramId::structure(of.map(Into::into)), "{key}");
            assert!(Arranged::new(&view, &shown, None).has(key), "{key}");
        }
    }

    #[test]
    fn test_what_a_drawn_line_means() {
        let view = view(
            json!([
                { "key": "N-1", "kind": "need" },
                { "key": "R-1", "kind": "requirement" },
                { "key": "lid", "kind": "part" },
            ]),
            json!([]),
            json!([]),
        );
        let link = |from: &str, to: &str| {
            let found = meaning(
                view.item(from).unwrap(),
                view.item(to).unwrap(),
                Words::ALL[0],
            );
            found.map(|(kind, from, to)| (kind, from.to_string(), to.to_string()))
        };
        let derive = Ok((LinkKind::Derive, "N-1".into(), "R-1".into()));
        assert_eq!(link("N-1", "R-1"), derive);
        assert_eq!(link("R-1", "N-1"), derive);
        let satisfy = Ok((LinkKind::Satisfy, "lid".into(), "R-1".into()));
        assert_eq!(link("R-1", "lid"), satisfy);
        assert!(link("N-1", "lid").is_err());
    }

    #[test]
    fn test_names_of_diagrams_in_documents() {
        for id in [
            DiagramId::TRACE,
            DiagramId::structure(None),
            DiagramId::structure(Some("case.lid".into())),
        ] {
            assert_eq!(DiagramId::read(&id.written()), id);
        }
    }
}
