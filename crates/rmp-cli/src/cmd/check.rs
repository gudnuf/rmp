//! `rmp check [--full] [--locked] [--only ids] [--skip ids]` (M1-SPEC 8.11). Every step runs, so one call
//! reports everything.

use super::build::{self, Target};
use crate::cargo;
use crate::cli::CheckArgs;
use crate::error::{CliError, Result};
use crate::output::step;
use crate::proc::{Cmd, Env, EnvMap, run};
use crate::project::{Ctx, Project};
use serde_json::{Value, json};
use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, Instant};

const STEPS: &[&str] = &[
    "config",
    "gen",
    "rules",
    "fmt",
    "clippy",
    "test",
    "bindings",
    "swift-package",
    "app-macos",
    "app-ios",
];

fn failure(name: &str, file: Option<&str>, line: Option<u64>, message: &str) -> Value {
    json!({"name": name, "file": file, "line": line, "message": message})
}

pub fn command(p: &mut Project, ctx: &Ctx, a: CheckArgs) -> Result<Value> {
    for id in a.only.iter().chain(a.skip.iter()) {
        if !STEPS.contains(&id.as_str()) {
            return Err(
                CliError::new("E_USAGE", format!("unknown check step {id:?}"))
                    .detail("steps", STEPS),
            );
        }
    }
    let wanted = |id: &str| {
        let full_only = matches!(id, "swift-package" | "app-macos" | "app-ios");
        (a.only.is_empty() || a.only.iter().any(|x| x == id))
            && !a.skip.iter().any(|x| x == id)
            && (!full_only || a.full)
    };
    let _lock = crate::lock::acquire(&p.root, "check", Duration::from_secs(600))?;
    p.load_dev()?;
    if cfg!(target_os = "macos") {
        p.load_xcode(ctx.xcode_flag.as_deref())?;
    }
    let env = p.base_env();
    let mut steps: Vec<Value> = Vec::new();
    let mut record =
        |id: &str, t: Instant, failures: Vec<Value>, skipped: Option<&str>, log: Option<String>| {
            let status = if skipped.is_some() {
                "skipped"
            } else if failures.is_empty() {
                "ok"
            } else {
                "fail"
            };
            let mut s = json!({"id": id, "status": status, "ms": t.elapsed().as_millis() as u64});
            if !failures.is_empty() {
                s["failures"] = json!(failures.into_iter().take(50).collect::<Vec<_>>());
            }
            if let Some(r) = skipped {
                s["reason"] = json!(r);
            }
            if let Some(l) = log {
                s["log"] = json!(l);
            }
            step("check", id, status, Some(t));
            steps.push(s);
        };
    let log = Some(p.log_shown());

    for id in STEPS {
        let t = Instant::now();
        if !wanted(id) {
            continue;
        }
        match *id {
            "config" => record(id, t, vec![], None, None),
            "gen" => {
                let mut f = Vec::new();
                match super::generate::write_derived(&p.root, &p.cfg, &p.names)
                    .and_then(|_| super::generate::run(&p.root, &p.cfg, &p.names, true, false))
                {
                    Ok(r) => {
                        for d in r.drift {
                            f.push(json!({"name": format!("gen.{}", d.kind), "file": d.path, "line": null, "message": d.advice.unwrap_or("differs from a fresh render; run rmp gen")}));
                        }
                    }
                    Err(e) => f.push(failure(
                        "gen",
                        e.details["file"].as_str(),
                        e.details["line"].as_u64(),
                        &e.message,
                    )),
                }
                record(id, t, f, None, None);
            }
            "rules" => {
                let f = rules(p);
                record(id, t, f, None, None);
            }
            "fmt" => {
                let f = fmt(p, &env)?;
                record(id, t, f, None, log.clone());
            }
            "clippy" => {
                let f = clippy(p, &env, a.locked)?;
                record(id, t, f, None, log.clone());
            }
            "test" => {
                let f = test(p, &env, a.locked)?;
                record(id, t, f, None, log.clone());
            }
            "bindings" => {
                let f = match super::bindings::run(p, ctx, true) {
                    Ok(_) => vec![],
                    Err(e) if e.code == "E_BINDINGS_DRIFT" => e
                        .result
                        .as_ref()
                        .and_then(|r| r["drift"].as_array().cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|d| json!({"name": format!("bindings.{}", d["kind"].as_str().unwrap_or("")), "file": d["path"], "line": null, "message": "the committed bindings differ from the library; run rmp bindings"}))
                        .collect(),
                    Err(e) => error_failures(&e),
                };
                record(id, t, f, None, log.clone());
            }
            "swift-package" => {
                if !cfg!(target_os = "macos") || !p.cfg.has_platform("macos") {
                    record(
                        id,
                        t,
                        vec![],
                        Some("needs macOS and the macos platform"),
                        None,
                    );
                    continue;
                }
                let f = swift_package(p, ctx, &env, a.locked);
                record(id, t, f, None, log.clone());
            }
            "app-macos" | "app-ios" => {
                let (target, plat) = if *id == "app-macos" {
                    (Target::Macos, "macos")
                } else {
                    (Target::IosSim, "ios")
                };
                if !cfg!(target_os = "macos") || !p.cfg.has_platform(plat) {
                    record(
                        id,
                        t,
                        vec![],
                        Some("platform not configured or not on macOS"),
                        None,
                    );
                    continue;
                }
                let f = match build::build(
                    p,
                    ctx,
                    &build::Options {
                        target,
                        release: false,
                        core_only: false,
                        destination: None,
                        locked: a.locked,
                    },
                ) {
                    Ok(_) => vec![],
                    Err(e) => error_failures(&e),
                };
                record(id, t, f, None, log.clone());
            }
            _ => unreachable!(),
        }
    }
    let count = |s: &str| steps.iter().filter(|x| x["status"] == s).count();
    let summary = json!({"ok": count("ok"), "fail": count("fail"), "skipped": count("skipped")});
    let failed: Vec<String> = steps
        .iter()
        .filter(|x| x["status"] == "fail")
        .filter_map(|x| x["id"].as_str().map(str::to_owned))
        .collect();
    let result = json!({"steps": steps, "summary": summary});
    if !failed.is_empty() {
        return Err(CliError::new(
            "E_CHECK_FAILED",
            format!("check failed: {}", failed.join(", ")),
        )
        .hint(format!("rmp check --only {}", failed.join(",")))
        .log(p.log_shown())
        .result(result));
    }
    Ok(result)
}

