//! `stockbridge` (host runs and tests; on the camera it is `shell stockbridge`).

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("query") {
        return match stockbridge::query(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("stockbridge: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let cfg = match stockbridge::parse_args(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("stockbridge: {e}\nusage: {}", stockbridge::USAGE);
            return ExitCode::from(2);
        }
    };
    match stockbridge::run(cfg) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("stockbridge: {e}");
            ExitCode::FAILURE
        }
    }
}
