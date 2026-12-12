---
summary: rmp-runtime — the App trait, the actor model, effects, the durable-change seam, fault containment, the sidecar, and TestCore.
read_when: You write or review app logic in crates/core, add an effect or a mutation, or debug a fault.
---

# rmp-runtime

## Model

One actor thread owns the app. Native code calls `dispatch(action)`; the actor runs `on_action`, which
changes state, records durable changes with `self.commit(mutation, cx)`, and starts effects with
`cx.effect(..)` / `cx.daemon(..)`. Effects run on a tokio pool and send `Event`s back (`on_event`). After
handling up to 64 messages the actor calls `view()`; if the state changed and 16 ms have passed it emits it
(`rev` + 1). Unchanged state never emits.

## The App trait (summary)

`init(&Boot) -> (Self, Services)`, `on_start`, `on_action`, `on_event(event, from_effect)`,
`apply(&Op<Mutation>)` (durable, idempotent, also used for replay), `view() -> State`,
`run_effect(services, effect, EffectCx)` (async). Optional: `ingest(stream, bytes)`, `on_effect_panic`.

## Effects

- Foreground (`cx.effect`) counts toward "busy"; daemon (`cx.daemon`) does not, so idle and settle ignore
  it.
- `cx.cancel(id)`: events sent after the cancel are dropped; the task is aborted after a 250 ms grace.
- In an effect: `cx.send(event) -> bool` (false once cancelled), `cx.sleep(d)`, `cx.blocking(f)` for CPU or
  blocking IO.

## Durable changes

`self.commit(m, cx)` stamps an `Op { id: UUIDv7, hlc, device, mutation }`, calls `apply`, and keeps it.
`apply` must be idempotent (the template's store uses `INSERT OR IGNORE` on the op id in the same
transaction). SQL writes belong only in `store.rs` (`rmp check` rule `sql_outside_store`).

## Faults

A panic anywhere in the app (handler, `view`, effect, init, `on_start`) is caught; the core becomes
**faulted**: effects stop, `last_panic.json` is written, listeners get `on_fault`, and every later call
returns `CoreError::Faulted`. The process stays alive; the template shows a fault screen with Restart.

## Sidecar (`<data dir>/rmp/`)

`ready.json` (pid, rev, launch_id, settled, fault, …), `state.json` (debug builds or `rmp-dump-state=1`),
`diag.json`, `device.json`, `last_panic.json`. Launch args: `rmp-ephemeral`, `rmp-dispatch=<json>`,
`rmp-dump-state`, `rmp-launch-id`, `rmp-panic=init|start|action|effect|view`.

## Testing

`TestCore<App>` runs the app on a paused clock (virtual time from 2026-01-01). `dispatch`, `event`,
`effects()`/`take_effects()`, `run_effects()` (really runs them; timers fire instantly), `advance(d)`,
`restart()`, `assert_replay_equivalent()`, `assert_state_budget(bytes)`. `drive_main::<App>()` is the headless
JSON Lines driver behind `rmp drive`.
