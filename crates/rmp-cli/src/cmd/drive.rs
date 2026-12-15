//! `rmp drive` (M1-SPEC 8.7): run the core headless from JSON Lines.

use crate::cli::DriveArgs;
use crate::error::{CliError, Result};
use crate::output::{step, warn};
use crate::proc::{Cmd, Env, run};
use crate::project::{Ctx, Project};
use serde_json::Value;
use std::io::{IsTerminal, Read};
use std::time::{Duration, Instant};

pub fn command(p: &mut Project, ctx: &Ctx, a: DriveArgs) -> Result<Value> {
    // Read the script before taking the project lock, so waiting on stdin never blocks a build.
    let script = match &a.script {
        Some(f) => std::fs::read(f)
            .map_err(|e| CliError::new("E_USAGE", format!("--script {}: {e}", f.display())))?,
        None if std::io::stdin().is_terminal() => {
            // Nothing is piped in: waiting on the terminal would hang an agent (spec 8.1).
            return Err(CliError::new(
                "E_USAGE",
                "rmp drive reads its script from --script or stdin, and stdin is a terminal",
            )
            .hint("rmp drive --script script.jsonl"));
        }
        None => {
            let mut b = Vec::new();
            std::io::stdin()
                .read_to_end(&mut b)
                .map_err(|e| CliError::io("stdin", e))?;
            b
        }
    };
    // Regenerating derived files and building take `.rmp/lock` (spec 8.1); running the driver does not.
    let (env, exe) = {
        let _l = crate::lock::acquire(&p.root, "drive", crate::LOCK_WAIT)?;
        super::generate::run(&p.root, &p.cfg, &p.names, false, false)?;
        let env = super::bindings::prepare(p, ctx)?;
        let t = Instant::now();
        let exe = crate::cargo::build_bin(p, &env, "drive", false)?;
        step("drive", "cargo build --bin drive", "ok", Some(t));
        (env, exe)
    };

    let tmp = tempfile::Builder::new()
        .prefix("rmp-drive")
        .tempdir()
        .map_err(|e| CliError::io("tempdir", e))?;
    let script_path = tmp.path().join("script.jsonl");
    std::fs::write(&script_path, &script).map_err(|e| CliError::io(script_path.display(), e))?;
    let data_dir = match &a.data_dir {
        Some(d) => {
            // The driver runs in the project root: resolve against the caller's directory first.
            let d = std::path::absolute(d).map_err(|e| CliError::io(d.display(), e))?;
            std::fs::create_dir_all(&d).map_err(|e| CliError::io(d.display(), e))?;
            d
        }
        None => tmp.path().join("data"),
    };
    let mut cmd = Cmd::new(&exe, Env::Exact(env))
        .arg("--script")
        .arg(script_path.as_os_str())
        .arg("--data-dir")
        .arg(data_dir.as_os_str())
        .cwd(&p.root)
        .timeout(Duration::from_secs(900));
    for kv in &a.args {
        cmd = cmd.args(["--arg", kv]);
    }
    if a.final_only {
        cmd = cmd.arg("--final-only");
    }
    if let Some(ms) = a.settle_ms {
        cmd = cmd.args(["--settle-ms", &ms.to_string()]);
    }
    let t = Instant::now();
    let out = run(&cmd, true, &p.log)?;
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(str::to_owned);
    let v: Value = match line.as_deref().map(serde_json::from_str::<Value>) {
        Some(Ok(v)) if v.get("ok").is_some() => v,
        _ => {
            let msg = if out.timed_out {
                "the driver timed out"
            } else {
                "the driver exited without a result"
            };
            return Err(CliError::new("E_INTERNAL", msg)
                .excerpt(out.stderr_tail)
                .log(p.log_shown()));
        }
    };
    step(
        "drive",
        "drive",
        if v["ok"] == true { "ok" } else { "failed" },
        Some(t),
    );
    for w in v["warnings"].as_array().into_iter().flatten() {
        warn(
            w["code"].as_str().unwrap_or("W_UNKNOWN"),
            w["message"].as_str().unwrap_or(""),
        );
    }
    if v["ok"] == true {
        return Ok(v["result"].clone());
    }
    let e = &v["error"];
    let code: &'static str = match e["code"].as_str().unwrap_or("") {
        "E_DRIVE_BAD_INPUT" => "E_DRIVE_BAD_INPUT",
        "E_APP_FAULTED" => "E_APP_FAULTED",
        "E_USAGE" => "E_USAGE",
        _ => "E_INTERNAL",
    };
    let mut err = CliError::new(code, e["message"].as_str().unwrap_or("drive failed"))
        .details(e["details"].clone())
        .log(p.log_shown());
    if !v["result"].is_null() {
        err = err.result(v["result"].clone());
    }
    if code == "E_DRIVE_BAD_INPUT" {
        err = err.fix("fix the line; actions use serde's enum form, e.g. \"Increment\" or {\"AddItem\":{\"title\":\"milk\"}}");
    }
    Err(err)
}
