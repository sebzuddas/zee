//! What an agent can do with a mechanism. It names joints and links, and gives
//! positions as numbers, where a person draws.

use serde::Deserialize;
use serde_json::{Map, Value as Json, json};
use simulator_kit::{
    Advance, Command, Problem, Run, advance_command, described, find_row, name_matches, text_for,
};

use super::*;

/// An item by its name, or by its number.
#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub enum Reference {
    Number(u32),
    Name(String),
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AddParts {
    joints: Vec<NewJoint>,
    links: Vec<NewItem>,
    motors: Vec<NewMotor>,
    springs: Vec<NewItem>,
    gears: Vec<NewItem>,
    racks: Vec<NewItem>,
    cams: Vec<NewItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewJoint {
    name: Option<String>,
    at: Position,
    #[serde(default)]
    values: Map<String, Json>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewItem {
    name: Option<String>,
    joints: Vec<Reference>,
    #[serde(default)]
    values: Map<String, Json>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewMotor {
    joint: Reference,
    link: Option<Reference>,
    speed: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeItems {
    items: Vec<ChangedItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangedItem {
    item: Reference,
    values: Map<String, Json>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReadMechanism {
    item: Option<Reference>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    item: Reference,
    quantity: Quantity,
}

pub fn commands() -> Vec<Command> {
    let item = json!({
        "type": ["string", "integer"],
        "description": "Its name or number in `read_mechanism`.",
    });
    let values = json!({
        "type": "object",
        "description": "Values by their names in `read_mechanism`, such as {\"Thickness\": 6}.",
    });
    let list = |description: &str, count: &str| {
        json!({
            "type": "array",
            "description": description,
            "items": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "joints": { "type": "array", "items": item, "description": count },
                    "values": values,
                },
                "required": ["joints"],
                "additionalProperties": false,
            },
        })
    };
    vec![
        Command::new(
            "read_mechanism",
            "Read Mechanism",
            "Lists all joints, links, and other items with their values and what can be measured of \
             them now. With `item`, only that one, and what can be chosen for its values.",
            json!({ "item": item }),
            &[],
        )
        .read_only(),
        Command::new(
            "add_parts",
            "Add Joints, Links, and More",
            "Builds in one step, in the order of the arguments below, so that links can name new \
             joints. Positions are millimetres with y up, at time zero, and give the links their \
             lengths.",
            json!({
                "joints": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": { "type": "string" },
                            "at": {
                                "type": "array", "items": { "type": "number" },
                                "minItems": 2, "maxItems": 2,
                            },
                            "values": {
                                "type": "object",
                                "description": "Such as {\"Ground\": \"Fixed\"}, or {\"Ground\": \
                                                \"Slider\", \"Slider Angle\": 90}. A joint is free \
                                                without it.",
                            },
                        },
                        "required": ["at"],
                        "additionalProperties": false,
                    },
                },
                "links": list("Rigid parts.", "Two or more joints."),
                "motors": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "joint": item,
                            "link": item,
                            "speed": {
                                "type": "number",
                                "description": "In rpm. Positive is counterclockwise.",
                            },
                        },
                        "required": ["joint"],
                        "additionalProperties": false,
                    },
                },
                "springs": list("Springs.", "The two ends."),
                "gears": list(
                    "Two wheels that turn each other. Their middles are fixed to the ground if \
                     nothing holds them apart, and a wheel without a link gets a short one.",
                    "The middles of both wheels.",
                ),
                "racks": list(
                    "A bar with teeth along a wheel. A new bar slides past a fixed wheel.",
                    "The middle of the wheel, and the joint of the bar that is across from it.",
                ),
                "cams": list(
                    "A disc that lifts a roller. The roller gets a rod that slides if it has none.",
                    "The middle of the cam, and the middle of the roller at its lowest place.",
                ),
            }),
            &[],
        ),
        Command::new(
            "change_items",
            "Change Items",
            "Sets values of joints, links, and other items in one step. `X` and `Y` move a joint. A \
             new length of a link moves its joints and leaves the other links as long as they are.",
            json!({ "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": { "item": item, "values": values },
                    "required": ["item", "values"],
                    "additionalProperties": false,
                },
            } }),
            &["items"],
        ),
        Command::new(
            "remove_items",
            "Remove Items",
            "Removes items, and what cannot be without them.",
            json!({ "items": { "type": "array", "items": item } }),
            &["items"],
        ),
        Command::new(
            "remove_motor",
            "Remove Motor",
            "Takes the motor away from a joint, which stays fixed.",
            json!({ "joint": item }),
            &["joint"],
        ),
        Command::new(
            "set_gravity",
            "Switch Gravity",
            "Switches gravity on or off. It pulls down, along -y.",
            json!({ "is_on": { "type": "boolean" } }),
            &["is_on"],
        ),
        Command::new(
            "choose_motion",
            "Choose Motion",
            "How a motor with limits speeds up and slows down between them, or how a cam lifts.",
            json!({
                "item": item,
                "motion": {
                    "enum": [
                        "brisk", "smooth", "gentle_start", "gentle_stop",
                        "angles", "even", "twice", "slow_rise", "slow_fall",
                    ],
                    "description": "The first four are for motors and the others for cams.",
                },
            }),
            &["item", "motion"],
        ),
        Command::new(
            "add_plot",
            "Add Plot",
            "Shows the person a plot over time.",
            json!({ "item": item, "quantity": quantity_schema() }),
            &["item", "quantity"],
        ),
        advance_command(json!({
            "type": "object",
            "properties": { "item": item, "quantity": quantity_schema() },
            "required": ["item", "quantity"],
            "additionalProperties": false,
        })),
        Command::new(
            "reset",
            "Reset",
            "Goes back to time zero.",
            json!({}),
            &[],
        )
        .read_only(),
    ]
}

