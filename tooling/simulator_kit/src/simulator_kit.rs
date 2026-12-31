//! What the simulators of Zee share: their requests, the commands that they
//! offer to agents, values by their names, and runs for a simulated time.

mod run;
mod values;

use std::io::{self, BufRead as _, Write as _};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

pub use run::{Advance, Run};
pub use values::{described, find_row, name_matches, text_for};

pub type Result<T> = std::result::Result<T, String>;

pub fn read<T: DeserializeOwned>(params: Value) -> Result<T> {
    serde_json::from_value(params).map_err(|error| format!("the request is wrong: {error}"))
}

pub fn write(reply: impl Serialize) -> Result<Value> {
    serde_json::to_value(reply).map_err(|error| error.to_string())
}

/// Something that an agent can ask of a simulator.
#[derive(Serialize)]
pub struct Command {
    pub name: &'static str,
    title: &'static str,
    description: &'static str,
    /// A JSON schema.
    arguments: Value,
    read_only: bool,
}

impl Command {
    /// A command that changes the design. The properties are those of a JSON
    /// schema.
    pub fn new(
        name: &'static str,
        title: &'static str,
        description: &'static str,
        properties: Value,
        required: &[&str],
    ) -> Self {
        Self {
            name,
            title,
            description,
            arguments: json!({
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            }),
            read_only: false,
        }
    }

    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }
}

/// Describes [`Advance`], for a simulator with its own things to watch.
pub fn advance_command(watch: Value) -> Command {
    Command::new(
        "advance",
        "Run for a Time",
        "Runs the simulation for some simulated seconds and then holds it. The result does not \
         depend on how fast the computer is. Gives the last, lowest, highest, average, and RMS \
         value of everything in `watch`, with samples over time.",
        json!({
            "seconds": { "type": "number", "description": "Simulated time. 5 without it." },
            "from_start": {
                "type": "boolean",
                "description": "Resets first, so that the run begins at time zero.",
            },
            "time_limit": {
                "type": "number",
                "description": "Real seconds after which the run gives up. 60 without it, at most \
                                3600.",
            },
            "watch": { "type": "array", "items": watch },
        }),
        &[],
    )
    .read_only()
}

/// A mistake in a design that a check found.
#[derive(Debug, PartialEq, Serialize)]
pub struct Problem {
    pub is_error: bool,
    pub text: String,
}

#[derive(Deserialize)]
struct Request {
    id: Option<u64>,
    method: String,
    #[serde(default)]
    params: Value,
}

/// Reads JSON-RPC requests from the input, one in each line, and answers them in
/// order. Unsaved work is copied after each one, and when the input ends: that
/// is when Zee closes the design, and also when Zee crashes.
pub fn serve<D>(
    answer: impl Fn(&mut Option<D>, &str, Value) -> Result<Value>,
    keep_copy: impl Fn(&mut D, bool) -> Result<()>,
) -> io::Result<()> {
    let keep_copy = |design: &mut Option<D>, is_last: bool| {
        if let Some(Err(error)) = design.as_mut().map(|design| keep_copy(design, is_last)) {
            eprintln!("{error}");
        }
    };
    let mut design = None;
    let mut output = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let Request { id, method, params } = match serde_json::from_str(&line?) {
            Ok(request) => request,
            Err(error) => {
                eprintln!("a line is not a request: {error}");
                continue;
            }
        };
        let reply = answer(&mut design, &method, params);
        if let Some(id) = id {
            let reply = match reply {
                Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Err(message) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32000, "message": message },
                }),
            };
            serde_json::to_writer(&mut output, &reply)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
        keep_copy(&mut design, false);
    }
    keep_copy(&mut design, true);
    Ok(())
}
