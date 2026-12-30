//! What an agent can do with a circuit. It places parts by coordinates and
//! names their values, where a person uses the mouse and the panel.

use serde::Deserialize;
use serde_json::{Map, Value, json};
use simulator_kit::{
    Advance, Command, Problem, Run, advance_command, described, find_row, name_matches, text_for,
};

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddParts {
    parts: Vec<NewPart>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewPart {
    kind: String,
    from: [i32; 2],
    to: Option<[i32; 2]>,
    #[serde(default)]
    values: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeParts {
    parts: Vec<ChangedPart>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangedPart {
    part: usize,
    from: Option<[i32; 2]>,
    to: Option<[i32; 2]>,
    #[serde(default)]
    values: Map<String, Value>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReadCircuit {
    /// Only this part, with what can be chosen for its values.
    part: Option<usize>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Quantity {
    Voltage,
    Current,
    Power,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    part: usize,
    quantity: Quantity,
    /// The voltage of this pin against ground, instead of across the part.
    pin: Option<usize>,
}

pub fn commands() -> Vec<Command> {
    let point = |description: &str| {
        json!({
            "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2,
            "description": description,
        })
    };
    let part = json!({ "type": "integer", "description": "Its number in `read_circuit`." });
    let values = json!({
        "type": "object",
        "description": "Values by their names in `read_circuit`, such as {\"Resistance\": \"4.7k\"}.",
    });
    vec![
        Command::new(
            "read_circuit",
            "Read Circuit",
            "Lists every part with its values, where its pins are, and the voltages and currents \
             now. Parts whose pins have the same `net` are connected. With `part`, only that one, \
             and what can be chosen for its values.",
            json!({ "part": part }),
            &[],
        )
        .read_only(),
        Command::new(
            "list_part_kinds",
            "List Kinds of Parts",
            "Names every kind of part that `add_parts` can place, in groups.",
            json!({}),
            &[],
        )
        .read_only(),
        Command::new(
            "add_parts",
            "Add Parts and Wires",
            "Places parts in one step. A part goes from its first pin to its second one, and pins \
             at the same point are connected. Coordinates are on a grid of 16, with y down; a part \
             needs 64 or more between its pins. The reply tells where all pins are, which matters \
             for parts with more than two.",
            json!({ "parts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "kind": {
                            "type": "string",
                            "description": "As `list_part_kinds` names it, such as Resistor, Wire, or Ground.",
                        },
                        "from": point("The first pin. For a voltage source, the negative one."),
                        "to": point("The other end. Without it, the usual size and direction."),
                        "values": values,
                    },
                    "required": ["kind", "from"],
                    "additionalProperties": false,
                },
            } }),
            &["parts"],
        ),
        Command::new(
            "change_parts",
            "Change Parts",
            "Sets values of parts or moves their ends, in one step.",
            json!({ "parts": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "part": part,
                        "from": point("Where the first end goes."),
                        "to": point("Where the second end goes."),
                        "values": values,
                    },
                    "required": ["part"],
                    "additionalProperties": false,
                },
            } }),
            &["parts"],
        ),
        Command::new(
            "remove_parts",
            "Remove Parts",
            "Removes parts and wires. The parts after them get lower numbers.",
            json!({ "parts": { "type": "array", "items": { "type": "integer" } } }),
            &["parts"],
        ),
        Command::new(
            "flip_switch",
            "Flip Switch",
            "Opens or closes a switch, or changes a logic input.",
            json!({ "part": part }),
            &["part"],
        ),
        Command::new(
            "set_time_step",
            "Set Time Step",
            "Sets how long a step of the simulation is, in seconds. It has to be a small part of \
             the fastest change in the circuit: a hundredth of a period, or of a time constant.",
            json!({ "seconds": { "type": "number" } }),
            &["seconds"],
        ),
        Command::new(
            "add_scope",
            "Add Scope",
            "Shows the person a scope with the voltage and the current of a part.",
            json!({ "index": part }),
            &["index"],
        ),
        advance_command(json!({
            "type": "object",
            "properties": {
                "part": part,
                "quantity": { "enum": ["voltage", "current", "power"] },
                "pin": {
                    "type": "integer",
                    "description": "Measures the voltage of this pin against ground, instead of \
                                    across the part. The first pin is 0.",
                },
            },
            "required": ["part", "quantity"],
            "additionalProperties": false,
        })),
        Command::new(
            "reset",
            "Reset",
            "Goes back to time zero and lets the circuit run.",
            json!({}),
            &[],
        )
        .read_only(),
    ]
}

