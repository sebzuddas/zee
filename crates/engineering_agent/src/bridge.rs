use std::{
    io::{self, Write as _},
    net::Shutdown,
    path::Path,
};

use anyhow::{Context as _, Result};
use net::UnixStream;
use serde_json::json;

use crate::outside::Address;

/// Names the conversation that a bridge belongs to.
pub(crate) const TOKEN_VARIABLE: &str = "ZEE_AGENT_TOKEN";

/// Connects the standard input and output of this process to the server in the
/// running Zee. Agents start their servers as programs, and this is the program.
/// Without a socket, it belongs to an agent outside Zee.
pub fn run_bridge(socket: Option<&Path>) -> Result<()> {
    let (socket, token) = match socket {
        Some(socket) => (socket.to_path_buf(), std::env::var(TOKEN_VARIABLE).ok()),
        None => {
            let address = Address::read(paths::data_dir())?;
            (address.socket, Some(address.token))
        }
    };
    let mut stream = UnixStream::connect(socket).context("Zee is not running any more")?;
    if let Some(token) = token {
        let folder = std::env::current_dir()?.canonicalize()?;
        let introduction = json!({
            "jsonrpc": "2.0",
            "method": context_server::listener::INTRODUCTION,
            "params": { "token": token, "folder": folder },
        });
        writeln!(stream, "{introduction}")?;
    }
    let mut requests = stream.try_clone()?;
    std::thread::spawn(move || {
        if let Err(error) = io::copy(&mut io::stdin().lock(), &mut requests) {
            eprintln!("could not pass a request to Zee: {error}");
        }
        // The agent has closed the server. Replies that are under way still
        // arrive, and then Zee closes the other direction.
        if let Err(error) = requests.shutdown(Shutdown::Write) {
            eprintln!("could not close the connection to Zee: {error}");
        }
    });
    let mut output = io::stdout().lock();
    let mut buffer = [0; 16 * 1024];
    loop {
        let count = io::Read::read(&mut stream, &mut buffer)?;
        let Some(reply) = buffer.get(..count).filter(|reply| !reply.is_empty()) else {
            return Ok(());
        };
        output.write_all(reply)?;
        output.flush()?;
    }
}
