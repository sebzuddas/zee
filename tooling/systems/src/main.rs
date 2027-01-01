//! Keeps the model of a system and its documents in step for Zee, as a process
//! without a window.
//!
//! It reads JSON-RPC requests from its input, one in each line, and answers them in
//! order.

mod breakdown;
mod draft;
mod evidence;
mod files;
mod model;
mod page;
mod system;
#[cfg(test)]
mod tests;

use std::{
    env, io,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use serde_json::Value;
use simulator_kit::{Result, read, serve};

use system::System;

const LIBRARY_VARIABLE: &str = "ZEE_SYSML_LIBRARY";

#[derive(Deserialize)]
struct Open {
    path: PathBuf,
    recovery: PathBuf,
}

/// The standard library of SysML is installed as files beside the program.
fn library() -> Result<PathBuf> {
    if let Some(folder) = env::var_os(LIBRARY_VARIABLE) {
        return Ok(folder.into());
    }
    // Zee can start the program through a link.
    let program = env::current_exe().and_then(|it| it.canonicalize());
    let program = program.map_err(|error| format!("could not find the program: {error}"))?;
    let folder = program
        .parent()
        .unwrap_or(Path::new("."))
        .join("sysml-library");
    match folder.is_dir() {
        true => Ok(folder),
        false => Err(format!(
            "The standard library of SysML is missing at {}.",
            folder.display()
        )),
    }
}

fn answer(system: &mut Option<System>, method: &str, params: Value) -> Result<Value> {
    if method == "open" {
        let Open { path, recovery } = read(params)?;
        let opened = System::open(path, &recovery, &library()?)?;
        return system.insert(opened).answer("state", Value::Null);
    }
    let system = system.as_mut().ok_or("No system is open.")?;
    system.answer(method, params)
}

fn main() -> io::Result<()> {
    serve(answer, |system, is_last| system.keep_copy(is_last))
}
