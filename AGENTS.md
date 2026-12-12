# rmp

rmp builds Rust multi-platform apps: a Rust core (all logic) rendered by thin SwiftUI shells on iOS and macOS,
driven by a CLI made for agents (one JSON object on stdout, stable error codes, no prompts).

## Layout

- `crates/rmp-runtime` — the runtime apps link (actor, effects, journal seam, faults, sidecar, TestCore, drive).
- `crates/rmp-cli` — the `rmp` binary. `src/cmd/*` one file per command; `env.rs`/`proc.rs` build every child.
- `templates/app` — the app template (minijinja, embedded); `template.toml` lists files and ownership classes.
- `tests/acceptance/m1.sh` — the 39 acceptance tests (`bare`, `devshell`, `poison`); `tests/fixtures/`.
- `docs/` — cli.md (contract), runtime.md, env.md, nix.md. `schemas/` — JSON Schemas of the output.

## Working here

- `nix develop` (or direnv) for the pinned toolchain. Lint with the toolchain's own binaries:
  `cargo-clippy clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all -- --check` with
  `RUSTC` set to the devshell rustc (a rustup proxy in `~/.cargo/bin` otherwise wins).
- `cargo test --workspace` runs on Linux and macOS. Apple paths are covered by `tests/acceptance/m1.sh`.
- Template changes must stay rustfmt-clean for any app name and must not contain the word "demo".
- Error codes are stable: add, never rename (`error.rs` has a test that every `"E_…"` literal is listed).
- No secrets, no personal emails: this repo is public.
