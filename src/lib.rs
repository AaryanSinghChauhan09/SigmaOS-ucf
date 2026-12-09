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
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

const PROG_VERSION: &str = "Revision: 3.00 ";

/// Set once the debconf confmodule has been "sourced": the reference
/// script then does `exec 3>&1; exec 1>&2`, so every subsequent write to
/// stdout actually lands on stderr, while db_* protocol commands go to
/// the (former) stdout — fd 1 — and responses are read from stdin.
static PROTOCOL_MODE: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------
// small helpers mirroring shell builtins / $()
// ---------------------------------------------------------------------

/// Run a command, returning (stdout with trailing newlines stripped —
/// `$()` semantics, exit status). stdin is /dev/null, stderr inherited,
/// matching the shell's command-substitution behaviour.
fn cmd_out(args: &[&str]) -> (String, i32) {
    let child = match Command::new(args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return (String::new(), 127),
    };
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

/// Like cmd_out but the command's stdout is redirected to our stderr
/// (the shell's `cmd >&2` inside a diagnostic block).
fn cmd_out_err(args: &[&str]) -> i32 {
    // cmd >&2 — stdout goes to our stderr
    let out = cmd_out(args);
    if !out.0.is_empty() {
        eprint_line(&out.0);
    }
    out.1
}

/// Run a command inheriting all stdio; returns exit status. After the
/// confmodule redirect, a child's stdout is the script's stderr.
fn cmd_run(args: &[&str]) -> i32 {
    let mut c = Command::new(args[0]);
    c.args(&args[1..]);
    if PROTOCOL_MODE.load(Ordering::SeqCst) {
        c.stdout(Stdio::from(std::io::stderr()));
    }
    match c.status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(_) => 127,
    }
}

