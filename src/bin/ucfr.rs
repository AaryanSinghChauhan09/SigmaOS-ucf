//! ucfr — register a configuration file as belonging to a package.
//!
//! Faithful port of the reference POSIX sh implementation (ucf
//! "Revision 3.00"): same getopt invocation, same external commands
//! resolved through PATH (getopt, id, readlink, sed, grep, awk, seq,
//! cp, mv, touch, mkdir, dpkg-divert), dash `echo` backslash-escape
//! semantics, `[ ... -ge/-eq ]` "Illegal number" diagnostics with the
//! script's own line numbers, `set -e` exit-status propagation, the
//! `/etc/ucf.conf` source hook, and the dry-run quirk where
//! `$action fn_name` merely echoes the function name.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const PVERSION: &str = "Revision 3.00";

/// Variables the script (and /etc/ucf.conf) can set. Values use the
/// "__UCFR_UNSET__" marker for unset — downstream tests only distinguish
/// empty vs non-empty, matching the shell's `X$var = X` idiom.
#[derive(Default)]
struct Vars {
    force: String,
    verbose: String,
    docmd: String,
    action: String,
    debug: String,
    purge: String,
    threeway: String,
    conf_state_dir: String,
    opt_state_dir: String,
    statedir: String,
    pkg: String,
    conf_file: String,
    real_conf_file: String,
    pkg_re: String,
    conf_file_re: String,
    real_conf_file_re: String,
}

const VAR_NAMES: [&str; 16] = [
    "FORCE",
    "VERBOSE",
    "docmd",
    "action",
    "DEBUG",
    "PURGE",
    "THREEWAY",
    "conf_state_dir",
    "opt_state_dir",
    "statedir",
    "pkg",
    "conf_file",
    "real_conf_file",
    "pkg_re",
    "conf_file_re",
    "real_conf_file_re",
];

impl Vars {
    fn get(&self, name: &str) -> &str {
        match name {
            "FORCE" => &self.force,
            "VERBOSE" => &self.verbose,
            "docmd" => &self.docmd,
            "action" => &self.action,
            "DEBUG" => &self.debug,
            "PURGE" => &self.purge,
            "THREEWAY" => &self.threeway,
            "conf_state_dir" => &self.conf_state_dir,
            "opt_state_dir" => &self.opt_state_dir,
            "statedir" => &self.statedir,
            "pkg" => &self.pkg,
            "conf_file" => &self.conf_file,
            "real_conf_file" => &self.real_conf_file,
            "pkg_re" => &self.pkg_re,
            "conf_file_re" => &self.conf_file_re,
            "real_conf_file_re" => &self.real_conf_file_re,
            _ => "",
        }
    }
    fn set(&mut self, name: &str, val: &str) {
        let slot = match name {
            "FORCE" => &mut self.force,
            "VERBOSE" => &mut self.verbose,
            "docmd" => &mut self.docmd,
            "action" => &mut self.action,
            "DEBUG" => &mut self.debug,
            "PURGE" => &mut self.purge,
            "THREEWAY" => &mut self.threeway,
            "conf_state_dir" => &mut self.conf_state_dir,
            "opt_state_dir" => &mut self.opt_state_dir,
            "statedir" => &mut self.statedir,
            "pkg" => &mut self.pkg,
            "conf_file" => &mut self.conf_file,
            "real_conf_file" => &mut self.real_conf_file,
            "pkg_re" => &mut self.pkg_re,
            "conf_file_re" => &mut self.conf_file_re,
            "real_conf_file_re" => &mut self.real_conf_file_re,
            _ => return,
        };
        *slot = val.to_string();
    }
    /// X$var != X  → non-empty.
    fn nonempty(&self, name: &str) -> bool {
        let v = self.get(name);
        v != "__UCFR_UNSET__" && !v.is_empty()
    }
}

struct Ctx {
    prog: String,  // basename($0)
    prog0: String, // $0 verbatim (dash diagnostics)
    out: Vec<u8>,
    err: Vec<u8>,
}

impl Ctx {
    fn eprint(&mut self, s: &str) {
        self.err.extend_from_slice(s.as_bytes());
        self.err.push(b'\n');
    }
    fn print_bytes(&mut self, b: &[u8]) {
        self.out.extend_from_slice(b);
    }
}

fn basename(p: &str) -> String {
    p.rsplit('/').next().unwrap_or(p).to_string()
}

