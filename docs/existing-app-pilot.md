# Adopting RMP in an existing app

Proposed experiment for v2. Can a team use RMP for one feature while keeping its existing Rust workspace, persistence, native app targets and release process?

## Rehearsal

Use a synthetic list with stable item IDs. An item is saved locally while a background operation is pending. Terminate the process, reopen from the app's own store, edit the item, then deliver the old completion twice. Expect one item, the user's edit intact, and no remaining work after reconciliation. Include a control where the completion arrives before the edit.

1. Establish the expected states with TestCore and drive where supported. Use a real process restart for the persistence check. The host owns storage, revision conflict rules and retry policy.
2. Render the same scenario on iOS and macOS. Check stable selection, pending feedback, accessibility and the final value. Capture before and after screenshots. Keep platform navigation native.
3. Record which steps require generated project ownership or changes to the host's targets. Compare with an app created by rmp new. Record setup time, handwritten adapter code and duplicated build scripts.
4. If existing APIs suffice, contribute a tested adoption example. If blocked, add the smallest neutral failing fixture upstream before changing the CLI or runtime. Keep the generated app path working and preserve machine-readable diagnostics.
5. Consume a pinned revision from the existing app. Verify a clean checkout without absolute local paths, compare results with a generated app and demonstrate reverting the dependency without a data migration.

Success means one feature can be exercised through RMP while unrelated screens and the existing release build keep working. Record unsupported steps explicitly. This proposal makes no claim of current support.