fn quantity_schema() -> Json {
    json!({
        "enum": [
            "x", "y", "speed", "acceleration", "force", "torque", "angle", "angular_speed", "length",
        ],
        "description": "Joints have all but the last three, and torque only with a motor. Links have \
                        angle and angular_speed, springs force and length, and gears, racks, and \
                        cams force.",
    })
}

fn find(design: &Design, reference: &Reference) -> Result<u32> {
    match reference {
        Reference::Number(id) if design.has(*id) => Ok(*id),
        Reference::Number(id) => Err(format!("There is no item with the number {id}.")),
        Reference::Name(wanted) => {
            let is_meant = |id: &u32| {
                let joint = design.joint(*id);
                joint.is_some_and(|joint| name_matches(&joint.name, wanted))
                    || values::name(design, *id).is_some_and(|name| name_matches(&name, wanted))
            };
            let mut found = design.all_ids().filter(is_meant);
            match (found.next(), found.next()) {
                (Some(id), None) => Ok(id),
                (Some(_), Some(_)) => Err(format!(
                    "Several items are named “{wanted}”. Use the number of the one you mean."
                )),
                _ => Err(format!("There is no item named “{wanted}”.")),
            }
        }
    }
}

fn rows_of(design: &Design, id: u32) -> Result<Vec<Json>> {
    values::of(design, id)
        .into_iter()
        .map(simulator_kit::write)
        .collect()
}

fn set_named(design: &mut Design, id: u32, values: &Map<String, Json>) -> Result<()> {
    // Other values only exist for some choices, whatever order they came in.
    let is_choice =
        |name: &&String| ["ground", "limit angle"].contains(&name.trim().to_lowercase().as_str());
    let (first, rest): (Vec<_>, Vec<_>) = values.keys().partition(is_choice);
    for name in first.into_iter().chain(rest) {
        let rows = rows_of(design, id)?;
        let row = find_row(&rows, name)?;
        let text = text_for(row, &values[name])?;
        let index = row["row"].as_u64().unwrap_or_default() as usize;
        values::set(design, id, index, &text)?;
    }
    Ok(())
}

fn set_name(design: &mut Design, id: u32, name: &Option<String>) -> Result<()> {
    match name {
        Some(name) => values::set(design, id, values::NAME, name),
        None => Ok(()),
    }
}

type AddPair = fn(&mut Design, [u32; 2]) -> Result<u32>;

fn add_pairs(design: &mut Design, items: &[NewItem], add: AddPair) -> Result<Vec<u32>> {
    let mut added = Vec::new();
    for item in items {
        let joints: Result<Vec<_>> = item.joints.iter().map(|it| find(design, it)).collect();
        let [one, other] = joints?[..] else {
            return Err("Springs, gears, racks, and cams need exactly two joints.".into());
        };
        if [one, other].iter().any(|id| design.joint(*id).is_none()) || one == other {
            return Err("Springs, gears, racks, and cams go between two different joints.".into());
        }
        let id = add(design, [one, other])?;
        set_name(design, id, &item.name)?;
        set_named(design, id, &item.values)?;
        added.push(id);
    }
    Ok(added)
}