/// dash `echo` builtin: joins args with single spaces; a first arg of
/// exactly "-n" suppresses the trailing newline; backslash escapes
/// (\\ \a \b \c \f \n \r \t \v \0ooo) are interpreted per arg; unknown
/// escapes and a trailing lone backslash stay literal; \c stops output.
fn dash_echo(args: &[String]) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::new();
    let mut newline = true;
    let mut first = true;
    let mut pending_space = false;
    for a in args.iter() {
        if first && a == "-n" {
            newline = false;
            first = false;
            continue;
        }
        first = false;
        if pending_space {
            buf.push(b' ');
        }
        pending_space = true;
        let b = a.as_bytes();
        let mut i = 0;
        let mut stop = false;
        while i < b.len() {
            if b[i] == b'\\' && i + 1 < b.len() {
                i += 1;
                match b[i] {
                    b'\\' => buf.push(b'\\'),
                    b'a' => buf.push(0x07),
                    b'b' => buf.push(0x08),
                    b'c' => {
                        stop = true;
                        break;
                    }
                    b'f' => buf.push(0x0c),
                    b'n' => buf.push(b'\n'),
                    b'r' => buf.push(b'\r'),
                    b't' => buf.push(b'\t'),
                    b'v' => buf.push(0x0b),
                    b'0'..=b'7' => {
                        let mut val: u32 = 0;
                        let mut n = 0;
                        // \0ooo — the leading 0 plus up to 3 more octal digits
                        if b[i] == b'0' {
                            while n < 3 && i + 1 < b.len() && (b'0'..=b'7').contains(&b[i + 1]) {
                                i += 1;
                                val = val * 8 + (b[i] - b'0') as u32;
                                n += 1;
                            }
                            buf.push(val as u8);
                        } else {
                            // \ooo without leading 0? dash treats \0 only;
                            // other digits fall through to literal below.
                            buf.push(b'\\');
                            buf.push(b[i]);
                        }
                    }
                    other => {
                        buf.push(b'\\');
                        buf.push(other);
                    }
                }
                i += 1;
            } else {
                buf.push(b[i]);
                i += 1;
            }
        }
        if stop {
            return buf;
        }
    }
    if newline {
        buf.push(b'\n');
    }
    buf
}

struct Runner<'a> {
    ctx: &'a mut Ctx,
    /// Set when a command could not be spawned: dash prints
    /// `{prog0}: {line}: {cmd}: not found` and the script exits 127 —
    /// unless `set +e` is active at the call site.
    fatal: Option<i32>,
    /// Exit status requested by purge_from_registry/replace_in_registry.
    exit_code: Option<i32>,
    /// Vars dumped by /etc/ucf.conf sourcing.
    last_dump: Option<Vec<(String, String)>>,
}

impl<'a> Runner<'a> {
    fn new(ctx: &'a mut Ctx) -> Self {
        Runner {
            ctx,
            fatal: None,
            exit_code: None,
            last_dump: None,
        }
    }

    fn not_found(&mut self, line: u32, cmd: &str, set_e: bool) -> i32 {
        self.ctx
            .eprint(&format!("{}: {}: {}: not found", self.ctx.prog0, line, cmd));
        if set_e {
            self.fatal = Some(127);
        }
        127
    }

    fn spawn_err(&mut self, line: u32, cmd: &str, set_e: bool) -> i32 {
        self.not_found(line, cmd, set_e)
    }

    /// Capture stdout; stderr is appended to ctx.err (preserving order
    /// because callers emit their own messages at deterministic points).
    /// `set_e`: whether a spawn failure is fatal (127) or just yields 127.
    fn capture(&mut self, line: u32, cmd: &str, args: &[String], set_e: bool) -> Option<Output> {
        match Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .output()
        {
            Ok(mut o) => {
                if !o.stderr.is_empty() {
                    let e = std::mem::take(&mut o.stderr);
                    self.ctx.err.extend_from_slice(&e);
                }
                Some(o)
            }
            Err(_) => {
                self.spawn_err(line, cmd, set_e);
                None
            }
        }
    }

    /// stdout → file, stderr → ctx.err. Returns exit status (127 on
    /// spawn failure). Used under `set +e` for grep -Ev > tmp.
    fn redirect_to_file(&mut self, line: u32, cmd: &str, args: &[String], path: &Path) -> i32 {
        match Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .output()
        {
            Ok(mut o) => {
                if !o.stderr.is_empty() {
                    let e = std::mem::take(&mut o.stderr);
                    self.ctx.err.extend_from_slice(&e);
                }
                if let Ok(mut f) = std::fs::File::create(path) {
                    let _ = f.write_all(&o.stdout);
                }
                o.status.code().unwrap_or(-1)
            }
            Err(_) => self.spawn_err(line, cmd, false),
        }
    }

    /// Run with stdout forwarded to ctx.out, stderr → ctx.err.
    /// Returns exit status.
    fn run(&mut self, line: u32, cmd: &str, args: &[String], set_e: bool) -> i32 {
        match Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .output()
        {
            Ok(mut o) => {
                if !o.stderr.is_empty() {
                    let e = std::mem::take(&mut o.stderr);
                    self.ctx.err.extend_from_slice(&e);
                }
                self.ctx.out.extend_from_slice(&o.stdout);
                o.status.code().unwrap_or(-1)
            }
            Err(_) => self.spawn_err(line, cmd, set_e),
        }
    }
}

/// `$(cmd)` semantics — strip trailing newlines only.
fn subst_trim(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout)
        .trim_end_matches('\n')
        .to_string()
}

/// Unquoted shell expansion: IFS whitespace word splitting.
fn isplit(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_string).collect()
}

