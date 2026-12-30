//! What tells an agent which thing is selected, and finds it again later.

use anyhow::{Result, bail};
use engineering_workbench::{
    SelectedItem,
    camera::{Ray, Vector, add, dot, normalized, scaled, subtract},
};
use gpui::Task;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ui::prelude::*;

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
    },
    Edge {
        body: SharedString,
        point: Vector,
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
            },
            PickedItem::Edge { body, point, .. } => Self::Edge {
                body: body.clone(),
                point: *point,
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
            Self::Face { body, point, .. } => {
                Some(json!({ "items": [{ "type": "face", "body": body, "point": point }] }))
            }
            Self::Edge { body, point } => {
                Some(json!({ "items": [{ "type": "edge", "body": body, "point": point }] }))
            }
            Self::Body { name } => Some(json!({ "bodies": [name] })),
            Self::Plane { .. } | Self::Curve { .. } => None,
        }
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
            } => self
                .face_near(body, *point, *normal)
                .or_else(|| self.numbered_face(body, *number, *normal)),
            Reference::Edge { body, point } => self.edge_near(body, *point),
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
                let sizes = measured
                    .map(|measured| session.query_as::<Value>("inspect.measure", measured, cx));
                (reference, sizes)
            });
            items.collect::<Vec<_>>()
        });
        cx.background_spawn(async move {
            let mut selected = Vec::new();
            for (reference, sizes) in items {
                let mut details = json!({ "item": reference });
                if let Some(sizes) = sizes {
                    details["measured"] = sizes.await?;
                }
                selected.push(SelectedItem {
                    name: reference.title(),
                    reference: serde_json::to_value(&reference)?,
                    details,
                });
            }
            Ok(selected)
        })
    }

    pub(crate) fn select_again(
        &mut self,
        reference: Value,
        cx: &mut Context<Self>,
    ) -> Result<bool> {
        if self.tools.is_in_use() {
            bail!("Finish or cancel the open tool first.");
        }
        let reference: Reference = serde_json::from_value(reference)?;
        let pick = self.seen_part().and_then(|part| part.find(&reference));
        let is_found = pick.is_some();
        self.tools.selection = pick.into_iter().collect();
        self.measure_selection(cx);
        cx.notify();
        Ok(is_found)
    }
}
