---
summary: How rmp builds every child process environment (the scrub), where tools come from, and how Xcode is chosen.
read_when: A build behaves differently inside and outside a devshell, a native crate needs a tool or variable, or Xcode selection surprises you.
---

# Environment rules

Every child process is built by one module (`crates/rmp-cli/src/env.rs` + `proc.rs`): an argv vector, an
exact environment, a timeout, output to the log. No shell strings.

## The exception: nix

`nix` runs with the **inherited** environment, unchanged (it needs `NIX_CONFIG`, proxies, certificates).

## Base environment (macOS, every other child)

Starts **empty**, then: `HOME USER LOGNAME`; `TMPDIR` (else `/tmp`); `LANG` (else `en_US.UTF-8`), `LC_ALL`,
`TERM` if set; `PATH = /usr/bin:/bin:/usr/sbin:/sbin` + the resolved cargo dir + the xcodegen dir +
`[env].path_tools` dirs; `DEVELOPER_DIR` = the chosen Xcode; `LIBCLANG_PATH` = Xcode's toolchain lib;
`CC_/CXX_/AR_<host>` and the host linker = `/usr/bin/clang…`; `RUSTC`/`RUSTFMT` = the devshell's (so a
rustup proxy in `~/.cargo/bin` cannot swap the compiler); `CARGO_HOME`, private-git and proxy variables if
set; `RMP_INSIDE=1`; and every name or `PREFIX_*` pattern in `rmp.toml [env] pass` (devshell value first).

Everything else is gone — `SDKROOT`, `CC`, `LD`, `AR`, `LIBRARY_PATH`, `CFLAGS`, `RUSTFLAGS`,
`CARGO_BUILD_TARGET`, `CARGO_TARGET_DIR`, `RUSTC_WRAPPER`, `*_DEPLOYMENT_TARGET`, `NIX_*`, … `rmp doctor`
lists what it removed (`env.scrubbed`). A compiler cache is opt-in: `pass = ["RUSTC_WRAPPER", "SCCACHE_*"]`.

`cargo-clippy` and `cargo-fmt` are invoked by absolute path from the devshell's toolchain.

## Per-target cargo variables

For `cargo rustc --target T`: `IPHONEOS_/MACOSX_DEPLOYMENT_TARGET` from `rmp.toml`, `CC_/CXX_/AR_<t>`,
`CARGO_TARGET_<T>_LINKER`, and `BINDGEN_EXTRA_CLANG_ARGS_<t> = -isysroot <sdk>`. **`SDKROOT` is never set**:
it would point host build scripts at the iPhone SDK (`tests/fixtures/hostc-build-dep` keeps this honest).

## Finding Xcode

`--xcode` → `rmp.toml [apple] xcode` → `org.toml [apple] xcode` → `xcode-select -p` (run with an empty
environment). Valid = not in `/nix/store`, not the Command Line Tools, and has the iOS Simulator SDK. An
inherited `DEVELOPER_DIR` is never trusted. rmp never changes `xcode-select` and never picks the newest Xcode.

## Linux

The inherited environment is used unchanged (no Xcode to protect). `drive`, `check` (without `--full`),
`gen`, `bindings` work there.