/// `echo $var | sed -e 's,+,\\+,'` under set -e: returns the transformed
/// value, or None after recording the fatal exit.
fn echo_sed_plus(r: &mut Runner, line: u32, val: &str) -> Option<String> {
    let echoed = dash_echo(&isplit(val));
    let mut child = match Command::new("sed")
        .arg("-e")
        .arg("s,+,\\\\+,")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => {
            r.spawn_err(line, "sed", true);
            return None;
        }
    };
    if let Some(mut si) = child.stdin.take() {
        let _ = si.write_all(&echoed);
    }
    match child.wait_with_output() {
        Ok(mut o) => {
            if !o.stderr.is_empty() {
                let e = std::mem::take(&mut o.stderr);
                r.ctx.err.extend_from_slice(&e);
            }
            let rc = o.status.code().unwrap_or(-1);
            if rc != 0 {
                r.fatal = Some(rc);
                return None;
            }
            Some(subst_trim(&o))
        }
        Err(_) => {
            r.fatal = Some(127);
            None
        }
    }
}

/// dash `[ "$val" -ge N ]` / `-eq N`. None → "Illegal number" printed,
/// treated as false by the if (set -e does not apply to if conditions).
fn dash_int_cmp(ctx: &mut Ctx, line: u32, val: &str, op: &str, num: i64) -> Option<bool> {
    let t = val.trim();
    let parsed = (|| {
        let (neg, digits) = match t.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, t.strip_prefix('+').unwrap_or(t)),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let v: i64 = digits.parse().ok()?;
        Some(if neg { -v } else { v })
    })();
    match parsed {
        Some(v) => Some(if op == "-ge" { v >= num } else { v == num }),
        None => {
            ctx.eprint(&format!(
                "{}: {}: [: Illegal number: {}",
                ctx.prog0, line, val
            ));
            None
        }
    }
}

fn usageversion(ctx: &mut Ctx) {
    ctx.eprint(&format!(
        "Debian GNU/Linux {} {}.\n           Copyright (C) 2002-2006 Manoj Srivastava.\nThis is free software; see the GNU General Public Licence for copying\nconditions.  There is NO warranty.\n\nUsage: {}  [options] package_name path_for_configuration_file\nOptions:\n     -h,     --help          print this message\n     -f      --force         Force the association, even if another package\n                             used to own the configuration file.\n     -d [n], --debug    [n]  Set the Debug level to N\n     -n,     --no-action     Dry run. No action is actually taken.\n     -v,     --verbose       Make the script verbose\n     -p,     --purge         Remove any reference to the package/file association\n                             from the records\n             --state-dir bar Set the state directory to bar instead of the\n                             default '/var/lib/ucf'. Used mostly for testing.",
        ctx.prog, PVERSION, ctx.prog
    ));
}

/// Parse getopt's shell-quoted output into argv words.
fn parse_getopt_output(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                has = true;
                for c2 in chars.by_ref() {
                    if c2 == '\'' {
                        break;
                    }
                    cur.push(c2);
                }
            }
            '\\' => {
                has = true;
                if let Some(c2) = chars.next() {
                    cur.push(c2);
                }
            }
            c if c.is_ascii_whitespace() => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                has = true;
                cur.push(c);
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// `$action cmd args...` — empty action execs the command; an action
/// starting with the word "echo" invokes the dash echo builtin;
/// anything else prefixes the command line.
fn run_action(r: &mut Runner, line: u32, action: &str, cmd: &str, args: &[String]) -> i32 {
    let aw: Vec<String> = isplit(action);
    if aw.first().map(String::as_str) == Some("echo") {
        let mut eargs = aw[1..].to_vec();
        eargs.push(cmd.to_string());
        eargs.extend(args.iter().cloned());
        r.ctx.print_bytes(&dash_echo(&eargs));
        return 0;
    }
    let mut full = aw;
    full.push(cmd.to_string());
    full.extend(args.iter().cloned());
    let (head, tail) = full.split_first().unwrap();
    r.run(line, head, tail, true)
}

/// `[ -e reg -a ! -w reg ]` evaluated by a real dash `test` builtin —
/// identical access(2) semantics including root/capability handling.
fn reg_not_writable(r: &mut Runner, registry: &str) -> bool {
    let rc = r.run(
        305,
        "sh",
        &[
            "-c".into(),
            "[ -e \"$1\" -a ! -w \"$1\" ]".into(),
            "ucfr".into(),
            registry.to_string(),
        ],
        true,
    );
    rc == 0
}

