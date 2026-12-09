// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! sigmaos-ucf — update configuration files with conffile-like handling.
//!
//! Thin wrapper over the library port of the reference ucf script:
//! all option parsing, prompting, md5 registry handling, and file
//! operations live in `sigmaos_ucf::run`.

use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let argv0 = env::args().next().unwrap_or_else(|| "sigmaos-ucf".into());
    // $progname is basename "$0" in the reference script
    let progname = argv0.rsplit('/').next().unwrap_or(&argv0).to_string();
    let args: Vec<String> = env::args().skip(1).collect();
    ExitCode::from(sigmaos_ucf::run(&args, &progname, &argv0) as u8)
}
