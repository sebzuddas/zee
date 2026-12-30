//! Calculates controllers, wings, propellers, and heat for Zee, as a process
//! without a window.
//!
//! It reads JSON-RPC requests from its input, one in each line, and answers
//! them in order. The kind of study follows from the extension of its file.

mod chart;
mod control;
mod document;
mod fields;
mod flow;
mod heat;
mod numbers;
#[cfg(test)]
mod tests;

use std::{io, path::PathBuf};

use serde::Deserialize;
use serde_json::Value;

use document::{Document, Study};
use simulator_kit::serve;
pub use simulator_kit::{Result, read, write};

#[derive(Deserialize)]
struct Open {
    path: PathBuf,
    recovery: PathBuf,
    /// The file with the materials that a person defined.
    #[serde(default)]
    materials: Option<PathBuf>,
}

fn open(params: Value) -> Result<Box<dyn Study>> {
    let Open {
        path,
        recovery,
        materials,
    } = read(params)?;
    heat::use_materials(materials);
    let extension = path.extension().and_then(|extension| extension.to_str());
    Ok(match extension.unwrap_or_default() {
        "control" => Box::new(Document::<control::Design>::open(path, &recovery)?),
        "wing" => Box::new(Document::<flow::Wing>::open(path, &recovery)?),
        "propeller" => Box::new(Document::<flow::Propeller>::open(path, &recovery)?),
        "heat" => Box::new(Document::<heat::Design>::open(path, &recovery)?),
        _ => return Err(format!("{} is not a study.", path.display())),
    })
}

fn answer(study: &mut Option<Box<dyn Study>>, method: &str, params: Value) -> Result<Value> {
    if method == "open" {
        return study.insert(open(params)?).answer("state", Value::Null);
    }
    let study = study.as_mut().ok_or("No study is open.")?;
    study.answer(method, params)
}

fn main() -> io::Result<()> {
    serve(answer, |study, is_last| study.keep_copy(is_last))
}