pub fn run(argv0: &str, args: &[String]) -> i32 {
    let mut ctx = Ctx {
        prog: basename(argv0),
        prog0: argv0.to_string(),
        out: Vec::new(),
        err: Vec::new(),
    };
    let mut r = Runner::new(&mut ctx);

    // ---- getopt (line 216); failure exits via set -e with getopt's rc ----
    let mut gargs: Vec<String> = vec![
        "-a".into(),
        "-o".into(),
        "hd::D::fnvp".into(),
        "-n".into(),
        r.ctx.prog.clone(),
        "--long".into(),
        "help,debug::,DEBUG::,force,no-action,purge,verbose,state-dir:".into(),
        "--".into(),
    ];
    gargs.extend(args.iter().cloned());
    let gout = match r.capture(216, "getopt", &gargs, true) {
        Some(o) => o,
        None => return finish(r.ctx, r.fatal.unwrap_or(127)),
    };
    let grc = gout.status.code().unwrap_or(-1);
    if grc != 0 {
        return finish(r.ctx, grc);
    }
    let argv = parse_getopt_output(&String::from_utf8_lossy(&gout.stdout));

    // ---- option loop ----
    let mut vars = Vars {
        docmd: "YES".into(),
        action: String::new(),
        debug: "0".into(),
        statedir: "/var/lib/ucf".into(),
        ..Vars::default()
    };
    // Unset markers for shell-unset vars.
    for n in ["FORCE", "VERBOSE", "PURGE", "THREEWAY", "conf_state_dir"] {
        vars.set(n, "__UCFR_UNSET__");
    }
    vars.set("VERBOSE", ""); // VERBOSE=''

    let mut i = 0usize;
    loop {
        if i >= argv.len() {
            break;
        }
        match argv[i].as_str() {
            "-h" | "--help" => {
                usageversion(r.ctx);
                return finish(r.ctx, 0);
            }
            "-n" | "--no-action" => {
                vars.set("action", "echo");
                vars.set("docmd", "NO");
                i += 1;
            }
            "-v" | "--verbose" => {
                vars.set("VERBOSE", "1");
                i += 1;
            }
            "-f" | "--force" => {
                vars.set("FORCE", "1");
                i += 1;
            }
            "--state-dir" => {
                vars.set(
                    "opt_state_dir",
                    argv.get(i + 1).map(String::as_str).unwrap_or(""),
                );
                i += 2;
            }
            "-D" | "-d" | "--debug" | "--DEBUG" => {
                i += 2; // optional arg token consumed; DEBUG unused
            }
            "-p" | "--purge" => {
                vars.set("PURGE", "YES");
                i += 1;
            }
            "--" => {
                i += 1;
                break;
            }
            _ => {
                r.ctx.eprint(&format!("{}: Internal error!", r.ctx.prog));
                return finish(r.ctx, 1);
            }
        }
    }
    let positional: Vec<String> = if i <= argv.len() {
        argv[i..].to_vec()
    } else {
        Vec::new()
    };

    // ---- root check (line 249) ----
    let idout = match r.capture(249, "id", &["-u".to_string()], true) {
        Some(o) => o,
        None => return finish(r.ctx, r.fatal.unwrap_or(127)),
    };
    let idrc = idout.status.code().unwrap_or(-1);
    // test "$(id -u)" != 0 — string compare; failure → "" != 0 → true.
    let uid = if idrc == 0 {
        subst_trim(&idout)
    } else {
        String::new()
    };
    if uid != "0" && vars.get("docmd") == "YES" {
        r.ctx
            .eprint(&format!("{}: Need to be run as root.", r.ctx.prog));
        r.ctx
            .eprint(&format!("{}: Setting up no action mode.", r.ctx.prog));
        vars.set("action", "echo");
        vars.set("docmd", "NO");
    }

    // ---- arg count ----
    if positional.len() != 2 {
        r.ctx.eprint(&format!(
            "{}: *** ERROR: Need exactly two arguments, got {}",
            r.ctx.prog,
            positional.len()
        ));
        r.ctx.eprint("");
        usageversion(r.ctx);
        return finish(r.ctx, 3);
    }

    // ---- setq pkg (line ~262) ----
    let verbose_now = vars.nonempty("VERBOSE");
    let pkg_val = positional[0].clone();
    if pkg_val.is_empty() {
        r.ctx.eprint(&format!(
            "{}: Unable to determine The Package name",
            r.ctx.prog
        ));
        return finish(r.ctx, 1);
    }
    if verbose_now {
        r.ctx
            .eprint(&format!("{}: The Package name is {}", r.ctx.prog, pkg_val));
    }
    vars.set("pkg", &pkg_val);

    // ---- setq conf_file ----
    let conf_val = positional[1].clone();
    if conf_val.is_empty() {
        r.ctx.eprint(&format!(
            "{}: Unable to determine The Configuration file",
            r.ctx.prog
        ));
        return finish(r.ctx, 1);
    }
    if verbose_now {
        r.ctx.eprint(&format!(
            "{}: The Configuration file is {}",
            r.ctx.prog, conf_val
        ));
    }
    vars.set("conf_file", &conf_val);

    // ---- setq real_conf_file (line 269) ----
    let mut rargs = vec!["-q".to_string(), "-m".to_string()];
    rargs.extend(isplit(vars.get("conf_file")));
    let rout = match r.capture(269, "readlink", &rargs, true) {
        Some(o) => o,
        None => return finish(r.ctx, r.fatal.unwrap_or(127)),
    };
    let rrc = rout.status.code().unwrap_or(-1);
    if rrc != 0 {
        return finish(r.ctx, rrc);
    }
    let real_val = subst_trim(&rout);
    if real_val.is_empty() {
        r.ctx.eprint(&format!(
            "{}: Unable to determine The (real) Configuration file",
            r.ctx.prog
        ));
        return finish(r.ctx, 1);
    }
    if verbose_now {
        r.ctx.eprint(&format!(
            "{}: The (real) Configuration file is {}",
            r.ctx.prog, real_val
        ));
    }
    vars.set("real_conf_file", &real_val);

    // ---- _re vars (lines 271-273) ----
    for (name, line) in [
        ("pkg_re", 271u32),
        ("conf_file_re", 272),
        ("real_conf_file_re", 273),
    ] {
        // echo $var uses the ORIGINAL var, not the _re slot.
        let src = match name {
            "pkg_re" => vars.get("pkg").to_string(),
            "conf_file_re" => vars.get("conf_file").to_string(),
            _ => vars.get("real_conf_file").to_string(),
        };
        match echo_sed_plus(&mut r, line, &src) {
            Some(v) => vars.set(name, &v),
            None => return finish(r.ctx, r.fatal.unwrap_or(1)),
        }
    }

    // ---- fully-qualified check ----
    if !vars.get("conf_file_re").starts_with('/') {
        r.ctx.eprint(&format!(
            "{}: Need a fully qualified path for the file \"{}\"",
            r.ctx.prog,
            vars.get("conf_file")
        ));
        return finish(r.ctx, 0);
    }

    // ---- /etc/ucf.conf (line 287) ----
    if Path::new("/etc/ucf.conf").is_file() {
        if let Some(rc) = source_ucf_conf(&mut r, &vars) {
            return finish(r.ctx, rc);
        }
        // apply dumped vars back into `vars`
        if let Some(dumped) = &r.last_dump {
            for (k, v) in dumped {
                vars.set(k, v);
            }
        }
    }

    // ---- statedir selection (lines ~292-298) ----
    // setq statedir — verbose echo uses pre-normalization VERBOSE.
    let sd = if vars.nonempty("opt_state_dir") {
        vars.get("opt_state_dir").to_string()
    } else if std::env::var("UCF_STATE_DIR")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
    {
        std::env::var("UCF_STATE_DIR").unwrap()
    } else if vars.nonempty("conf_state_dir") {
        vars.get("conf_state_dir").to_string()
    } else {
        "/var/lib/ucf".to_string()
    };
    if sd.is_empty() {
        r.ctx.eprint(&format!(
            "{}: Unable to determine The State directory",
            r.ctx.prog
        ));
        return finish(r.ctx, 1);
    }
    if vars.nonempty("VERBOSE") {
        r.ctx
            .eprint(&format!("{}: The State directory is {}", r.ctx.prog, sd));
    }
    vars.set("statedir", &sd);

    // VERBOSE=0 → '' (line 302)
    if vars.get("VERBOSE") == "0" {
        vars.set("VERBOSE", "");
    }
    let verbose = vars.nonempty("VERBOSE");

    let registry = format!("{}/registry", vars.get("statedir"));

    // ---- registry write-privilege check ----
    let regp = Path::new(&registry);
    if regp.exists() {
        let not_writable = reg_not_writable(&mut r, &registry);
        if let Some(c) = r.fatal.take() {
            return finish(r.ctx, c);
        }
        if not_writable {
            r.ctx.eprint(&format!(
                "{}: do not have write privilege to the registry data",
                r.ctx.prog
            ));
            if vars.get("docmd") == "YES" {
                return finish(r.ctx, 1);
            }
        }
    }

    // ---- mkdir / touch via $action (lines 316, 320) ----
    if !Path::new(vars.get("statedir")).is_dir() {
        let action = vars.get("action").to_string();
        let sd2 = vars.get("statedir").to_string();
        let rc = run_action(&mut r, 316, &action, "mkdir", &["-p".into(), sd2]);
        if rc != 0 {
            return finish(r.ctx, rc);
        }
    }
    if !regp.is_file() {
        let action = vars.get("action").to_string();
        let rc = run_action(
            &mut r,
            320,
            &action,
            "touch",
            std::slice::from_ref(&registry),
        );
        if rc != 0 {
            return finish(r.ctx, rc);
        }
    }

    if verbose {
        r.ctx
            .eprint(&format!("{}: The registry exists", r.ctx.prog));
    }

    // ---- count (line 329) ----
    let pattern = format!("[[:space:]]{}$", vars.get("real_conf_file_re"));
    let count = {
        let args = vec![
            "-E".to_string(),
            "--count".to_string(),
            pattern.clone(),
            registry.clone(),
        ];
        match r.capture(329, "grep", &args, true) {
            Some(o) => {
                let _ = o.status; // || true
                subst_trim(&o)
            }
            None => return finish(r.ctx, r.fatal.unwrap_or(127)),
        }
    };

    // ---- corrupt check (line 331) ----
    if dash_int_cmp(r.ctx, 331, &count, "-ge", 2).unwrap_or(false) {
        r.ctx.eprint(&format!(
            "{}: Corrupt registry: Duplicate entries for {}",
            r.ctx.prog,
            vars.get("conf_file")
        ));
        let args = vec!["-E".to_string(), pattern.clone(), registry.clone()];
        let _ = r.run(332, "grep", &args, true);
        if let Some(c) = r.fatal.take() {
            return finish(r.ctx, c);
        }
        let code: i64 = count.trim().parse().unwrap_or(0);
        return finish(r.ctx, (code as u8) as i32);
    }

    // ---- dispatch (lines 337-341): `$action fn_name` ----
    // action="" runs the function; action="echo" (dry run) merely echoes
    // the function name — the registry logic never executes.
    let funcname = if vars.nonempty("PURGE") {
        "purge_from_registry"
    } else {
        "replace_in_registry"
    };
    let action = vars.get("action").to_string();
    if action.is_empty() {
        if vars.nonempty("PURGE") {
            purge_from_registry(&mut r, &vars, &registry, &pattern, &count);
        } else {
            replace_in_registry(&mut r, &vars, &registry, &pattern, &count);
        }
        if let Some(c) = r.fatal.take() {
            return finish(r.ctx, c);
        }
        finish(r.ctx, r.exit_code.unwrap_or(0))
    } else {
        let rc = run_action(&mut r, 339, &action, funcname, &[]);
        if let Some(c) = r.fatal.take() {
            return finish(r.ctx, c);
        }
        if rc != 0 {
            return finish(r.ctx, rc);
        }
        finish(r.ctx, 0)
    }
}

