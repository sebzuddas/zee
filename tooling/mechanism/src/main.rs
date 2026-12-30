//! Simulates planar mechanisms for Zee, as a process without a window.
//!
//! It reads JSON-RPC requests from its input, one in each line, and answers
//! them in order. Zee asks for each frame, so a mechanism stands still while
//! nobody looks at it.

mod design;
mod hinge;
mod mechanism;
mod mesh;
mod motion;
#[cfg(test)]
mod physics_tests;
mod simulation;
mod solver;
#[cfg(test)]
mod tests;
mod values;

use std::{io, path::PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use design::Quantity;
use mechanism::{
    FrameRequest, Mechanism, Tool,
    agent::{self, Reference},
};
use motion::{CurvePoint, LiftPreset, Preset};
use simulator_kit::{Result, read, serve, write};

#[derive(Deserialize)]
struct Open {
    path: PathBuf,
    recovery: PathBuf,
}

#[derive(Deserialize)]
struct Take {
    tool: Option<Tool>,
}

#[derive(Deserialize)]
struct Row {
    part: u32,
    row: usize,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct Curve {
    item: u32,
    points: Vec<CurvePoint>,
    is_first: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Chosen {
    Motion { joint: u32, preset: Preset },
    Lift { cam: u32, preset: LiftPreset },
}

#[derive(Deserialize)]
struct Items {
    items: Vec<Reference>,
}

#[derive(Deserialize)]
struct AtJoint {
    joint: Reference,
}

#[derive(Deserialize)]
struct ChooseMotion {
    item: Reference,
    motion: Motions,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Motions {
    Motor(Preset),
    Cam(LiftPreset),
}

#[derive(Deserialize)]
struct AddPlot {
    item: Reference,
    quantity: Quantity,
}

#[derive(Deserialize)]
struct Typed {
    text: String,
}

#[derive(Deserialize)]
struct Slide {
    index: usize,
    position: f64,
    is_first: bool,
}

#[derive(Deserialize)]
struct Numbered {
    index: usize,
    #[serde(default)]
    is_longer: bool,
}

#[derive(Deserialize)]
struct Scope {
    item: u32,
    quantity: Quantity,
}

#[derive(Deserialize)]
struct Speed {
    speed: f64,
}

#[derive(Deserialize)]
struct Flag {
    is_on: bool,
}

pub(crate) fn answer(
    mechanism: &mut Option<Mechanism>,
    method: &str,
    params: Value,
) -> Result<Value> {
    if method == "open" {
        let Open { path, recovery } = read(params)?;
        return write(mechanism.insert(Mechanism::open(path, &recovery)?).state());
    }
    if method == "commands" {
        return write(agent::commands());
    }
    let mechanism = mechanism.as_mut().ok_or("No mechanism is open.")?;
    match method {
        "state" => return write(mechanism.state()),
        "frame" => return write(mechanism.frame(read::<FrameRequest>(params)?)?),
        "read_mechanism" => return mechanism.read_mechanism(read(params)?),
        "problems" => return write(mechanism.problems()),
        "add_parts" => return mechanism.add_parts(read(params)?),
        "change_items" => return mechanism.change_items(read(params)?),
        "remove_items" => return mechanism.remove_items(&read::<Items>(params)?.items),
        "advance" => return mechanism.advance_for(Some(read(params)?)),
        "advance_on" => return mechanism.advance_for(None),
        "remove_motor" => mechanism.remove_motor(&read::<AtJoint>(params)?.joint)?,
        "choose_motion" => {
            let ChooseMotion { item, motion } = read(params)?;
            let item = mechanism.find_item(&item)?;
            let is_cam = mechanism.is_cam(item);
            let points = match motion {
                Motions::Motor(preset) if !is_cam => preset.points(),
                Motions::Cam(preset) if is_cam => preset.points(),
                _ => return Err("That motion is for something else.".into()),
            };
            mechanism.set_curve(item, points, true)?;
        }
        "add_plot" => {
            let AddPlot { item, quantity } = read(params)?;
            let item = mechanism.find_item(&item)?;
            mechanism.add_scope(item, quantity)?;
        }
        "solid_source" => return write(mechanism.solid_source()),
        "save" => mechanism.save()?,
        "reopen" => mechanism.reopen(read::<Flag>(params)?.is_on)?,
        "recover" => mechanism.recover(read::<Flag>(params)?.is_on)?,
        "run" => mechanism.set_running(read::<Flag>(params)?.is_on),
        "reset" => mechanism.reset(),
        "undo" => mechanism.undo()?,
        "redo" => mechanism.redo()?,
        "take" => mechanism.set_tool(read::<Take>(params)?.tool),
        "select" => mechanism.select(&read::<Vec<u32>>(params)?),
        "select_all" => mechanism.select_all(),
        "delete" => mechanism.delete()?,
        "set_speed" => mechanism.set_speed(read::<Speed>(params)?.speed)?,
        "set_gravity" => mechanism.set_gravity(read::<Flag>(params)?.is_on)?,
        "set_value" => {
            let Row { part, row, text } = read(params)?;
            mechanism.set_value(part, row, &text)?;
        }
        "set_curve" => {
            let Curve {
                item,
                points,
                is_first,
            } = read(params)?;
            mechanism.set_curve(item, points, is_first)?;
        }
        "choose_curve" => {
            let (item, points) = match read(params)? {
                Chosen::Motion { joint, preset } => (joint, preset.points()),
                Chosen::Lift { cam, preset } => (cam, preset.points()),
            };
            mechanism.set_curve(item, points, true)?;
        }
        "set_typed_length" => {
            mechanism.set_typed_length(&read::<Typed>(params)?.text)?;
        }
        "add_slider" => {
            let Row { part, row, .. } = read(params)?;
            mechanism.add_slider(part, row)?;
        }
        "remove_slider" => mechanism.remove_slider(read::<Numbered>(params)?.index)?,
        "slide" => {
            let Slide {
                index,
                position,
                is_first,
            } = read(params)?;
            mechanism.slide(index, position, is_first)?;
        }
        "add_scope" => {
            let Scope { item, quantity } = read(params)?;
            mechanism.add_scope(item, quantity)?;
        }
        "remove_scope" => mechanism.remove_scope(read::<Numbered>(params)?.index)?,
        "scale_scope" => {
            let Numbered { index, is_longer } = read(params)?;
            mechanism.scale_scope(index, is_longer)?;
        }
        _ => return Err(format!("There is no command named {method}.")),
    }
    Ok(json!({}))
}

fn main() -> io::Result<()> {
    serve(answer, Mechanism::keep_copy)
}