fn set_motor(design: &mut Design, motor: &NewMotor) -> Result<()> {
    let joint = find(design, &motor.joint)?;
    let index = design.joint_index(joint).ok_or("A motor needs a joint.")?;
    if design.joints[index].motor.is_none() {
        toggle_motor(design, index)?;
    }
    let link = motor.link.as_ref().map(|link| find(design, link));
    let link = link.transpose()?;
    if let Some(changed) = &mut design.joints[index].motor {
        changed.link = link.unwrap_or(changed.link);
        changed.speed = motor.speed.unwrap_or(changed.speed);
    }
    Ok(())
}

impl Mechanism {
    fn describe_all(&self, ids: impl Iterator<Item = u32>) -> Result<Vec<Json>> {
        ids.map(|id| self.described(id, false)).collect()
    }

    fn described(&self, id: u32, with_choices: bool) -> Result<Json> {
        let part = self.part(id).ok_or("The item does not exist.")?;
        let (values, choices) = described(&rows_of(&self.design, id)?);
        let mut shown = json!({
            "item": id,
            "name": part.name,
            "values": values,
            "now": part.readings,
        });
        let joints = match self.design.link(id) {
            Some(link) => link.joints.clone(),
            None => {
                let spring = self.design.spring(id).map(|spring| spring.joints);
                let gears = || self.design.gears(id).map(|gears| gears.joints);
                let cam = || self.design.cam(id).map(|cam| [cam.joint, cam.follower]);
                let pair = spring.or_else(gears).or_else(cam);
                pair.map_or(Vec::new(), |pair| pair.to_vec())
            }
        };
        if !joints.is_empty() {
            let names = joints.iter().filter_map(|id| self.design.joint(*id));
            shown["joints"] = names.map(|joint| joint.name.as_str()).collect();
        }
        if with_choices {
            shown["choices"] = choices;
        }
        Ok(shown)
    }

    pub fn read_mechanism(&self, ReadMechanism { item }: ReadMechanism) -> Result<Json> {
        if let Some(item) = item {
            return self.described(find(&self.design, &item)?, true);
        }
        Ok(json!({
            "time": self.time(),
            "is_running": self.is_running,
            "has_gravity": self.design.has_gravity,
            "items": self.describe_all(self.design.all_ids())?,
            "problems": self.problems(),
        }))
    }

    pub fn add_parts(&mut self, parts: AddParts) -> Result<Json> {
        let before: Vec<_> = self.design.all_ids().collect();
        self.change(|design| {
            for joint in &parts.joints {
                if design.joints.iter().any(|other| other.at == joint.at) {
                    return Err(format!("There is a joint at {:?} already.", joint.at));
                }
                let id = add_joint(design, joint.at);
                set_name(design, id, &joint.name)?;
                set_named(design, id, &joint.values)?;
            }
            for link in &parts.links {
                let joints: Result<Vec<_>> =
                    link.joints.iter().map(|it| find(design, it)).collect();
                let joints = joints?;
                let [one, other, rest @ ..] = &joints[..] else {
                    return Err("A link needs two or more joints.".into());
                };
                let id = add_link(design, [*one, *other])?;
                if let Some(link) = design.link_mut(id) {
                    link.joints.extend(rest);
                }
                set_name(design, id, &link.name)?;
                design.check()?;
                set_named(design, id, &link.values)?;
            }
            for motor in &parts.motors {
                set_motor(design, motor)?;
            }
            add_pairs(design, &parts.springs, add_spring)?;
            add_pairs(design, &parts.gears, add_gears)?;
            add_pairs(design, &parts.racks, add_rack)?;
            add_pairs(design, &parts.cams, add_cam)?;
            Ok(())
        })?;
        let added = self.design.all_ids().filter(|id| !before.contains(id));
        Ok(json!({ "added": self.describe_all(added)?, "problems": self.problems() }))
    }

    pub fn change_items(&mut self, ChangeItems { items }: ChangeItems) -> Result<Json> {
        let mut changed = Vec::new();
        self.change(|design| {
            for ChangedItem { item, values } in &items {
                let id = find(design, item)?;
                set_named(design, id, values)?;
                changed.push(id);
            }
            Ok(())
        })?;
        Ok(json!({
            "items": self.describe_all(changed.into_iter())?,
            "problems": self.problems(),
        }))
    }

