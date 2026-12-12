//! Running cargo for the core: the library build (host or a target triple) with JSON messages, so the
//! artifact path comes from cargo, never guessed, and compiler errors come back structured.

use crate::error::{CliError, Result};
use crate::proc::{Cmd, Env, EnvMap, Output, run};
use crate::project::Project;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Diagnostic {
    pub file: String,
    pub line: u64,
    pub column: u64,
    pub severity: String,
    pub message: String,
    pub notes: Vec<String>,
    pub generated: bool,
}

pub struct LibBuild {
    pub lib: PathBuf,
    /// `native-static-libs:` flags when rustc ran (absent when the library was fresh).
    pub native_static_libs: Option<String>,
    pub fresh: bool,
}

/// Paths rmp owns (G, D, B) relative to the project root: an error there is fixed by regenerating.
pub fn generated_paths(p: &Project) -> Vec<String> {
    let mut v = crate::template::RmpLock::load(&p.root)
        .map(|l| l.generated)
        .unwrap_or_default();
    v.push(p.names.bindings_swift());
    v.push(p.names.contract_swift());
    v
}

pub fn is_generated(p: &Project, file: &str) -> bool {
    let rel = Path::new(file)
        .strip_prefix(&p.root)
        .map(|r| r.display().to_string())
        .unwrap_or_else(|_| file.to_owned());
    generated_paths(p).contains(&rel)
}

/// Parse cargo's JSON message stream.
/// What cargo reported: the core library (path, fresh), the native-static-libs note, raw diagnostics.
pub type Messages = (
    Option<(PathBuf, bool)>,
    Option<String>,
    Vec<(Value, String)>,
);

pub fn parse_messages(stdout: &[u8], core_pkg: &str) -> Messages {
    let mut lib = None;
    let mut native = None;
    let mut diags = Vec::new();
    for line in stdout.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        match v["reason"].as_str() {
            Some("compiler-artifact") => {
                let is_core = v["target"]["name"].as_str().map(|n| n.replace('-', "_"))
                    == Some(core_pkg.replace('-', "_"));
                let kinds: Vec<&str> = v["target"]["kind"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                if is_core && kinds.iter().any(|k| k.contains("lib")) {
                    let fresh = v["fresh"].as_bool().unwrap_or(false);
                    for f in v["filenames"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        if f.ends_with(".a") {
                            lib = Some((PathBuf::from(f), fresh));
                        }
                    }
                }
            }
            Some("compiler-message") => {
                let m = &v["message"];
                let text = m["message"].as_str().unwrap_or("");
                if let Some(rest) = text.strip_prefix("native-static-libs:") {
                    native = Some(rest.trim().to_owned());
                    continue;
                }
                let pkg = v["package_id"].as_str().unwrap_or("").to_owned();
                diags.push((m.clone(), pkg));
            }
            _ => {}
        }
    }
    (lib, native, diags)
}

pub fn to_diagnostics(
    raw: &[(Value, String)],
    root: &Path,
    is_gen: &dyn Fn(&str) -> bool,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for (m, _) in raw {
        let level = m["level"].as_str().unwrap_or("");
        if level != "error" && level != "warning" {
            continue;
        }
        if level == "warning" && out.iter().any(|d: &Diagnostic| d.severity == "error") {
            continue;
        }
        let spans = m["spans"].as_array().cloned().unwrap_or_default();
        let primary = spans
            .iter()
            .find(|s| s["is_primary"] == true)
            .or(spans.first());
        let (file, line, column) = match primary {
            Some(s) => (
                s["file_name"].as_str().unwrap_or("").to_owned(),
                s["line_start"].as_u64().unwrap_or(0),
                s["column_start"].as_u64().unwrap_or(0),
            ),
            None => (String::new(), 0, 0),
        };
        if file.is_empty() && level == "warning" {
            continue;
        }
        let abs = if file.is_empty() || Path::new(&file).is_absolute() {
            file.clone()
        } else {
            root.join(&file).display().to_string()
        };
        let notes = m["children"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                c["message"]
                    .as_str()
                    .map(|s| format!("{}: {s}", c["level"].as_str().unwrap_or("note")))
            })
            .collect();
        let rel = Path::new(&abs)
            .strip_prefix(root)
            .map(|p| p.display().to_string())
            .unwrap_or(abs.clone());
        out.push(Diagnostic {
            generated: !rel.is_empty() && is_gen(&rel),
            file: rel,
            line,
            column,
            severity: level.to_owned(),
            message: m["message"].as_str().unwrap_or("").to_owned(),
            notes,
        });
    }
    // Errors first.
    out.sort_by_key(|d| d.severity != "error");
    out.truncate(50);
    out
}

