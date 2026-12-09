// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! ucf — update configuration files with conffile-like handling.
//!
//! Faithful port of the reference `ucf` shell script (ucf 3.00):
//! `ucf [options] new_file destination` / `ucf -p destination`.
//! State lives in `$state-dir/hashfile` (+ `.0`–`.7` rotations) and
//! `$state-dir/cache/`; decisions are driven by md5sums of the new,
//! installed, and historically-seen file versions.
//!
//! Like the reference, byte-exact utilities (`getopt`, `readlink`,
//! `dpkg-divert`, `md5sum`, `grep`, `diff`, `cp -p`, …) are delegated to
//! the same external commands so output and filesystem effects match.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const PROG_VERSION: &str = "Revision: 3.00 ";
const HASH_KEEP: usize = 7; // hashfile.0 .. hashfile.6 rotated to .1 .. .7

// ---------------------------------------------------------------------
// small helpers mirroring shell builtins / $()
// ---------------------------------------------------------------------

/// Run a command, returning (stdout with trailing newlines stripped —
/// `$()` semantics, exit status). stderr is inherited, matching the
/// shell's command-substitution behaviour.
fn cmd_out(args: &[&str]) -> (String, i32) {
    cmd_out_stdin("", args)
}

/// Run a command with piped stdin; stdout captured ($() semantics),
/// stderr inherited.
fn cmd_out_stdin(input: &str, args: &[&str]) -> (String, i32) {
    let prog = args[0];
    let mut child = match Command::new(prog)
        .args(&args[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return (String::new(), 127),
    };
    if let Some(mut w) = child.stdin.take() {
        let _ = w.write_all(input.as_bytes());
    }
    let out = child
        .wait_with_output()
        .unwrap_or_else(|_| std::process::Output {
            status: std::process::ExitStatus::default(),
            stdout: Vec::new(),
            stderr: Vec::new(),
        });
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    while s.ends_with('\n') {
        s.pop();
    }
    (s, out.status.code().unwrap_or(1))
}

/// Run a command inheriting all stdio; returns exit status (set -e model:
/// callers decide whether a nonzero status is fatal).
fn cmd_run(args: &[&str]) -> i32 {
    match Command::new(args[0]).args(&args[1..]).status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(_) => 127,
    }
}

