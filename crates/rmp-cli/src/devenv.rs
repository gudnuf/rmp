//! rmp enters the project's devshell itself (M1-SPEC 8.1): find nix, run `nix print-dev-env --json` with
//! the INHERITED environment (cached by the hash of flake.nix and flake.lock), resolve cargo, rustc and
//! xcodegen to absolute paths in its PATH, and re-exec the devshell's rmp when the versions differ.

use crate::env::Tools;
use crate::error::{CliError, Result};
use crate::output::{VERSION, warn};
use crate::proc::{Cmd, Env, Log, home, is_executable, run, which_in};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct DevEnv {
    /// `cached` | `loaded` | `inherit` | `none` (no flake.nix).
    pub source: &'static str,
    pub tools: Tools,
    /// The devshell's `rmp`, if it has one.
    pub rmp: Option<PathBuf>,
}

pub fn find_nix() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("PATH")
        && let Some(n) = which_in(&p, "nix")
    {
        return Some(n);
    }
    let candidates = [
        PathBuf::from("/nix/var/nix/profiles/default/bin/nix"),
        PathBuf::from("/run/current-system/sw/bin/nix"),
        home().join(".nix-profile/bin/nix"),
    ];
    candidates.into_iter().find(|p| is_executable(p))
}

fn key(root: &Path) -> String {
    let mut h = blake3::Hasher::new();
    for f in ["flake.nix", "flake.lock"] {
        h.update(f.as_bytes());
        h.update(&std::fs::read(root.join(f)).unwrap_or_default());
    }
    h.finalize().to_hex()[..16].to_string()
}

