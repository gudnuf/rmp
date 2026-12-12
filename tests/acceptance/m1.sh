#!/usr/bin/env bash
# rmp M1 acceptance tests (M1-SPEC section 13), run on a Mac with Xcode and Nix.
#
#   tests/acceptance/m1.sh <bare|devshell|poison> [--only 2,8,14]
#
# Prints one line per test (PASS/FAIL/REPORT, plus the failing JSON) and a summary. Everything runs under a
# fresh work directory; rmp creates its own per-project simulators, and the script deletes only those (and the
# two simulators it creates for test 33), stops only pids it started, and archives (moves into the work
# directory) the Application Support directories of its test bundle ids instead of deleting them.
#
# Modes:
#   bare      env -i HOME USER PATH=<rmp dir>:<nix dir>:/usr/bin:/bin  (an agent's shell)
#   devshell  inside an app devshell (rmp.lib.mkAppShell, exactly what `rmp new` writes into flake.nix)
#   poison    inside tests/acceptance/poison: nixpkgs clang, xcbuild's stub xcrun, DEVELOPER_DIR=/nix/store/…,
#             SDKROOT, CC, LD, AR, LIBRARY_PATH, RUSTFLAGS=-Cbogus…
set -uo pipefail

CHECKOUT=$(cd "$(dirname "$0")/../.." && pwd)
SELF="$CHECKOUT/tests/acceptance/m1.sh"

# ---------------------------------------------------------------- outer: enter the mode's environment
if [[ "${1:-}" != "--inner" ]]; then
  MODE=${1:?usage: m1.sh <bare|devshell|poison> [--only list]}
  shift
  RMP_BIN=${RMP_BIN:-$CHECKOUT/target/debug/rmp}
  [[ -x "$RMP_BIN" ]] || { echo "build rmp first (cargo build -p rmp-cli), or set RMP_BIN" >&2; exit 2; }
  NIX=$(command -v nix || ls /nix/var/nix/profiles/default/bin/nix 2>/dev/null || true)
  [[ -n "$NIX" ]] || { echo "nix not found" >&2; exit 2; }
  WORK=$(mktemp -d "${TMPDIR:-/tmp}/rmp-m1-$MODE.XXXXXX")
  WORK=$(cd "$WORK" && pwd -P)
  echo "mode=$MODE work=$WORK rmp=$RMP_BIN" >&2
  RMPDIR=$(dirname "$RMP_BIN")
  NIXDIR=$(dirname "$NIX")
  case "$MODE" in
    bare)
      exec env -i HOME="$HOME" USER="$USER" PATH="$RMPDIR:$NIXDIR:/usr/bin:/bin" \
        /bin/bash "$SELF" --inner "$MODE" "$WORK" "$CHECKOUT" "$@" ;;
    devshell)
      mkdir -p "$WORK/shell"
      # The same flake `rmp new --rmp-source` writes, so this is "the app's own devshell".
      cat > "$WORK/shell/flake.nix" <<EOF
{
  inputs = { rmp.url = "git+file://$CHECKOUT"; nixpkgs.follows = "rmp/nixpkgs"; flake-utils.follows = "rmp/flake-utils"; };
  outputs = { self, nixpkgs, flake-utils, rmp }:
    flake-utils.lib.eachDefaultSystem (system: { devShells.default = rmp.lib.mkAppShell { inherit system; }; });
}
EOF
      exec "$NIX" --extra-experimental-features "nix-command flakes" develop "path:$WORK/shell" -c \
        env PATH="$RMPDIR:$NIXDIR:/usr/bin:/bin:\$PATH" /bin/bash -c 'export PATH="'"$RMPDIR"':$PATH"; exec /bin/bash "$0" "$@"' \
        "$SELF" --inner "$MODE" "$WORK" "$CHECKOUT" "$@" ;;
    poison)
      exec "$NIX" --extra-experimental-features "nix-command flakes" develop "path:$CHECKOUT/tests/acceptance/poison" -c \
        /bin/bash -c 'export PATH="'"$RMPDIR"':$PATH:'"$NIXDIR"':/usr/bin:/bin"; exec /bin/bash "$0" "$@"' \
        "$SELF" --inner "$MODE" "$WORK" "$CHECKOUT" "$@" ;;
    *) echo "unknown mode $MODE" >&2; exit 2 ;;
  esac
fi