/// `rmp.toml` did not parse or validate: report it as the `config` step's failure and skip the rest, so
/// `check` still returns its report (spec 8.11) instead of a bare `E_CONFIG_INVALID`.
pub fn config_failed(e: CliError) -> CliError {
    if e.code != "E_CONFIG_INVALID" {
        return e;
    }
    let steps: Vec<Value> = STEPS
        .iter()
        .map(|id| {
            if *id == "config" {
                json!({"id": id, "status": "fail", "ms": 0,
                       "failures": [failure("config.invalid", Some("rmp.toml"), e.details["line"].as_u64(), &e.message)]})
            } else {
                json!({"id": id, "status": "skipped", "ms": 0, "reason": "rmp.toml is invalid"})
            }
        })
        .collect();
    let summary = json!({"ok": 0, "fail": 1, "skipped": STEPS.len() - 1});
    CliError::new(
        "E_CHECK_FAILED",
        format!("check failed: config: {}", e.message),
    )
    .hint("rmp check --only config")
    .result(json!({"steps": steps, "summary": summary}))
}

/// A build error's diagnostics as check failures.
fn error_failures(e: &CliError) -> Vec<Value> {
    let diags = e.details["diagnostics"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if diags.is_empty() {
        return vec![json!({"name": e.code, "file": null, "line": null, "message": e.message})];
    }
    diags
        .into_iter()
        .map(|d| json!({"name": e.code, "file": d["file"], "line": d["line"], "column": d["column"], "message": d["message"], "notes": d["notes"], "generated": d["generated"]}))
        .collect()
}

fn fmt(p: &Project, env: &EnvMap) -> Result<Vec<Value>> {
    let tools = p.tools();
    let bin = crate::devenv::need(&tools.cargo_fmt, "cargo-fmt", &tools.search_path)?;
    let out = run(
        &Cmd::new(bin, Env::Exact(env.clone()))
            .args(["fmt", "--", "--check"])
            .cwd(&p.root),
        true,
        &p.log,
    )?;
    p.log.write(&out.stdout);
    if out.ok() {
        return Ok(vec![]);
    }
    let mut f = Vec::new();
    for l in out.stdout_str().lines() {
        if let Some(rest) = l.strip_prefix("Diff in ") {
            let rest = rest.trim_end_matches(':');
            let mut it = rest.rsplitn(2, ':');
            let line = it.next().and_then(|n| n.parse::<u64>().ok());
            let file = it.next().unwrap_or(rest);
            // Only the app's own files (a path dependency such as an rmp checkout is not the app's to format).
            let Ok(rel) = Path::new(file).strip_prefix(&p.root) else {
                continue;
            };
            let rel = rel.display().to_string();
            f.push(json!({"name": "fmt", "file": rel, "line": line, "message": "not formatted; run cargo fmt"}));
        }
    }
    if f.is_empty() && !out.stdout_str().contains("Diff in ") {
        f.push(failure(
            "fmt",
            None,
            None,
            out.stderr_tail
                .last()
                .map(String::as_str)
                .unwrap_or("cargo fmt --check failed"),
        ));
    }
    Ok(f)
}

fn clippy(p: &Project, env: &EnvMap, locked: bool) -> Result<Vec<Value>> {
    let tools = p.tools();
    let bin = crate::devenv::need(&tools.cargo_clippy, "cargo-clippy", &tools.search_path)?;
    let mut args = vec![
        "clippy",
        "--workspace",
        "--all-targets",
        "--message-format=json",
    ];
    if locked {
        args.push("--locked");
    }
    args.extend(["--", "-D", "warnings"]);
    let out = run(
        &Cmd::new(bin, Env::Exact(env.clone()))
            .args(args)
            .cwd(&p.root)
            .timeout(Duration::from_secs(1800)),
        true,
        &p.log,
    )?;
    p.log.write(&out.stdout);
    if out.ok() {
        return Ok(vec![]);
    }
    let (_, _, raw) = cargo::parse_messages(&out.stdout, &p.names.core_pkg);
    let is_gen = |f: &str| cargo::is_generated(p, f);
    let d = cargo::to_diagnostics(&raw, &p.root, &is_gen);
    let mut f: Vec<Value> = d
        .into_iter()
        .filter(|d| d.severity == "error")
        .map(|d| json!({"name": "clippy", "file": d.file, "line": d.line, "column": d.column, "message": d.message, "notes": d.notes, "generated": d.generated}))
        .collect();
    if f.is_empty() {
        f.push(failure("clippy", None, None, &out.stderr_tail.join("\n")));
    }
    Ok(f)
}

fn test(p: &Project, env: &EnvMap, locked: bool) -> Result<Vec<Value>> {
    let tools = p.tools();
    let cargo_bin = crate::devenv::need(&tools.cargo, "cargo", &tools.search_path)?;
    let mut args = vec!["test", "--workspace", "--message-format=json"];
    if locked {
        args.push("--locked");
    }
    let out = run(
        &Cmd::new(cargo_bin, Env::Exact(env.clone()))
            .args(args)
            .cwd(&p.root)
            .timeout(Duration::from_secs(1800)),
        true,
        &p.log,
    )?;
    p.log.write(&out.stdout);
    if out.ok() {
        return Ok(vec![]);
    }
    let text = out.stdout_str();
    let mut f = Vec::new();
    // Compile errors (JSON lines).
    let (_, _, raw) = cargo::parse_messages(&out.stdout, &p.names.core_pkg);
    let is_gen = |x: &str| cargo::is_generated(p, x);
    for d in cargo::to_diagnostics(&raw, &p.root, &is_gen)
        .into_iter()
        .filter(|d| d.severity == "error")
    {
        f.push(json!({"name": "compile", "file": d.file, "line": d.line, "message": d.message, "generated": d.generated}));
    }
    // libtest results.
    for l in text.lines() {
        if let Some(name) = l
            .strip_prefix("test ")
            .and_then(|r| r.strip_suffix(" ... FAILED"))
        {
            let msg = panic_message(&text, name);
            f.push(json!({"name": name, "file": null, "line": null, "message": msg}));
        }
    }
    if f.is_empty() {
        let tail = out
            .stderr_tail
            .iter()
            .rev()
            .take(5)
            .rev()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        f.push(failure(
            "test",
            None,
            None,
            if locked && tail.contains("lock file") {
                "Cargo.lock needs to be updated but --locked was passed"
            } else {
                &tail
            },
        ));
    }
    Ok(f)
}

fn panic_message(text: &str, name: &str) -> String {
    let marker = format!("---- {name} stdout ----");
    let Some(i) = text.find(&marker) else {
        return String::new();
    };
    text[i + marker.len()..]
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(4)
        .collect::<Vec<_>>()
        .join(" ")
}

fn swift_package(p: &mut Project, ctx: &Ctx, env: &EnvMap, locked: bool) -> Vec<Value> {
    if let Err(e) = build::build(
        p,
        ctx,
        &build::Options {
            target: Target::Macos,
            release: false,
            core_only: true,
            destination: None,
            locked,
        },
    ) {
        return error_failures(&e);
    }
    let pkg = p.root.join(p.names.package_dir());
    let scratch = p.root.join(".rmp/build/swiftpm");
    let out = match run(
        &Cmd::new("/usr/bin/xcrun", Env::Exact(env.clone()))
            .args(["swift", "test", "--package-path"])
            .arg(pkg.as_os_str())
            .arg("--scratch-path")
            .arg(scratch.as_os_str())
            .timeout(Duration::from_secs(1800)),
        true,
        &p.log,
    ) {
        Ok(o) => o,
        Err(e) => return error_failures(&e),
    };
    p.log.write(&out.stdout);
    if out.ok() {
        return vec![];
    }
    let text = format!("{}\n{}", out.stdout_str(), out.stderr_tail.join("\n"));
    let mut f = Vec::new();
    for l in text.lines() {
        // XCTest: `/path/File.swift:12: error: -[Mod.Class testName] : XCTAssert… failed`
        if let Some(i) = l.find("error: -[") {
            let rest = &l[i + 9..];
            let name = rest.split(']').next().unwrap_or(rest).to_owned();
            let msg = rest.split("] : ").nth(1).unwrap_or("").to_owned();
            let loc = &l[..i];
            let mut parts = loc.trim_end_matches(": ").rsplitn(2, ':');
            let line = parts.next().and_then(|n| n.trim().parse::<u64>().ok());
            let file = parts.next().map(|f| {
                Path::new(f)
                    .strip_prefix(&p.root)
                    .map(|r| r.display().to_string())
                    .unwrap_or(f.to_owned())
            });
            f.push(json!({"name": name, "file": file, "line": line, "message": msg}));
        }
    }
    if f.is_empty() {
        let is_gen = |x: &str| cargo::is_generated(p, x);
        for d in build::swift_diagnostics(&text, &p.root, &is_gen) {
            f.push(json!({"name": "swift", "file": d.file, "line": d.line, "message": d.message, "generated": d.generated}));
        }
    }
    if f.is_empty() {
        f.push(failure(
            "swift test",
            None,
            None,
            &out.stderr_tail
                .iter()
                .rev()
                .take(5)
                .rev()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    }
    f
}

/// Static rules (no compiler). Each failure carries a rule id.
pub fn rules(p: &Project) -> Vec<Value> {
    let mut f = Vec::new();
    let mut fail = |rule: &str, file: Option<&str>, line: Option<u64>, msg: String| {
        f.push(
            json!({"name": format!("rules.{rule}"), "file": file, "line": line, "message": msg}),
        );
    };
    let read = |rel: &str| std::fs::read_to_string(p.root.join(rel)).unwrap_or_default();

    let lib = read("crates/core/src/lib.rs");
    if !lib.contains("uniffi::setup_scaffolding!();") {
        fail(
            "scaffolding",
            Some("crates/core/src/lib.rs"),
            None,
            "lib.rs must keep `uniffi::setup_scaffolding!();`".into(),
        );
    }
    if !lib.lines().any(|l| l.trim() == "mod ffi;") {
        fail(
            "ffi_module",
            Some("crates/core/src/lib.rs"),
            None,
            "lib.rs must keep `mod ffi;`".into(),
        );
    }

    let ws: toml::Table = toml::from_str(&read("Cargo.toml")).unwrap_or_default();
    let deps = ws.get("workspace").and_then(|w| w.get("dependencies"));
    let dep_version = |name: &str| -> Option<String> {
        let d = deps?.get(name)?;
        d.as_str()
            .map(str::to_owned)
            .or_else(|| d.get("version").and_then(|v| v.as_str()).map(str::to_owned))
    };
    let want = format!("={}", crate::template::UNIFFI_VERSION);
    if dep_version("uniffi").as_deref() != Some(&want) {
        fail(
            "uniffi_pin",
            Some("Cargo.toml"),
            None,
            format!("[workspace.dependencies] uniffi must be \"{want}\""),
        );
    }
    if let Some(msg) = runtime_pin_problem(&p.root, deps.and_then(|d| d.get("rmp-runtime"))) {
        fail("runtime_pin", Some("Cargo.toml"), None, msg);
    }
    for rel in ["Cargo.toml", "crates/core/Cargo.toml"] {
        let t: toml::Table = toml::from_str(&read(rel)).unwrap_or_default();
        for (name, prof) in t
            .get("profile")
            .and_then(|v| v.as_table())
            .into_iter()
            .flatten()
        {
            if prof.get("panic").and_then(|v| v.as_str()) == Some("abort") {
                fail(
                    "panic_abort",
                    Some(rel),
                    None,
                    format!(
                        "[profile.{name}] sets panic = \"abort\"; rmp's fault containment needs unwind"
                    ),
                );
            }
        }
    }
    if !p.cfg.kits.is_empty() {
        fail(
            "kits",
            Some("rmp.toml"),
            None,
            "[kits] must be empty in rmp 0.1".into(),
        );
    }
    if let Err(e) = crate::statefields::read(&p.root) {
        fail(
            "app_state",
            e.details["file"].as_str(),
            e.details["line"].as_u64(),
            e.message,
        );
    }
    for rel in [
        ".cargo/config.toml",
        ".cargo/config",
        "crates/core/.cargo/config.toml",
        "crates/core/.cargo/config",
    ] {
        let path = p.root.join(rel);
        if let Ok(text) = std::fs::read_to_string(&path) {
            let t: toml::Table = toml::from_str(&text).unwrap_or_default();
            let b = t.get("build");
            let bad = b.and_then(|b| b.get("target")).is_some()
                || b.and_then(|b| b.get("rustflags")).is_some()
                || t.get("target")
                    .and_then(|v| v.as_table())
                    .into_iter()
                    .flatten()
                    .any(|(_, v)| v.get("linker").is_some() || v.get("rustflags").is_some());
            if bad {
                fail(
                    "cargo_config",
                    Some(rel),
                    None,
                    format!(
                        "{rel} sets a linker, rustflags or a build target; rmp sets these per target"
                    ),
                );
            }
        }
    }
    for (file, line, lit) in sql_writes(&p.root.join("crates/core/src")) {
        let rel = Path::new(&file)
            .strip_prefix(&p.root)
            .map(|r| r.display().to_string())
            .unwrap_or(file.clone());
        fail(
            "sql_outside_store",
            Some(&rel),
            Some(line),
            format!(
                "SQL write outside store.rs: {lit}; durable changes go through self.commit(Mutation) and Store::apply"
            ),
        );
    }
    f
}

fn runtime_pin_problem(root: &Path, dep: Option<&toml::Value>) -> Option<String> {
    let mine = crate::output::VERSION;
    let mm = |v: &str| {
        v.trim_start_matches('v')
            .split('.')
            .take(2)
            .collect::<Vec<_>>()
            .join(".")
    };
    let Some(dep) = dep else {
        return Some("[workspace.dependencies] has no rmp-runtime".into());
    };
    if let Some(tag) = dep.get("tag").and_then(|v| v.as_str()) {
        return (mm(tag) != mm(mine)).then(|| format!("rmp-runtime is pinned to tag {tag} but this rmp is {mine}; write: rmp-runtime = {{ git = \"{}\", tag = \"v{mine}\" }}", crate::template::REPO));
    }
    if let Some(path) = dep.get("path").and_then(|v| v.as_str()) {
        let crate_dir = root.join(path);
        let ws = crate_dir.join("../../Cargo.toml");
        let t: toml::Table =
            toml::from_str(&std::fs::read_to_string(&ws).unwrap_or_default()).unwrap_or_default();
        let v = t
            .get("workspace")
            .and_then(|w| w.get("package"))
            .and_then(|p| p.get("version"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if v.is_empty() {
            return Some(format!("rmp-runtime path {path} is not an rmp checkout"));
        }
        return (mm(v) != mm(mine))
            .then(|| format!("rmp-runtime at {path} is {v} but this rmp is {mine}"));
    }
    None // a `rev` pin cannot be checked offline
}

/// String literals with SQL write statements in `.rs` files under `dir`, except store.rs.
pub fn sql_writes(dir: &Path) -> Vec<(String, u64, String)> {
    let mut out = Vec::new();
    let mut files = Vec::new();
    walk(dir, &mut files);
    files.sort();
    for f in files {
        if f.file_name().is_some_and(|n| n == "store.rs") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        let Ok(ts) = proc_macro2::TokenStream::from_str(&text) else {
            continue;
        };
        scan(ts, &f.display().to_string(), &mut out);
    }
    out
}

fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn scan(ts: proc_macro2::TokenStream, file: &str, out: &mut Vec<(String, u64, String)>) {
    for tt in ts {
        match tt {
            proc_macro2::TokenTree::Group(g) => scan(g.stream(), file, out),
            proc_macro2::TokenTree::Literal(l) => {
                let s = l.to_string();
                if !(s.starts_with('"') || s.starts_with("r\"") || s.starts_with("r#")) {
                    continue;
                }
                if is_sql_write(&s) {
                    let short: String = s.chars().take(60).collect();
                    out.push((file.to_owned(), l.span().start().line as u64, short));
                }
            }
            _ => {}
        }
    }
}

pub fn is_sql_write(lit: &str) -> bool {
    let u = lit.to_uppercase();
    let words: Vec<&str> = u
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .collect();
    let has = |a: &str, b: &str| words.windows(2).any(|w| w[0] == a && w[1] == b);
    words.first() == Some(&"INSERT")
        || words.contains(&"INSERT") && words.contains(&"INTO")
        || has("DELETE", "FROM")
        || has("REPLACE", "INTO")
        || (words.contains(&"UPDATE") && words.contains(&"SET"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_detection() {
        assert!(is_sql_write("\"UPDATE items SET title = ''\""));
        assert!(is_sql_write("\"insert into x values (1)\""));
        assert!(is_sql_write("r#\"DELETE FROM items\"#"));
        assert!(!is_sql_write("\"SELECT * FROM items\""));
        assert!(!is_sql_write("\"update the view\""));
    }

    #[test]
    fn scans_literals_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.rs"), "// UPDATE items SET x\nfn f(c: &C) {\n    c.execute(\"UPDATE items SET title = ''\", []);\n}\n").unwrap();
        std::fs::write(
            dir.path().join("store.rs"),
            "fn g() { x(\"DELETE FROM items\"); }\n",
        )
        .unwrap();
        let hits = sql_writes(dir.path());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].1, 3);
    }
}
