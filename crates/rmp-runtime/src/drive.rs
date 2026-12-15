//! The headless driver behind `rmp drive` (M1-SPEC 8.7). An app's generated `src/bin/drive.rs` calls
//! `drive_main::<AppModel>()`.
//!
//! Arguments: `--script <file>` (default stdin), `--data-dir <dir>` (default: a temp dir, removed
//! afterwards), `--arg k=v` (repeatable), `--final-only`, `--settle-ms <n>` (default 2000).
//!
//! Input is JSON Lines: an action in serde's default enum form, or a control object (`{"$wait_ms": n}`,
//! `{"$settle_ms": n}`, `{"$restart": true}`). Output is one line of JSON on stdout, the last line the
//! process prints: `{"ok": true, "result": {…}, "warnings": […]}` or
//! `{"ok": false, "error": {"code", "message", "details"}, "result": …}`. Exit codes follow the CLI
//! (0 ok, 1 fault, 2 bad input or usage).

use crate::app::App;
use crate::core_impl::{Core, CoreConfig, CoreError, Host, Options};
use serde_json::{Value, json};
use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

struct Args {
    script: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    args: Vec<String>,
    final_only: bool,
    settle: Duration,
}

enum Line<A: App> {
    Action(A::Action),
    WaitMs(u64),
    SettleMs(u64),
    Restart,
}

fn emit(v: Value) {
    println!("{v}");
}