# ---------------------------------------------------------------- inner: the tests
shift
MODE=$1 WORK=$2 CHECKOUT=$3
shift 3
ONLY=""
if [[ "${1:-}" == "--only" ]]; then ONLY=",$2,"; fi
cd "$WORK"
OUT="$WORK/out"
mkdir -p "$OUT" "$WORK/archive"
RESULTS="$OUT/results.txt"
: > "$RESULTS"
export RMP_ORG_CONFIG="$WORK/no-org.toml"   # no org profile: --bundle-id is explicit everywhere
unset RMP_OUTPUT
RMP=rmp
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$CHECKOUT/Cargo.toml" | head -1)
GIT=(git -c user.name=rmp-acceptance -c user.email=acceptance@localhost -c commit.gpgsign=false)
PIDS=()
JSON_VIOLATIONS=0
N=0

# The script's own tools are macOS's: a devshell (poison has GNU sed first on PATH) must not change how the
# test edits files. rmp's children are scrubbed by rmp; these are the harness's.
sed() { /usr/bin/sed "$@"; }
plutil() { /usr/bin/plutil "$@"; }   # nixpkgs xcbuild (in the poison shell) ships a plutil without -extract
file() { /usr/bin/file "$@"; }
script() { /usr/bin/script "$@"; }

want() { [[ -z "$ONLY" || "$ONLY" == *",$1,"* ]]; }
log() { echo "$*" >&2; }

result() {  # result <test#> <PASS|FAIL|REPORT> <name> [json or note]
  local line="$2  $1  $3"
  [[ -n "${4:-}" ]] && line="$line  $(echo "$4" | tr '\n' ' ' | cut -c1-1500)"
  echo "$line" | tee -a "$RESULTS"
}

# r <tag> <rmp args…>: run rmp with stdout piped; saves $OUT/<tag>.json, sets RC and J (the stdout text).
r() {
  local tag=$1; shift
  N=$((N + 1))
  "$RMP" "$@" > "$OUT/$tag.json" 2> "$OUT/$tag.err"
  RC=$?
  J=$(cat "$OUT/$tag.json")
  if ! jq -es 'length == 1' "$OUT/$tag.json" > /dev/null 2>&1; then
    JSON_VIOLATIONS=$((JSON_VIOLATIONS + 1))
    echo "$tag" >> "$OUT/json-violations.txt"
  fi
}
jt() { echo "$J" | jq -e "$1" > /dev/null 2>&1; }        # jt <jq filter>: true if it holds on J
check() {  # check <test#> <name> <condition-cmd…>
  local t=$1 name=$2; shift 2
  if "$@"; then result "$t" PASS "$name"; else result "$t" FAIL "$name" "rc=$RC $J"; fi
}

# Apple tools for the script's own use: never the devshell's xcrun, never a poisoned DEVELOPER_DIR.
X() { env -u DEVELOPER_DIR -u SDKROOT /usr/bin/xcrun "$@"; }

frontmost() {  # "unknown" when the session has no foreground app (e.g. no GUI login)
  local asn n
  asn=$(/usr/bin/lsappinfo front 2>/dev/null)
  n=$(/usr/bin/lsappinfo info -only name "$asn" 2>/dev/null | sed -n 's/.*="\(.*\)"/\1/p')
  echo "${n:-unknown ($asn)}"
}
appsupport() { ls "$HOME/Library/Application Support" 2>/dev/null | sort; }

cleanup() {
  for pid in ${PIDS[@]+"${PIDS[@]}"}; do kill "$pid" 2>/dev/null; done
  for app in demo my-app; do
    [[ -d "$WORK/$app" ]] && "$RMP" devices --delete-project-sim --cwd "$WORK/$app" > /dev/null 2>&1
    "$RMP" stop macos --cwd "$WORK/$app" > /dev/null 2>&1
  done
  for udid in $(cat "$OUT/created-sims.txt" 2>/dev/null); do X simctl delete "$udid" > /dev/null 2>&1; done
  for b in dev.rmptest.demo dev.rmptest.myapp; do
    [[ -d "$HOME/Library/Application Support/$b" ]] && mv "$HOME/Library/Application Support/$b" "$WORK/archive/$b-$(date +%s)"
  done
}
trap cleanup EXIT

log "== rmp M1 acceptance, mode $MODE, rmp $(command -v rmp) ($VERSION)"
START=$(date +%s)

# ---- 2 Scaffold
if want 2 || true; then
  r new-demo new demo --bundle-id dev.rmptest.demo --rmp-source "$CHECKOUT"
  check 2 "scaffold (bootstrap.bindings ok)" jt '.ok and .result.bootstrap.bindings == "ok"'