fn class_of(kind: &str) -> Result<&'static str> {
    let mut entries = catalogue::entries();
    entries
        .find(|entry| name_matches(entry.name, kind) || name_matches(entry.class, kind))
        .map(|entry| entry.class)
        .ok_or_else(|| {
            format!("There is no kind of part named “{kind}”. `list_part_kinds` names all.")
        })
}

fn set_named(session: &mut Session, part: usize, values: &Map<String, Value>) -> Result<()> {
    for (name, value) in values {
        // A value can bring others or take them away, as a waveform does.
        let rows = rows_of(session, part)?;
        let row = find_row(&rows, name)?;
        let text = text_for(row, value)?;
        let index = row["row"].as_u64().unwrap_or_default() as usize;
        set_row(session, part, index, &text)?;
    }
    Ok(())
}

fn rows_of(session: &Session, part: usize) -> Result<Vec<Value>> {
    let element = session.sim.get_elm(part);
    let element = element.ok_or_else(|| format!("There is no part {part}."))?;
    values_of(element)
        .into_iter()
        .map(simulator_kit::write)
        .collect()
}

impl Circuit {
    /// Runs a change of several parts as one step. If any part of it fails,
    /// nothing changes.
    fn change_all(&mut self, change: impl FnOnce(&mut Session) -> Result<()>) -> Result<()> {
        let undo = self.session.editor.undo_stack.len();
        let redo = self.session.editor.redo_stack.clone();
        let before = self.session.dump();
        let mut failed = None;
        self.change(|session| {
            failed = change(session).err();
            Ok(())
        })?;
        let Some(error) = failed else {
            return Ok(());
        };
        if self.session.dump() != before {
            self.session.undo();
            self.revision -= 1;
        }
        self.session.editor.undo_stack.truncate(undo);
        self.session.editor.redo_stack = redo;
        Err(error)
    }

    pub fn add_parts(&mut self, AddParts { parts }: AddParts) -> Result<Value> {
        let first = self.session.element_count();
        self.change_all(|session| {
            for part in &parts {
                let class = class_of(&part.kind)?;
                let [x, y] = part.from;
                let [to_x, to_y] = match part.to {
                    Some(to) => to,
                    None => {
                        let [across, down] = usual_size(class);
                        [x + across as i32, y + down as i32]
                    }
                };
                let added = Editor::add_element(&mut session.sim, class, x, y)
                    .ok_or_else(|| format!("{} cannot be placed.", part.kind))?;
                if !Editor::finish_add(&mut session.sim, added, to_x, to_y) {
                    return Err(format!(
                        "{} from {:?} to {:?} has no room. Put its ends farther apart.",
                        part.kind,
                        part.from,
                        [to_x, to_y]
                    ));
                }
                set_named(session, added, &part.values)?;
            }
            Ok(())
        })?;
        if first == 0 {
            self.session.render(&mut self.metrics);
            self.session.zoom_to_fit();
        }
        self.session.advance_analysis();
        let added = first..self.session.element_count();
        let parts: Result<Vec<_>> = added.map(|part| self.described_part(part, false)).collect();
        Ok(json!({ "parts": parts?, "problems": self.problems() }))
    }

    pub fn change_parts(&mut self, ChangeParts { parts }: ChangeParts) -> Result<Value> {
        self.change_all(|session| {
            for part in &parts {
                let element = session.sim.get_elm_mut(part.part);
                let element = element.ok_or_else(|| format!("There is no part {}.", part.part))?;
                for (end, at) in [part.from, part.to].into_iter().enumerate() {
                    let Some([x, y]) = at else {
                        continue;
                    };
                    let is_there = {
                        let base = element.base();
                        let now = if end == 0 {
                            [base.x, base.y]
                        } else {
                            [base.x2, base.y2]
                        };
                        now == [x, y]
                    };
                    if !is_there && !element.move_point(end, x, y) {
                        return Err(format!("Part {} has no room there.", part.part));
                    }
                }
                set_named(session, part.part, &part.values)?;
            }
            Ok(())
        })?;
        self.session.advance_analysis();
        let parts = parts.iter();
        let parts: Result<Vec<_>> = parts
            .map(|part| self.described_part(part.part, false))
            .collect();
        Ok(json!({ "parts": parts?, "problems": self.problems() }))
    }