/// `$()` capture with input fed on stdin (e.g. `printf %s X | cmd`).
fn cmd_out_stdin(args: &[&str], input: &str) -> (String, i32) {
    let mut child = match Command::new(args[0])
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

/// Shell word-splitting on default IFS (space, tab, newline) — used
/// wherever the reference leaves a variable unquoted.
fn ifs_split(s: &str) -> Vec<String> {
    s.split([' ', '\t', '\n'])
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

fn eprint_msg(prog: &str, msg: &str) {
    let _ = writeln!(std::io::stderr(), "{prog}: {msg}");
}

fn eprint_line(msg: &str) {
    let _ = writeln!(std::io::stderr(), "{msg}");
}

fn print_line(msg: &str) {
    if PROTOCOL_MODE.load(Ordering::SeqCst) {
        let _ = writeln!(std::io::stderr(), "{msg}");
    } else {
        let _ = writeln!(std::io::stdout(), "{msg}");
    }
}

fn print_err_raw(msg: &str) {
    let _ = write!(std::io::stderr(), "{msg}");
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

/// test(1)-style flag check for flags std can't express (-w via access).
fn test_flag(flag: &str, p: &str) -> bool {
    cmd_out(&["test", flag, p]).1 == 0
}

/// perl `\Q...\E` (quotemeta): backslash-escape every non-word byte.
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
    // awk '{print $1}' prints a (possibly empty) field per line
    text.lines()
        .map(|l| l.split_whitespace().next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// md5sum "$f" | awk '{print $1}' — first field of the (single) line.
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

/// What `$action` expands to. The reference sets `action=''` (silent
/// exec) by default and `action='echo'` for `-n`/non-root dry runs —
/// the `withecho` value is dead code in the script.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Exec,
    Echo,
}

impl Action {
    /// `$action cmd args...` — Exec runs silently; Echo prints the
    /// (unquoted, word-joined) command line to stdout only.
    fn run(self, args: &[String]) -> i32 {
        match self {
            Action::Exec => {
                let v: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                cmd_run(&v)
            }
            Action::Echo => {
                print_line(&args.join(" "));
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
    // raw shell-variable equivalents (strings, like the script)
    debug_raw: String,         // DEBUG (init "0")
    verbose_raw: String,       // VERBOSE (init "")
    threeway_raw: String,      // THREEWAY (init "")
    cli_verbose: bool,         // -v seen (before conf sourcing)
    cli_debug: Option<String>, // -d/-D/--debug value (before conf)
    cli_debconf_ok: bool,      // --debconf-ok
    debconf_ok: String,        // DEBCONF_OK final
    debconf_already_running: String,
    frontend_raw: String,        // DEBIAN_HAS_FRONTEND effective
    conf: Vec<(String, String)>, // variables set by /etc/ucf.conf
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
    statedir: String,
    cached_file: String,
    old_mdsum_dir: String,
    lastsum: String,
    do_replace_md5sum: bool,
    retain_old: bool,
    newsum: String,
    destsum: String,
    my_pager: String,
    debconf_loaded: bool,
    purge: bool,
    /// The original argv (`$@` in the reference script) — preserved for
    /// the confmodule's `exec frontend $0 "$@"` re-exec.
    all_args: Vec<String>,
}

impl Ucf {
    fn new(progname: String, argv0: String) -> Self {
        Ucf {
            progname,
            argv0,
            docmd_yes: true,
            action: Action::Exec,
            selinux: String::new(),
            debug_raw: "0".to_string(),
            verbose_raw: String::new(),
            threeway_raw: String::new(),
            cli_verbose: false,
            cli_debug: None,
            cli_debconf_ok: false,
            debconf_ok: String::new(),
            debconf_already_running: String::new(),
            frontend_raw: String::new(),
            conf: Vec::new(),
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
            statedir: "/var/lib/ucf".to_string(),
            cached_file: String::new(),
            old_mdsum_dir: String::new(),
            lastsum: String::new(),
            do_replace_md5sum: false,
            retain_old: false,
            newsum: String::new(),
            destsum: String::new(),
            my_pager: String::new(),
            debconf_loaded: false,
            purge: false,
            all_args: Vec::new(),
        }
    }

    /// Effective VERBOSE after the `X0 → ''` normalisation.
    fn verbose_on(&self) -> bool {
        !self.verbose_raw.is_empty() && self.verbose_raw != "0"
    }

    /// `[ "X$THREEWAY" != "X" ]`
    fn threeway_on(&self) -> bool {
        !self.threeway_raw.is_empty()
    }

    /// A shell variable's effective value: /etc/ucf.conf assignment wins
    /// over the process environment (it is sourced after startup).
    fn shell_var(&self, name: &str) -> String {
        if let Some((_, v)) = self.conf.iter().find(|(k, _)| k == name) {
            if !v.is_empty() {
                return v.clone();
            }
        }
        std::env::var(name).unwrap_or_default()
    }

    fn conf_var(&self, name: &str) -> String {
        self.conf
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    /// VERBOSE echo — plain stderr, no progname prefix.
    fn v(&self, msg: &str) {
        if self.verbose_on() {
            eprint_line(msg);
        }
    }

    /// setq(): assign after non-empty check; verbose echo.
    fn setq(&mut self, val: &str, what: &str) -> Result<(), i32> {
        if val.is_empty() {
            eprint_msg(&self.progname, &format!("Unable to determine {what}"));
            return Err(1);
        }
        if self.verbose_on() {
            eprint_msg(&self.progname, &format!("{what} is {val}"));
        }
        Ok(())
    }
}

/// Entry point mirroring the whole script. `argv0` is used for
/// command-not-found diagnostics (the shell reports `$0: line: cmd`).
pub fn run(args: &[String], progname: &str, argv0: &str) -> i32 {
    let mut u = Ucf::new(progname.to_string(), argv0.to_string());
    u.all_args = args.to_vec();
    run_inner(&mut u, args)
}

fn internal_error() -> i32 {
    eprint_line("Internal error!");
    1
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
    let mut i = 0;
    let mut positional: Vec<String> = Vec::new();
    while i < words.len() {
        let w = words[i].clone();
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
                u.cli_verbose = true;
                u.verbose_raw = "1".to_string();
                i += 1;
            }
            "-P" | "--package" => {
                if i + 1 >= words.len() {
                    return internal_error();
                }
                u.opt_package = words[i + 1].clone();
                i += 2;
            }
            "-s" | "--src-dir" => {
                if i + 1 >= words.len() {
                    return internal_error();
                }
                u.opt_source_dir = words[i + 1].clone();
                i += 2;
            }
            "--sum-file" => {
                if i + 1 >= words.len() {
                    return internal_error();
                }
                u.opt_old_mdsum_file = words[i + 1].clone();
                i += 2;
            }
            "--state-dir" => {
                if i + 1 >= words.len() {
                    return internal_error();
                }
                u.opt_state_dir = words[i + 1].clone();
                i += 2;
            }
            "--debconf-template" => {
                if i + 1 >= words.len() {
                    return internal_error();
                }
                u.override_template = words[i + 1].clone();
                i += 2;
            }
            "-D" | "-d" | "--debug" | "--DEBUG" => {
                // getopt always emits a following word for optional args
                // (empty string when absent).
                let val = if i + 1 < words.len() {
                    words[i + 1].clone()
                } else {
                    String::new()
                };
                let shown = if val.is_empty() { "1" } else { &val };
                if u.verbose_on() {
                    eprint_msg(&u.progname, &format!("The Debug value is {shown}"));
                }
                u.cli_debug = Some(if val.is_empty() { "1".into() } else { val });
                u.debug_raw = u.cli_debug.clone().unwrap();
                i += 2;
            }
            "-p" | "--purge" => {
                u.purge = true;
                i += 1;
            }
            "--three-way" => {
                u.threeway_raw = "YES".to_string();
                i += 1;
            }
            "--debconf-ok" => {
                u.cli_debconf_ok = true;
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
            _ => return internal_error(),
        }
    }
    positional.extend(words[i..].iter().cloned());
    // (confmodule re-execs "$0" "$@" — the ORIGINAL argument vector,
    // options included; kept in u.all_args.)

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
            // $(readlink -q -m $temp_dest_file) — unquoted → word-split
            let parts: Vec<String> = ifs_split(&temp_dest);
            let mut rargs: Vec<&str> = vec!["readlink", "-q", "-m"];
            rargs.extend(parts.iter().map(|s| s.as_str()));
            let (rl, _) = cmd_out(&rargs);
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
        // $(readlink -q -m $temp_new_file) / $(readlink -q -m $temp_dest_file)
        // — both unquoted → word-split args (multi-arg readlink emits one
        // canonical path per line, embedding newlines in the result).
        let parts: Vec<String> = ifs_split(&temp_new);
        let mut rargs: Vec<&str> = vec!["readlink", "-q", "-m"];
        rargs.extend(parts.iter().map(|s| s.as_str()));
        let (nf, _) = cmd_out(&rargs);
        if let Err(rc) = u.setq(&nf, "The new file") {
            return rc;
        }
        u.new_file = nf.clone();
        let d = if file_exists(&temp_dest) {
            let parts: Vec<String> = ifs_split(&temp_dest);
            let mut rargs: Vec<&str> = vec!["readlink", "-q", "-m"];
            rargs.extend(parts.iter().map(|s| s.as_str()));
            let (rl, _) = cmd_out(&rargs);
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
    u.safe_dest_file = u
        .dest_file
        .lines()
        .map(quotemeta)
        .collect::<Vec<_>>()
        .join("\n");

    // ---- /etc/ucf.conf (sourced like the shell script) ----
    const CONF_VARS: &[&str] = &[
        "conf_source_dir",
        "conf_state_dir",
        "conf_force_conffold",
        "conf_force_conffnew",
        "conf_force_conffmiss",
        "conf_old_mdsum_file",
        "VERBOSE",
        "DEBUG",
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
        "PAGER",
    ];
    if file_exists("/etc/ucf.conf") {
        // Source it in a real shell so arbitrary shell syntax works, then
        // dump the variables the script reads (NUL-separated).
        let mut script = String::from(". /etc/ucf.conf\n");
        for v in CONF_VARS {
            script.push_str(&format!("printf '%s\\0' \"${{{v}-}}\"\n"));
        }
        let (out, crc) = cmd_out(&["sh", "-c", &script]);
        if crc != 0 {
            return crc;
        }
        let vals: Vec<&str> = out.split('\0').collect();
        for (ix, name) in CONF_VARS.iter().enumerate() {
            if let Some(v) = vals.get(ix) {
                // record every assignment, even empty ones
                u.conf.push((name.to_string(), v.to_string()));
            }
        }
        // sourced VERBOSE/DEBUG/THREEWAY override the CLI/init values
        let cv = u.conf_var("VERBOSE");
        if !cv.is_empty() {
            u.verbose_raw = cv;
        }
        let cd = u.conf_var("DEBUG");
        if !cd.is_empty() {
            u.debug_raw = cd;
        }
        let ct = u.conf_var("THREEWAY");
        if !ct.is_empty() {
            u.threeway_raw = ct;
        }
    }

    // ---- source_dir ----
    if !u.opt_source_dir.is_empty() {
        if let Err(rc) = u.setq(&u.opt_source_dir.clone(), "The Source directory") {
            return rc;
        }
        u.source_dir = u.opt_source_dir.clone();
    } else {
        let v = u.shell_var("UCF_SOURCE_DIR");
        if !v.is_empty() {
            if let Err(rc) = u.setq(&v, "The Source directory") {
                return rc;
            }
            u.source_dir = v;
        } else {
            let v = u.conf_var("conf_source_dir");
            if !v.is_empty() {
                if let Err(rc) = u.setq(&v, "The Source directory") {
                    return rc;
                }
                u.source_dir = v;
            } else if !u.new_file.is_empty() {
                // $(dirname $new_file) — unquoted → word-split args
                let parts: Vec<&str> = u.new_file.split_whitespace().collect();
                let mut dargs: Vec<&str> = vec!["dirname"];
                dargs.extend(parts);
                let (v, _) = cmd_out(&dargs);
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
        }
    }

    // ---- my_pager ----
    let pager_env = u.shell_var("PAGER");
    if !pager_env.is_empty() {
        // if ... which "$PAGER" >/dev/null 2>&1; then my_pager="$(which $PAGER)"
        // — the condition quotes $PAGER, the assignment does not.
        let (w_rc, _) = {
            let c = Command::new("which")
                .arg(&pager_env)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| (s.code().unwrap_or(1), ()))
                .unwrap_or((127, ()));
            c
        };
        if w_rc == 0 {
            let parts: Vec<String> = ifs_split(&pager_env);
            let mut wargs: Vec<&str> = vec!["which"];
            wargs.extend(parts.iter().map(|s| s.as_str()));
            let (w_out, _) = cmd_out(&wargs);
            let mut s = w_out;
            while s.ends_with('\n') {
                s.pop();
            }
            u.my_pager = s;
        }
    }
    if u.my_pager.is_empty() {
        // -s /usr/bin/pager && readlink -e nonempty
        let rl = cmd_out(&["readlink", "-e", "/usr/bin/pager"]).0;
        if file_nonempty("/usr/bin/pager") && !rl.is_empty() {
            u.my_pager = "/usr/bin/pager".to_string();
        } else if is_executable("/usr/bin/sensible-pager") {
            u.my_pager = "/usr/bin/sensible-pager".to_string();
        } else if is_executable("/bin/more") {
            u.my_pager = "/bin/more".to_string();
        }
    }

    // ---- statedir ----
    if !u.opt_state_dir.is_empty() {
        if let Err(rc) = u.setq(&u.opt_state_dir.clone(), "The State directory") {
            return rc;
        }
        u.statedir = u.opt_state_dir.clone();
    } else {
        let v = u.shell_var("UCF_STATE_DIR");
        if !v.is_empty() {
            if let Err(rc) = u.setq(&v, "The State directory") {
                return rc;
            }
            u.statedir = v;
        } else {
            let v = u.conf_var("conf_state_dir");
            if !v.is_empty() {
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
        }
    }

    // ---- force_conffold / new / miss ----
    let pick_force = |u: &Ucf, envn: &str, confn: &str, what: &str| -> Result<String, i32> {
        let v = u.shell_var(envn);
        if !v.is_empty() {
            u.setq_pub(&v, what)?;
            return Ok(v);
        }
        let v = u.conf_var(confn);
        if !v.is_empty() {
            u.setq_pub(&v, what)?;
            return Ok(v);
        }
        Ok(String::new())
    };
    match pick_force(
        u,
        "UCF_FORCE_CONFFOLD",
        "conf_force_conffold",
        "Keep the old file",
    ) {
        Ok(v) => u.force_conffold = v,
        Err(rc) => return rc,
    }
    match pick_force(
        u,
        "UCF_FORCE_CONFFNEW",
        "conf_force_conffnew",
        "Replace the old file",
    ) {
        Ok(v) => u.force_conffnew = v,
        Err(rc) => return rc,
    }
    match pick_force(
        u,
        "UCF_FORCE_CONFFMISS",
        "conf_force_conffmiss",
        "Replace any missing files",
    ) {
        Ok(v) => u.force_conffmiss = v,
        Err(rc) => return rc,
    }

    // ---- old_mdsum_file ----
    if !u.opt_old_mdsum_file.is_empty() {
        if let Err(rc) = u.setq(&u.opt_old_mdsum_file.clone(), "The md5sum is found here") {
            return rc;
        }
        u.old_mdsum_file = u.opt_old_mdsum_file.clone();
    } else {
        let v = u.shell_var("UCF_OLD_MDSUM_FILE");
        if !v.is_empty() {
            if let Err(rc) = u.setq(&v, "The md5sum is found here") {
                return rc;
            }
            u.old_mdsum_file = v;
        } else {
            let v = u.conf_var("conf_old_mdsum_file");
            if !v.is_empty() {
                if let Err(rc) = u.setq(&v, "Replace the old file") {
                    return rc;
                }
                u.old_mdsum_file = v;
            } else if !u.new_file.is_empty() {
                // old_mdsum_file="$source_dir/$(basename ${new_file}).md5sum"
                // — unquoted ${new_file} → word-split args; the assignment
                // propagates basename's status (set -e).
                let parts: Vec<String> = ifs_split(&u.new_file);
                let mut bargs: Vec<&str> = vec!["basename"];
                bargs.extend(parts.iter().map(|s| s.as_str()));
                let (b, brc) = cmd_out(&bargs);
                if brc != 0 {
                    return brc;
                }
                u.old_mdsum_file = format!("{}/{}.md5sum", u.source_dir, b);
            } else {
                u.old_mdsum_file = String::new();
            }
        }
    }

    // ---- sanity ----
    if !u.force_conffold.is_empty() && !u.force_conffnew.is_empty() {
        eprint_line("Error: Only one of force_conffold and force_conffnew should");
        eprint_line("       be set");
        return 1;
    }
    // VERBOSE of 0 is the same as unset
    if u.verbose_raw == "0" {
        u.verbose_raw = String::new();
    }

    let hashfile = format!("{}/hashfile", u.statedir);
    if file_exists(&hashfile) && !test_flag("-w", &hashfile) {
        eprint_line("ucf: do not have write privilege to the state data");
        if u.docmd_yes {
            return 1;
        }
    }

    let cache_dir = format!("{}/cache", u.statedir);
    if !is_dir(&cache_dir) {
        // $action mkdir -p $statedir/cache — unquoted path
        let mut margs: Vec<String> = vec!["mkdir".into(), "-p".into()];
        margs.extend(cache_dir.split_whitespace().map(|s| s.to_string()));
        let rc = u.action.run(&margs);
        if rc != 0 {
            return rc;
        }
    }

    if file_exists(&hashfile) {
        if u.verbose_on() {
            eprint_line("The hash file exists");
            eprint_line(&format!(
                "grep -E [[:space:]]{}$ {}",
                u.safe_dest_file, hashfile
            ));
            let _ = cmd_out_err(&[
                "grep",
                "-E",
                &format!("[[:space:]]{}$", u.safe_dest_file),
                &hashfile,
            ]);
        }
        let (g, _) = cmd_out(&[
            "grep",
            "-E",
            &format!("[[:space:]]{}$", u.safe_dest_file),
            &hashfile,
        ]);
        u.lastsum = awk_first_field(&g);
    }

    if !u.new_file.is_empty() {
        // old_mdsum_dir="$source_dir/"$(basename "${new_file}")".md5sum.d"
        // — quoted arg; assignment propagates basename's status.
        let (b, brc) = cmd_out(&["basename", &u.new_file]);
        if brc != 0 {
            return brc;
        }
        u.old_mdsum_dir = format!("{}/{}.md5sum.d", u.source_dir, b);
    } else {
        u.old_mdsum_dir = String::new();
    }
    // cached_file="$(echo $dest_file | tr / :)" — unquoted echo word-splits
    let echoed = u.dest_file.split_whitespace().collect::<Vec<_>>().join(" ");
    u.cached_file = echoed.replace('/', ":");

    // ---- debug dump: [ $DEBUG -gt 0 ] ----
    let debug_num: Option<i64> = u.debug_raw.trim().parse().ok();
    if debug_num.is_none() {
        // dash: [: Illegal number: X  (if-condition → non-fatal)
        eprint_line(&format!(
            "{}: 604: [: Illegal number: {}",
            u.argv0, u.debug_raw
        ));
    } else if debug_num.is_some_and(|n| n > 0) {
        // heredoc → stderr, with literal \` and \' sequences
        eprint_line(&format!("The new start file is      `{}\\'", u.new_file));
        eprint_line(&format!(
            "The destination is         `{}\\' (`{}\\')",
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
        // everything below goes to STDOUT
        if file_nonempty(&u.dest_file) {
            print_line("The destination file exists, and has md5sum:");
            let (m, _) = cmd_out(&["md5sum", &u.dest_file]);
            if !m.is_empty() {
                print_line(&m);
            }
        } else {
            print_line("The destination file does not exist.");
        }
        if !u.lastsum.is_empty() {
            print_line("The old md5sum exists, and is:");
            print_line(&u.lastsum);
        } else {
            print_line("The old md5sum does not exist.");
            if is_dir(&u.old_mdsum_dir) || is_file(&u.old_mdsum_file) {
                print_line("However, there are historical md5sums around.");
            }
        }
        if file_exists(&u.new_file) {
            print_line("The new file exists, and has md5sum:");
            let (m, _) = cmd_out(&["md5sum", &u.new_file]);
            if !m.is_empty() {
                print_line(&m);
            }
        } else {
            print_line("The new file does not exist.");
        }
        if is_dir(&u.old_mdsum_dir) {
            print_line(&format!(
                "The historical md5sum dir {} exists",
                u.old_mdsum_dir
            ));
        } else if is_file(&u.old_mdsum_file) {
            print_line(&format!(
                "The historical md5sum file {} exists",
                u.old_mdsum_file
            ));
        } else {
            print_line("Historical md5sums are not available");
        }
    }

    // ---- purge short-circuit ----
    if u.purge {
        u.v(&format!("Preparing to purge {}", u.dest_file));
        let rc = purge_md5sum(u);
        if rc != 0 {
            return rc;
        }
        return 0;
    }

    // ---- debconf setup ----
    if u.debconf_already_running.is_empty() {
        let v = u.shell_var("DEBCONF_ALREADY_RUNNING");
        if !v.is_empty() {
            u.debconf_already_running = v;
        }
    }
    if u.debconf_already_running.is_empty() {
        u.frontend_raw = u.shell_var("DEBIAN_HAS_FRONTEND");
        u.debconf_already_running = if !u.frontend_raw.is_empty() {
            "YES".to_string()
        } else {
            "NO".to_string()
        };
    }
    // DEBCONF_OK: conf > cli > env > default
    let dok = u.conf_var("DEBCONF_OK");
    if !dok.is_empty() {
        u.debconf_ok = dok;
    } else if u.cli_debconf_ok {
        u.debconf_ok = "YES".to_string();
    } else {
        u.debconf_ok = u.shell_var("DEBCONF_OK");
    }
    if u.debconf_ok.is_empty() {
        u.debconf_ok = if u.debconf_already_running == "YES" {
            "NO".to_string()
        } else {
            "YES".to_string()
        };
    }
    if u.debconf_already_running == "YES" && u.debconf_ok == "NO" {
        print_line("*** WARNING: ucf was run from a maintainer script that uses debconf, but");
        print_line("             the script did not pass --debconf-ok to ucf. The maintainer");
        print_line("             script should be fixed to not stop debconf before calling ucf,");
        print_line("             and pass it this parameter. For now, ucf will revert to using");
        print_line("             old-style, non-debconf prompting. Ugh!");
        print_line("");
        print_line("             Please inform the package maintainer about this problem.");
    }
    // frontend_raw may also come from conf/env even when ALREADY_RUNNING
    // was preset — the prompt condition tests the variable itself.
    if u.frontend_raw.is_empty() {
        u.frontend_raw = u.shell_var("DEBIAN_HAS_FRONTEND");
    }

    // export DEBCONF_ALREADY_RUNNING — the frontend re-exec inherits it,
    // so the second pass does not mistake itself for a nested run.
    std::env::set_var("DEBCONF_ALREADY_RUNNING", &u.debconf_already_running);

    // confmodule — sourcing /usr/share/debconf/confmodule either execs
    // the debconf frontend (which re-runs `$0 "$@"` with
    // DEBIAN_HAS_FRONTEND set) or, when a frontend is already running,
    // redirects stdout to stderr and speaks the db_* protocol on the
    // former stdout (fd 3) / stdin.
    if file_exists("/usr/share/debconf/confmodule") {
        let root = cmd_out(&["id", "-u"]).0.trim() == "0";
        if root {
            let frontend = u.shell_var("DEBIAN_HAS_FRONTEND");
            if frontend.is_empty() {
                // . /usr/share/debconf/confmodule → exec frontend $0 "$@"
                let cdeb = !std::env::var("DEBCONF_USE_CDEBCONF")
                    .unwrap_or_default()
                    .is_empty();
                let prog = if cdeb {
                    "/usr/lib/cdebconf/debconf"
                } else {
                    "/usr/share/debconf/frontend"
                };
                let mut c = Command::new(prog);
                c.arg(&u.argv0).args(&u.all_args);
                return match c.status() {
                    Ok(st) => st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0)),
                    Err(_) => 127,
                };
            }
            u.debconf_loaded = true;
            PROTOCOL_MODE.store(true, Ordering::SeqCst);
            if u.debconf_ok == "YES" {
                let (cp, _) = cmd_out(&["dpkg-query", "--control-path", "ucf", "templates"]);
                let rc = debconf_cmd(u, &format!("X_LOADTEMPLATEFILE {cp} ucf"), 710);
                if rc != 0 {
                    return rc;
                }
            }
        } else {
            eprint_msg(
                &u.progname,
                "Not loading confmodule, since we are not running as root.",
            );
        }
        if u.debconf_already_running == "NO" {
            // db_settitle ucf/title 2>/dev/null || db_title "Modified configuration file"
            if u.debconf_loaded {
                let rc = debconf_cmd(u, "SETTITLE ucf/title", 719);
                if rc != 0 {
                    // only root reaches db_title in the reference
                    let rc2 = debconf_cmd(u, "TITLE Modified configuration file", 722);
                    if rc2 != 0 {
                        return rc2;
                    }
                }
            } else {
                // non-root: db_settitle is "not found" (stderr suppressed),
                // then the else branch prints the title notice.
                eprint_msg(
                    &u.progname,
                    "Not changing title, since we are not running as root.",
                );
            }
        }
    }

    main_flow(u)
}

impl Ucf {
    fn setq_pub(&self, val: &str, what: &str) -> Result<(), i32> {
        // setq without assignment (force_* vars are used via X$ tests)
        if val.is_empty() {
            eprint_msg(&self.progname, &format!("Unable to determine {what}"));
            return Err(1);
        }
        if self.verbose_on() {
            eprint_msg(&self.progname, &format!("{what} is {val}"));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------
// md5sum state file management
// ---------------------------------------------------------------------

fn hashfile_path(u: &Ucf) -> String {
    format!("{}/hashfile", u.statedir)
}

fn rotate_hashfiles(u: &Ucf, docmd: bool) -> i32 {
    for i in (0..=6).rev() {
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
        if u.verbose_on() {
            eprint_line(&format!("grep -Ev {pat} {hf}"));
            let _ = cmd_out_err(&["grep", "-Ev", &pat, &hf]);
        }
        let tmp = format!("{hf}.tmp");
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

/// md5sum "$orig" | sed "s|orig|dest|" — first occurrence per line.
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
            if u.verbose_on() {
                eprint_line(&format!(
                    "(grep -Ev \"[[:space:]]{}$\" \"{}\";",
                    u.safe_dest_file, hf
                ));
                let _ = cmd_out_err(&["grep", "-Ev", &pat, &hf]);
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
        // echo "...|" "> \"$statedir/hashfile\"" — the `>` and the
        // quoted path are separate echo args → `> "path"` on the wire.
        print_line(&format!(
            " md5sum \"{}\" | sed \"s|{}|{}|\" > \"{}\"",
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
        // real_file="$(readlink -nf $dest_file || :)" — unquoted → split;
        // `|| :` guards the status but keeps partial stdout.
        let parts: Vec<String> = ifs_split(&u.dest_file);
        let mut rargs: Vec<&str> = vec!["readlink", "-nf"];
        rargs.extend(parts.iter().map(|s| s.as_str()));
        let (rf, _) = cmd_out(&rargs);
        if rf.is_empty() {
            eprint_line(&format!("{} is a broken symlink!", u.dest_file));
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
    let exists = file_exists(&real_file);
    let mut args: Vec<String> = vec!["cp".to_string()];
    args.push(if exists {
        "-f".to_string()
    } else {
        "-pf".to_string()
    });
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
    } else if diff_cmd == "sdiff" {
        let (o, _) = cmd_out(&["sdiff", diff_opt, old, new]);
        if o.is_empty() {
            String::new()
        } else {
            format!("Old file: {old_label}\nNew file: {new_label}\n\n{o}")
        }
    } else {
        eprint_line(&format!("Unknown diff command: {diff_cmd}"));
        // caller handles exit
        String::new()
    }
}

fn show_diff(u: &Ucf, diff_text: &str) -> i32 {
    let diff = if diff_text.is_empty() {
        "There are no non-white space differences in the files.".to_string()
    } else {
        // "$(echo $1 | wc -c | awk '{print $1}')" — unquoted $1 word-splits
        let echoed = diff_text.split_whitespace().collect::<Vec<_>>().join(" ");
        let echoed = format!("{echoed}\n");
        let size = echoed.len();
        if 99999 < size {
            "The differences between the files are too large to display.".to_string()
        } else {
            diff_text.to_string()
        }
    };
    if u.debconf_ok == "YES" && !u.frontend_raw.is_empty() {
        debconf_show_diff(u, &diff)
    } else if u.my_pager.is_empty() {
        // echo "$DIFF" | sensible-pager
        let mut c = Command::new("sensible-pager");
        c.stdin(Stdio::piped()).stderr(Stdio::inherit());
        if PROTOCOL_MODE.load(Ordering::SeqCst) {
            c.stdout(Stdio::from(std::io::stderr()));
        } else {
            c.stdout(Stdio::inherit());
        }
        let mut child = match c.spawn() {
            Ok(ch) => ch,
            Err(_) => return 127,
        };
        if let Some(mut w) = child.stdin.take() {
            let _ = w.write_all(format!("{diff}\n").as_bytes());
        }
        child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
    } else {
        // echo "$DIFF" | $my_pager — unquoted → word-split
        let parts: Vec<&str> = u.my_pager.split_whitespace().collect();
        if parts.is_empty() {
            return 0;
        }
        let mut c = Command::new(parts[0]);
        c.args(&parts[1..])
            .stdin(Stdio::piped())
            .stderr(Stdio::inherit());
        if PROTOCOL_MODE.load(Ordering::SeqCst) {
            c.stdout(Stdio::from(std::io::stderr()));
        } else {
            c.stdout(Stdio::inherit());
        }
        let mut child = match c.spawn() {
            Ok(ch) => ch,
            Err(_) => return 127,
        };
        if let Some(mut w) = child.stdin.take() {
            let _ = w.write_all(format!("{diff}\n").as_bytes());
        }
        child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
    }
}

// ---------------------------------------------------------------------
// main decision flow
// ---------------------------------------------------------------------

fn main_flow(u: &mut Ucf) -> i32 {
    macro_rules! db_or_exit {
        ($e:expr) => {{
            let rc = $e;
            if rc != 0 {
                return rc;
            }
        }};
    }
    u.newsum = md5_first(&u.new_file);
    if file_exists(&u.dest_file) {
        u.destsum = md5_first(&u.dest_file);
        if u.lastsum.is_empty() {
            // historical md5sums
            if is_dir(&u.old_mdsum_dir) || is_file(&u.old_mdsum_file) {
                if is_dir(&u.old_mdsum_dir) {
                    // for file in ${old_mdsum_dir}/* — the unquoted pattern
                    // is IFS-split first, then each fragment glob-expanded;
                    // unmatched fragments stay literal.
                    let pat = format!("{}/*", u.old_mdsum_dir);
                    let mut words: Vec<String> = Vec::new();
                    for frag in ifs_split(&pat) {
                        if let Some(dir) = frag.strip_suffix("/*") {
                            if is_dir(dir) {
                                let mut entries: Vec<String> = Vec::new();
                                if let Ok(rd) = std::fs::read_dir(dir) {
                                    for e in rd.flatten() {
                                        if let Some(n) = e.file_name().to_str() {
                                            if !n.starts_with('.') {
                                                entries.push(format!("{dir}/{n}"));
                                            }
                                        }
                                    }
                                }
                                entries.sort();
                                if entries.is_empty() {
                                    words.push(frag);
                                } else {
                                    words.extend(entries);
                                }
                                continue;
                            }
                        }
                        words.push(frag);
                    }
                    for f in words {
                        // oldsum="$(awk '{print $1}' $file)" — unquoted $file,
                        // assignment propagates awk's status (set -e).
                        let parts: Vec<String> = ifs_split(&f);
                        let mut aargs: Vec<&str> = vec!["awk", "{print $1}"];
                        aargs.extend(parts.iter().map(|s| s.as_str()));
                        let (oldsum, arc) = cmd_out(&aargs);
                        if arc != 0 {
                            return arc;
                        }
                        if oldsum == u.destsum {
                            if u.force_conffold.is_empty() {
                                u.v(&format!(
                                    "Replacing config file {} with new version",
                                    u.dest_file
                                ));
                                return replace_conf_file(u);
                            }
                            let rc = replace_md5sum(u);
                            if rc != 0 {
                                return rc;
                            }
                            return raw_cp(u);
                        }
                    }
                } else if is_file(&u.old_mdsum_file) {
                    let (g, _) =
                        cmd_out(&["grep", "-E", &format!("^{}", u.destsum), &u.old_mdsum_file]);
                    if !g.is_empty() {
                        if u.force_conffold.is_empty() {
                            u.v(&format!(
                                "Replacing config file {} with new version",
                                u.dest_file
                            ));
                            return replace_conf_file(u);
                        }
                        let rc = replace_md5sum(u);
                        if rc != 0 {
                            return rc;
                        }
                        return raw_cp(u);
                    }
                }
                u.v("Historical md5sums did not match.");
                if is_dir(&u.old_mdsum_dir) {
                    let def = format!("{}/default", u.old_mdsum_dir);
                    if file_exists(&def) {
                        u.v("However, a default entry exists, using it.");
                        // lastsum="$(awk '{print $1;}' ${old_mdsum_dir}/default)"
                        // — unquoted path → word-split; rc propagates.
                        let parts: Vec<String> = ifs_split(&def);
                        let mut aargs: Vec<&str> = vec!["awk", "{print $1;}"];
                        aargs.extend(parts.iter().map(|s| s.as_str()));
                        let (content, arc) = cmd_out(&aargs);
                        if arc != 0 {
                            return arc;
                        }
                        u.lastsum = content;
                        u.do_replace_md5sum = true;
                    }
                } else if is_file(&u.old_mdsum_file) {
                    let (g, _) = cmd_out(&["grep", "-E", "[[:space:]]default$", &u.old_mdsum_file]);
                    let oldsum = awk_first_field(&g);
                    if !oldsum.is_empty() {
                        u.lastsum = oldsum;
                        u.do_replace_md5sum = true;
                    }
                }
            }
            if u.lastsum.is_empty() {
                u.v("No match found, we shall ask.");
                u.lastsum = "A".repeat(32);
            }
        }
    } else {
        // destination does not exist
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
                eprint_line(&format!(
                    "Recreating deleted config file {} with new version, as asked",
                    u.dest_file
                ));
                return replace_conf_file(u);
            }
            eprint_line(&format!(
                "Not replacing deleted config file {}",
                u.dest_file
            ));
        } else {
            if !u.force_conffmiss.is_empty() {
                eprint_line("");
                eprint_line(&format!(
                    "Recreating deleted config file {} with new version, as asked",
                    u.dest_file
                ));
                return replace_conf_file(u);
            }
            // force_conffold SET → exit 0; EMPTY → fake destsum, prompt
            if !u.force_conffold.is_empty() {
                return 0;
            }
            u.destsum = "A".repeat(32);
        }
    }

    // ---- destination exists from here on ----
    if u.lastsum == u.newsum {
        u.v("md5sums match, nothing needs be done.");
        if u.do_replace_md5sum {
            let rc = replace_md5sum(u);
            if rc != 0 {
                return rc;
            }
        }
        return 0;
    }
    if u.destsum == u.lastsum {
        if u.force_conffold.is_empty() {
            eprint_line(&format!(
                "Replacing config file {} with new version",
                u.dest_file
            ));
            return replace_conf_file(u);
        }
        let rc = replace_md5sum(u);
        if rc != 0 {
            return rc;
        }
        return raw_cp(u);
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
        let rc = replace_md5sum(u);
        if rc != 0 {
            return rc;
        }
        return raw_cp(u);
    }
    if u.newsum == u.destsum {
        u.v("md5sums of the file in place matches, nothing needs be done.");
        let rc = replace_md5sum(u);
        if rc != 0 {
            return rc;
        }
        return 0;
    }

    // ---- prompt loop (while done=NO — exits only via return) ----
    loop {
        let answer = if u.debconf_ok == "YES" && !u.frontend_raw.is_empty() {
            let templ = if file_exists(&format!("{}/cache/{}", u.statedir, u.cached_file))
                && u.threeway_on()
            {
                "ucf/changeprompt_threeway"
            } else {
                "ucf/changeprompt"
            };
            let mut templ = templ.to_string();
            if !u.override_template.is_empty() {
                // choices="$(db_metaget $templ Choices-C)" — assignments
                // propagate db_metaget's status under set -e.
                let (c1, rc1) = debconf_metaget(u, &templ, "Choices-C", 967);
                if rc1 != 0 {
                    return rc1;
                }
                let (c2, rc2) = debconf_metaget(u, &u.override_template, "Choices-C", 968);
                if rc2 != 0 {
                    return rc2;
                }
                if c1 == c2 {
                    templ = u.override_template.clone();
                }
            }
            db_or_exit!(debconf_fset(u, &templ, "seen", "false", 973));
            db_or_exit!(debconf_reset(u, &templ, 974));
            db_or_exit!(debconf_subst(u, &templ, "FILE", &u.dest_file, 975));
            db_or_exit!(debconf_subst(u, &templ, "NEW", &u.new_file, 976));
            // BASENAME "$(basename $dest_file)" — unquoted inside → split
            let parts: Vec<String> = ifs_split(&u.dest_file);
            let mut bargs: Vec<&str> = vec!["basename"];
            bargs.extend(parts.iter().map(|s| s.as_str()));
            let (bname, _) = cmd_out(&bargs);
            db_or_exit!(debconf_subst(u, &templ, "BASENAME", &bname, 977));
            let _ = debconf_input(u, "critical", &templ, 978); // || true
            let grc = debconf_go(u, 979);
            if grc != 0 {
                continue;
            }
            let (ret, grc2) = debconf_get(u, &templ, 987);
            if grc2 != 0 {
                return grc2;
            }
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
                let d = run_diff(
                    u,
                    "diff",
                    "-uBbwt",
                    &u.dest_file.clone(),
                    &u.new_file.clone(),
                );
                let rc = show_diff(u, &d);
                if rc != 0 {
                    return rc;
                }
            }
            "sdiff" | "S" | "s" => {
                let d = run_diff(
                    u,
                    "sdiff",
                    "-BbW",
                    &u.dest_file.clone(),
                    &u.new_file.clone(),
                );
                let rc = show_diff(u, &d);
                if rc != 0 {
                    return rc;
                }
            }
            "diff_threeway" | "3" | "t" | "T" => {
                let cache = format!("{}/cache/{}", u.statedir, u.cached_file);
                let diff_out = if file_exists(&cache) && u.threeway_on() {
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
                    run_diff(
                        u,
                        "diff",
                        "-uBbwt",
                        &u.dest_file.clone(),
                        &u.new_file.clone(),
                    )
                };
                let rc = show_diff(u, &diff_out);
                if rc != 0 {
                    return rc;
                }
            }
            "merge_threeway" | "M" | "m" => {
                eprint_line("Merging changes into the new version");
                let cache = format!("{}/cache/{}", u.statedir, u.cached_file);
                if file_exists(&cache) && u.threeway_on() {
                    let new_sfx = format!("{}.ucf-new", u.dest_file);
                    let rc = {
                        match std::fs::File::create(&new_sfx) {
                            Ok(f) => Command::new("diff3")
                                .args([
                                    "-L",
                                    "Current",
                                    "-L",
                                    "Older",
                                    "-L",
                                    "New",
                                    "-m",
                                    &u.dest_file,
                                    &cache,
                                    &u.new_file,
                                ])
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
                        if r != 0 {
                            return r;
                        }
                        // rm -f "$dest_file.${NEW_SUFFIX}" — unguarded
                        let rmrc = cmd_run(&["rm", "-f", &new_sfx]);
                        if rmrc != 0 {
                            return rmrc;
                        }
                        return 0;
                    }
                    // mv "$dest_file.${NEW_SUFFIX}" "$dest_file.${ERR_SUFFIX}"
                    let err_sfx = format!("{}.merge-error", u.dest_file);
                    let mrc = cmd_run(&["mv", &new_sfx, &err_sfx]);
                    if mrc != 0 {
                        return mrc;
                    }
                    db_or_exit!(debconf_subst(
                        u,
                        "ucf/conflicts_found",
                        "dest_file",
                        &u.dest_file.clone(),
                        1078
                    ));
                    db_or_exit!(debconf_subst(
                        u,
                        "ucf/conflicts_found",
                        "ERR_SUFFIX",
                        "merge-error",
                        1079
                    ));
                    let _ = debconf_input(u, "critical", "ucf/conflicts_found", 1080); // || true
                    let _ = debconf_go(u, 1081); // || true
                } else {
                    let r = replace_conf_file(u);
                    if r != 0 {
                        return r;
                    }
                    let new_sfx = format!("{}.ucf-new", u.dest_file);
                    let rmrc = cmd_run(&["rm", "-f", &new_sfx]);
                    if rmrc != 0 {
                        return rmrc;
                    }
                    return 0;
                }
            }
            "shell" | "Z" | "z" => {
                let pid = std::process::id().to_string();
                let (ps, _) = cmd_out(&["ps", "-o", "stat=", "--ppid", &pid]);
                if ps.contains('+') {
                    std::env::set_var("UCF_CONFFILE_OLD", &u.dest_file);
                    std::env::set_var("UCF_CONFFILE_NEW", &u.new_file);
                    // bash >/dev/tty </dev/tty || true
                    let tty_in = std::fs::File::open("/dev/tty");
                    let tty_out = std::fs::File::options().write(true).open("/dev/tty");
                    if let (Ok(i), Ok(o)) = (tty_in, tty_out) {
                        let _ = Command::new("bash")
                            .stdin(Stdio::from(i))
                            .stdout(Stdio::from(o))
                            .stderr(Stdio::inherit())
                            .status();
                    } else {
                        let _ = cmd_run(&["bash"]);
                    }
                } else if !std::env::var("DISPLAY").unwrap_or_default().is_empty() {
                    let _ = cmd_run(&["x-terminal-emulator"]);
                } else {
                    eprint_line("No terminal, and no DISPLAY set, can't fork shell.");
                    let _ = cmd_run(&["sleep", "3"]);
                }
            }
            "keep_current" | "n" | "N" | "o" | "O" | "" => {
                let rc = replace_md5sum(u);
                if rc != 0 {
                    return rc;
                }
                return raw_cp(u);
            }
            _ => {
                if u.debconf_ok == "YES" {
                    eprint_line(&format!("Error: unknown response from debconf:'{answer}'"));
                    return 1;
                }
                print_line("");
                eprint_line("Please answer with one of the single letters listed.");
                print_line("");
            }
        }
    }
}

/// cp -pf "$orig_new_file" "$dest_file.ucf-dist" — raw, NOT via $action
/// (the reference script runs it even in no-action mode); unguarded, so
/// its status propagates under set -e.
fn raw_cp(u: &Ucf) -> i32 {
    let dst = format!("{}.ucf-dist", u.dest_file);
    cmd_run(&["cp", "-pf", &u.orig_new_file, &dst])
}

// ---------------------------------------------------------------------
// debconf — db_* commands over the confmodule protocol
//
// With the confmodule "sourced", the script's fd 1 is the command pipe
// to the frontend (dup'ed to fd 3 for `>&3` writes) and fd 0 carries
// responses. `_db_cmd` writes `CMD args\n` and reads one reply line:
// `RC rest` — RC is the return status; a leading `1` marks escaped
// data (unescaped via `debconf-escape -u`, status forced to 0).
// ---------------------------------------------------------------------

fn db_not_found(u: &Ucf, cmd: &str, line: i64) -> i32 {
    eprint_line(&format!("{}: {line}: {cmd}: not found", u.argv0));
    127
}

/// `_db_cmd`: send one protocol line on the command pipe (the process's
/// original stdout, reachable via /proc/self/fd/1) and read the reply
/// from stdin. Returns (status, RET).
fn db_proto(line: &str, line_no: i64, argv0: &str) -> (i32, String) {
    // printf '%s\n' "$*" >&3
    let sent = std::fs::OpenOptions::new()
        .write(true)
        .open("/proc/self/fd/1")
        .and_then(|mut f| {
            f.write_all(format!("{line}\n").as_bytes())?;
            f.flush()
        })
        .is_ok();
    if !sent {
        return (1, String::new());
    }
    // IFS='\n'; read -r line
    let mut l = String::new();
    let _ = std::io::stdin().read_line(&mut l);
    if l.ends_with('\n') {
        l.pop();
    }
    // RET="${line#[! \t][ \t]}" — strip a leading "X " / "X\t" pair.
    let b = l.as_bytes();
    let mut ret: &str = &l;
    if b.len() >= 2 && b[0] != b' ' && b[0] != b'\t' && (b[1] == b' ' || b[1] == b'\t') {
        ret = &l[2..];
    }
    let token: String = l.chars().take_while(|c| *c != ' ' && *c != '\t').collect();
    if token == "1" {
        // escaped data → debconf-escape -u, status 0
        let (u, _) = cmd_out_stdin(&["debconf-escape", "-u"], ret);
        return (0, u);
    }
    match token.parse::<i32>() {
        Ok(rc) => (rc, ret.to_string()),
        Err(_) => {
            // dash: return: Illegal number: X
            eprint_line(&format!(
                "{argv0}: {line_no}: return: Illegal number: {token}"
            ));
            (2, ret.to_string())
        }
    }
}

/// Run one db_* protocol command. Without the confmodule the shell
/// functions don't exist → dash's "not found" diagnostic (rc 127).
fn debconf_cmd(u: &Ucf, line: &str, line_no: i64) -> i32 {
    if !u.debconf_loaded {
        // dash reports the missing shell *function* name, lowercase
        let name = line.split_whitespace().next().unwrap_or(line);
        return db_not_found(u, &format!("db_{}", name.to_lowercase()), line_no);
    }
    db_proto(line, line_no, &u.argv0).0
}

fn debconf_val(u: &Ucf, line: &str, line_no: i64) -> (String, i32) {
    if !u.debconf_loaded {
        let name = line.split_whitespace().next().unwrap_or(line);
        let _ = db_not_found(u, &format!("db_{}", name.to_lowercase()), line_no);
        return (String::new(), 127);
    }
    let (rc, val) = db_proto(line, line_no, &u.argv0);
    (val, rc)
}

fn debconf_metaget(u: &Ucf, q: &str, field: &str, line_no: i64) -> (String, i32) {
    debconf_val(u, &format!("METAGET {q} {field}"), line_no)
}
fn debconf_fset(u: &Ucf, q: &str, flag: &str, val: &str, line_no: i64) -> i32 {
    debconf_cmd(u, &format!("FSET {q} {flag} {val}"), line_no)
}
fn debconf_reset(u: &Ucf, q: &str, line_no: i64) -> i32 {
    debconf_cmd(u, &format!("RESET {q}"), line_no)
}
fn debconf_subst(u: &Ucf, q: &str, field: &str, val: &str, line_no: i64) -> i32 {
    debconf_cmd(u, &format!("SUBST {q} {field} {val}"), line_no)
}
fn debconf_input(u: &Ucf, prio: &str, q: &str, line_no: i64) -> i32 {
    debconf_cmd(u, &format!("INPUT {prio} {q}"), line_no)
}
fn debconf_go(u: &Ucf, line_no: i64) -> i32 {
    // db_go () { _db_cmd "GO $@"; } — empty $@ leaves a trailing space
    debconf_cmd(u, "GO ", line_no)
}
fn debconf_get(u: &Ucf, q: &str, line_no: i64) -> (String, i32) {
    debconf_val(u, &format!("GET {q}"), line_no)
}

/// show_diff's debconf branch — every unguarded db_* call propagates
/// its status under set -e; only INPUT/GO carry `|| true`.
fn debconf_show_diff(u: &Ucf, diff: &str) -> i32 {
    if !u.debconf_loaded {
        return db_not_found(u, "db_capb", 120);
    }
    let templ = "ucf/show_diff";
    // db_capb escape
    let rc = debconf_cmd(u, "CAPB escape", 120);
    if rc != 0 {
        return rc;
    }
    // db_subst $templ DIFF "$(printf %s "$DIFF" | debconf-escape -e)"
    let (esc, _) = cmd_out_stdin(&["debconf-escape", "-e"], diff);
    let rc = debconf_cmd(u, &format!("SUBST {templ} DIFF {esc}"), 121);
    if rc != 0 {
        return rc;
    }
    let rc = debconf_fset(u, templ, "seen", "false", 122);
    if rc != 0 {
        return rc;
    }
    let _ = debconf_input(u, "critical", templ, 123); // || true
    let _ = debconf_go(u, 124); // || true
    let (_, rc) = debconf_get(u, templ, 125);
    if rc != 0 {
        return rc;
    }
    // clear immediately — may contain sensitive information
    let rc = debconf_cmd(u, &format!("SUBST {templ} DIFF "), 129);
    if rc != 0 {
        return rc;
    }
    let rc = debconf_reset(u, templ, 130);
    if rc != 0 {
        return rc;
    }
    debconf_cmd(u, "CAPB ", 131)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ifs_split_words() {
        assert_eq!(ifs_split("a b  c"), vec!["a", "b", "c"]);
        assert_eq!(ifs_split("  x\ty\nz  "), vec!["x", "y", "z"]);
        assert!(ifs_split("").is_empty());
        assert!(ifs_split("   ").is_empty());
    }

    #[test]
    fn quotemeta_escapes_nonword() {
        assert_eq!(quotemeta("a.b/c"), "a\\.b\\/c");
        assert_eq!(quotemeta("plain_1"), "plain_1");
    }

    #[test]
    fn md5_first_extracts_hash() {
        let expected = cmd_out(&["md5sum", "/etc/hostname"])
            .0
            .split_whitespace()
            .next()
            .unwrap()
            .to_string();
        assert_eq!(md5_first("/etc/hostname"), expected);
    }
}