fi
DEMO="$WORK/demo"
[[ -d "$DEMO" ]] || { log "demo was not created; stopping"; exit 1; }
cd "$DEMO"
baseline() { "${GIT[@]}" add -A > /dev/null && "${GIT[@]}" commit -qm "acceptance baseline" > /dev/null 2>&1; true; }
restore() { "${GIT[@]}" checkout -q -- . && "${GIT[@]}" clean -qfd -e .rmp -e target > /dev/null; }

# ---- 3 Hyphenated name
if want 3; then
  r new-myapp new my-app --bundle-id dev.rmptest.myapp --rmp-source "$CHECKOUT" --cwd "$WORK"
  ok_new=$RC
  r check-myapp check --cwd "$WORK/my-app"
  hits=$(grep -rIl --exclude-dir=target --exclude-dir=.rmp --exclude-dir=.git "demo\|{{" "$WORK/my-app" || true)
  if [[ $ok_new == 0 ]] && jt '.ok' && [[ -z "$hits" ]]; then result 3 PASS "hyphenated name"; else result 3 FAIL "hyphenated name" "new_rc=$ok_new hits=[$hits] $J"; fi
fi

# ---- 4 Deterministic
if want 4; then
  r new-d2a new demo2 --bundle-id dev.rmptest.demo2 --rmp-source "$CHECKOUT" --no-bootstrap --no-git --dir "$WORK/det-a/demo2"
  r new-d2b new demo2 --bundle-id dev.rmptest.demo2 --rmp-source "$CHECKOUT" --no-bootstrap --no-git --dir "$WORK/det-b/demo2"
  if d=$(diff -r "$WORK/det-a/demo2" "$WORK/det-b/demo2"); then result 4 PASS "deterministic"; else result 4 FAIL "deterministic" "$d"; fi
fi

# ---- 5 Doctor
if want 5; then
  r doctor doctor
  if [[ "$MODE" == poison ]]; then
    check 5 "doctor (+ DEVELOPER_DIR scrubbed)" jt '.ok and .result.summary.fail == 0 and (.result.env.scrubbed | index("DEVELOPER_DIR") != null)'
  else
    check 5 "doctor" jt '.ok and .result.summary.fail == 0'
  fi
fi

# ---- 6 Check --full (also 12: the template's coalescing test runs in the test step)
if want 6 || want 12; then
  r check-full check --full
  check 6 "check --full" jt '.ok and ([.result.steps[] | select(.status == "fail")] | length == 0) and ([.result.steps[].id] | index("app-macos") != null and index("app-ios") != null)'
  check 12 "coalescing test ran in check (test step ok)" jt '[.result.steps[] | select(.id == "test" and .status == "ok")] | length == 1'
fi
baseline

# ---- 7 Check compiles views
if want 7; then
  sed -i '' 's/^    pub items: Vec<Item>,/    pub entries: Vec<Item>,/' crates/core/src/state.rs
  sed -i '' 's/^            items: self\.store/            entries: self.store/' crates/core/src/app.rs
  r check-rename check --full
  check 7 "check --full catches a view that reads a renamed field" bash -c '[[ '"$RC"' == 3 ]] && jq -e "[.result.steps[] | select(.id == \"app-macos\" and .status == \"fail\") | .failures[] | select((.file // \"\" | test(\"RootView.swift\")) and .generated == false)] | length > 0" "'"$OUT/check-rename.json"'" > /dev/null'
  restore
  "$RMP" gen > /dev/null 2>&1
fi

# ---- 8, 9 Headless
if want 8 || want 9; then
  N=$((N + 1))
  t0=$(date +%s)
  printf '"Increment"\n{"AddItem":{"title":"milk"}}\n{"$restart":true}\n' | "$RMP" drive > "$OUT/drive8.json" 2> "$OUT/drive8.err"
  RC=$? J=$(cat "$OUT/drive8.json") el=$(( $(date +%s) - t0 ))
  check 8 "drive: state survives restart" jt '.ok and .result.final.state.count == 1 and (.result.final.state.items | length == 1) and .result.steps[1].mutations == ["ItemAdded"]'
  check 9 "drive: settled with a daemon running, under 5 s (${el}s)" bash -c '[[ '"$el"' -lt 5 ]] && jq -e "([.result.steps[].settled] | all) and ([.result.effects_running[] | select(.kind == \"daemon\" and .name == \"Heartbeat\")] | length == 1)" "'"$OUT/drive8.json"'" > /dev/null'
fi

# ---- 10 Bad action
if want 10; then
  echo '"Nope"' | "$RMP" drive > "$OUT/drive10.json" 2> /dev/null; RC=$?; J=$(cat "$OUT/drive10.json")
  check 10 "drive: bad action" bash -c '[[ '"$RC"' == 2 ]] && jq -e ".error.code == \"E_DRIVE_BAD_INPUT\" and .error.details.line == 1" "'"$OUT/drive10.json"'" > /dev/null'