fn finish(ctx: &mut Ctx, code: i32) -> i32 {
    use std::io::Write as _;
    let _ = std::io::stdout().write_all(&ctx.out);
    let _ = std::io::stderr().write_all(&ctx.err);
    code
}

/// Source /etc/ucf.conf in `sh -ec`, dumping VAR_NAMES on fd redirected
/// to a temp file. Returns Some(rc) on failure, None on success; the
/// dumped vars are stored in `r.last_dump`.
fn source_ucf_conf(r: &mut Runner, vars: &Vars) -> Option<i32> {
    let dump_path = std::env::temp_dir().join(format!("ucfr-dump-{}", std::process::id()));
    // Build the sh program. Current var values arrive via UCFR_V_<name>
    // env vars (unset → marker). `done > "$1"` redirects only the dump.
    let mut script = String::from(
        "for v in FORCE VERBOSE docmd action DEBUG PURGE THREEWAY conf_state_dir opt_state_dir statedir pkg conf_file real_conf_file pkg_re conf_file_re real_conf_file_re; do\n  eval \"$v=\\\"\\${UCFR_V_$v-__UCFR_UNSET__}\\\"\"\ndone\n. /etc/ucf.conf\nfor v in FORCE VERBOSE docmd action DEBUG PURGE THREEWAY conf_state_dir opt_state_dir statedir pkg conf_file real_conf_file pkg_re conf_file_re real_conf_file_re; do\n  eval \"printf '%s\\t%s\\n' \\\"$v\\\" \\\"\\${$v-__UCFR_UNSET__}\\\"\"\ndone > \"$1\"\n",
    );
    let _ = &mut script;
    let mut cmd = Command::new("sh");
    cmd.arg("-ec")
        .arg(script)
        .arg("ucfr")
        .arg(&dump_path)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped());
    // Pass current values.
    for n in VAR_NAMES {
        let v = vars.get(n);
        if v != "__UCFR_UNSET__" {
            cmd.env(format!("UCFR_V_{}", n), v);
        }
    }
    match cmd.output() {
        Ok(mut o) => {
            if !o.stderr.is_empty() {
                let e = std::mem::take(&mut o.stderr);
                r.ctx.err.extend_from_slice(&e);
            }
            let rc = o.status.code().unwrap_or(-1);
            if rc != 0 {
                return Some(rc);
            }
        }
        Err(_) => {
            r.spawn_err(287, "sh", true);
            return Some(r.fatal.unwrap_or(127));
        }
    }
    if let Ok(content) = std::fs::read(&dump_path) {
        let mut map = Vec::new();
        for line in content.split(|&b| b == b'\n') {
            if line.is_empty() {
                continue;
            }
            if let Some(tab) = line.iter().position(|&b| b == b'\t') {
                let name = String::from_utf8_lossy(&line[..tab]).into_owned();
                let val = String::from_utf8_lossy(&line[tab + 1..]).into_owned();
                map.push((name, val));
            }
        }
        r.last_dump = Some(map);
    }
    let _ = std::fs::remove_file(&dump_path);
    None
}