fn fail(
    code: &str,
    message: impl Into<String>,
    details: Value,
    result: Value,
    exit: u8,
) -> ExitCode {
    emit(json!({
        "ok": false,
        "error": {"code": code, "message": message.into(), "details": details},
        "result": result,
    }));
    ExitCode::from(exit)
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        script: None,
        data_dir: None,
        args: Vec::new(),
        final_only: false,
        settle: Duration::from_millis(2000),
    };
    let mut it = std::env::args().skip(1);
    while let Some(w) = it.next() {
        let mut val = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match w.as_str() {
            "--script" => a.script = Some(PathBuf::from(val("--script")?)),
            "--data-dir" => a.data_dir = Some(PathBuf::from(val("--data-dir")?)),
            "--arg" => a.args.push(val("--arg")?),
            "--final-only" => a.final_only = true,
            "--settle-ms" => {
                let v = val("--settle-ms")?;
                a.settle = Duration::from_millis(
                    v.parse()
                        .map_err(|_| format!("--settle-ms: not a number: {v}"))?,
                );
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(a)
}

fn parse_line<A: App>(text: &str) -> Result<Line<A>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if let Value::Object(m) = &v
        && m.len() == 1
        && let Some((k, val)) = m.iter().next()
        && k.starts_with('$')
    {
        return match k.as_str() {
            "$wait_ms" => val
                .as_u64()
                .map(Line::WaitMs)
                .ok_or_else(|| "$wait_ms needs a number".into()),
            "$settle_ms" => val
                .as_u64()
                .map(Line::SettleMs)
                .ok_or_else(|| "$settle_ms needs a number".into()),
            "$restart" => Ok(Line::Restart),
            other => Err(format!(
                "unknown control {other}; expected $wait_ms, $settle_ms or $restart"
            )),
        };
    }
    serde_json::from_value::<A::Action>(v)
        .map(Line::Action)
        .map_err(|e| e.to_string())
}

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn start<A: App>(data: &std::path::Path, args: &[String]) -> Result<Core<A>, CoreError> {
    Core::<A>::start_with(
        CoreConfig {
            data_dir: data.display().to_string(),
            cache_dir: data.join("cache").display().to_string(),
            launch_args: args.to_vec(),
        },
        Host::default(),
        Options::default(),
    )
}

fn fault_value<A: App>(core: &Core<A>) -> Option<Value> {
    core.fault()
        .map(|f| serde_json::to_value(f).unwrap_or(Value::Null))
}

fn read_last_panic(data: &std::path::Path) -> Value {
    std::fs::read(data.join("rmp").join("last_panic.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

/// Entry point for the generated `drive` binary.
pub fn drive_main<A: App>() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => return fail("E_USAGE", e, Value::Null, Value::Null, 2),
    };
    let mut input = String::new();
    let read = match &args.script {
        Some(p) => std::fs::read_to_string(p).map(|s| input = s),
        None => std::io::stdin().read_to_string(&mut input).map(|_| ()),
    };
    if let Err(e) = read {
        return fail(
            "E_USAGE",
            format!("cannot read script: {e}"),
            Value::Null,
            Value::Null,
            2,
        );
    }

    // Parse everything first: a bad line fails before anything runs.
    let mut lines = Vec::new();
    for (i, text) in input.lines().enumerate() {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        match parse_line::<A>(text) {
            Ok(l) => lines.push((i + 1, text.to_owned(), l)),
            Err(e) => {
                return fail(
                    "E_DRIVE_BAD_INPUT",
                    format!("line {}: {e}", i + 1),
                    json!({"line": i + 1, "input": text, "serde": e}),
                    Value::Null,
                    2,
                );
            }
        }
    }

    let _temp;
    let data = match &args.data_dir {
        Some(d) => d.clone(),
        None => {
            let d = std::env::temp_dir().join(format!("rmp-drive-{}", uuid::Uuid::new_v4()));
            _temp = TempDir(d.clone());
            d
        }
    };

    let t0 = Instant::now();
    let mut core = match start::<A>(&data, &args.args) {
        Ok(c) => c,
        Err(e) => {
            let panic = read_last_panic(&data);
            return fail(
                "E_APP_FAULTED",
                e.to_string(),
                json!({"panic": panic}),
                json!({"steps": [], "fault": panic}),
                1,
            );
        }
    };
    let mut settle = args.settle;
    let mut warnings: Vec<Value> = Vec::new();
    let mut steps: Vec<Value> = Vec::new();
    core.wait_idle(settle);
    core.take_commit_log();

    for (line, text, l) in lines {
        let mut settled = true;
        match l {
            Line::Action(a) => {
                if let Err(e) = core.dispatch(a) {
                    let fault = fault_value(&core);
                    return fail(
                        "E_APP_FAULTED",
                        e.to_string(),
                        json!({"line": line, "panic": fault}),
                        json!({"steps": steps, "fault": fault}),
                        1,
                    );
                }
                settled = core.wait_idle(settle);
            }
            Line::WaitMs(ms) => {
                std::thread::sleep(Duration::from_millis(ms));
                // Pick up whatever the wait produced without waiting for long-running effects.
                core.wait_idle(Duration::from_millis(0));
            }
            Line::SettleMs(ms) => settle = Duration::from_millis(ms),
            Line::Restart => {
                core.shutdown();
                drop(core);
                core = match start::<A>(&data, &args.args) {
                    Ok(c) => c,
                    Err(e) => {
                        let panic = read_last_panic(&data);
                        return fail(
                            "E_APP_FAULTED",
                            e.to_string(),
                            json!({"line": line, "panic": panic}),
                            json!({"steps": steps, "fault": panic}),
                            1,
                        );
                    }
                };
                settled = core.wait_idle(settle);
            }
        }
        if !settled {
            let running: Vec<String> = core
                .effects()
                .into_iter()
                .filter(|e| e.kind == crate::effect::EffectKind::Foreground && !e.cancelled)
                .map(|e| format!("{} ({})", e.name, e.id))
                .collect();
            warnings.push(json!({
                "code": "W_NOT_SETTLED",
                "message": format!("line {line}: still running after {} ms: {}", settle.as_millis(), running.join(", ")),
            }));
        }
        let snap = core.snapshot();
        let input: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        let mut step = json!({
            "line": line,
            "input": input,
            "rev": snap.rev,
            "settled": settled,
            "mutations": core.take_commit_log(),
        });
        if !args.final_only {
            step["state"] = serde_json::to_value(&snap.state).unwrap_or(Value::Null);
        }
        steps.push(step);
        if let Some(fault) = fault_value(&core) {
            return fail(
                "E_APP_FAULTED",
                format!(
                    "core faulted at line {line}: {}",
                    fault["message"].as_str().unwrap_or("")
                ),
                json!({"line": line, "panic": fault}),
                json!({"steps": steps, "fault": fault}),
                1,
            );
        }
    }

    // A fault with no line to blame (on_start, a daemon effect, or an empty script) is still a failure.
    core.wait_idle(Duration::from_millis(0));
    if let Some(fault) = fault_value(&core) {
        return fail(
            "E_APP_FAULTED",
            format!("core faulted: {}", fault["message"].as_str().unwrap_or("")),
            json!({"panic": fault}),
            json!({"steps": steps, "fault": fault}),
            1,
        );
    }

    let snap = core.snapshot();
    let state = serde_json::to_value(&snap.state).unwrap_or(Value::Null);
    let bytes = serde_json::to_vec(&state).map(|b| b.len()).unwrap_or(0);
    let effects_running: Vec<Value> = core
        .effects()
        .into_iter()
        .filter(|e| !e.cancelled)
        .map(|e| json!({"id": e.id, "kind": e.kind, "name": e.name}))
        .collect();
    let diag: Value = serde_json::from_str(&core.diagnostics_json()).unwrap_or(Value::Null);
    if let Some(w) = diag["warnings"].as_array() {
        for m in w {
            warnings.push(json!({"code": "W_STATE_BUDGET", "message": m}));
        }
    }
    let result = json!({
        "steps": steps,
        "final": {"rev": snap.rev, "state": state},
        "effects_running": effects_running,
        "fault": Value::Null,
        "state_json_bytes": bytes,
        "elapsed_ms": t0.elapsed().as_millis() as u64,
    });
    core.shutdown();
    emit(json!({"ok": true, "result": result, "warnings": warnings}));
    ExitCode::SUCCESS
}