fi

# ---- 11 Effect streaming and cancel
if want 11; then
  printf '{"StartTicker":{"ticks":5}}\n' | "$RMP" drive --settle-ms 3000 > "$OUT/drive11a.json" 2> /dev/null; RC=$?; J=$(cat "$OUT/drive11a.json")
  a=$(echo "$J" | jq -e '.result.final.state.ticker.count == 5' 2>/dev/null)
  printf '{"StartTicker":{"ticks":50}}\n{"$wait_ms":250}\n"StopTicker"\n{"$wait_ms":500}\n' | "$RMP" drive > "$OUT/drive11b.json" 2> /dev/null; RC=$?; J=$(cat "$OUT/drive11b.json")
  b=$(echo "$J" | jq -e '.result.steps[2].state.ticker.count == .result.steps[3].state.ticker.count and .result.steps[3].state.ticker.running == false' 2>/dev/null)
  if [[ "$a" == true && "$b" == true ]]; then result 11 PASS "drive: streaming and cancel"; else result 11 FAIL "drive: streaming and cancel" "a=$a b=$b $J"; fi
fi

# ---- 13 Headless fault
if want 13; then
  echo '"Increment"' | "$RMP" drive --arg rmp-panic=action > "$OUT/drive13.json" 2> /dev/null; RC=$?; J=$(cat "$OUT/drive13.json")
  check 13 "drive: fault" bash -c '[[ '"$RC"' == 1 ]] && jq -e ".error.code == \"E_APP_FAULTED\" and (.result.fault.message | test(\"rmp debug panic\"))" "'"$OUT/drive13.json"'" > /dev/null'
fi

# ---- 14 macOS run
if want 14; then
  before=$(frontmost)
  r run-macos run macos
  after=$(frontmost)
  check 14 "run macos" jt '.ok and .result.ready and .result.settled'
  result 14 REPORT "frontmost app before/after rmp run macos" "before=$before after=$after"
fi

# ---- 15–20 iOS
if want 15; then
  r run-ios run ios
  check 15 "run ios" jt '.ok and .result.launched and .result.ready and (.result.device.name | test("^rmp-demo-"))'
fi
if want 16; then
  r run-ios-16 run ios --fresh --dispatch '"Increment"' --dispatch '{"AddItem":{"title":"x"}}'
  check 16 "run ios: act and verify in one call" jt '.result.settled == true and .result.state.count == 1 and (.result.state.items | length == 1)'
fi
if want 17; then
  r run-ios-17 run ios
  check 17 "run ios: persistence" jt '.result.state.items | length == 1'
fi
if want 18; then
  r run-ios-18 run ios --ephemeral
  e1=$(echo "$J" | jq -e '(.result.state.items | length) == 0' 2>/dev/null)
  r diag-ios-18 diag ios
  e2=$(echo "$J" | jq -e '.result.ready.ephemeral == true' 2>/dev/null)
  r run-ios-18b run ios
  e3=$(echo "$J" | jq -e '(.result.state.items | length) == 1' 2>/dev/null)
  if [[ "$e1$e2$e3" == truetruetrue ]]; then result 18 PASS "ephemeral"; else result 18 FAIL "ephemeral" "$e1 $e2 $e3 $J"; fi
fi
if want 19; then
  r shot-ios shot ios
  png=$(echo "$J" | jq -r '.result.path // empty')
  if jt '.ok and .result.width > 0' && [[ -n "$png" ]] && file "$png" | grep -q PNG; then result 19 PASS "screenshot"; else result 19 FAIL "screenshot" "$J"; fi
fi
if want 20; then
  r run-ios-20 run ios --arg rmp-panic=start
  p1=$( [[ $RC == 1 ]] && echo "$J" | jq -e '.error.code == "E_APP_FAULTED" and (.error.details.panic.message | test("rmp debug panic"))' 2>/dev/null)
  r diag-ios-20 diag ios
  p2=$(echo "$J" | jq -e '.result.process.alive == true and .result.last_panic.location != "" and .result.ready.fault != null' 2>/dev/null)
  r shot-ios-20 shot ios --out .rmp/shots/fault-screen.png
  if [[ "$p1$p2" == truetrue ]]; then result 20 PASS "panic containment (ios)"; else result 20 FAIL "panic containment (ios)" "$p1 $p2 $J"; fi
  result 20 REPORT "fault screen for the operator" "$DEMO/.rmp/shots/fault-screen.png"
fi