/// Run a command with stdout redirected to our stderr (`>&2`),
/// stderr inherited. Returns exit status.
fn cmd_out_err(args: &[&str]) -> i32 {
    match Command::new(args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
    {
        Ok(o) => {
            let _ = std::io::stderr().write_all(&o.stdout);
            o.status.code().unwrap_or(1)
        }
        Err(_) => 127,
    }
}

fn eprint_msg(prog: &str, msg: &str) {
    let _ = writeln!(std::io::stderr(), "{prog}: {msg}");
}

fn eprint_line(msg: &str) {
    let _ = writeln!(std::io::stderr(), "{msg}");
}

fn print_line(msg: &str) {
    let _ = writeln!(std::io::stdout(), "{msg}");
}

fn print_err_raw(msg: &str) {
    let _ = write!(std::io::stderr(), "{msg}");
}

/// `$(echo "${VAR:-}")` — env var or empty string.
fn env_get(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

fn file_exists(p: &str) -> bool {
    Path::new(p).exists()
}

fn is_dir(p: &str) -> bool {
    Path::new(p).is_dir()
}

fn is_file(p: &str) -> bool {
    Path::new(p).is_file()
}

fn file_nonempty(p: &str) -> bool {
    Path::new(p)
        .metadata()
        .map(|m| m.len() > 0)
        .unwrap_or(false)
}

fn is_symlink(p: &str) -> bool {
    std::fs::symlink_metadata(p)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

fn is_executable(p: &str) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        Path::new(p).exists()
    }
}

/// test(1)-style flag check for flags std can't express (-w, -x via access).
fn test_flag(flag: &str, p: &str) -> bool {
    cmd_out(&["test", flag, p]).1 == 0
}

fn basename(p: &str) -> String {
    p.rsplit('/').next().unwrap_or(p).to_string()
}

fn dirname(p: &str) -> String {
    match p.rfind('/') {
        None => ".".to_string(),
        Some(0) => "/".to_string(),
        Some(i) => p[..i].to_string(),
    }
}

/// perl `\Q...\E` (quotemeta): backslash-escape every non-word byte.
/// Works on raw bytes so non-UTF-8 paths match perl's byte semantics.
fn quotemeta(s: &str) -> String {
    let mut out: Vec<u8> = Vec::with_capacity(s.len() * 2);
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' {
            out.push(b);
        } else {
            out.push(b'\\');
            out.push(b);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// awk '{print $1}' — first whitespace-separated field of each line.
fn awk_first_field(text: &str) -> String {
    text.lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
fn md5_of(path: &str) -> String {
    let (out, _) = cmd_out(&["md5sum", path]);
    awk_first_field(&out)
}

/// md5sum "$f" | awk '{print $1}' — first field of first line.
fn md5_first(path: &str) -> String {
    let (out, _) = cmd_out(&["md5sum", path]);
    out.lines()
        .next()
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or("")
        .to_string()
}

// ---------------------------------------------------------------------
// getopt output parser (getopt prints shell-quoted words)
// ---------------------------------------------------------------------

/// Split getopt's output into words: bare chars, 'literal' runs, and \x
/// escapes outside quotes (the '\'' idiom for embedded single quotes).
fn parse_getopt_output(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut i = 0;
    let mut in_quote = false;
    while i < b.len() {
        let c = b[i];
        if in_quote {
            if c == b'\'' {
                in_quote = false;
            } else {
                cur.push(c as char);
            }
            i += 1;
            continue;
        }
        match c {
            b' ' | b'\t' | b'\n' => {
                if has {
                    words.push(std::mem::take(&mut cur));
                    has = false;
                }
                i += 1;
            }
            b'\'' => {
                in_quote = true;
                has = true;
                i += 1;
            }
            b'\\' => {
                if i + 1 < b.len() {
                    cur.push(b[i + 1] as char);
                    i += 2;
                } else {
                    i += 1;
                }
                has = true;
            }
            _ => {
                cur.push(c as char);
                has = true;
                i += 1;
            }
        }
    }
    if has {
        words.push(cur);
    }
    words
}

// ---------------------------------------------------------------------
// usage text (verbatim from the reference script)
// ---------------------------------------------------------------------

fn usage(progname: &str) -> String {
    format!(
        "Debian GNU/Linux {progname} {PROG_VERSION}.\n\
         \x20          Copyright (C) 2002-2005 Manoj Srivastava.\n\
         This is free software; see the GNU General Public Licence for copying\n\
         conditions.  There is NO warranty.\n\
         \n\
         Usage: {progname}  [options] new_file  destination\n\
         Options:\n\
         \x20    -h,     --help          print this message\n\
         \x20    -s foo, --src-dir  foo  Set the src dir (historical md5sums live here)\n\
         \x20            --sum-file bar  Force the historical md5sums to be read from\n\
         \x20                            this file.  Overrides any setting of --src-dir.\n\
         \x20    -d[n], --debug=[n]      Set the Debug level to N. Please note there must\n\
         \x20                            be no spaces before the debug level\n\
         \x20    -n,     --no-action     Dry run. No action is actually taken.\n\
         \x20    -P foo, --package foo   Don't follow dpkg-divert diversions by package foo.\n\
         \x20    -v,     --verbose       Make the script verbose\n\
         \x20            --three-way     Register this file in the cache, and turn on the\n\
         \x20                            diff3 option allowing the merging of maintainer\n\
         \x20                            changes into a (potentially modified) local\n\
         \x20                            configuration file. )\n\
         \x20            --state-dir bar Set the state directory to bar instead of the\n\
         \x20                            default '/var/lib/ucf'. Used mostly for testing.\n\
         \x20            --debconf-ok    Indicate that it is ok for ucf to use an already\n\
         \x20                            running debconf instance for prompting.\n\
         \x20            --debconf-template bar\n\
         \x20                            Specify an alternate, caller-provided debconf\n\
         \x20                            template to use for prompting.\n\
         Usage: {progname}  -p  destination\n\
         \x20    -p,     --purge         Remove any reference to destination from records\n\
         \n\
         By default, the directory the new_file lives in is assumed to be the src-dir,\n\
         which is where we look for any historical md5sums.\n\
         \n"
    )
}

// ---------------------------------------------------------------------
// the port
// ---------------------------------------------------------------------

/// What `$action` expands to: withecho (verbose exec), echo (dry run).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Withecho,
    Echo,
}

impl Action {
    /// `$action cmd args...` — withecho prints the command line to stderr
    /// then executes; echo prints it to stdout only.
    fn run(self, args: &[String]) -> i32 {
        let line = args.join(" ");
        match self {
            Action::Withecho => {
                eprint_line(&line);
                let v: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                cmd_run(&v)
            }
            Action::Echo => {
                print_line(&line);
                0
            }
        }
    }
}

pub struct Ucf {
    progname: String,
    argv0: String,
    docmd_yes: bool,
    action: Action,
    selinux: String,
    debug: i64,
    verbose: bool,
    statedir: String,
    threeway: bool,
    purge: bool,
    debconf_ok_set: bool,
    debconf_ok: bool,
    debconf_already_running: String, // "", "YES", "NO"
    override_template: String,
    opt_package: String,
    opt_source_dir: String,
    opt_old_mdsum_file: String,
    opt_state_dir: String,
    force_conffold: String,
    force_conffnew: String,
    force_conffmiss: String,
    old_mdsum_file: String,
    // resolved
    new_file: String,
    orig_new_file: String,
    dest_file: String,
    safe_dest_file: String,
    source_dir: String,
    cached_file: String,
    old_mdsum_dir: String,
    lastsum: String,
    do_replace_md5sum: bool,
    retain_old: bool,
    newsum: String,
    destsum: String,
    my_pager: String,
    debconf_loaded: bool,
}

impl Ucf {
    fn new(progname: String, argv0: String) -> Self {
        Ucf {
            progname,
            argv0,
            docmd_yes: true,
            action: Action::Withecho,
            selinux: String::new(),
            debug: 0,
            verbose: false,
            statedir: "/var/lib/ucf".to_string(),
            threeway: false,
            purge: false,
            debconf_ok_set: false,
            debconf_ok: false,
            debconf_already_running: String::new(),
            override_template: String::new(),
            opt_package: String::new(),
            opt_source_dir: String::new(),
            opt_old_mdsum_file: String::new(),
            opt_state_dir: String::new(),
            force_conffold: String::new(),
            force_conffnew: String::new(),
            force_conffmiss: String::new(),
            old_mdsum_file: String::new(),
            new_file: String::new(),
            orig_new_file: String::new(),
            dest_file: String::new(),
            safe_dest_file: String::new(),
            source_dir: String::new(),
            cached_file: String::new(),
            old_mdsum_dir: String::new(),
            lastsum: String::new(),
            do_replace_md5sum: false,
            retain_old: false,
            newsum: String::new(),
            destsum: String::new(),
            my_pager: String::new(),
            debconf_loaded: false,
        }
    }

    /// VERBOSE echo — plain stderr, no progname prefix (the reference
    /// script's `echo ... >&2` lines carry no prefix).
    fn v(&self, msg: &str) {
        if self.verbose {
            eprint_line(msg);
        }
    }

    /// Three-way mode: explicit `--three-way`, or the conffile is
    /// diverted — `dpkg-divert --list` reporting it means the
    /// original is recoverable, so a three-way merge is possible.
    fn threeway_on(&self) -> bool {
        if self.threeway {
            return true;
        }
        if self.dest_file.is_empty() {
            return false;
        }
        let (out, rc) = cmd_out(&["dpkg-divert", "--list", &self.dest_file]);
        rc == 0 && !out.is_empty()
    }

    /// setq(): assign after non-empty check; verbose echo.
    fn setq(&mut self, val: &str, what: &str) -> Result<(), i32> {
        if val.is_empty() {
            eprint_msg(&self.progname, &format!("Unable to determine {what}"));
            return Err(1);
        }
        if self.verbose {
            eprint_msg(&self.progname, &format!("{what} is {val}"));
        }
        Ok(())
    }
}

/// Entry point mirroring the whole script. `argv0` is used for
/// command-not-found diagnostics (the shell reports `$0: line: cmd`).
pub fn run(args: &[String], progname: &str, argv0: &str) -> i32 {
    let mut u = Ucf::new(progname.to_string(), argv0.to_string());
    run_inner(&mut u, args)
}

fn run_inner(u: &mut Ucf, args: &[String]) -> i32 {
    // ---- getopt ----
    let mut gargs: Vec<String> = vec![
        "getopt".into(),
        "-a".into(),
        "-o".into(),
        "hs:d::D::npP:Zv".into(),
        "-n".into(),
        u.progname.clone(),
        "--long".into(),
        "help,src-dir:,sum-file:,dest-dir:,debug::,DEBUG::,no-action,package:,purge,verbose,three-way,debconf-ok,debconf-template:,state-dir:".into(),
        "--".into(),
    ];
    gargs.extend(args.iter().cloned());
    let gargs_ref: Vec<&str> = gargs.iter().map(|s| s.as_str()).collect();
    let (temp, grc) = cmd_out(&gargs_ref);
    if grc != 0 {
        return grc;
    }
    let words = parse_getopt_output(&temp);
    // eval set -- "$TEMP" → option loop
    let mut i = 0;
    let mut positional: Vec<String> = Vec::new();
    while i < words.len() {
        let w = &words[i];
        match w.as_str() {
            "-h" | "--help" => {
                print_err_raw(&usage(&u.progname));
                return 0;
            }
            "-n" | "--no-action" => {
                u.action = Action::Echo;
                u.docmd_yes = false;
                i += 1;
            }
            "-v" | "--verbose" => {
                u.verbose = true;
                i += 1;
            }
            "-P" | "--package" => {
                if i + 1 >= words.len() {
                    return internal_error(u);
                }
                u.opt_package = words[i + 1].clone();
                i += 2;
            }
            "-s" | "--src-dir" => {
                if i + 1 >= words.len() {
                    return internal_error(u);
                }
                u.opt_source_dir = words[i + 1].clone();
                i += 2;
            }
            "--sum-file" => {
                if i + 1 >= words.len() {
                    return internal_error(u);
                }
                u.opt_old_mdsum_file = words[i + 1].clone();
                i += 2;
            }
            "--state-dir" => {
                if i + 1 >= words.len() {
                    return internal_error(u);
                }
                u.opt_state_dir = words[i + 1].clone();
                i += 2;
            }
            "--debconf-template" => {
                if i + 1 >= words.len() {
                    return internal_error(u);
                }
                u.override_template = words[i + 1].clone();
                i += 2;
            }
            "-D" | "-d" | "--debug" | "--DEBUG" => {
                // optional arg: next word is the value or ""
                let val = if i + 1 < words.len() {
                    words[i + 1].clone()
                } else {
                    String::new()
                };
                let dbg: i64 = if val.is_empty() {
                    1
                } else {
                    val.parse().unwrap_or(0)
                };
                // setq DEBUG — always non-empty after the case mapping
                if u.verbose {
                    eprint_msg(
                        &u.progname,
                        &format!(
                            "The Debug value is {}",
                            if val.is_empty() { "1" } else { &val }
                        ),
                    );
                }
                u.debug = dbg;
                i += 2;
            }
            "-p" | "--purge" => {
                u.purge = true;
                i += 1;
            }
            "--three-way" => {
                u.threeway = true;
                i += 1;
            }
            "--debconf-ok" => {
                u.debconf_ok_set = true;
                u.debconf_ok = true;
                i += 1;
            }
            "-Z" => {
                u.selinux = "-Z".to_string();
                i += 1;
            }
            "--" => {
                i += 1;
                break;
            }
            _ => return internal_error(u),
        }
    }
    positional.extend(words[i..].iter().cloned());

    // ---- root check ----
    let (uid_out, _) = cmd_out(&["id", "-u"]);
    if uid_out.trim() != "0" && u.docmd_yes {
        eprint_msg(&u.progname, "Need to be run as root.");
        eprint_msg(&u.progname, "Setting up no action mode.");
        u.action = Action::Echo;
        u.docmd_yes = false;
    }

    // ---- arg sanity ----
    if u.purge {
        if positional.len() != 1 {
            eprint_line(&format!(
                "*** ERROR: Need exactly one argument when purging, got {}",
                positional.len()
            ));
            eprint_line("");
            print_err_raw(&usage(&u.progname));
            return 2;
        }
        let temp_dest = positional[0].clone();
        let d = if file_exists(&temp_dest) {
            let (rl, _) = cmd_out(&["readlink", "-q", "-m", &temp_dest]);
            rl
        } else {
            temp_dest
        };
        if let Err(rc) = u.setq(&d, "The Destination file") {
            return rc;
        }
        u.dest_file = d;
    } else {
        if positional.len() != 2 {
            eprint_line(&format!(
                "*** ERROR: Need exactly two arguments, got {}",
                positional.len()
            ));
            eprint_line("");
            print_err_raw(&usage(&u.progname));
            return 2;
        }
        let temp_new = positional[0].clone();
        let temp_dest = positional[1].clone();
        if !file_exists(&temp_new) {
            eprint_line(&format!("Error: The new file {temp_new} does not exist!"));
            return 1;
        }
        let (nf, _) = cmd_out(&["readlink", "-q", "-m", &temp_new]);
        if let Err(rc) = u.setq(&nf, "The new file") {
            return rc;
        }
        u.new_file = nf.clone();
        let d = if file_exists(&temp_dest) {
            let (rl, _) = cmd_out(&["readlink", "-q", "-m", &temp_dest]);
            rl
        } else {
            temp_dest
        };
        if let Err(rc) = u.setq(&d, "The Destination file") {
            return rc;
        }
        u.dest_file = d;
        u.orig_new_file = u.new_file.clone();
    }

    // ---- dpkg-divert ----
    let (divert_line, drc) = cmd_out(&["dpkg-divert", "--listpackage", &u.dest_file]);
    if drc != 0 {
        return drc;
    }
    if !divert_line.is_empty() && divert_line != u.opt_package {
        let (tn, trc) = cmd_out(&["dpkg-divert", "--truename", &u.dest_file]);
        if trc != 0 {
            return trc;
        }
        u.dest_file = tn;
    }
    // safe_dest_file: echo "$dest_file" | perl -nle 'print "\Q$_\E\n"'
    // quotemeta per input line.
    u.safe_dest_file = u
        .dest_file
        .lines()
        .map(quotemeta)
        .collect::<Vec<_>>()
        .join("\n");

    // ---- /etc/ucf.conf + precedence ----
    // Source the config in a real shell so arbitrary shell syntax works;
    // extract the variables the script reads.
    let conf_vars = [
        "conf_source_dir",
        "conf_state_dir",
        "conf_force_conffold",
        "conf_force_conffnew",
        "conf_force_conffmiss",
        "conf_old_mdsum_file",
        "VERBOSE",
        "DEBUG",
        "PAGER",
        "THREEWAY",
        "DEBCONF_OK",
        "DEBCONF_ALREADY_RUNNING",
        "DEBIAN_HAS_FRONTEND",
        "UCF_SOURCE_DIR",
        "UCF_STATE_DIR",
        "UCF_FORCE_CONFFOLD",
        "UCF_FORCE_CONFFNEW",
        "UCF_FORCE_CONFFMISS",
        "UCF_OLD_MDSUM_FILE",
    ];
    let mut conf: Vec<String> = Vec::new();
    if file_exists("/etc/ucf.conf") {
        let mut script = String::from(". /etc/ucf.conf\n");
        for v in conf_vars {
            script.push_str(&format!("printf '%s\\0' \"${{{v}-}}\"\n"));
        }
        let (out, crc) = cmd_out(&["sh", "-c", &script]);
        if crc != 0 {
            return crc;
        }
        conf = out.split('\0').map(|s| s.to_string()).collect();
        // sourced VERBOSE/DEBUG/THREEWAY/DEBCONF_* may override CLI state,
        // exactly as the shell script's variables would.
        let get = |name: &str| -> String {
            conf_vars
                .iter()
                .position(|v| *v == name)
                .and_then(|ix| conf.get(ix))
                .cloned()
                .unwrap_or_default()
        };
        // Only apply when the conf file actually set them — but an empty
        // value is indistinguishable from unset here, matching `x$var`
        // tests in the script for the conf_* lookups. For VERBOSE/DEBUG
        // the script simply uses whatever the sourced value is.
        let cv = get("VERBOSE");
        if !cv.is_empty() {
            u.verbose = cv != "0";
        }
        let cd = get("DEBUG");
        if !cd.is_empty() {
            u.debug = cd.parse().unwrap_or(0);
        }
        if get("THREEWAY") == "YES" {
            u.threeway = true;
        }
        if get("DEBCONF_OK") == "YES" {
            u.debconf_ok = true;
        }
        let dar = get("DEBCONF_ALREADY_RUNNING");
        if !dar.is_empty() {
            u.debconf_already_running = dar;
        }
    }
    let conf_get = |name: &str| -> String {
        conf_vars
            .iter()
            .position(|v| *v == name)
            .and_then(|ix| conf.get(ix))
            .cloned()
            .unwrap_or_default()
    };
    let env_get = |name: &str| std::env::var(name).unwrap_or_default();

    // source_dir
    if !u.opt_source_dir.is_empty() {
        if let Err(rc) = u.setq(&u.opt_source_dir.clone(), "The Source directory") {
            return rc;
        }
        u.source_dir = u.opt_source_dir.clone();
    } else if !env_get("UCF_SOURCE_DIR").is_empty() {
        let v = env_get("UCF_SOURCE_DIR");
        if let Err(rc) = u.setq(&v, "The Source directory") {
            return rc;
        }
        u.source_dir = v;
    } else if !conf_get("conf_source_dir").is_empty() {
        let v = conf_get("conf_source_dir");
        if let Err(rc) = u.setq(&v, "The Source directory") {
            return rc;
        }
        u.source_dir = v;
    } else if !u.new_file.is_empty() {
        let v = dirname(&u.new_file);
        if let Err(rc) = u.setq(&v, "The Source directory") {
            return rc;
        }
        u.source_dir = v;
    } else {
        if let Err(rc) = u.setq("/tmp", "The Source directory") {
            return rc;
        }
        u.source_dir = "/tmp".to_string();
    }

    // my_pager
    let pager_env = env_get("PAGER");
    if !pager_env.is_empty() {
        let (w, wrc) = cmd_out(&["which", &pager_env]);
        if wrc == 0 && !w.is_empty() {
            u.my_pager = w.lines().next().unwrap_or("").to_string();
        }
    }
    if u.my_pager.is_empty() {
        let pager_link = cmd_out(&["readlink", "-e", "/usr/bin/pager"]).0;
        if file_nonempty("/usr/bin/pager") && !pager_link.is_empty() {
            u.my_pager = "/usr/bin/pager".to_string();
        } else if is_executable("/usr/bin/sensible-pager") {
            u.my_pager = "/usr/bin/sensible-pager".to_string();
        } else if is_executable("/bin/more") {
            u.my_pager = "/bin/more".to_string();
        }
    }

    // statedir
    if !u.opt_state_dir.is_empty() {
        if let Err(rc) = u.setq(&u.opt_state_dir.clone(), "The State directory") {
            return rc;
        }
        u.statedir = u.opt_state_dir.clone();
    } else if !env_get("UCF_STATE_DIR").is_empty() {
        let v = env_get("UCF_STATE_DIR");
        if let Err(rc) = u.setq(&v, "The State directory") {
            return rc;
        }
        u.statedir = v;
    } else if !conf_get("conf_state_dir").is_empty() {
        let v = conf_get("conf_state_dir");
        if let Err(rc) = u.setq(&v, "The State directory") {
            return rc;
        }
        u.statedir = v;
    } else {
        if let Err(rc) = u.setq("/var/lib/ucf", "The State directory") {
            return rc;
        }
        u.statedir = "/var/lib/ucf".to_string();
    }

    // force_conffold / force_conffnew / force_conffmiss
    let pick3 = |opt: &str, envn: &str, confn: &str| -> String {
        if !opt.is_empty() {
            opt.to_string()
        } else if !env_get(envn).is_empty() {
            env_get(envn)
        } else if !conf_get(confn).is_empty() {
            conf_get(confn)
        } else {
            String::new()
        }
    };
    u.force_conffold = pick3("", "UCF_FORCE_CONFFOLD", "conf_force_conffold");
    u.force_conffnew = pick3("", "UCF_FORCE_CONFFNEW", "conf_force_conffnew");
    u.force_conffmiss = pick3("", "UCF_FORCE_CONFFMISS", "conf_force_conffmiss");

    // old_mdsum_file
    if !u.opt_old_mdsum_file.is_empty() {
        if let Err(rc) = u.setq(&u.opt_old_mdsum_file.clone(), "The md5sum is found here") {
            return rc;
        }
        u.old_mdsum_file = u.opt_old_mdsum_file.clone();
    } else if !env_get("UCF_OLD_MDSUM_FILE").is_empty() {
        let v = env_get("UCF_OLD_MDSUM_FILE");
        if let Err(rc) = u.setq(&v, "The md5sum is found here") {
            return rc;
        }
        u.old_mdsum_file = v;
    } else if !conf_get("conf_old_mdsum_file").is_empty() {
        let v = conf_get("conf_old_mdsum_file");
        if let Err(rc) = u.setq(&v, "Replace the old file") {
            return rc;
        }
        u.old_mdsum_file = v;
    } else if !u.new_file.is_empty() {
        u.old_mdsum_file = format!("{}/{}.md5sum", u.source_dir, basename(&u.new_file));
    } else {
        u.old_mdsum_file = String::new();
    }

    if !u.force_conffold.is_empty() && !u.force_conffnew.is_empty() {
        eprint_line("Error: Only one of force_conffold and force_conffnew should");
        eprint_line("       be set");
        return 1;
    }
    if u.verbose && u.debug == 0 {
        // VERBOSE of 0 handled by parse; nothing here
    }
    // VERBOSE=0 → unset (covered: verbose flag only set by -v/conf)

    // hashfile writable check
    let hashfile = format!("{}/hashfile", u.statedir);
    if file_exists(&hashfile) && !test_flag("-w", &hashfile) {
        eprint_line("ucf: do not have write privilege to the state data");
        if u.docmd_yes {
            return 1;
        }
    }

    // mkdir -p statedir/cache via $action (unquoted → word-split)
    let cache_dir = format!("{}/cache", u.statedir);
    let mut mkdir_args: Vec<String> = vec!["mkdir".into(), "-p".into()];
    mkdir_args.extend(cache_dir.split_whitespace().map(|s| s.to_string()));
    let rc = u.action.run(&mkdir_args);
    if rc != 0 {
        return rc;
    }

    // lastsum from hashfile
    if file_exists(&hashfile) {
        if u.verbose {
            eprint_line("The hash file exists");
            eprint_line(&format!(
                "grep -E \"[[:space:]]{}$\" \"{}\"",
                u.safe_dest_file, hashfile
            ));
            let (g, _) = cmd_out(&[
                "grep",
                "-E",
                &format!("[[:space:]]{}$", u.safe_dest_file),
                &hashfile,
            ]);
            for l in g.lines() {
                eprint_line(l);
            }
        }
        let pat = format!("[[:space:]]{}$", u.safe_dest_file);
        let (g, _) = cmd_out(&["grep", "-E", &pat, &hashfile]);
        u.lastsum = awk_first_field(&g);
    }

    if !u.new_file.is_empty() {
        u.old_mdsum_dir = format!("{}/{}.md5sum.d", u.source_dir, basename(&u.new_file));
    } else {
        u.old_mdsum_dir = String::new();
    }
    u.cached_file = u.dest_file.replace('/', ":");

    // ---- debug dump ----
    if u.debug > 0 {
        eprint_line(&format!(
            "The new start file is      \\`{}\\'",
            if u.purge { "" } else { &u.new_file }
        ));
        eprint_line(&format!(
            "The destination is         \\`{}\\' (\\`{}\\')",
            u.dest_file, u.safe_dest_file
        ));
        eprint_line(&format!(
            "The history is kept under  \\'{}\\'",
            u.source_dir
        ));
        eprint_line(&format!(
            "The file may be cached at \\'{}/cache/{}\\'",
            u.statedir, u.cached_file
        ));
        if file_nonempty(&u.dest_file) {
            eprint_line("The destination file exists, and has md5sum:");
            let (m, _) = cmd_out(&["md5sum", &u.dest_file]);
            for l in m.lines() {
                eprint_line(l);
            }
        } else {
            eprint_line("The destination file does not exist.");
        }
        if !u.lastsum.is_empty() {
            eprint_line("The old md5sum exists, and is:");
            eprint_line(&u.lastsum);
        } else {
            eprint_line("The old md5sum does not exist.");
            if is_dir(&u.old_mdsum_dir) || file_exists(&u.old_mdsum_file) {
                eprint_line("However, there are historical md5sums around.");
            }
        }
        if !u.new_file.is_empty() && file_exists(&u.new_file) {
            eprint_line("The new file exists, and has md5sum:");
            let (m, _) = cmd_out(&["md5sum", &u.new_file]);
            for l in m.lines() {
                eprint_line(l);
            }
        } else {
            eprint_line("The new file does not exist.");
        }
        if is_dir(&u.old_mdsum_dir) {
            eprint_line(&format!(
                "The historical md5sum dir {} exists",
                u.old_mdsum_dir
            ));
        } else if file_exists(&u.old_mdsum_file) {
            eprint_line(&format!(
                "The historical md5sum file {} exists",
                u.old_mdsum_file
            ));
        } else {
            eprint_line("Historical md5sums are not available");
        }
    }

    // ---- purge short-circuit ----
    if u.purge {
        if u.verbose {
            u.v(&format!("Preparing to purge {}", u.dest_file));
        }
        return purge_md5sum(u);
    }

    // ---- debconf setup ----
    if u.debconf_already_running.is_empty() {
        if !env_get("DEBIAN_HAS_FRONTEND").is_empty() {
            u.debconf_already_running = "YES".to_string();
        } else {
            u.debconf_already_running = "NO".to_string();
        }
    }
    if !u.debconf_ok_set {
        u.debconf_ok = u.debconf_already_running != "YES";
    }
    if u.debconf_already_running == "YES" && !u.debconf_ok {
        print_line("*** WARNING: ucf was run from a maintainer script that uses debconf, but");
        print_line("             the script did not pass --debconf-ok to ucf. The maintainer");
        print_line("             script should be fixed to not stop debconf before calling ucf,");
        print_line("             and pass it this parameter. For now, ucf will revert to using");
        print_line("             old-style, non-debconf prompting. Ugh!");
        print_line("");
        print_line("             Please inform the package maintainer about this problem.");
    }
    // confmodule
    if file_exists("/usr/share/debconf/confmodule") {
        let root = cmd_out(&["id", "-u"]).0.trim() == "0";
        if root {
            // . /usr/share/debconf/confmodule  → debconf-communicate client
            u.debconf_loaded = true;
            if u.debconf_ok {
                let (cp, _) = cmd_out(&["dpkg-query", "--control-path", "ucf", "templates"]);
                let _ = debconf_cmd(u, &format!("loadtemplatefile {cp} ucf"));
            }
        } else {
            eprint_msg(
                &u.progname,
                "Not loading confmodule, since we are not running as root.",
            );
        }
    }
    if u.debconf_already_running == "NO" {
        // db_settitle ucf/title || db_title "Modified configuration file"
        if !u.debconf_loaded {
            // not loaded → the db_* calls would be "not found"; but the
            // script guards with `if ! db_settitle ... ; then` — a missing
            // command yields rc 127 → ! → true → tries db_title → also
            // fails under set -e? db_title is inside `if test id -u = 0`
            // → non-root prints "Not changing title" instead.
            let root = cmd_out(&["id", "-u"]).0.trim() == "0";
            if !root {
                eprint_msg(
                    &u.progname,
                    "Not changing title, since we are not running as root.",
                );
            } else {
                // root but confmodule missing → db_settitle fails →
                // db_title runs → also fails → set -e exits 127
                return db_not_found(u, "db_settitle", 719);
            }
        } else {
            let rc = debconf_cmd(u, "settitle ucf/title");
            if rc != 0 {
                let root = true;
                if root {
                    let rc2 = debconf_cmd(u, "title Modified configuration file");
                    if rc2 != 0 {
                        return db_not_found(u, "db_title", 722);
                    }
                } else {
                    eprint_msg(
                        &u.progname,
                        "Not changing title, since we are not running as root.",
                    );
                }
            }
        }
    }

    // ---- main flow ----
    u.newsum = md5_first(&u.new_file);
    if file_exists(&u.dest_file) {
        u.destsum = md5_first(&u.dest_file);
        if u.lastsum.is_empty() {
            // historical md5sums
            if is_dir(&u.old_mdsum_dir) || file_exists(&u.old_mdsum_file) {
                if is_dir(&u.old_mdsum_dir) {
                    // for file in dir/* — glob expansion, sorted
                    let mut entries: Vec<String> = Vec::new();
                    if let Ok(rd) = std::fs::read_dir(&u.old_mdsum_dir) {
                        for e in rd.flatten() {
                            if let Some(n) = e.file_name().to_str() {
                                entries.push(format!("{}/{}", u.old_mdsum_dir, n));
                            }
                        }
                    }
                    entries.sort();
                    for f in entries {
                        let (content, _) = cmd_out(&["cat", &f]);
                        let oldsum = awk_first_field(&content);
                        if oldsum.lines().next() == Some(u.destsum.as_str()) || oldsum == u.destsum
                        {
                            if u.force_conffold.is_empty() {
                                if u.verbose {
                                    u.v(&format!(
                                        "Replacing config file {} with new version",
                                        u.dest_file
                                    ));
                                }
                                return replace_conf_file(u);
                            } else {
                                replace_md5sum(u);
                                raw_cp(u, &format!("{}.ucf-dist", u.dest_file));
                                return 0;
                            }
                        }
                    }
                } else if file_exists(&u.old_mdsum_file) {
                    let (g, _) =
                        cmd_out(&["grep", "-E", &format!("^{}", u.destsum), &u.old_mdsum_file]);
                    if !g.is_empty() {
                        if u.force_conffold.is_empty() {
                            if u.verbose {
                                u.v(&format!(
                                    "Replacing config file {} with new version",
                                    u.dest_file
                                ));
                            }
                            return replace_conf_file(u);
                        } else {
                            replace_md5sum(u);
                            raw_cp(u, &format!("{}.ucf-dist", u.dest_file));
                            return 0;
                        }
                    }
                }
                if u.verbose {
                    u.v("Historical md5sums did not match.");
                }
                if is_dir(&u.old_mdsum_dir) {
                    let def = format!("{}/default", u.old_mdsum_dir);
                    if file_exists(&def) {
                        if u.verbose {
                            u.v("However, a default entry exists, using it.");
                        }
                        let (content, _) = cmd_out(&["cat", &def]);
                        u.lastsum = awk_first_field(&content);
                        u.do_replace_md5sum = true;
                    }
                } else if file_exists(&u.old_mdsum_file) {
                    let (g, _) = cmd_out(&["grep", "-E", "[[:space:]]default$", &u.old_mdsum_file]);
                    let oldsum = awk_first_field(&g);
                    if !oldsum.is_empty() {
                        u.lastsum = oldsum;
                        u.do_replace_md5sum = true;
                    }
                }
            }
            if u.lastsum.is_empty() {
                if u.verbose {
                    u.v("No match found, we shall ask.");
                }
                u.lastsum = "A".repeat(32);
            }
        }
    } else {
        // dest does not exist
        if u.lastsum.is_empty() {
            eprint_line("");
            eprint_line(&format!(
                "Creating config file {} with new version",
                u.dest_file
            ));
            return replace_conf_file(u);
        } else if u.lastsum == u.newsum {
            if !u.force_conffmiss.is_empty() {
                eprint_line("");
                u.v(&format!(
                    "Recreating deleted config file {} with new version, as asked",
                    u.dest_file
                ));
                return replace_conf_file(u);
            } else {
                eprint_line(&format!(
                    "Not replacing deleted config file {}",
                    u.dest_file
                ));
            }
        } else {
            if !u.force_conffmiss.is_empty() {
                eprint_line("");
                u.v(&format!(
                    "Recreating deleted config file {} with new version, as asked",
                    u.dest_file
                ));
                return replace_conf_file(u);
            } else if u.force_conffold.is_empty() {
                return 0;
            } else {
                u.destsum = "A".repeat(32);
            }
        }
    }

    // dest exists here
    if u.lastsum == u.newsum {
        u.v("md5sums match, nothing needs be done.");
        if u.do_replace_md5sum {
            replace_md5sum(u);
        }
        return 0;
    }
    if u.destsum == u.lastsum {
        if !u.force_conffold.is_empty() {
            eprint_line(&format!(
                "Replacing config file {} with new version",
                u.dest_file
            ));
            return replace_conf_file(u);
        } else {
            replace_md5sum(u);
            raw_cp(u, &format!("{}.ucf-dist", u.dest_file));
            return 0;
        }
    }
    if !u.force_conffnew.is_empty() {
        eprint_line(&format!(
            "Replacing config file {} with new version",
            u.dest_file
        ));
        eprint_line("since you asked for it.");
        if u.destsum == u.newsum {
            eprint_line("The new and the old files are identical, AFAICS");
        } else {
            eprint_line("The new and the old files are different");
        }
        return replace_conf_file(u);
    }
    if !u.force_conffold.is_empty() {
        replace_md5sum(u);
        raw_cp(u, &format!("{}.ucf-dist", u.dest_file));
        return 0;
    }
    if u.newsum == u.destsum {
        u.v("md5sums of the file in place matches, nothing needs be done.");
        replace_md5sum(u);
        return 0;
    }

    // ---- prompt loop ----
    let mut done = false;
    while !done {
        let answer = if u.debconf_ok && !env_get("DEBIAN_HAS_FRONTEND").is_empty() {
            let templ =
                if file_exists(&format!("{}/cache/{}", u.statedir, u.cached_file)) && u.threeway {
                    "ucf/changeprompt_threeway"
                } else {
                    "ucf/changeprompt"
                };
            let mut templ = templ.to_string();
            if !u.override_template.is_empty() {
                let (c1, _) = debconf_metaget(u, &templ, "Choices-C");
                let (c2, _) = debconf_metaget(u, &u.override_template, "Choices-C");
                if c1 == c2 {
                    templ = u.override_template.clone();
                }
            }
            debconf_fset(u, &templ, "seen", "false");
            debconf_reset(u, &templ);
            debconf_subst(u, &templ, "FILE", &u.dest_file);
            debconf_subst(u, &templ, "NEW", &u.new_file);
            debconf_subst(u, &templ, "BASENAME", &basename(&u.dest_file));
            debconf_input(u, "critical", &templ);
            let grc = debconf_go(u);
            if grc != 0 {
                continue;
            }
            let (ret, _) = debconf_get(u, &templ);
            ret
        } else {
            eprint_line("Need debconf to interact");
            return 2;
        };

        match answer.as_str() {
            "install_new" | "y" | "Y" | "I" | "i" => {
                eprint_line(&format!(
                    "Replacing config file {} with new version",
                    u.dest_file
                ));
                u.retain_old = true;
                return replace_conf_file(u);
            }
            "diff" | "D" | "d" => {
                let d = run_diff(u, "diff", "-uBbwt", &u.dest_file, &u.new_file);
                show_diff(u, &d);
            }
            "sdiff" | "S" | "s" => {
                let d = run_diff(u, "sdiff", "-BbW", &u.dest_file, &u.new_file);
                show_diff(u, &d);
            }
            "diff_threeway" | "3" | "t" | "T" => {
                let cache = format!("{}/cache/{}", u.statedir, u.cached_file);
                let diff_out = if file_exists(&cache) && u.threeway {
                    let older = if file_exists(&u.dest_file) {
                        u.dest_file.clone()
                    } else {
                        "/dev/null".to_string()
                    };
                    let (o, _) = cmd_out(&[
                        "diff3",
                        "-L",
                        "Current",
                        "-L",
                        "Older",
                        "-L",
                        "New",
                        "-A",
                        &older,
                        &cache,
                        &u.new_file,
                    ]);
                    o
                } else {
                    run_diff(u, "diff", "-uBbwt", &u.dest_file, &u.new_file)
                };
                show_diff(u, &diff_out);
            }
            "merge_threeway" | "M" | "m" => {
                eprint_line("Merging changes into the new version");
                let cache = format!("{}/cache/{}", u.statedir, u.cached_file);
                if file_exists(&cache) && u.threeway {
                    let new_sfx = format!("{}.ucf-new", u.dest_file);
                    let args = vec![
                        "diff3".to_string(),
                        "-L".into(),
                        "Current".into(),
                        "-L".into(),
                        "Older".into(),
                        "-L".into(),
                        "New".into(),
                        "-m".into(),
                        u.dest_file.clone(),
                        cache.clone(),
                        u.new_file.clone(),
                    ];
                    // diff3 ... > dest.ucf-new
                    let rc = {
                        let out = std::fs::File::create(&new_sfx);
                        match out {
                            Ok(f) => Command::new("diff3")
                                .args(&args[1..])
                                .stdout(Stdio::from(f))
                                .status()
                                .map(|s| s.code().unwrap_or(1))
                                .unwrap_or(127),
                            Err(_) => 1,
                        }
                    };
                    if rc == 0 {
                        u.new_file = new_sfx.clone();
                        u.retain_old = true;
                        let r = replace_conf_file(u);
                        let _ = std::fs::remove_file(&new_sfx);
                        return r;
                    } else {
                        let err_sfx = format!("{}.merge-error", u.dest_file);
                        let _ = std::fs::rename(&new_sfx, &err_sfx);
                        debconf_subst(u, "ucf/conflicts_found", "dest_file", &u.dest_file);
                        debconf_subst(u, "ucf/conflicts_found", "ERR_SUFFIX", "merge-error");
                        debconf_input(u, "critical", "ucf/conflicts_found");
                        let _ = debconf_go(u);
                    }
                } else {
                    let r = replace_conf_file(u);
                    let new_sfx = format!("{}.ucf-new", u.dest_file);
                    let _ = std::fs::remove_file(&new_sfx);
                    return r;
                }
            }
            "shell" | "Z" | "z" => {
                // ps -o stat= --ppid $$ | grep -q '+'
                let pid = std::process::id().to_string();
                let (ps, _) = cmd_out(&["ps", "-o", "stat=", "--ppid", &pid]);
                let has_tty = ps.contains('+');
                if has_tty {
                    std::env::set_var("UCF_CONFFILE_OLD", &u.dest_file);
                    std::env::set_var("UCF_CONFFILE_NEW", &u.new_file);
                    let _ = Command::new("bash")
                        .stdin(Stdio::from(std::fs::File::open("/dev/tty").unwrap_or_else(
                            |_| std::fs::File::create("/dev/null").unwrap(),
                        )))
                        .stdout(Stdio::from(std::fs::File::open("/dev/tty").unwrap_or_else(
                            |_| std::fs::File::create("/dev/null").unwrap(),
                        )))
                        .stderr(Stdio::inherit())
                        .status();
                } else if !env_get("DISPLAY").is_empty() {
                    let _ = cmd_run(&["x-terminal-emulator"]);
                } else {
                    eprint_line("No terminal, and no DISPLAY set, can't fork shell.");
                    let _ = cmd_run(&["sleep", "3"]);
                }
            }
            "keep_current" | "n" | "N" | "o" | "O" | "" => {
                replace_md5sum(u);
                raw_cp(u, &format!("{}.ucf-dist", u.dest_file));
                return 0;
            }
            _ => {
                if u.debconf_ok {
                    eprint_line(&format!("Error: unknown response from debconf:'{answer}'"));
                    return 1;
                } else {
                    print_line("");
                    eprint_line("Please answer with one of the single letters listed.");
                    print_line("");
                }
            }
        }
        done = matches!(
            answer.as_str(),
            "install_new" | "y" | "Y" | "I" | "i" | "keep_current" | "n" | "N" | "o" | "O" | ""
        );
    }
    let _ = debconf_stop(u);
    0
}

fn internal_error(u: &Ucf) -> i32 {
    eprint_line("Internal error!");
    let _ = u;
    1
}

/// cp -pf "$orig_new_file" "$dest_file.ucf-dist" — raw, NOT via $action
/// (the reference script runs it even in no-action mode).
fn raw_cp(u: &Ucf, dest_sfx: &str) {
    let args = [
        "cp".to_string(),
        "-pf".to_string(),
        u.orig_new_file.clone(),
        dest_sfx.to_string(),
    ];
    let v: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let _ = cmd_run(&v);
}

// ---------------------------------------------------------------------
// md5sum state file management
// ---------------------------------------------------------------------

fn hashfile_path(u: &Ucf) -> String {
    format!("{}/hashfile", u.statedir)
}

fn rotate_hashfiles(u: &Ucf, docmd: bool) -> i32 {
    // for i in $(seq 6 -1 0): cp -pf hashfile.i hashfile.(i+1)
    // docmd YES → direct cp; docmd NO → plain echo to stdout.
    for i in (0..HASH_KEEP).rev() {
        let s = format!("{}/hashfile.{}", u.statedir, i);
        if file_exists(&s) {
            let d = format!("{}/hashfile.{}", u.statedir, i + 1);
            if docmd {
                let rc = cmd_run(&["cp", "-pf", &s, &d]);
                if rc != 0 {
                    return rc;
                }
            } else {
                print_line(&format!("cp -pf {s} {d}"));
            }
        }
    }
    let hf = hashfile_path(u);
    if file_exists(&hf) {
        let d0 = format!("{hf}.0");
        if docmd {
            let rc = cmd_run(&["cp", "-pf", &hf, &d0]);
            if rc != 0 {
                return rc;
            }
        } else {
            print_line(&format!("cp -pf {hf} {d0}"));
        }
    }
    0
}

fn purge_md5sum(u: &Ucf) -> i32 {
    let docmd = u.docmd_yes;
    let rc = rotate_hashfiles(u, docmd);
    if rc != 0 {
        return rc;
    }
    let hf = hashfile_path(u);
    if file_exists(&hf) && docmd {
        let pat = format!("[[:space:]]{}$", u.safe_dest_file);
        if u.verbose {
            eprint_line(&format!("grep -Ev {pat} {hf}"));
            let _ = cmd_out(&["grep", "-Ev", &pat, &hf]);
        }
        let tmp = format!("{hf}.tmp");
        // grep -Ev pat hf > tmp || true  (stderr of grep inherited;
        // output captured then written — equivalent bytes)
        let (out, _) = cmd_out(&["grep", "-Ev", &pat, &hf]);
        let mut content = out;
        if !content.is_empty() {
            content.push('\n');
        }
        if std::fs::write(&tmp, content).is_err() {
            return 1;
        }
        let rc = cmd_run(&["mv", "-f", &tmp, &hf]);
        if rc != 0 {
            return rc;
        }
    }
    u.v(&format!("The cache file is {}", u.cached_file));
    let cache = format!("{}/cache/{}", u.statedir, u.cached_file);
    if !u.cached_file.is_empty() && is_file(&cache) {
        let args = vec!["rm".to_string(), "-f".to_string(), cache];
        return u.action.run(&args);
    }
    0
}

/// md5sum "$orig" | sed "s|orig|dest|" applied per line.
fn md5sum_sed_lines(u: &Ucf) -> String {
    let (ms, _) = cmd_out(&["md5sum", &u.orig_new_file]);
    let mut out = String::new();
    for line in ms.lines() {
        out.push_str(&line.replacen(&u.orig_new_file, &u.dest_file, 1));
        out.push('\n');
    }
    out
}

fn replace_md5sum(u: &Ucf) -> i32 {
    let docmd = u.docmd_yes;
    let rc = rotate_hashfiles(u, docmd);
    if rc != 0 {
        return rc;
    }
    let hf = hashfile_path(u);
    if file_exists(&hf) {
        if docmd {
            let pat = format!("[[:space:]]{}$", u.safe_dest_file);
            if u.verbose {
                eprint_line(&format!(
                    "(grep -Ev \"[[:space:]]{}$\" \"{}\";",
                    u.safe_dest_file, hf
                ));
                // grep ... >&2 || true — stdout redirected to stderr
                let _ = cmd_out_err(&["grep", "-Ev", &pat, &hf]);
                // md5sum orig | sed ... >&2
                let (ms, _) = cmd_out(&["md5sum", &u.orig_new_file]);
                for line in ms.lines() {
                    eprint_line(&line.replacen(&u.orig_new_file, &u.dest_file, 1));
                }
            }
            let tmp = format!("{hf}.tmp");
            let (out, _) = cmd_out(&["grep", "-Ev", &pat, &hf]);
            let mut content = String::new();
            if !out.is_empty() {
                content.push_str(&out);
                content.push('\n');
            }
            content.push_str(&md5sum_sed_lines(u));
            if std::fs::write(&tmp, content).is_err() {
                return 1;
            }
            let rc = cmd_run(&["mv", "-f", &tmp, &hf]);
            if rc != 0 {
                return rc;
            }
        } else {
            print_line(&format!(
                "(grep -Ev \"[[:space:]]{}$\" \"{}\"",
                u.safe_dest_file, hf
            ));
            print_line(&format!(
                " md5sum \"{}\" | sed \"s|{}|{}|\"; ",
                u.orig_new_file, u.orig_new_file, u.dest_file
            ));
            print_line(&format!(") | sort > \"{}\"", hf));
        }
    } else if docmd {
        let content = md5sum_sed_lines(u);
        if std::fs::write(&hf, content).is_err() {
            return 1;
        }
    } else {
        print_line(&format!(
            " md5sum \"{}\" | sed \"s|{}|{}|\" >\"{}\"",
            u.orig_new_file, u.orig_new_file, u.dest_file, hf
        ));
    }
    let (sz_out, src_) = cmd_out(&["stat", "-c", "%s", &u.orig_new_file]);
    if src_ != 0 {
        return src_;
    }
    let size: i64 = sz_out.trim().parse().unwrap_or(0);
    if u.threeway_on() || size < 25600 {
        let cache = format!("{}/cache/{}", u.statedir, u.cached_file);
        let args = vec![
            "cp".to_string(),
            "-pf".to_string(),
            u.orig_new_file.clone(),
            cache,
        ];
        let rc = u.action.run(&args);
        if rc != 0 {
            return rc;
        }
    }
    0
}

fn replace_conf_file(u: &mut Ucf) -> i32 {
    let mut real_file = u.dest_file.clone();
    if is_symlink(&u.dest_file) {
        let (rf, _) = cmd_out(&["readlink", "-nf", &u.dest_file]);
        if rf.is_empty() {
            eprint_msg(
                &u.progname,
                &format!("{} is a broken symlink!", u.dest_file),
            );
            let args = vec!["rm".to_string(), "-f".to_string(), u.dest_file.clone()];
            let rc = u.action.run(&args);
            if rc != 0 {
                return rc;
            }
            real_file = u.dest_file.clone();
        } else {
            real_file = rf;
        }
    }
    if file_exists(&real_file) {
        if !u.retain_old {
            u.v(&format!("Not saving {real_file}, since it was unmodified"));
        } else {
            let mut args: Vec<String> = vec!["cp".to_string(), "-pf".to_string()];
            if !u.selinux.is_empty() {
                args.push(u.selinux.clone());
            }
            args.push(real_file.clone());
            args.push(format!("{real_file}.ucf-old"));
            let rc = u.action.run(&args);
            if rc != 0 {
                return rc;
            }
        }
    }
    let mut args: Vec<String> = vec!["cp".to_string(), "-f".to_string()];
    if !u.selinux.is_empty() {
        args.push(u.selinux.clone());
    }
    args.push(u.new_file.clone());
    args.push(real_file.clone());
    let rc = u.action.run(&args);
    if rc != 0 {
        return rc;
    }
    replace_md5sum(u)
}

// ---------------------------------------------------------------------
// diff display
// ---------------------------------------------------------------------

fn get_file_metadata(path: &str) -> String {
    if file_exists(path) {
        // moddate=$(date +"%F %T" --date $(stat --format '@%Y' file))
        let (sec, _) = cmd_out(&["stat", "--format", "@%Y", path]);
        let (moddate, _) = cmd_out(&["date", "+%F %T", "--date", &format!("@{}", sec.trim())]);
        let fmt = format!("%n %U.%G 0%a {}", moddate);
        let (label, _) = cmd_out(&["stat", "--format", &fmt, path]);
        label
    } else {
        "/dev/null".to_string()
    }
}

fn run_diff(u: &Ucf, diff_cmd: &str, diff_opt: &str, old_file: &str, new_file: &str) -> String {
    let _ = u;
    let old_label = get_file_metadata(old_file);
    let new_label = get_file_metadata(new_file);
    let old = if file_exists(old_file) {
        old_file
    } else {
        "/dev/null"
    };
    let new = if file_exists(new_file) {
        new_file
    } else {
        "/dev/null"
    };
    if diff_cmd == "diff" {
        let args: Vec<String> = [
            "diff".to_string(),
            diff_opt.to_string(),
            "--label".into(),
            old_label,
            old.to_string(),
            "--label".into(),
            new_label,
            new.to_string(),
        ]
        .to_vec();
        let v: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let (o, _) = cmd_out(&v);
        o
    } else {
        // sdiff has no --label; wrap output
        let (o, _) = cmd_out(&["sdiff", diff_opt, old, new]);
        if o.is_empty() {
            String::new()
        } else {
            format!("Old file: {old_label}\nNew file: {new_label}\n\n{o}")
        }
    }
}

fn show_diff(u: &Ucf, diff_text: &str) {
    let diff = if diff_text.is_empty() {
        "There are no non-white space differences in the files.".to_string()
    } else {
        // echo $1 | wc -c — unquoted → word-split then space-joined + \n
        let words: Vec<&str> = diff_text.split_whitespace().collect();
        let echoed = if words.is_empty() {
            "\n".to_string()
        } else {
            format!("{}\n", words.join(" "))
        };
        let size = echoed.len();
        if 99999 < size {
            "The differences between the files are too large to display.".to_string()
        } else {
            diff_text.to_string()
        }
    };
    if u.debconf_ok && !env_get("DEBIAN_HAS_FRONTEND").is_empty() {
        // debconf path
        debconf_show_diff(u, &diff);
    } else {
        if u.my_pager.is_empty() {
            // echo "$DIFF" | sensible-pager — pager empty → still exec?
            // real: `echo "$DIFF" | sensible-pager` literal command
            let mut child = Command::new("sensible-pager")
                .stdin(Stdio::piped())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn();
            if let Ok(c) = child.as_mut() {
                if let Some(mut w) = c.stdin.take() {
                    let _ = w.write_all(format!("{diff}\n").as_bytes());
                }
                let _ = c.wait();
            }
        } else {
            let mut child = Command::new(&u.my_pager)
                .stdin(Stdio::piped())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .spawn();
            if let Ok(c) = child.as_mut() {
                if let Some(mut w) = c.stdin.take() {
                    let _ = w.write_all(format!("{diff}\n").as_bytes());
                }
                let _ = c.wait();
            }
        }
    }
}

// ---------------------------------------------------------------------
// debconf — db_* commands via debconf-communicate when confmodule loaded
// ---------------------------------------------------------------------

/// The confmodule db_* calls are perl functions; without confmodule they
/// are "command not found" (127). With confmodule (root only) they speak
/// the debconf protocol — we drive debconf-communicate equivalently.
fn db_not_found(u: &Ucf, cmd: &str, line: i64) -> i32 {
    eprint_line(&format!("{}: {line}: {cmd}: not found", u.argv0));
    127
}

struct Debconf {
    // Held so the debconf-communicate process stays owned for the
    // session; dropping the pipes (stdin/stdout) is what ends it.
    #[allow(dead_code)]
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: std::io::BufReader<std::process::ChildStdout>,
    buf: String,
}

fn debconf_start() -> Option<Debconf> {
    let mut child = Command::new("debconf-communicate")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .ok()?;
    let stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    Some(Debconf {
        child,
        stdin,
        stdout: std::io::BufReader::new(stdout),
        buf: String::new(),
    })
}

impl Debconf {
    fn cmd(&mut self, line: &str) -> i32 {
        use std::io::{BufRead, Write};
        let _ = writeln!(self.stdin, "{line}");
        let _ = self.stdin.flush();
        // read one response line from the persistent buffered stdout —
        // a fresh BufReader per call would discard read-ahead bytes.
        let mut l = String::new();
        match self.stdout.read_line(&mut l) {
            Ok(0) | Err(_) => 1,
            Ok(_) => {
                // responses: "0\n", "1\n", or "value\n" for get
                let t = l.trim_end_matches('\n');
                if t == "0" {
                    0
                } else if t == "1" {
                    1
                } else {
                    // value response — store in buf
                    self.buf = t.to_string();
                    0
                }
            }
        }
    }
}

fn with_debconf<R>(f: impl FnOnce(&mut Debconf) -> R) -> Option<R> {
    let mut d = debconf_start()?;
    Some(f(&mut d))
}

fn debconf_cmd(u: &Ucf, line: &str) -> i32 {
    if !u.debconf_loaded {
        // command not found — emulate the shell diagnostic
        let name = line.split_whitespace().next().unwrap_or(line);
        let map = [
            ("loadtemplatefile", 710),
            ("settitle", 719),
            ("title", 722),
            ("fset", 973),
            ("reset", 974),
            ("subst", 975),
            ("input", 978),
            ("go", 979),
            ("get", 987),
            ("stop", 1136),
            ("metaget", 967),
        ];
        for (n, l) in map {
            if name == n {
                return db_not_found(u, &format!("db_{n}"), l);
            }
        }
        return db_not_found(u, &format!("db_{name}"), 0);
    }
    with_debconf(|d| d.cmd(line)).unwrap_or(1)
}

fn debconf_metaget(u: &Ucf, q: &str, field: &str) -> (String, i32) {
    if !u.debconf_loaded {
        let _ = db_not_found(u, "db_metaget", 967);
        return (String::new(), 127);
    }
    with_debconf(|d| {
        let rc = d.cmd(&format!("metaget {q} {field}"));
        (d.buf.clone(), rc)
    })
    .unwrap_or((String::new(), 1))
}

fn debconf_fset(u: &Ucf, q: &str, flag: &str, val: &str) -> i32 {
    debconf_cmd(u, &format!("fset {q} {flag} {val}"))
}
fn debconf_reset(u: &Ucf, q: &str) -> i32 {
    debconf_cmd(u, &format!("reset {q}"))
}
fn debconf_subst(u: &Ucf, q: &str, field: &str, val: &str) -> i32 {
    debconf_cmd(u, &format!("subst {q} {field} {val}"))
}
fn debconf_input(u: &Ucf, prio: &str, q: &str) -> i32 {
    debconf_cmd(u, &format!("input {prio} {q}"))
}
fn debconf_go(u: &Ucf) -> i32 {
    debconf_cmd(u, "go")
}
fn debconf_get(u: &Ucf, q: &str) -> (String, i32) {
    if !u.debconf_loaded {
        let _ = db_not_found(u, "db_get", 987);
        return (String::new(), 127);
    }
    with_debconf(|d| {
        let rc = d.cmd(&format!("get {q}"));
        (d.buf.clone(), rc)
    })
    .unwrap_or((String::new(), 1))
}
fn debconf_stop(u: &Ucf) -> i32 {
    debconf_cmd(u, "stop")
}

fn debconf_show_diff(u: &Ucf, diff: &str) {
    if !u.debconf_loaded {
        // db_capb escape / db_subst / db_input / db_go / db_get / db_capb
        let _ = db_not_found(u, "db_capb", 120);
        return;
    }
    with_debconf(|d| {
        let _ = d.cmd("capb escape");
        let _ = d.cmd(&format!(
            "subst ucf/show_diff DIFF {}",
            debconf_escape(diff)
        ));
        let _ = d.cmd("fset ucf/show_diff seen false");
        let _ = d.cmd("input critical ucf/show_diff");
        let _ = d.cmd("go");
        let _ = d.cmd("get ucf/show_diff");
        let _ = d.cmd("subst ucf/show_diff DIFF ");
        let _ = d.cmd("reset ucf/show_diff");
        let _ = d.cmd("capb");
    });
}

fn debconf_escape(s: &str) -> String {
    // debconf-escape -e: escape for template substitution
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basename_basic() {
        assert_eq!(basename("/etc/ucf.conf"), "ucf.conf");
        assert_eq!(basename("file"), "file");
        assert_eq!(basename("/"), "");
        assert_eq!(basename("a/b/c.d"), "c.d");
    }

    #[test]
    fn dirname_basic() {
        assert_eq!(dirname("/etc/ucf.conf"), "/etc");
        assert_eq!(dirname("file"), ".");
        assert_eq!(dirname("/file"), "/");
        assert_eq!(dirname("a/b/c"), "a/b");
    }

    #[test]
    fn quotemeta_escapes_nonword() {
        assert_eq!(quotemeta("abc"), "abc");
        assert_eq!(quotemeta("a.b"), "a\\.b");
        assert_eq!(quotemeta("x/y"), "x\\/y");
        assert_eq!(quotemeta("a-b_c9"), "a\\-b_c9");
        assert_eq!(quotemeta(""), "");
    }

    #[test]
    fn awk_first_field_lines() {
        assert_eq!(awk_first_field("abc def\n  ghi  jkl\n"), "abc\nghi");
        assert_eq!(awk_first_field(""), "");
        assert_eq!(awk_first_field("   \n\t\n"), "");
    }

    #[test]
    fn getopt_words_bare() {
        assert_eq!(
            parse_getopt_output("--help -n --package foo "),
            vec!["--help", "-n", "--package", "foo"]
        );
    }

    #[test]
    fn getopt_words_quoted() {
        // getopt shell-quotes words containing spaces/specials
        assert_eq!(
            parse_getopt_output("'a b' 'it'\\''s' plain"),
            vec!["a b", "it's", "plain"]
        );
    }

    #[test]
    fn getopt_words_empty() {
        assert!(parse_getopt_output("").is_empty());
        assert!(parse_getopt_output("   \n\t ").is_empty());
    }

    #[test]
    fn md5_empty_file() {
        let dir = std::env::temp_dir().join(format!("ucf-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("empty");
        std::fs::write(&f, b"").unwrap();
        let path = f.to_string_lossy().to_string();
        assert_eq!(md5_first(&path), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_of(&path), "d41d8cd98f00b204e9800998ecf8427e");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn file_metadata_missing_is_devnull() {
        assert_eq!(get_file_metadata("/nonexistent-ucf-path"), "/dev/null");
    }

    #[test]
    fn file_metadata_present_has_name() {
        let dir = std::env::temp_dir().join(format!("ucf-test-m-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("ucf-meta-file");
        std::fs::write(&f, b"x").unwrap();
        let meta = get_file_metadata(&f.to_string_lossy());
        assert!(meta.contains("ucf-meta-file"), "meta: {meta}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn run_help_returns_zero() {
        let args = vec!["--help".to_string()];
        assert_eq!(run(&args, "ucf", "ucf"), 0);
    }

    #[test]
    fn run_h_returns_zero() {
        let args = vec!["-h".to_string()];
        assert_eq!(run(&args, "ucf", "ucf"), 0);
    }

    #[test]
    fn run_bad_option_nonzero() {
        let args = vec!["--definitely-not-an-option".to_string()];
        assert_ne!(run(&args, "ucf", "ucf"), 0);
    }

    #[test]
    fn debconf_escape_roundtrip_chars() {
        assert_eq!(debconf_escape("a\\b\"c\nd"), "a\\\\b\\\"c\\nd");
        assert_eq!(debconf_escape("plain"), "plain");
    }

    #[test]
    fn usage_mentions_ucf() {
        let u = usage("ucf");
        assert!(u.contains("ucf"));
        assert!(!u.is_empty());
    }
}