/// old_pkg=$(grep -E "PAT" registry | awk '{print $1;}') — pipeline rc is
/// awk's, so a grep failure still yields "" without aborting.
fn old_pkg(r: &mut Runner, line: u32, registry: &str, pattern: &str) -> String {
    let gargs = vec!["-E".to_string(), pattern.to_string(), registry.to_string()];
    let grep = Command::new("grep")
        .args(&gargs)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn();
    let gout_bytes = match grep {
        Ok(c) => match c.wait_with_output() {
            Ok(mut o) => {
                if !o.stderr.is_empty() {
                    let e = std::mem::take(&mut o.stderr);
                    r.ctx.err.extend_from_slice(&e);
                }
                o.stdout
            }
            Err(_) => Vec::new(),
        },
        Err(_) => {
            r.spawn_err(line, "grep", false);
            Vec::new()
        }
    };

    let awk = Command::new("awk")
        .arg("{print $1;}")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn();
    match awk {
        Ok(mut child) => {
            use std::io::Write as _;
            if let Some(mut si) = child.stdin.take() {
                let _ = si.write_all(&gout_bytes);
            }
            match child.wait_with_output() {
                Ok(mut o) => {
                    if !o.stderr.is_empty() {
                        let e = std::mem::take(&mut o.stderr);
                        r.ctx.err.extend_from_slice(&e);
                    }
                    let rc = o.status.code().unwrap_or(-1);
                    if rc != 0 {
                        r.fatal = Some(rc);
                    }
                    subst_trim(&o)
                }
                Err(_) => String::new(),
            }
        }
        Err(_) => {
            r.spawn_err(line + 1, "awk", true);
            String::new()
        }
    }
}