# ---- 21 Same on macOS (16, 17, 20)
if want 21; then
  r run-mac-16 run macos --fresh --dispatch '"Increment"' --dispatch '{"AddItem":{"title":"x"}}'
  m1=$(echo "$J" | jq -e '.result.settled == true and .result.state.count == 1 and (.result.state.items | length == 1)' 2>/dev/null)
  r run-mac-17 run macos
  m2=$(echo "$J" | jq -e '.result.state.items | length == 1' 2>/dev/null)
  r run-mac-20 run macos --arg rmp-panic=start
  m3=$( [[ $RC == 1 ]] && echo "$J" | jq -e '.error.code == "E_APP_FAULTED" and (.error.details.panic.message | test("rmp debug panic"))' 2>/dev/null)
  r diag-mac-20 diag macos
  m4=$(echo "$J" | jq -e '.result.process.alive == true and .result.last_panic.location != "" and .result.ready.fault != null' 2>/dev/null)
  "$RMP" stop macos > /dev/null 2>&1
  if [[ "$m1$m2$m3$m4" == truetruetruetrue ]]; then result 21 PASS "macos: act+verify, persistence, panic"; else result 21 FAIL "macos: act+verify, persistence, panic" "$m1 $m2 $m3 $m4 $J"; fi
fi

# ---- 22 macOS release
if want 22; then
  r run-mac-rel run macos --release
  check 22 "run macos --release" jt '.ok and .result.ready'
  "$RMP" stop macos > /dev/null 2>&1
fi

# ---- 23 Two apps do not share data on macOS
if want 23 && [[ -d "$WORK/my-app" ]]; then
  before=$(appsupport)
  r build-23a build macos
  r build-23b build macos --cwd "$WORK/my-app"
  ok=true
  for pair in "demo:Demo:dev.rmptest.demo" "my-app:MyApp:dev.rmptest.myapp"; do
    IFS=: read -r dir pascal bundle <<< "$pair"
    exe="$WORK/$dir/.rmp/dd/macos/Build/Products/Debug/$pascal.app/Contents/MacOS/$pascal"
    "$exe" > /dev/null 2>&1 &
    PIDS+=($!)
  done
  for i in $(seq 1 100); do
    [[ -f "$HOME/Library/Application Support/dev.rmptest.demo/rmp/ready.json" && -f "$HOME/Library/Application Support/dev.rmptest.myapp/rmp/ready.json" ]] && break
    sleep 0.1
  done
  for pid in ${PIDS[@]+"${PIDS[@]}"}; do kill "$pid" 2> /dev/null; done
  PIDS=()
  d1=$(jq -r '.device_id // empty' "$HOME/Library/Application Support/dev.rmptest.demo/rmp/ready.json" 2> /dev/null)
  d2=$(jq -r '.device_id // empty' "$HOME/Library/Application Support/dev.rmptest.myapp/rmp/ready.json" 2> /dev/null)
  after=$(appsupport)
  shared=$( [[ -e "$HOME/Library/Application Support/rmp" ]] && echo yes || echo no)
  for b in dev.rmptest.demo dev.rmptest.myapp; do
    [[ -d "$HOME/Library/Application Support/$b" ]] && mv "$HOME/Library/Application Support/$b" "$WORK/archive/$b-23"
  done
  new_entries=$(comm -13 <(echo "$before") <(echo "$after") | tr '\n' ' ')
  if [[ -n "$d1" && -n "$d2" && "$d1" != "$d2" && "$shared" == no ]]; then result 23 PASS "two apps, two data dirs"; else result 23 FAIL "two apps, two data dirs" "d1=$d1 d2=$d2 shared=$shared new=[$new_entries]"; fi
fi

# ---- 24 Stale core is detected
if want 24; then
  sed -i '' 's/^    pub ticker: TickerState,/    pub ticker: TickerState,\n    pub flag: bool,/' crates/core/src/state.rs
  sed -i '' 's/^            ticker: TickerState {/            flag: false,\n            ticker: TickerState {/' crates/core/src/app.rs
  r bindings-24 bindings
  r run-mac-24 run macos --no-build
  s1=$( [[ $RC == 1 ]] && echo "$J" | jq -e '.error.code == "E_STALE_CORE"' 2>/dev/null)
  r run-mac-24b run macos
  s2=$(echo "$J" | jq -e '.ok' 2>/dev/null)
  "$RMP" stop macos > /dev/null 2>&1
  if [[ "$s1$s2" == truetrue ]]; then result 24 PASS "stale core"; else result 24 FAIL "stale core" "$s1 $s2 $J"; fi
  restore
fi

