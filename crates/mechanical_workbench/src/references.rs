//! What tells an agent which thing is selected, and finds it again later.

use std::sync::Arc;

use anyhow::{Result, bail};
use engineering_workbench::{
    Reading, SelectedItem,
    camera::{Ray, Vector, add, dot, normalized, scaled, subtract},
};
use gpui::Task;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ui::prelude::*;
use util::ResultExt as _;

use crate::{
    PartCanvas,
    part::{Part, segments_along},
    picking::{Pick, PickedItem},
};

/// How far a place can be from where it was, in millimetres. Round faces are
/// drawn with flat pieces, which can change.
const SAME_PLACE: f32 = 0.02;

/// Names a thing by what stays the same for as long as possible. The engine
/// takes faces and edges in the same form.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Reference {
    Face {
        body: SharedString,
        point: Vector,
        normal: Vector,
        /// Its number among the faces of the body.
        number: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<SharedString>,
    },
    Edge {
        body: SharedString,
        point: Vector,
        /// What the engine calls it, which stays when its size changes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<SharedString>,
    },
    Body {
        name: SharedString,
    },
    Plane {
        name: SharedString,
    },
    Curve {
        sketch: u64,
        sketch_name: SharedString,
        id: SharedString,
    },
}

impl Reference {
    fn to(pick: &Pick) -> Option<Self> {
        Some(match &pick.item {
            PickedItem::Face {
                body,
                point,
                normal,
                number,
                ..
            } => Self::Face {
                body: body.clone(),
                point: *point,
                normal: *normal,
                number: *number,
                name: None,
            },
            PickedItem::Edge { body, point, .. } => Self::Edge {
                body: body.clone(),
                point: *point,
                name: None,
            },
            PickedItem::Body(name) => Self::Body { name: name.clone() },
            PickedItem::Plane(name) => Self::Plane { name: name.clone() },
            PickedItem::Curve {
                sketch,
                sketch_name,
                id,
                ..
            } => Self::Curve {
                sketch: *sketch,
                sketch_name: sketch_name.clone(),
                id: id.clone(),
            },
            _ => return None,
        })
    }

    fn title(&self) -> SharedString {
        match self {
            Self::Face { body, .. } => format!("Face of {body}").into(),
            Self::Edge { body, .. } => format!("Edge of {body}").into(),
            Self::Body { name } | Self::Plane { name } => name.clone(),
            Self::Curve {
                sketch_name, id, ..
            } => format!("{id} of {sketch_name}").into(),
        }
    }

    /// What the engine is asked to measure.
    fn measured(&self) -> Option<Value> {
        match self {
            Self::Face {
                body, point, name, ..
            } => Some(measured_item("face", body, *point, name)),
            Self::Edge { body, point, name } => Some(measured_item("edge", body, *point, name)),
            Self::Body { name } => Some(json!({ "bodies": [name] })),
            Self::Plane { .. } | Self::Curve { .. } => None,
        }
    }

    /// The command that lists the engine's names for things like this one.
    fn list(&self) -> Option<(&'static str, &SharedString)> {
        match self {
            Self::Face { body, .. } => Some(("model.faces", body)),
            Self::Edge { body, .. } => Some(("model.edges", body)),
            _ => None,
        }
    }

    fn name_mut(&mut self) -> Option<&mut Option<SharedString>> {
        match self {
            Self::Face { name, .. } | Self::Edge { name, .. } => Some(name),
            _ => None,
        }
    }

    /// Finds its name. The size has to be the same, so that a wrong thing never
    /// gets linked.
    fn name_in(&self, known: &NamedItems, measured: &Value) -> Option<SharedString> {
        let measured = &measured["items"][0];
        let has_size = |size: Option<f64>, measured: &Value| {
            let (Some(size), Some(measured)) = (size, measured.as_f64()) else {
                return false;
            };
            (size - measured).abs() <= measured.abs() * 1e-4
        };
        let found = match self {
            Self::Face { number, .. } => known
                .items
                .iter()
                .find(|it| it.index == *number && has_size(it.area, &measured["area_mm2"])),
            Self::Edge { point, .. } => {
                let same_size = known
                    .items
                    .iter()
                    .filter(|it| has_size(it.length, &measured["length_mm"]));
                same_size.min_by(|one, other| {
                    one.distance_to(*point)
                        .total_cmp(&other.distance_to(*point))
                })
            }
            _ => None,
        };
        found.map(|it| it.name.clone())
    }