/// cp lines: loop cp is one source line; final `cp registry registry.0`
/// is `final_line`. (purge: 76/83, replace: 139/148)
fn rotate(r: &mut Runner, vars: &Vars, registry: &str, loop_line: u32, final_line: u32) {
    let docmd_yes = vars.get("docmd") == "YES";
    for i in (0..=6i64).rev() {
        let src = format!("{}.{}", registry, i);
        if Path::new(&src).exists() {
            let dst = format!("{}.{}", registry, i + 1);
            if docmd_yes {
                let rc = r.run(
                    loop_line,
                    "cp",
                    &["-f".into(), src.clone(), dst.clone()],
                    true,
                );
                if rc != 0 {
                    r.fatal = Some(rc);
                    return;
                }
            } else {
                r.ctx
                    .print_bytes(&dash_echo(&["cp".into(), "-f".into(), src, dst]));
            }
        }
    }
    let src = registry.to_string();
    let dst = format!("{}.0", registry);
    if docmd_yes {
        let rc = r.run(final_line, "cp", &["-f".into(), src, dst], true);
        if rc != 0 {
            r.fatal = Some(rc);
        }
    } else {
        r.ctx
            .print_bytes(&dash_echo(&["cp".into(), "-f".into(), src, dst]));
    }
}

fn purge_from_registry(r: &mut Runner, vars: &Vars, registry: &str, pattern: &str, count: &str) {
    if !Path::new(registry).exists() {
        r.ctx.eprint(&format!(
            "{}: Internal error: {}/registry does not exist",
            r.ctx.prog,
            vars.get("statedir")
        ));
        r.exit_code = Some(6);
        return;
    }
    if dash_int_cmp(r.ctx, 56, count, "-eq", 0).unwrap_or(false) {
        if vars.nonempty("VERBOSE") {
            r.ctx.eprint(&format!(
                "{}: Association already purged. No changes.",
                r.ctx.prog
            ));
        }
        r.exit_code = Some(0);
        return;
    }
    let pkg = vars.get("pkg").to_string();
    let opkg = old_pkg(r, 62, registry, pattern);
    if r.fatal.is_some() {
        return;
    }
    if pkg != opkg {
        r.ctx.eprint(&format!(
            "ucfr: Association belongs to {}, not {}",
            opkg, pkg
        ));
        if !vars.nonempty("FORCE") {
            r.ctx.eprint("ucfr: Aborting");
            r.exit_code = Some(5);
            return;
        }
    }
    rotate(r, vars, registry, 76, 83);
    if r.fatal.is_some() {
        return;
    }
    // set +e region — whole tail is inside `if docmd YES`.
    if vars.get("docmd") == "YES" {
        let tmp = format!("{}.tmp", registry);
        if vars.nonempty("VERBOSE") {
            // echo "<whole line>" — single argument, like the script.
            r.ctx.print_bytes(&dash_echo(&[format!(
                "grep -Ev [[:space:]]{}$ {}/registry >\\",
                vars.get("real_conf_file_re"),
                vars.get("statedir")
            )]));
            r.ctx.print_bytes(&dash_echo(&[format!(
                "\t{}/registry.tmp || true",
                vars.get("statedir")
            )]));
        }
        let _ = r.redirect_to_file(
            94,
            "grep",
            &[
                "-Ev".into(),
                format!("[[:space:]]{}$", vars.get("real_conf_file_re")),
                registry.to_string(),
            ],
            Path::new(&tmp),
        );
        let _ = r.run(97, "mv", &["-f".into(), tmp, registry.to_string()], false);
    }
    r.exit_code = Some(0);
}