# ---- 25 Generated drift
if want 25; then
  echo "# edited by hand" >> apple/project.yml
  r gen-25 gen --check
  g1=$( [[ $RC == 3 ]] && echo "$J" | jq -e '.error.code == "E_GEN_DRIFT" and .result.drift[0].path == "apple/project.yml" and (.result.drift[0].advice | test("rmp.toml"))' 2>/dev/null)
  r gen-25b gen
  r gen-25c gen --check
  g2=$( [[ $RC == 0 ]] && echo true)
  if [[ "$g1$g2" == truetrue ]]; then result 25 PASS "gen drift"; else result 25 FAIL "gen drift" "$g1 $g2 $J"; fi
  restore
fi

# ---- 26 Info.plist from config
if want 26; then
  sed -i '' 's/^\[apple.info_plist\]$/[apple.info_plist]\nNSMicrophoneUsageDescription = "x"/' rmp.toml
  r build-26 build ios-sim
  app="$DEMO/$(echo "$J" | jq -r '.result.artifacts.app // empty')"
  v=$(plutil -extract NSMicrophoneUsageDescription raw "$app/Info.plist" 2> /dev/null)
  if jt '.ok' && [[ "$v" == x ]]; then result 26 PASS "Info.plist from rmp.toml"; else result 26 FAIL "Info.plist from rmp.toml" "plist=$v $J"; fi
  restore
  "$RMP" gen > /dev/null 2>&1
fi

# ---- 27 Bindings drift
if want 27; then
  sed -i '' 's/^    StopTicker,/    StopTicker,\n    Reset,/' crates/core/src/action.rs
  sed -i '' 's/^            AppAction::StopTicker => {/            AppAction::Reset => {}\n            AppAction::StopTicker => {/' crates/core/src/app.rs
  r bindings-27 bindings --check
  b1=$( [[ $RC == 3 ]] && echo "$J" | jq -e '.error.code == "E_BINDINGS_DRIFT"' 2>/dev/null)
  r run-mac-27 run macos
  b2=$(echo "$J" | jq -e '.ok' 2>/dev/null)
  b3=$("${GIT[@]}" status --porcelain | grep -q "DemoCore/DemoCore.swift" && echo true)
  "$RMP" stop macos > /dev/null 2>&1
  if [[ "$b1$b2$b3" == truetruetrue ]]; then result 27 PASS "bindings drift"; else result 27 FAIL "bindings drift" "$b1 $b2 $b3 $J"; fi
  restore
fi

# ---- 28 Compile errors are structured
if want 28; then
  printf '\nfn _rmp_type_error() -> u32 {\n    "not a number"\n}\n' >> crates/core/src/app.rs
  r build-28a build macos
  c1=$( [[ $RC == 1 ]] && echo "$J" | jq -e '.error.code == "E_CARGO_FAILED" and (.error.details.diagnostics[0].file | test("app.rs")) and .error.details.diagnostics[0].line > 0' 2>/dev/null)
  restore
  printf '\nlet rmpTypeError: Int = "not a number"\n' >> apple/App/Sources/RootView.swift
  r build-28b build macos
  c2=$( [[ $RC == 1 ]] && echo "$J" | jq -e '.error.code == "E_XCODEBUILD_FAILED" and (.error.details.diagnostics[0].file | test("RootView.swift")) and .error.details.diagnostics[0].line > 0' 2>/dev/null)
  restore
  if [[ "$c1$c2" == truetrue ]]; then result 28 PASS "compile errors are structured"; else result 28 FAIL "compile errors are structured" "$c1 $c2 $J"; fi
fi

# ---- 29 Native link flows through
if want 29; then
  sed -i '' "s|^\[dependencies\]$|[dependencies]\nlinks-security = { path = \"$CHECKOUT/tests/fixtures/links-security\" }|" crates/core/Cargo.toml
  sed -i '' 's/^    fn on_start(&mut self, cx: &mut Cx<Self>) {/    fn on_start(\&mut self, cx: \&mut Cx<Self>) {\n        let _ = links_security::random_u64();/' crates/core/src/app.rs
  r run-mac-29 run macos
  l1=$(echo "$J" | jq -e '.ok and (.warnings | map(.code) | index("W_LINK_CHANGED") != null)' 2>/dev/null)
  l2=$(jq -e '.link.frameworks | index("Security") != null' rmp.lock 2> /dev/null)
  "$RMP" stop macos > /dev/null 2>&1
  sed -i '' "s|^\[dependencies\]$|[dependencies]\nhostc-build-dep = { path = \"$CHECKOUT/tests/fixtures/hostc-build-dep\" }|" crates/core/Cargo.toml
  r build-29 build ios-sim
  l3=$(echo "$J" | jq -e '.ok' 2>/dev/null)
  blog=$(ls -t .rmp/logs/build-*.log | head -1)
  sysroot_warn=$(grep -c "using sysroot for\|incompatible-sysroot" "$blog")
  if [[ "$l1$l2$l3" == truetruetrue && "$sysroot_warn" == 0 ]]; then result 29 PASS "native link + host C build dep"; else result 29 FAIL "native link + host C build dep" "$l1 $l2 $l3 sysroot_warnings=$sysroot_warn $J"; fi
  restore
