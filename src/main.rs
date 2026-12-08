// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! sigmaos-ucf — update conffiles with three-way merge.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use sigmaos_ucf::{process, Action, UcfError};

fn usage() -> ! {
    eprintln!(
        "usage: sigmaos-ucf [options] <conffile> <new-version> [dist-version]\n\
         \x20 options:\n\
         \x20  --force     overwrite installed file unconditionally\n\
         \x20  --dry-run   report action without writing\n\
         \x20  -h          this help\n\
         \x20 actions: install-new | no-action | keep-modified | merge | force"
    );
    std::process::exit(2);
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut force = false;
    let mut dry = false;
    let mut pos: Vec<String> = Vec::new();
    for a in &args {
        match a.as_str() {
            "--force" => force = true,
            "--dry-run" => dry = true,
            "-h" | "--help" => usage(),
            _ if a.starts_with('-') => usage(),
            _ => pos.push(a.clone()),
        }
    }
    if pos.len() < 2 {
        usage();
    }
    let conf = PathBuf::from(&pos[0]);
    let new = PathBuf::from(&pos[1]);
    let dist = pos.get(2).map(PathBuf::from);

    match process(&conf, &new, dist.as_deref(), force) {
        Ok((action, content)) => {
            let name = action_name(action);
            match action {
                Action::NoAction => println!("{name}: {}", conf.display()),
                Action::KeepModified => {
                    println!("{name}: {} (local modifications kept)", conf.display())
                }
                _ => {
                    if let Some(c) = content {
                        if dry {
                            println!("{name}: {} (dry-run, {} bytes)", conf.display(), c.len());
                        } else {
                            match std::fs::write(&conf, c) {
                                Ok(()) => println!("{name}: {}", conf.display()),
                                Err(e) => {
                                    eprintln!("sigmaos-ucf: cannot write {}: {e}", conf.display());
                                    return ExitCode::FAILURE;
                                }
                            }
                        }
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Err(UcfError::Missing(p)) => {
            eprintln!("sigmaos-ucf: {p}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("sigmaos-ucf: {e}");
            ExitCode::FAILURE
        }
    }
}

fn action_name(a: Action) -> &'static str {
    match a {
        Action::InstallNew => "install-new",
        Action::NoAction => "no-action",
        Action::KeepModified => "keep-modified",
        Action::Merge => "merge",
        Action::Force => "force",
    }
}