fn replace_in_registry(r: &mut Runner, vars: &Vars, registry: &str, pattern: &str, count: &str) {
    if !Path::new(registry).exists() {
        r.ctx.eprint(&format!(
            "{}: Internal error: {}/registry does not exist",
            r.ctx.prog,
            vars.get("statedir")
        ));
        r.exit_code = Some(6);
        return;
    }
    if dash_int_cmp(r.ctx, 110, count, "-eq", 1).unwrap_or(false) {
        let pkg = vars.get("pkg").to_string();
        let opkg = old_pkg(r, 111, registry, pattern);
        if r.fatal.is_some() {
            return;
        }
        if pkg != opkg {
            // divert_package=$(dpkg-divert --listpackage "$conf_file")
            let dargs = vec![
                "--listpackage".to_string(),
                vars.get("conf_file").to_string(),
            ];
            let div = match r.capture(115, "dpkg-divert", &dargs, true) {
                Some(o) => {
                    let rc = o.status.code().unwrap_or(-1);
                    if rc != 0 {
                        r.fatal = Some(rc);
                        return;
                    }
                    subst_trim(&o)
                }
                None => return,
            };
            if !div.is_empty() {
                if vars.nonempty("VERBOSE") {
                    r.ctx.eprint(&format!(
                        "{}: Package {} will not take away diverted {} from package {}",
                        r.ctx.prog,
                        pkg,
                        vars.get("conf_file"),
                        div
                    ));
                }
                r.exit_code = Some(0);
                return;
            }
            if !vars.nonempty("FORCE") {
                r.ctx.eprint(&format!(
                    "{}: Attempt from package {}  to take {} away from package {}",
                    r.ctx.prog,
                    pkg,
                    vars.get("real_conf_file"),
                    opkg
                ));
                r.ctx.eprint("ucfr: Aborting.");
                r.exit_code = Some(4);
                return;
            }
        } else {
            if vars.nonempty("VERBOSE") {
                r.ctx.eprint(&format!(
                    "{}: Association already recorded. No changes.",
                    r.ctx.prog
                ));
            }
            r.exit_code = Some(0);
            return;
        }
    }
    rotate(r, vars, registry, 139, 148);
    if r.fatal.is_some() {
        return;
    }
    let tmp = format!("{}.tmp", registry);
    if vars.get("docmd") == "YES" {
        // set +e
        if vars.nonempty("VERBOSE") {
            r.ctx.print_bytes(&dash_echo(&[format!(
                "grep -Ev \"[[:space:]]{}$\" \"{}/registry\"  \\",
                vars.get("real_conf_file_re"),
                vars.get("statedir")
            )]));
            r.ctx.print_bytes(&dash_echo(&[format!(
                "\t{}/registry.tmp || true",
                vars.get("statedir")
            )]));
            r.ctx.print_bytes(&dash_echo(&[format!(
                "echo \"{} \t {}\" >> \"{}/registry.tmp\"",
                vars.get("pkg"),
                vars.get("real_conf_file"),
                vars.get("statedir")
            )]));
            r.ctx.print_bytes(&dash_echo(&[format!(
                "mv -f  {}/registry.tmp {}/registry",
                vars.get("statedir"),
                vars.get("statedir")
            )]));
        }
        let _ = r.redirect_to_file(
            160,
            "grep",
            &[
                "-Ev".into(),
                format!("[[:space:]]{}$", vars.get("real_conf_file_re")),
                registry.to_string(),
            ],
            Path::new(&tmp),
        );
        // echo "$pkg \t $real_conf_file" >> tmp — literal TAB in arg.
        let line = dash_echo(&[format!(
            "{} \t {}",
            vars.get("pkg"),
            vars.get("real_conf_file")
        )]);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&tmp)
        {
            let _ = f.write_all(&line);
        }
        let _ = r.run(163, "mv", &["-f".into(), tmp, registry.to_string()], false);
    } else {
        r.ctx.print_bytes(&dash_echo(&[format!(
            "grep -Ev \"[[:space:]]{}$\" \"{}/registry\"  \\",
            vars.get("real_conf_file_re"),
            vars.get("statedir")
        )]));
        r.ctx.print_bytes(&dash_echo(&[format!(
            "\t{}/registry.tmp || true",
            vars.get("statedir")
        )]));
        r.ctx.print_bytes(&dash_echo(&[format!(
            "echo \"{} \t {}\" >> \"{}/registry.tmp\"",
            vars.get("pkg"),
            vars.get("real_conf_file"),
            vars.get("statedir")
        )]));
        r.ctx.print_bytes(&dash_echo(&[format!(
            "mv -f  {}/registry.tmp {}/registry",
            vars.get("statedir"),
            vars.get("statedir")
        )]));
    }
    r.exit_code = Some(0);
}

fn main() -> std::process::ExitCode {
    let mut it = std::env::args_os();
    let argv0 = it
        .next()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ucfr".to_string());
    let args: Vec<String> = it.map(|a| a.to_string_lossy().into_owned()).collect();
    std::process::ExitCode::from(run(&argv0, &args) as u8)
}
