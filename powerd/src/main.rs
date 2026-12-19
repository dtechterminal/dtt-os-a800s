//! `powerd` on the camera; the command line is [`powerd::cli`].

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    powerd::cli::main(&args)
}