/// Load the devshell for the project at `root` (or the inherited PATH when asked or when there is no flake).
pub fn load(root: &Path, pass: &[String], path_tools: &[String], log: &Log) -> Result<DevEnv> {
    let inherit = std::env::var("RMP_DEVENV").ok().as_deref() == Some("inherit");
    let has_flake = root.join("flake.nix").is_file();
    if inherit || !has_flake {
        if std::env::var_os("IN_NIX_SHELL").is_none() && has_flake {
            warn(
                "W_NOT_IN_DEVSHELL",
                "RMP_DEVENV=inherit but IN_NIX_SHELL is not set; tools come from the inherited PATH",
            );
        }
        let path = std::env::var("PATH").unwrap_or_default();
        let tools = resolve(&path, &BTreeMap::new(), pass, path_tools);
        return Ok(DevEnv {
            source: if inherit { "inherit" } else { "none" },
            rmp: None,
            tools,
        });
    }
    let nix = find_nix().ok_or_else(|| {
        CliError::new(
            "E_NIX_MISSING",
            "nix was not found on PATH or in the standard profile locations",
        )
        .fix("install Nix (https://nixos.org/download), then re-run")
    })?;
    let cache_dir = root.join(".rmp/devenv");
    let cache = cache_dir.join(format!("{}.json", key(root)));
    let (vars, source) = match std::fs::read(&cache)
        .ok()
        .and_then(|b| serde_json::from_slice::<BTreeMap<String, String>>(&b).ok())
    {
        Some(v) => (v, "cached"),
        None => {
            let started = std::time::Instant::now();
            crate::output::step("devenv", "nix print-dev-env", "…", None);
            let out = run(
                &Cmd::new(&nix, Env::Inherit)
                    .args([
                        "--extra-experimental-features",
                        "nix-command flakes",
                        "print-dev-env",
                        "--json",
                    ])
                    .arg(root.as_os_str())
                    .cwd(root)
                    .timeout(Duration::from_secs(1800)),
                true,
                log,
            )?;
            if !out.ok() {
                return Err(CliError::new(
                    "E_DEVENV_FAILED",
                    "nix print-dev-env failed for this project",
                )
                .hint("nix develop --command true   # to see the full error")
                .log(log.shown(Some(root)))
                .excerpt(out.stderr_tail.clone()));
            }
            let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
                CliError::new(
                    "E_DEVENV_FAILED",
                    format!("nix print-dev-env returned bad JSON: {e}"),
                )
            })?;
            let mut vars = BTreeMap::new();
            if let Some(obj) = v["variables"].as_object() {
                for (k, var) in obj {
                    if var["type"] == "exported"
                        && let Some(s) = var["value"].as_str()
                    {
                        vars.insert(k.clone(), s.to_owned());
                    }
                }
            }
            let _ = std::fs::create_dir_all(&cache_dir);
            // Only the newest key is kept.
            if let Ok(rd) = std::fs::read_dir(&cache_dir) {
                for e in rd.flatten() {
                    // Finished cache files only; another rmp may be mid-write on a temporary file.
                    if e.path().extension().is_some_and(|x| x == "json") {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
            let bytes = serde_json::to_vec(&vars).unwrap_or_default();
            write_atomic(&cache, &bytes);
            crate::output::step("devenv", "nix print-dev-env", "ok", Some(started));
            // flake.lock may have just been written; re-key so the next run hits the cache.
            write_atomic(&cache_dir.join(format!("{}.json", key(root))), &bytes);
            (vars, "loaded")
        }
    };
    let path = vars.get("PATH").cloned().unwrap_or_default();
    let tools = resolve(&path, &vars, pass, path_tools);
    let rmp = which_in(&path, "rmp");
    Ok(DevEnv { source, tools, rmp })
}

fn resolve(
    path: &str,
    devshell: &BTreeMap<String, String>,
    pass: &[String],
    path_tools: &[String],
) -> Tools {
    let cargo = which_in(path, "cargo");
    // Prefer the tools that sit next to cargo (one toolchain), then the rest of PATH.
    let sibling = |name: &str| {
        cargo
            .as_ref()
            .and_then(|c| c.parent())
            .map(|d| d.join(name))
            .filter(|p| is_executable(p))
            .or_else(|| which_in(path, name))
    };
    let mut path_tool_dirs = Vec::new();
    for t in path_tools {
        if let Some(p) = which_in(path, t).and_then(|p| p.parent().map(Path::to_path_buf))
            && !path_tool_dirs.contains(&p)
        {
            path_tool_dirs.push(p);
        }
    }
    Tools {
        rustc: sibling("rustc"),
        cargo_clippy: sibling("cargo-clippy"),
        cargo_fmt: sibling("cargo-fmt"),
        rustfmt: sibling("rustfmt"),
        xcodegen: which_in(path, "xcodegen"),
        cargo,
        path_tool_dirs,
        search_path: path.to_owned(),
        devshell_vars: devshell
            .iter()
            .filter(|(k, _)| crate::env::pass_matches(pass, k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    }
}

/// The version this process reports (overridable for the version-pin acceptance test).
pub fn own_version() -> String {
    std::env::var("RMP_VERSION_OVERRIDE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| VERSION.to_owned())
}

fn major_minor(v: &str) -> String {
    v.split('.').take(2).collect::<Vec<_>>().join(".")
}

/// The version of another rmp binary: from its Nix store path (`…-rmp-0.1.0/bin/rmp`), else by asking it.
fn version_of(bin: &Path) -> Option<String> {
    let real = std::fs::canonicalize(bin).unwrap_or_else(|_| bin.to_path_buf());
    for comp in real.components() {
        let s = comp.as_os_str().to_string_lossy();
        if let Some(i) = s.find("-rmp-") {
            let v = &s[i + 5..];
            if v.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return Some(v.to_owned());
            }
        }
    }
    // Through proc.rs like every child (spec 10): a timeout, so a broken binary cannot hang rmp.
    let env: crate::proc::EnvMap = std::env::vars()
        .filter(|(k, _)| k != "RMP_VERSION_OVERRIDE")
        .collect();
    let out = crate::proc::run(
        &crate::proc::Cmd::new(&real, crate::proc::Env::Exact(env))
            .args(["version", "--json"])
            .timeout(std::time::Duration::from_secs(15)),
        true,
        &crate::proc::Log::new(PathBuf::from("/dev/null"), false),
    )
    .ok()?;
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    v["rmp"].as_str().map(str::to_owned)
}

/// Step 4: if the devshell pins a different rmp major.minor, exec it with the same arguments (once).
pub fn maybe_reexec(dev: &DevEnv) -> Result<()> {
    if std::env::var_os("RMP_REEXEC").is_some() {
        return Ok(());
    }
    let Some(theirs) = dev.rmp.as_ref() else {
        return Ok(());
    };
    let me = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::canonicalize(p).ok());
    if me.is_some() && me == std::fs::canonicalize(theirs).ok() {
        return Ok(());
    }
    let Some(their_version) = version_of(theirs) else {
        return Ok(());
    };
    if major_minor(&their_version) == major_minor(&own_version()) {
        return Ok(());
    }
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(theirs)
        .args(std::env::args_os().skip(1))
        .env("RMP_REEXEC", "1")
        .env_remove("RMP_VERSION_OVERRIDE")
        .exec();
    Err(CliError::new(
        "E_INTERNAL",
        format!("re-exec of {} failed: {err}", theirs.display()),
    ))
}

pub fn need<'a>(tool: &'a Option<PathBuf>, name: &str, search: &str) -> Result<&'a PathBuf> {
    tool.as_ref().ok_or_else(|| {
        CliError::new(
            "E_TOOL_MISSING",
            format!("{name} was not found in the project's devshell"),
        )
        .hint("rmp doctor")
        .detail(
            "searched",
            search.split(':').take(12).collect::<Vec<_>>().join(":"),
        )
    })
}

/// Write via a temporary file and a rename, so a concurrent reader never sees a partial cache file.
fn write_atomic(path: &Path, bytes: &[u8]) {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}
