---
summary: The rmp CLI contract — output, exit codes, error codes, and every M1 command with its result.
read_when: You call rmp from an agent or a script, or you change a command's output.
---

# rmp CLI

## Contract (every command)

- **Output.** `--json` or `--human`; else `RMP_OUTPUT=json|human`; else JSON when stdout is not a terminal.
  In JSON mode stdout is exactly one JSON object and a newline, on success and on failure.
- **stderr** carries short step lines. Child output goes to `.rmp/logs/<command>-<utc>.log`; `-v` also
  streams it to stderr.
- **No prompts.** Ambiguity is an error with `choices`.
- **Global flags:** `--json`, `--human`, `-v`, `--cwd <dir>` (default: nearest ancestor with `rmp.toml`),
  `--xcode <path>`.
- **Idempotent.** Files are rewritten only when their bytes change.
- **One build at a time** per project (`.rmp/lock`; waits up to 600 s, then `E_LOCKED`).
- **rmp finds its own tools.** It loads the project's devshell with `nix print-dev-env` (cached under
  `.rmp/devenv/`), takes only `PATH` (to resolve cargo, rustc, xcodegen, `[env].path_tools`) and the
  variables named in `[env].pass`, and re-executes the devshell's `rmp` if its major.minor differs.
  `RMP_DEVENV=inherit` uses the inherited `PATH` instead. See [env.md](env.md).

```json
{"ok": true, "command": "run", "rmp": "0.1.0", "schema": 1, "duration_ms": 8421, "result": {}, "warnings": []}
{"ok": false, "command": "run", "rmp": "0.1.0", "schema": 1, "duration_ms": 913,
 "error": {"code": "E_…", "message": "…", "hint": "a command to run next, or null", "choices": [],
           "log": ".rmp/logs/run-….log", "excerpt": [], "details": {}},
 "result": {}, "warnings": []}
```

`result` is present on failure when the command produced a report (`doctor`, `check`, `gen --check`,
`bindings --check`, `new` when bootstrap failed). Schemas: [`schemas/`](../schemas/).

**Exit codes:** 0 ok · 1 a tool or build failed · 2 usage, config, ambiguity, not implemented ·
3 a check failed (drift, tests, lint) · 4 the environment is incomplete.

**Error codes** (stable; new ones may be added, none renamed):

| Exit | Codes |
|---|---|
| 2 | `E_USAGE` `E_NOT_A_PROJECT` `E_CONFIG_INVALID` `E_NAME_INVALID` `E_DIR_EXISTS` `E_PLATFORM_UNSUPPORTED` `E_DEVICE_AMBIGUOUS` `E_DEVICE_NOT_FOUND` `E_VERSION_MISMATCH` `E_NOT_IMPLEMENTED` `E_DRIVE_BAD_INPUT` |
| 4 | `E_NOT_MACOS` `E_NIX_MISSING` `E_DEVENV_FAILED` `E_XCODE_NOT_FOUND` `E_XCODE_SDK_MISSING` `E_TOOL_MISSING` `E_RUST_TARGET_MISSING` `E_SIM_RUNTIME_MISSING` `E_DOCTOR_FAILED` |
| 1 | `E_CARGO_FAILED` `E_BINDGEN_FAILED` `E_XCFRAMEWORK_FAILED` `E_XCODEGEN_FAILED` `E_XCODEBUILD_FAILED` `E_SWIFT_TEST_FAILED` `E_SIM_CREATE_FAILED` `E_SIM_BOOT_FAILED` `E_INSTALL_FAILED` `E_LAUNCH_FAILED` `E_APP_NOT_READY` `E_APP_FAULTED` `E_STALE_CORE` `E_NO_APP_DATA` `E_SHOT_FAILED` `E_BOOTSTRAP_FAILED` `E_LOCKED` `E_TIMEOUT` `E_IO` `E_INTERNAL` |
| 3 | `E_GEN_DRIFT` `E_BINDINGS_DRIFT` `E_CHECK_FAILED` |

**Warnings:** `W_ORG_UNKNOWN_KEY` `W_NOT_IN_DEVSHELL` `W_XCODE_UNTESTED` `W_ENV_SCRUBBED`
`W_BOOTSTRAP_SKIPPED` `W_STATE_BUDGET` `W_INIT_SLOW` `W_NOT_SETTLED` `W_LINK_CHANGED`
`W_ENTITLEMENTS_UNSIGNED` `W_SIM_DEVICE_TYPE`.

Compiler errors from Rust and Swift come back in one shape, `error.details.diagnostics:
[{file, line, column, severity, message, notes, generated}]` (at most 50). `generated: true` means the error is
in a file rmp owns; the fix is the command in `hint`, never an edit.

## Commands

| Command | What it does |
|---|---|
| `rmp new <name> [--bundle-id] [--display-name] [--dir] [--platforms ios,macos] [--no-git] [--no-bootstrap] [--rmp-source <checkout> \| --rmp-rev <rev>]` | Render the app, `git init`, bootstrap (devshell, `Cargo.lock`, bindings), one commit. |
| `rmp doctor [--platform ios\|macos]` | Every check, nothing changed. Any `fail` → `E_DOCTOR_FAILED` (exit 4) with the report. |
| `rmp gen [--check] [--prune-link]` | Render generated (G) and derived (D) files; `--check` reports drift (`E_GEN_DRIFT`, exit 3). |
| `rmp bindings [--check]` | Host static library → uniffi-bindgen → committed Swift + contract hash. |
| `rmp drive [--script f] [--data-dir d] [--arg k=v] [--final-only] [--settle-ms n]` | Run the core headless from JSON Lines (`"Increment"`, `{"AddItem":{"title":"x"}}`, `{"$wait_ms":250}`, `{"$settle_ms":5000}`, `{"$restart":true}`). |
| `rmp build <ios-sim\|ios-device\|macos> [--release] [--core-only]` | gen → cargo → link → bindings → xcframework → xcodegen → xcodebuild; each step skipped when unchanged. `ios-device` needs `--core-only` in M1. |
| `rmp run <ios\|macos> [--device] [--release] [--no-build] [--fresh] [--ephemeral] [--dispatch json]… [--arg k=v]… [--wait-ready s]` | Build, install, launch, wait for `ready.json`, and return the settled state after the dispatched actions. `--wait-ready 0` launches and returns at once (`ready`, `settled`, `state` null). |
| `rmp stop <ios\|macos>` | Stop this project's app (macOS: only a pid whose executable is this project's app). |
| `rmp diag <ios\|macos> [--device] [--installed]` | The app's sidecar: ready, state, last panic, diagnostics, process liveness. |
| `rmp check [--full] [--locked] [--only ids] [--skip ids]` | config, gen, rules, fmt, clippy, test, bindings; `--full` adds swift-package, app-macos, app-ios. Every step runs. |
| `rmp shot ios [--device] [--out path]` | PNG of the simulator screen (`shot macos` is M2). |
| `rmp devices [--delete-project-sim]` | Simulators; the project simulator is the only one rmp ever creates or deletes. |
| `rmp version` | `{rmp, runtime, uniffi, template}`. |

Reserved (parse, then `E_NOT_IMPLEMENTED` with `details.milestone`): `dev`, `logs` (M2); `upgrade`,
`release`, `asc`, `icon`, `kit`, `org`, `agent` (M3).

## How an agent verifies a change

`rmp check` (logic, lint, drift) → `printf '"Increment"\n' | rmp drive` (headless) →
`rmp run ios --dispatch '"Increment"'` and read `result.state` (the real app) → `rmp shot ios` (pixels).
Done means `rmp check --full` exits 0.
