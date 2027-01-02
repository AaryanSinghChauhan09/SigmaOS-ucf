# SigmaOS-ucf

ucf-compatible conffile manager: md5sum state registry, debconf prompting, three-way merge, dpkg-divert awareness

**Status:** Implemented · stability `beta` · rust · GPL-3.0-or-later

## Component Contract

- **Provides:** `sigmaos-ucf`, `ucfr`
- **Depends on:** none declared
- **Test evidence:** `cargo test`
- **Next milestone:** runtime integration

## Overview

> `ucf`-compatible conffile manager

The "Update Configuration File" tool: decides whether a conffile shipped by
a package update should replace, keep, or merge with the administrator's
local version — using md5sum state, debconf prompting, three-way merge, and
dpkg-divert awareness.

## Details

- **Kind:** binary + library (`SigmaOS-ucf`), also ships `ucfr`
- **Language:** Rust
- **Maturity:** Implemented — `cargo test`
- **License:** GPL-3.0-or-later

## Build & Test

```sh
cargo build --release
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

## Usage

```sh
sigmaos-ucf [options] <old-file> <new-file> <target-file>
sigmaos-ucf --three-way --debconf <file>... 
sigmaos-ucf --purge / --summary / --verbose / --debug / --force
```

Maintains `/var/lib/ucf/hashfile` and `/var/lib/ucf/hashdir` state;
prompts via debconf unless `--force`/`--yes` semantics apply.

## What's next

Runtime integration — see `COMPONENT.toml`.

## See Also

- [SigmaOS-dpkg-divert](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg-divert) —
  divert-aware counterpart
- [SigmaOS-dpkg-query](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg-query)

## Links

- [Repository](https://github.com/AaryanSinghChauhan09/SigmaOS-ucf)
- [README](../README.md) · [AGENTS](../AGENTS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [SigmaOS Fleet Registry](https://github.com/AaryanSinghChauhan09/SigmaOS)
- [SigmaOS Documentation](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki)