    pub fn remove_parts(&mut self, parts: &[usize]) -> Result<Value> {
        let count = self.session.element_count();
        if let Some(part) = parts.iter().find(|part| **part >= count) {
            return Err(format!("There is no part {part}."));
        }
        let selected = Editor::selection(&self.session.sim);
        self.select(parts);
        let deleted = self.delete();
        if deleted.is_err() {
            self.select(&selected);
        }
        deleted?;
        Ok(json!({ "parts": self.session.element_count(), "problems": self.problems() }))
    }

    pub fn flip_switch(&mut self, part: usize) -> Result<Value> {
        let revision = self.revision;
        self.change(|session| {
            let element = session.sim.get_elm_mut(part);
            element
                .ok_or_else(|| format!("There is no part {part}."))?
                .toggle();
            Ok(())
        })?;
        if self.revision == revision {
            return Err(format!("Part {part} is not a switch."));
        }
        self.described_part(part, false)
    }

    pub fn set_time_step(&mut self, seconds: f64) -> Result<()> {
        self.change(|session| {
            let is_set = seconds.is_finite() && session.set_option("max_time_step", seconds);
            is_set
                .then_some(())
                .ok_or_else(|| format!("The time step cannot be {seconds}."))
        })
    }

    fn described_part(&self, part: usize, with_choices: bool) -> Result<Value> {
        let element = self.session.sim.get_elm(part);
        let element = element.ok_or_else(|| format!("There is no part {part}."))?;
        let base = element.base();
        let (values, choices) = described(&rows_of(&self.session, part)?);
        let pins = (0..element.post_count()).map(|pin| {
            let at = element.post(pin);
            json!({
                "at": [at.x, at.y],
                "net": base.nodes.get(pin),
                "voltage": base.volts.get(pin).copied().map(digits),
            })
        });
        let mut shown = json!({
            "part": part,
            "name": catalogue::spaced(&element.display_name()),
            "from": [base.x, base.y],
            "to": [base.x2, base.y2],
            "values": values,
            "pins": pins.collect::<Vec<_>>(),
            "current": digits(element.get_current()),
        });
        if with_choices {
            shown["choices"] = choices;
            let readings = editor::info_lines(&self.session.sim, Some(part), false);
            shown["readings"] = json!(readings);
        }
        Ok(shown)
    }

    pub fn read_circuit(&mut self, ReadCircuit { part }: ReadCircuit) -> Result<Value> {
        self.session.advance_analysis();
        if let Some(part) = part {
            return self.described_part(part, true);
        }
        let parts = 0..self.session.element_count();
        let parts: Result<Vec<_>> = parts.map(|part| self.described_part(part, false)).collect();
        let sliders = self.session.sim.adjustables.iter();
        Ok(json!({
            "time": digits(self.session.time()),
            "time_step": self.session.option("max_time_step"),
            "is_running": self.session.running(),
            "parts": parts?,
            "scopes": self.session.scope_count(),
            "sliders": sliders.map(|it| it.slider_text.as_str()).collect::<Vec<_>>(),
            "problems": self.problems(),
        }))
    }

