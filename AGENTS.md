# AGENTS.md — SigmaOS-ucf

SigmaOS component. Automated agents must:
- Maintain `#![forbid(unsafe_code)]`.
- Keep code/docs SigmaOS-native.
- Run `cargo test`, `cargo clippy -- -D warnings`, `cargo fmt` before committing.
- Keep `COMPONENT.toml`, `README.md`, `tools-sigmaos.sh` up to date.

## Rules
- Single `main` branch; GPL-3.0-or-later; no hardcoded secrets.
- No stubs — real working code only.

## Repository Skill

- Read `.agents/skills/sigmaos-ucf-maintenance/SKILL.md` before changing code, tests, manifests, or documentation.

- Also load `~/.agents/skills/sigmaos-universal-component-maintenance/SKILL.md` (universal rules for all SigmaOS repos).
- Also load `~/.agents/skills/sigmaos-engineering-principles-extended/SKILL.md` (domain-specific rules).
## Component notes

- `sigmaos-ucf` (src/lib.rs + src/main.rs): ucf-compatible conffile manager.
- `ucfr` (src/bin/ucfr.rs): faithful port of Debian's `ucfr` (ucf
  "Revision 3.00", 344-line POSIX sh). Shells out to real `getopt`, `id`,
  `readlink`, `sed`, `grep`, `awk`, `seq`, `cp`, `mv`, `touch`, `mkdir`,
  `dpkg-divert`, `sh` via PATH; reimplements dash `echo` backslash
  semantics and `[` integer-comparison diagnostics (with script line
  numbers) in Rust.
- ucfr fidelity quirks replicated: non-root forces `action=echo
  docmd=NO`; dry-run `$action fn` dispatch echoes the function name and
  never executes it; `/etc/ucf.conf` sourced via `sh -c` dump;
  state-dir precedence opt > UCF_STATE_DIR > conf > /var/lib/ucf;
  registry backup rotation .6→.7 … registry→registry.0; append line
  `pkg␣⇥␣path`; corrupt-registry exit = grep match count; purge prints
  "Association belongs to" unconditionally on owner mismatch (abort
  exit 5 only without -f).
- Differential-verified vs real ucfr: 61 dry-run + 47 fake-root
  (`unshare -r`) cases byte-identical (stdout, stderr, rc, registry
  trees), incl. ucf.conf sourcing via mount-namespace bind.
- Known approximation: non-UTF-8 argv bytes are lossy-converted
  (real sh passes raw bytes); valid-UTF-8 paths (e.g. UTF-8 conf names)
  are byte-exact.
- Also load `.agents/skills/sigmaos-debian-mint-parity/SKILL.md`, `.agents/skills/sigmaos-testing-and-verification/SKILL.md`, and `.agents/skills/sigmaos-docs-wiki-and-security/SKILL.md`.