fi

# ---- 30 No rebuild churn (devshell only; report)
if want 30 && [[ "$MODE" == devshell ]]; then
  cargo test > "$OUT/churn1.log" 2>&1
  "$RMP" check > "$OUT/churn-check.json" 2> /dev/null
  cargo test > "$OUT/churn2.log" 2>&1
  c=$(grep -c "Compiling libsqlite3-sys" "$OUT/churn2.log")
  chk=$(ls -t .rmp/logs/check-*.log | head -1)
  c2=$(grep -c "Compiling libsqlite3-sys" "$chk")
  # Report-only in M1 (spec 13): PASS when nothing recompiled, REPORT (not FAIL) otherwise.
  if [[ "$c" == 0 && "$c2" == 0 ]]; then
    result 30 PASS "no rebuild churn (libsqlite3-sys recompiled: check=0 second-cargo-test=0)"
  else
    result 30 REPORT "rebuild churn" "libsqlite3-sys recompiled: check=$c2 second-cargo-test=$c"
  fi
fi

# ---- 31 SQL outside the store
if want 31; then
  printf '\n#[allow(dead_code)]\nfn _rmp_sql(conn: &rusqlite::Connection) {\n    let _ = conn.execute("UPDATE items SET title = '"''"'", []);\n}\n' >> crates/core/src/app.rs
  r check-31 check
  check 31 "sql outside store" bash -c '[[ '"$RC"' == 3 ]] && jq -e "[.result.steps[] | select(.id == \"rules\") | .failures[] | select(.name == \"rules.sql_outside_store\")] | length == 1" "'"$OUT/check-31.json"'" > /dev/null'
  restore
fi