/// `cargo rustc -p <core> --lib --crate-type staticlib [--target T] [--release]`.
pub fn build_lib(
    p: &Project,
    env: EnvMap,
    target: Option<&str>,
    release: bool,
    features: &[String],
    locked: bool,
) -> Result<LibBuild> {
    let tools = p.tools();
    let cargo = crate::devenv::need(&tools.cargo, "cargo", &tools.search_path)?;
    let mut cmd = Cmd::new(cargo, Env::Exact(env))
        .args([
            "rustc",
            "-p",
            &p.names.core_pkg,
            "--lib",
            "--crate-type",
            "staticlib",
            "--message-format=json",
        ])
        .cwd(&p.root);
    if let Some(t) = target {
        cmd = cmd.args(["--target", t]);
    }
    if release {
        cmd = cmd.arg("--release");
    }
    if locked {
        cmd = cmd.arg("--locked");
    }
    if !p.cfg.core.default_features {
        cmd = cmd.arg("--no-default-features");
    }
    if !features.is_empty() {
        cmd = cmd.args(["--features", &features.join(",")]);
    }
    if target.is_some() {
        cmd = cmd.args(["--", "--print", "native-static-libs"]);
    }
    let out = run(&cmd, true, &p.log)?;
    p.log.write(&out.stdout);
    let (lib, native, raw) = parse_messages(&out.stdout, &p.names.core_pkg);
    if !out.ok() || lib.is_none() {
        return Err(cargo_error(
            p,
            &out,
            &raw,
            "cargo rustc failed for the core library",
        ));
    }
    let (lib, fresh) = lib.unwrap();
    Ok(LibBuild {
        lib,
        native_static_libs: native,
        fresh,
    })
}

pub fn cargo_error(p: &Project, out: &Output, raw: &[(Value, String)], what: &str) -> CliError {
    let is_gen = |f: &str| is_generated(p, f);
    let diags = to_diagnostics(raw, &p.root, &is_gen);
    let errors: Vec<&Diagnostic> = diags.iter().filter(|d| d.severity == "error").collect();
    let mut e = CliError::new(
        "E_CARGO_FAILED",
        match errors.first() {
            Some(d) => format!("{what}: {}:{}: {}", d.file, d.line, d.message),
            None if out.timed_out => format!("{what}: timed out"),
            None => what.to_owned(),
        },
    )
    .log(p.log_shown())
    .excerpt(out.stderr_tail.clone());
    if errors.iter().any(|d| d.generated) {
        e = e.hint("rmp gen   # the error is in a generated file; regenerate it, do not edit it");
    }
    let mut d: Vec<Diagnostic> = errors.into_iter().cloned().collect();
    if d.is_empty() {
        d = diags;
    }
    e.detail("diagnostics", serde_json::to_value(d).unwrap_or_default())
}

/// `cargo build -p <core> --bin <bin>` on the host; returns the executable path from cargo's messages.
pub fn build_bin(p: &Project, env: &EnvMap, bin: &str, locked: bool) -> Result<PathBuf> {
    let tools = p.tools();
    let cargo = crate::devenv::need(&tools.cargo, "cargo", &tools.search_path)?;
    let mut cmd = Cmd::new(cargo, Env::Exact(env.clone()))
        .args([
            "build",
            "-p",
            &p.names.core_pkg,
            "--bin",
            bin,
            "--message-format=json",
        ])
        .cwd(&p.root);
    if locked {
        cmd = cmd.arg("--locked");
    }
    let out = run(&cmd, true, &p.log)?;
    p.log.write(&out.stdout);
    let mut exe = None;
    for line in out.stdout.split(|b| *b == b'\n') {
        if let Ok(v) = serde_json::from_slice::<Value>(line)
            && v["reason"] == "compiler-artifact"
            && v["target"]["name"] == bin
            && let Some(e) = v["executable"].as_str()
        {
            exe = Some(PathBuf::from(e));
        }
    }
    match exe {
        Some(e) if out.ok() => Ok(e),
        _ => {
            let (_, _, raw) = parse_messages(&out.stdout, &p.names.core_pkg);
            Err(cargo_error(
                p,
                &out,
                &raw,
                &format!("cargo build --bin {bin} failed"),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_artifact_note_and_errors() {
        let stream = br#"{"reason":"compiler-message","package_id":"x","message":{"level":"error","message":"mismatched types","spans":[{"file_name":"crates/core/src/app.rs","line_start":12,"column_start":5,"is_primary":true}],"children":[{"level":"note","message":"expected i64"}]}}
{"reason":"compiler-message","package_id":"x","message":{"level":"note","message":"native-static-libs: -framework Security -lc++ -lSystem","spans":[],"children":[]}}
{"reason":"compiler-artifact","target":{"name":"demo_core","kind":["staticlib"]},"filenames":["/p/target/aarch64-apple-darwin/debug/libdemo_core.a"],"fresh":false}
"#;
        let (lib, native, raw) = parse_messages(stream, "demo-core");
        assert_eq!(
            lib.unwrap().0,
            PathBuf::from("/p/target/aarch64-apple-darwin/debug/libdemo_core.a")
        );
        assert_eq!(native.unwrap(), "-framework Security -lc++ -lSystem");
        let d = to_diagnostics(&raw, Path::new("/p"), &|f| f.ends_with("ffi.rs"));
        assert_eq!(d.len(), 1);
        assert_eq!(
            (d[0].file.as_str(), d[0].line, d[0].column),
            ("crates/core/src/app.rs", 12, 5)
        );
        assert_eq!(d[0].notes, ["note: expected i64"]);
        assert!(!d[0].generated);
    }
}
