# rmp — Rust multi-platform apps

rmp builds apps whose logic lives in a Rust core, with thin SwiftUI shells on iOS and macOS. It is driven by a
CLI made for agents: every command prints one JSON object, errors have stable codes, and nothing prompts.

```sh
rmp new my-app --bundle-id dev.example.myapp   # app, devshell, bindings, first commit
cd my-app
rmp check                                      # config, drift, rules, fmt, clippy, tests, bindings
printf '"Increment"\n' | rmp drive             # run the core headless
rmp run ios --dispatch '"Increment"'           # build, launch, act, and read the settled state back
```

- `crates/rmp-runtime`: the runtime apps link (actor, effects, durable-change seam, fault containment,
  sidecar, `TestCore`).
- `crates/rmp-cli`: the `rmp` binary.
- `templates/app`: the app template.
- `docs/`: [cli.md](docs/cli.md) (the contract), [runtime.md](docs/runtime.md), [env.md](docs/env.md),
  [nix.md](docs/nix.md). `schemas/` holds JSON Schemas of the output.
- `tests/acceptance/m1.sh`: the 39 milestone-1 acceptance tests. Results from nous are in
  [tests/acceptance/results](tests/acceptance/results/).

Status: milestone 1 (v0.1.0 in progress), on the `v2` branch. Nix and macOS are required for the Apple
targets; `drive`, `check`, `gen` and `bindings` also work on Linux.

## Origins

- **Upstream:** [damsac/rmp](https://github.com/damsac/rmp). This repository continues it. The original
  template (iOS + Android, scripts and docs) is preserved as the tag `v1-template` and the branch `legacy`.
  `v2` is a rewrite.
- **Based on:** the `rmp` CLI in [sledtools/pika](https://github.com/sledtools/pika) (`crates/rmp-cli`,
  MIT, © 2026 Justin Moon). v2 follows its approach: a Rust core with native shells over UniFFI, and a CLI
  that owns the build. It was written fresh against a new spec, and no pika code is copied. If any is
  copied later, `NOTICE` will carry pika's MIT notice.

## License

MIT. See [LICENSE](LICENSE).