    pub fn remove_items(&mut self, items: &[Reference]) -> Result<Json> {
        self.change(|design| {
            let ids: Result<Vec<_>> = items.iter().map(|item| find(design, item)).collect();
            design.remove(&ids?);
            Ok(())
        })?;
        let left = self
            .design
            .all_ids()
            .filter_map(|id| values::name(&self.design, id));
        Ok(json!({ "left": left.collect::<Vec<_>>(), "problems": self.problems() }))
    }

    pub fn remove_motor(&mut self, joint: &Reference) -> Result<()> {
        self.change(|design| {
            let joint = find(design, joint)?;
            let index = design.joint_index(joint);
            let index = index.filter(|index| design.joints[*index].motor.is_some());
            toggle_motor(design, index.ok_or("The joint has no motor.")?)
        })
    }

    pub fn find_item(&self, item: &Reference) -> Result<u32> {
        find(&self.design, item)
    }

    pub fn is_cam(&self, item: u32) -> bool {
        self.design.cam(item).is_some()
    }

    fn time(&self) -> f64 {
        self.steps as f64 / RATE
    }

    pub fn problems(&self) -> Vec<Problem> {
        let problem = |is_error, text| Problem { is_error, text };
        let stopped = self.stopped.clone().map(|text| problem(true, text));
        let advice = self.analysis.advice(&self.design);
        let advice = advice.map(|text| problem(false, text));
        let overload = self.overload().map(|text| problem(false, text));
        let is_loose = |joint: &&Joint| {
            let has_spring = self.design.springs.iter();
            let mut has_spring = has_spring.filter(|spring| spring.joints.contains(&joint.id));
            self.design.links_at(joint.id).next().is_none() && has_spring.next().is_none()
        };
        let loose = self.design.joints.iter().filter(is_loose);
        let loose =
            loose.map(|joint| problem(false, format!("Nothing is at joint {}.", joint.name)));
        let found = stopped.into_iter().chain(advice).chain(overload);
        found.chain(loose).collect()
    }

    /// Begins a run, or goes on with it. A canvas can show the mechanism between
    /// the slices.
    pub fn advance_for(&mut self, request: Option<Advance<Watch>>) -> Result<Json> {
        let (mut run, items) = match request {
            Some(request) => {
                let is_interrupted = self.is_running || self.run_revision != self.revision;
                if let Some((run, _)) = self.run.as_ref().filter(|_| !is_interrupted) {
                    run.check_is_free()?;
                }
                let mut items = Vec::new();
                for Watch { item, quantity } in &request.watch {
                    let id = find(&self.design, item)?;
                    if !self.quantities(id).contains(quantity) {
                        let name = values::name(&self.design, id).unwrap_or_default();
                        let quantity = quantity.name().to_lowercase();
                        return Err(format!("{name} has no {quantity}."));
                    }
                    items.push(id);
                }
                if self.design.links.is_empty() {
                    return Err("There are no links that could move.".into());
                }
                if request.from_start || self.stopped.is_some() {
                    self.reset();
                }
                self.set_tool(None);
                self.is_running = false;
                self.run_revision = self.revision;
                (Run::new(request, self.time())?, items)
            }
            None => self.run.take().ok_or("There is no run to go on with.")?,
        };
        if self.is_running || self.run_revision != self.revision {
            run.stop("The person ran or changed the mechanism.".into());
        }
        run.begin_slice();
        while run.has_time() {
            let left = (run.rest() * RATE).round().max(1.) as usize;
            let before = self.steps;
            self.take_steps(left.min(STEPS_PER_SAMPLE));
            if self.steps > before {
                let values = items.iter().zip(&run.watch).map(|(id, watch)| {
                    let item = Item::of(&self.design, *id);
                    let simulation = self.simulation.as_ref();
                    let value = item
                        .zip(simulation)
                        .and_then(|(item, simulation)| simulation.measure(item, watch.quantity));
                    value.unwrap_or(0.) * shown_unit(watch.quantity).0
                });
                let values: Vec<_> = values.collect();
                run.record(self.time(), values.into_iter());
            }
            if let Some(reason) = &self.stopped {
                run.stop(reason.clone());
            } else if self.steps == before {
                run.stop("The mechanism does not move.".into());
            }
        }
        if !run.is_over() {
            self.run = Some((run, items));
            return Ok(json!({ "is_done": false }));
        }
        let mut results = run.results(|watch| {
            let id = find(&self.design, &watch.item).ok();
            json!({
                "item": id.and_then(|id| values::name(&self.design, id)),
                "quantity": watch.quantity,
                "unit": shown_unit(watch.quantity).1,
            })
        });
        results["problems"] = simulator_kit::write(self.problems())?;
        Ok(results)
    }
}
