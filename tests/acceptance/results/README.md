# M1 acceptance results (nous)

Run with `tests/acceptance/m1.sh <mode>` at commit `948b2b9` on 2026-12-14 (after the round-3 review fixes), macOS 26.2,
Xcode 26.2 Build version 17C52 (Xcode 26.2; the Xcode 27 run happens before v0.1.0), Rust 1.100.1.

| Mode | Result | Time |
|---|---|---|
| bare (`env -i`, no devshell) | 38 PASS, 0 FAIL | 491 s |
| devshell (app devshell from this checkout) | **39 PASS**, 0 FAIL | 503 s |
| poison (devshell that exports SDKROOT, CC, LD, RUSTFLAGS, CARGO_TARGET_DIR, RUSTC_WRAPPER, …) | 38 PASS, 0 FAIL | 473 s |

Test 30 (rebuild churn) runs only in devshell mode (spec 13), so bare and poison grade 38.
REPORT lines are for the operator: test 14's frontmost-app check reads `unknown` because the agent's
session has no foreground GUI app (`lsappinfo front` → NULL); test 20 saves the fault screen PNG.

`earlier/` keeps the 2026-12-12 runs at `81a4515` (`*-81a4515.txt`, same counts) and the first runs. Their failures were all in the harness, not rmp: `script(1)` echoing ^D into
the pty transcript (test 1), and the poison devshell's GNU sed and xcbuild plutil shadowing the macOS tools
the script edits and reads files with (tests 7, 24, 26, 27, 29, 35).
