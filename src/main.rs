// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! sigmaos-ucf — update conffiles with three-way merge.
//!
//! Thin wrapper over the library port of the reference ucf script:
//! all option parsing, prompting, md5 registry handling, and file
//! operations live in `sigmaos_ucf::run`.

use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    // args are the raw CLI operands — getopt permutes them; argv0 is
    // only used for "$0: line N: cmd: not found" diagnostics.
    let args: Vec<String> = env::args().skip(1).collect();
    let argv0 = env::args().next().unwrap_or_else(|| "sigmaos-ucf".into());
    ExitCode::from(sigmaos_ucf::run(&args, "sigmaos-ucf", &argv0) as u8)
}
