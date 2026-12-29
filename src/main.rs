mod bench;
mod cli;
mod ipc;
mod json;
mod mcp;
use std::{io::Write, process::ExitCode};
fn main() -> ExitCode {
    match cli::dispatch() {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "{err}");
            ExitCode::FAILURE
        }
    }
}