    pub fn problems(&mut self) -> Vec<Problem> {
        self.session.advance_analysis();
        let sim = &self.session.sim;
        let mut problems = Vec::new();
        if let Some(reason) = &sim.st.stop_message {
            problems.push(Problem {
                is_error: true,
                text: format!("The simulation stopped: {reason}"),
            });
        }
        problems.extend(sim.bad_connection_list.iter().map(|at| Problem {
            is_error: true,
            text: format!(
                "The pin at [{}, {}] touches a part but is not connected to it. Wires connect \
                 only at their ends.",
                at.x, at.y
            ),
        }));
        let mut ends: BTreeMap<(i32, i32), Vec<usize>> = BTreeMap::new();
        for (part, element) in sim.elms.iter().enumerate() {
            for pin in 0..element.post_count() {
                let at = element.post(pin);
                ends.entry((at.x, at.y)).or_default().push(part);
            }
        }
        for ((x, y), parts) in ends {
            let is_bad = sim
                .bad_connection_list
                .iter()
                .any(|it| (it.x, it.y) == (x, y));
            if let ([part], false) = (&parts[..], is_bad) {
                let name = sim.get_elm(*part).map(|part| part.display_name());
                let name = catalogue::spaced(&name.unwrap_or_default());
                problems.push(Problem {
                    is_error: false,
                    text: format!("Nothing is connected at [{x}, {y}] to part {part}, {name}."),
                });
            }
        }
        problems
    }

    /// Begins a run, or goes on with it. A canvas can show the circuit between
    /// the slices.
    pub fn advance(&mut self, request: Option<Advance<Watch>>) -> Result<Value> {
        let mut run = match request {
            Some(request) => {
                let is_interrupted = self.session.running() || self.run_revision != self.revision;
                if let Some(run) = self.run.as_ref().filter(|_| !is_interrupted) {
                    run.check_is_free()?;
                }
                for watch in &request.watch {
                    let element = self.session.sim.get_elm(watch.part);
                    let element =
                        element.ok_or_else(|| format!("There is no part {}.", watch.part))?;
                    if watch.pin.is_some_and(|pin| pin >= element.post_count()) {
                        return Err(format!("Part {} has no such pin.", watch.part));
                    }
                }
                if request.from_start {
                    self.session.reset();
                }
                self.session.set_running(false);
                self.run_revision = self.revision;
                Run::new(request, self.session.time())?
            }
            None => self.run.take().ok_or("There is no run to go on with.")?,
        };
        if self.session.running() || self.run_revision != self.revision {
            run.stop("The person ran or changed the circuit.".into());
        }
        self.session.advance_analysis();
        run.begin_slice();
        self.session.set_running(true);
        while run.has_time() {
            let sim = &mut self.session.sim;
            if let Some(reason) = &sim.st.stop_message {
                run.stop(format!("The simulation stopped: {reason}"));
                break;
            }
            // A step that has to be repeated with a shorter time needs the rest
            // of its group.
            let steps = if sim.st.adjust_time_step { 64 } else { 1 };
            let left = (run.rest() / sim.st.time_step).ceil().clamp(1., 64.) as u32;
            let before = sim.st.t;
            sim.run_circuit(steps.min(left));
            if sim.st.t <= before && sim.st.stop_message.is_none() {
                run.stop("The time stands still, because the circuit is empty.".into());
                break;
            }
            let values = run.watch.iter().map(|watch| {
                let element = sim.get_elm(watch.part);
                element.map_or(0., |element| match (watch.quantity, watch.pin) {
                    (Quantity::Voltage, Some(pin)) => element.get_post_voltage(pin),
                    (Quantity::Voltage, None) => element.get_voltage_diff(),
                    (Quantity::Current, _) => element.get_current(),
                    (Quantity::Power, _) => element.get_power(),
                })
            });
            let values: Vec<_> = values.collect();
            run.record(sim.st.t, values.into_iter());
        }
        self.session.set_running(false);
        if !run.is_over() {
            self.run = Some(run);
            return Ok(json!({ "is_done": false }));
        }
        let results = run.results(|watch| {
            let element = self.session.sim.get_elm(watch.part);
            let name = element.map(|element| catalogue::spaced(&element.display_name()));
            let (quantity, unit) = match watch.quantity {
                Quantity::Voltage => ("voltage", "V"),
                Quantity::Current => ("current", "A"),
                Quantity::Power => ("power", "W"),
            };
            let mut shown = json!({
                "part": watch.part, "name": name, "quantity": quantity, "unit": unit,
            });
            if let Some(pin) = watch.pin {
                shown["pin"] = json!(pin);
            }
            shown
        });
        Ok(results)
    }
}

/// Six digits, which is more than a simulation is right by.
fn digits(value: f64) -> f64 {
    format!("{value:.5e}").parse().unwrap_or(value)
}