    /// Where the thing with its name is now.
    fn moved_to(&self, known: &NamedItems) -> Option<Self> {
        let mut moved = self.clone();
        let named = |name: &Option<SharedString>| {
            let name = name.clone();
            let named = known.items.iter();
            named.filter(move |it| Some(&it.name) == name.as_ref())
        };
        match &mut moved {
            Self::Face { name, number, .. } => *number = named(name).next()?.index,
            Self::Edge { name, point, .. } => {
                let nearest = named(name).min_by(|one, other| {
                    one.distance_to(*point)
                        .total_cmp(&other.distance_to(*point))
                });
                *point = nearest?.mid?;
            }
            _ => return None,
        }
        Some(moved)
    }
}

fn measured_item(
    kind: &str,
    body: &SharedString,
    point: Vector,
    name: &Option<SharedString>,
) -> Value {
    let mut item = json!({ "type": kind, "body": body, "point": point });
    if let Some(name) = name {
        item["name"] = json!(name);
    }
    json!({ "items": [item] })
}

#[derive(Deserialize)]
struct NamedItems {
    #[serde(alias = "edges", alias = "faces")]
    items: Vec<NamedItem>,
}

#[derive(Deserialize)]
struct NamedItem {
    name: SharedString,
    index: usize,
    area: Option<f64>,
    length: Option<f64>,
    start: Option<Vector>,
    mid: Option<Vector>,
    end: Option<Vector>,
}

impl NamedItem {
    fn distance_to(&self, point: Vector) -> f32 {
        let (Some(start), Some(mid), Some(end)) = (self.start, self.mid, self.end) else {
            return f32::MAX;
        };
        let halves = [(start, mid), (mid, end)];
        let [one, other] = halves.map(|(from, to)| distance_to_segment(point, from, to));
        one.min(other)
    }
}

fn distance_to_segment(point: Vector, start: Vector, end: Vector) -> f32 {
    let along = subtract(end, start);
    let share = dot(subtract(point, start), along) / dot(along, along).max(f32::MIN_POSITIVE);
    let offset = subtract(point, add(start, scaled(along, share.clamp(0., 1.))));
    dot(offset, offset).sqrt()
}

impl Part {
    fn find(&self, reference: &Reference) -> Option<Pick> {
        match reference {
            Reference::Face {
                body,
                point,
                normal,
                number,
                ..
            } => self
                .face_near(body, *point, *normal)
                .or_else(|| self.numbered_face(body, *number, *normal)),
            Reference::Edge { body, point, .. } => self.edge_near(body, *point),
            Reference::Body { name } => {
                let body = self.bodies.iter().position(|body| body.name == *name)?;
                self.body_pick(body)
            }
            Reference::Plane { name } => {
                let named = self.planes.iter().find(|plane| plane.name == *name)?;
                Some(self.plane_pick(named))
            }
            Reference::Curve { sketch, id, .. } => {
                let sketch = self.sketches.iter().find(|shown| shown.id == *sketch)?;
                let curve = sketch.curves.iter().find(|curve| curve.id == *id)?;
                Some(Pick {
                    item: PickedItem::Curve {
                        sketch: sketch.id,
                        sketch_name: sketch.name.clone(),
                        id: curve.id.clone(),
                        at: *curve.points.first()?,
                    },
                    outline: segments_along(sketch.plane, &curve.points),
                })
            }
        }
    }

    /// Looks at the place from just outside of the face.
    fn face_near(&self, body: &SharedString, point: Vector, normal: Vector) -> Option<Pick> {
        let ray = Ray {
            origin: add(point, scaled(normal, SAME_PLACE)),
            direction: scaled(normal, -1.),
        };
        let pick = self.face_pick(ray)?;
        let PickedItem::Face {
            body: found,
            point: at,
            normal: faces,
            ..
        } = &pick.item
        else {
            return None;
        };
        let offset = subtract(*at, point);
        let is_same =
            found == body && dot(offset, offset).sqrt() <= SAME_PLACE && dot(*faces, normal) > 0.9;
        is_same.then_some(pick)
    }

    /// A face keeps its number when a size of the part changes, but it moves.
    fn numbered_face(&self, body: &SharedString, number: usize, normal: Vector) -> Option<Pick> {
        let body = self.bodies.iter().position(|shown| shown.name == *body)?;
        let mut faces = self.faces.iter().filter(|face| face.body == body);
        let face = faces.nth(number)?;
        let corners = self.indices.get(face.indices.clone())?.first_chunk::<3>()?;
        let corners = corners.map(|corner| self.vertices.get(corner as usize));
        let [Some(one), Some(two), Some(three)] = corners else {
            return None;
        };
        if dot(normalized(one.normal), normal) < 0.999 {
            return None;
        }
        let sum = add(add(one.position, two.position), three.position);
        self.face_near(&self.bodies[body].name, scaled(sum, 1. / 3.), normal)
    }

