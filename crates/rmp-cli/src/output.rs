//! Output mode, the JSON envelope, warnings, and stderr step lines (M1-SPEC 8.1).

use crate::error::CliError;
use serde::Serialize;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::io::{IsTerminal, Write};
use std::time::Instant;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SCHEMA: u32 = 1;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Warning {
    pub code: String,
    pub message: String,
}

thread_local! {
    static WARNINGS: RefCell<Vec<Warning>> = const { RefCell::new(Vec::new()) };
}

/// Record a warning for the envelope (duplicates are dropped).
pub fn warn(code: &str, message: impl Into<String>) {
    let w = Warning {
        code: code.to_owned(),
        message: message.into(),
    };
    WARNINGS.with(|ws| {
        let mut ws = ws.borrow_mut();
        if !ws.contains(&w) {
            ws.push(w);
        }
    });
}

pub fn take_warnings() -> Vec<Warning> {
    WARNINGS.with(|ws| std::mem::take(&mut *ws.borrow_mut()))
}

/// JSON or human, decided once: flag, then `RMP_OUTPUT`, then whether stdout is a terminal.
pub fn json_mode(flag_json: bool, flag_human: bool) -> bool {
    if flag_json {
        return true;
    }
    if flag_human {
        return false;
    }
    match std::env::var("RMP_OUTPUT").ok().as_deref() {
        Some("json") => true,
        Some("human") => false,
        _ => !std::io::stdout().is_terminal(),
    }
}

/// A short progress line on stderr: `build  cargo rustc aarch64-apple-ios-sim … ok 12.3s`.
pub fn step(scope: &str, what: &str, status: &str, started: Option<Instant>) {
    let t = started
        .map(|s| format!(" {:.1}s", s.elapsed().as_secs_f64()))
        .unwrap_or_default();
    let _ = writeln!(std::io::stderr(), "{scope:<8} {what} … {status}{t}");
}

pub fn envelope_ok(command: &str, started: Instant, result: Value) -> Value {
    json!({
        "ok": true,
        "command": command,
        "rmp": crate::devenv::own_version(),
        "schema": SCHEMA,
        "duration_ms": started.elapsed().as_millis() as u64,
        "result": result,
        "warnings": take_warnings(),
    })
}

pub fn envelope_err(command: &str, started: Instant, e: &CliError) -> Value {
    let mut v = json!({
        "ok": false,
        "command": command,
        "rmp": crate::devenv::own_version(),
        "schema": SCHEMA,
        "duration_ms": started.elapsed().as_millis() as u64,
        "error": {
            "code": e.code,
            "message": e.message,
            "hint": e.hint,
            "choices": e.choices,
            "log": e.log,
            "excerpt": e.excerpt,
            "details": e.details,
        },
        "warnings": take_warnings(),
    });
    if let Some(r) = &e.result {
        v["result"] = r.clone();
    }
    v
}

pub fn print(json: bool, v: &Value) {
    let mut out = std::io::stdout().lock();
    if json {
        let _ = writeln!(out, "{v}");
        return;
    }
    // Human mode: a short headline, then the details pretty-printed.
    if v["ok"].as_bool() == Some(true) {
        let _ = writeln!(out, "ok: rmp {}", v["command"].as_str().unwrap_or(""));
        if !v["result"].is_null() {
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&v["result"]).unwrap_or_default()
            );
        }
    } else {
        let e = &v["error"];
        let _ = writeln!(
            out,
            "error {}: {}",
            e["code"].as_str().unwrap_or(""),
            e["message"].as_str().unwrap_or("")
        );
        if let Some(h) = e["hint"].as_str() {
            let _ = writeln!(out, "hint: {h}");
        }
        if let Some(l) = e["log"].as_str() {
            let _ = writeln!(out, "log: {l}");
        }
        for line in e["excerpt"].as_array().into_iter().flatten() {
            let _ = writeln!(out, "  | {}", line.as_str().unwrap_or(""));
        }
        if let Some(r) = v.get("result") {
            let _ = writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(r).unwrap_or_default()
            );
        }
    }
    for w in v["warnings"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "warning {}: {}",
            w["code"].as_str().unwrap_or(""),
            w["message"].as_str().unwrap_or("")
        );
    }
}