# ---- 32 Device slice
if want 32; then
  r build-32 build ios-device --core-only
  xcf="$DEMO/apple/Packages/DemoCore/Artifacts/DemoCoreFFI.xcframework"
  slice=$(ls "$DEMO"/.rmp/build/slices/ios-device/debug/*.a 2> /dev/null | head -1)
  arch=$(X lipo -info "$slice" 2> /dev/null)
  n=$(find "$xcf" -mindepth 1 -maxdepth 1 -type d | wc -l | tr -d ' ')
  if jt '.ok' && [[ "$arch" == *arm64* && "$n" == 3 ]]; then result 32 PASS "device slice"; else result 32 FAIL "device slice" "arch=[$arch] slices=$n $J"; fi
fi

# ---- 33 Explicit device ambiguity
if want 33; then
  rt=$(X simctl list runtimes --json | jq -r '[.runtimes[] | select(.platform == "iOS" and .isAvailable)] | last | .identifier')
  dt=$(X simctl list runtimes --json | jq -r '[.runtimes[] | select(.platform == "iOS" and .isAvailable)] | last | .supportedDeviceTypes | map(select(.name | startswith("iPhone"))) | last | .identifier')
  for i in 1 2; do X simctl create rmp-dup "$dt" "$rt" >> "$OUT/created-sims.txt" 2> /dev/null; done
  r run-33 run ios --device rmp-dup
  check 33 "device ambiguity" bash -c '[[ '"$RC"' == 2 ]] && jq -e ".error.code == \"E_DEVICE_AMBIGUOUS\" and (.error.choices | length == 2)" "'"$OUT/run-33.json"'" > /dev/null'
  for udid in $(cat "$OUT/created-sims.txt"); do X simctl delete "$udid" > /dev/null 2>&1; done
  : > "$OUT/created-sims.txt"
fi

# ---- 34 Lock
if want 34; then
  "$RMP" build ios-sim > "$OUT/lock-a.json" 2> "$OUT/lock-a.err" &
  pa=$!
  sleep 0.5
  "$RMP" build ios-sim > "$OUT/lock-b.json" 2> "$OUT/lock-b.err" &
  pb=$!
  wait $pa; ra=$?
  wait $pb; rb=$?
  J=$(cat "$OUT/lock-b.json")
  cached=$(jq -e '[.result.steps[] | select(.name == "cargo" and .status == "cached")] | length == 1' "$OUT/lock-b.json" 2> /dev/null)
  if [[ $ra == 0 && $rb == 0 && "$cached" == true ]]; then result 34 PASS "lock"; else result 34 FAIL "lock" "ra=$ra rb=$rb cached=$cached $J"; fi
fi

# ---- 35 Adding a crate works; --locked catches a stale lock
if want 35; then
  cp Cargo.lock "$OUT/Cargo.lock.before"
  sed -i '' 's/^\[dependencies\]$/[dependencies]\nitoa = "1"/' crates/core/Cargo.toml
  sed -i '' 's/^    fn on_start(&mut self, cx: &mut Cx<Self>) {/    fn on_start(\&mut self, cx: \&mut Cx<Self>) {\n        let _ = itoa::Buffer::new().format(1u8).len();/' crates/core/src/app.rs
  r run-mac-35 run macos
  a1=$(echo "$J" | jq -e '.ok' 2>/dev/null)
  "$RMP" stop macos > /dev/null 2>&1
  "${GIT[@]}" checkout -q -- Cargo.lock
  r check-35 check --locked
  a2=$( [[ $RC == 3 ]] && echo true)
  if [[ "$a1$a2" == truetrue ]]; then result 35 PASS "add a crate; --locked"; else result 35 FAIL "add a crate; --locked" "$a1 $a2 $J"; fi
  restore
fi

# ---- 36 No-op speed, 37 Edit speed
if want 36; then
  "$RMP" run ios > /dev/null 2>&1
  r run-36 run ios
  ms=$(echo "$J" | jq '.duration_ms')
  if [[ "$ms" -le 20000 ]]; then result 36 PASS "no-op run ios ${ms} ms (target 10000)"; else result 36 FAIL "no-op run ios ${ms} ms" "$J"; fi
fi
if want 37; then
  sed -i '' 's/format!("Sample {i}")/format!("Sample #{i}")/' crates/core/src/app.rs
  r run-37 run ios
  ms=$(echo "$J" | jq '.duration_ms')
  if jt '.ok' && [[ "$ms" -le 60000 ]]; then result 37 PASS "edit-and-run ios ${ms} ms (target 30000)"; else result 37 FAIL "edit-and-run ios ${ms} ms" "$J"; fi
  restore
fi

# ---- 38 Reserved names
if want 38; then
  r release-38 release ios
  check 38 "reserved names" bash -c '[[ '"$RC"' == 2 ]] && jq -e ".error.code == \"E_NOT_IMPLEMENTED\" and .error.details.milestone == \"M3\"" "'"$OUT/release-38.json"'" > /dev/null'
fi

# ---- 39 Version pin
if want 39; then
  mkdir -p "$WORK/stub"
  real=$(command -v rmp)
  printf '#!/bin/sh\n# A different rmp minor version first on PATH.\nRMP_VERSION_OVERRIDE=0.99.0 exec "%s" "$@"\n' "$real" > "$WORK/stub/rmp"
  chmod +x "$WORK/stub/rmp"
  PATH="$WORK/stub:$PATH" "$WORK/stub/rmp" doctor > "$OUT/doctor-39.json" 2> "$OUT/doctor-39.err"; RC=$?; J=$(cat "$OUT/doctor-39.json")
  check 39 "version pin (re-exec devshell rmp)" jt ".rmp == \"$VERSION\""
fi

# ---- 1 JSON only (every command above, plus one run under a pseudo-terminal)
if want 1; then
  RMP_OUTPUT=json script -q "$OUT/pty.txt" "$RMP" version > /dev/null 2>&1
  # The pty echoes EOF from script's stdin as "^D" plus two backspaces; that is the terminal, not rmp.
  pty=$(tr -d '\r' < "$OUT/pty.txt" | sed $'s/^\\^D\b\b//' | jq -es 'length == 1 and .[0].ok' 2> /dev/null)
  if [[ $JSON_VIOLATIONS == 0 && "$pty" == true ]]; then result 1 PASS "JSON only ($N commands, plus a pty)"; else result 1 FAIL "JSON only" "violations=$(cat "$OUT/json-violations.txt" 2> /dev/null | tr '\n' ' ') pty=$pty"; fi
fi

ELAPSED=$(( $(date +%s) - START ))
P=$(grep -c '^PASS' "$RESULTS"); F=$(grep -c '^FAIL' "$RESULTS")
echo "== mode $MODE: $P passed, $F failed, ${ELAPSED}s; results in $RESULTS" | tee -a "$RESULTS"
[[ $F == 0 ]]
