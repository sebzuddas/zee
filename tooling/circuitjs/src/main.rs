//! Runs CircuitJS1 for Zee, as a process without a window.
//!
//! It reads JSON-RPC requests from its input, one in each line, and answers
//! them in order. Zee asks for each frame, so the simulation stands still
//! while nobody looks at it.

mod catalogue;
mod circuit;
#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, io, path::PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use circuit::{Circuit, FrameRequest, agent};
use simulator_kit::{Result, read, serve, write};

#[derive(Deserialize)]
struct Open {
    path: PathBuf,
    recovery: PathBuf,
}

#[derive(Deserialize)]
struct Place {
    class: Option<String>,
}

#[derive(Deserialize)]
struct Row {
    part: usize,
    row: usize,
    #[serde(default)]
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
struct SetOption {
    name: String,
    value: f64,
}

#[derive(Deserialize)]
struct Flag {
    is_on: bool,
}

#[derive(Deserialize)]
struct Parts {
    parts: Vec<usize>,
}

#[derive(Deserialize)]
struct Part {
    part: usize,
}

#[derive(Deserialize)]
struct TimeStep {
    seconds: f64,
}

pub(crate) fn answer(circuit: &mut Option<Circuit>, method: &str, params: Value) -> Result<Value> {
    if method == "open" {
        let Open { path, recovery } = read(params)?;
        return write(circuit.insert(Circuit::open(path, &recovery)?).state());
    }
    if method == "catalogue" {
        return write(catalogue::entries().collect::<Vec<_>>());
    }
    if method == "commands" {
        return write(agent::commands());
    }
    if method == "list_part_kinds" {
        let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for entry in catalogue::entries() {
            groups.entry(entry.group).or_default().push(entry.name);
        }
        return write(groups);
    }
    let circuit = circuit.as_mut().ok_or("No circuit is open.")?;
    match method {
        "state" => return write(circuit.state()),
        "frame" => return write(circuit.frame(read::<FrameRequest>(params)?)?),
        "read_circuit" => return circuit.read_circuit(read(params)?),
        "problems" => return write(circuit.problems()),
        "add_parts" => return circuit.add_parts(read(params)?),
        "change_parts" => return circuit.change_parts(read(params)?),
        "remove_parts" => return circuit.remove_parts(&read::<Parts>(params)?.parts),
        "flip_switch" => return circuit.flip_switch(read::<Part>(params)?.part),
        "advance" => return circuit.advance(Some(read(params)?)),
        "advance_on" => return circuit.advance(None),
        "set_time_step" => circuit.set_time_step(read::<TimeStep>(params)?.seconds)?,
        "netlist" => return write(circuit.netlist()),
        "widths" => circuit.set_widths(read::<BTreeMap<char, f64>>(params)?),
        "save" => circuit.save()?,
        "reopen" => circuit.reopen(read::<Flag>(params)?.is_on)?,
        "recover" => circuit.recover(read::<Flag>(params)?.is_on)?,
        "run" => circuit.set_running(read::<Flag>(params)?.is_on),
        "reset" => circuit.reset(),
        "undo" => circuit.undo()?,
        "redo" => circuit.redo()?,
        "place" => circuit.place(read::<Place>(params)?.class.as_deref())?,
        "select" => circuit.select(&read::<Vec<usize>>(params)?),
        "select_all" => circuit.select_all(),
        "delete" => circuit.delete()?,
        "duplicate" => circuit.duplicate()?,
        "set_value" => {
            let Row { part, row, text } = read(params)?;
            circuit.set_value(part, row, &text)?;
        }
        "add_slider" => {
            let Row { part, row, .. } = read(params)?;
            circuit.add_slider(part, row)?;
        }
        "remove_slider" => circuit.remove_slider(read::<Numbered>(params)?.index)?,
        "slide" => {
            let Slide {
                index,
                position,
                is_first,
            } = read(params)?;
            circuit.slide(index, position, is_first)?;
        }
        "add_scope" => circuit.add_scope(read::<Numbered>(params)?.index)?,
        "remove_scope" => circuit.remove_scope(read::<Numbered>(params)?.index)?,
        "scale_scope" => {
            let Numbered { index, is_longer } = read(params)?;
            circuit.scale_scope(index, is_longer)?;
        }
        "set_option" => {
            let SetOption { name, value } = read(params)?;
            circuit.set_option(&name, value)?;
        }
        _ => return Err(format!("There is no command named {method}.")),
    }
    Ok(json!({}))
}

fn main() -> io::Result<()> {
    serve(answer, Circuit::keep_copy)
}