    fn edge_near(&self, body: &SharedString, point: Vector) -> Option<Pick> {
        let body = self.bodies.iter().position(|shown| shown.name == *body)?;
        let faces = self.faces.iter().filter(|face| face.body == body);
        let (_, index) = faces
            .flat_map(|face| face.edges.clone())
            .filter_map(|index| {
                let segment = self.edges.get(index)?;
                let distance = distance_to_segment(point, segment.start, segment.end);
                (distance <= SAME_PLACE).then_some((distance, index))
            })
            .min_by(|(one, _), (other, _)| one.total_cmp(other))?;
        self.edge_pick(index)
    }
}

/// The body that a reference is, or is on.
pub(crate) fn body_of(reference: &Value) -> Option<(SharedString, Value)> {
    let name = match Reference::deserialize(reference).ok()? {
        Reference::Face { body, .. } | Reference::Edge { body, .. } => body,
        Reference::Body { name } => name,
        Reference::Plane { .. } | Reference::Curve { .. } => return None,
    };
    let body = Reference::Body { name: name.clone() };
    Some((name, serde_json::to_value(body).ok()?))
}

impl PartCanvas {
    pub(crate) fn describe_selection(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Task<Result<Vec<SelectedItem>>> {
        let Some(session) = self.session(cx) else {
            return Task::ready(Ok(Vec::new()));
        };
        let references = self.tools.selection.iter().filter_map(Reference::to);
        let items = session.update(cx, |session, cx| {
            let items = references.map(|reference| {
                let measured = reference.measured();
                let reading = measured.map(|arguments| Reading {
                    command: "inspect.measure",
                    arguments,
                });
                let sizes = reading.clone().map(|reading| {
                    session.query_as::<Value>(reading.command, reading.arguments, cx)
                });
                let known = reference.list().map(|(list, body)| {
                    session.query_as::<NamedItems>(list, json!({ "body": body }), cx)
                });
                (reference, reading, sizes, known)
            });
            items.collect::<Vec<_>>()
        });
        cx.background_spawn(async move {
            let mut selected = Vec::new();
            for (mut reference, mut reading, sizes, known) in items {
                let sizes = match sizes {
                    Some(sizes) => Some(sizes.await?),
                    None => None,
                };
                if let (Some(sizes), Some(known)) = (&sizes, known) {
                    let found = reference.name_in(&known.await?, sizes);
                    if let Some(name) = reference.name_mut() {
                        *name = found;
                    }
                    if let (Some(reading), Some(arguments)) = (&mut reading, reference.measured()) {
                        reading.arguments = arguments;
                    }
                }
                let mut details = json!({ "item": reference });
                if let Some(sizes) = sizes {
                    details["measured"] = sizes;
                }
                selected.push(SelectedItem {
                    name: reference.title(),
                    reference: serde_json::to_value(&reference)?,
                    details,
                    reading,
                });
            }
            Ok(selected)
        })
    }

    pub(crate) fn select_again(
        &mut self,
        reference: Value,
        cx: &mut Context<Self>,
    ) -> Task<Result<bool>> {
        let mut reference: Reference = match serde_json::from_value(reference) {
            Ok(reference) => reference,
            Err(error) => return Task::ready(Err(error.into())),
        };
        let has_name = reference.name_mut().is_some_and(|name| name.is_some());
        let is_seen = |part: Arc<Part>| part.find(&reference).is_some();
        if !has_name || self.seen_part().is_some_and(is_seen) {
            return Task::ready(self.select_found(&reference, cx));
        }
        let known = self
            .session(cx)
            .zip(reference.list())
            .map(|(session, (list, body))| {
                session.update(cx, |session, cx| {
                    session.query_as::<NamedItems>(list, json!({ "body": body }), cx)
                })
            });
        cx.spawn(async move |this, cx| {
            // The body can be gone as well.
            let known = match known {
                Some(known) => known.await.log_err(),
                None => None,
            };
            let moved = known.and_then(|known| reference.moved_to(&known));
            let reference = moved.unwrap_or(reference);
            this.update(cx, |this, cx| this.select_found(&reference, cx))?
        })
    }

    fn select_found(&mut self, reference: &Reference, cx: &mut Context<Self>) -> Result<bool> {
        if self.tools.is_in_use() {
            bail!("Finish or cancel the open tool first.");
        }
        let pick = self.seen_part().and_then(|part| part.find(reference));
        let is_found = pick.is_some();
        self.tools.selection = pick.into_iter().collect();
        self.measure_selection(cx);
        cx.notify();
        Ok(is_found)
    }
}
