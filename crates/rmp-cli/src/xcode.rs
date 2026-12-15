//! Finding Xcode (M1-SPEC 10.3) and asking it for SDK paths and its version. An inherited DEVELOPER_DIR is
//! never trusted; rmp never changes xcode-select and never picks the newest Xcode on its own.

use crate::error::{Choice, CliError, Result};
use crate::proc::{Cmd, Env, EnvMap, Log, run};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const TESTED: &[(&str, &str)] = &[("26.2", "17C52")];

#[derive(Debug, Clone)]
pub struct Xcode {
    /// `…/Xcode.app/Contents/Developer`.
    pub developer_dir: PathBuf,
    /// How it was found: `flag` | `rmp.toml` | `org.toml` | `xcode-select`.
    pub source: &'static str,
}

fn normalize(p: &Path) -> PathBuf {
    if p.extension().is_some_and(|e| e == "app") {
        p.join("Contents/Developer")
    } else {
        p.to_path_buf()
    }
}

fn minimal_env(dd: Option<&Path>) -> EnvMap {
    let mut env = EnvMap::new();
    env.insert("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into());
    if let Some(h) = std::env::var_os("HOME") {
        env.insert("HOME".into(), h.to_string_lossy().into_owned());
    }
    if let Some(d) = dd {
        env.insert("DEVELOPER_DIR".into(), d.display().to_string());
    }
    env
}

fn valid(dd: &Path, log: &Log) -> bool {
    let s = dd.to_string_lossy();
    if s.starts_with("/nix/store") || s.contains("CommandLineTools") || !dd.is_dir() {
        return false;
    }
    run(
        &Cmd::new("/usr/bin/xcrun", Env::Exact(minimal_env(Some(dd))))
            .args(["--sdk", "iphonesimulator", "--show-sdk-path"])
            .timeout(Duration::from_secs(60)),
        true,
        log,
    )
    .map(|o| o.ok())
    .unwrap_or(false)
}

pub fn resolve(
    flag: Option<&Path>,
    project: Option<&Path>,
    org: Option<&Path>,
    log: &Log,
) -> Result<Xcode> {
    let mut tried = Vec::new();
    let candidates: [(Option<&Path>, &'static str); 3] =
        [(flag, "flag"), (project, "rmp.toml"), (org, "org.toml")];
    for (c, source) in candidates {
        if let Some(c) = c {
            let dd = normalize(c);
            if valid(&dd, log) {
                return Ok(Xcode {
                    developer_dir: dd,
                    source,
                });
            }
            tried.push(format!("{} ({source})", dd.display()));
            // An explicit choice that does not work is an error, not a reason to fall through silently.
            return Err(not_found(tried));
        }
    }
    let out = run(
        &Cmd::new("/usr/bin/xcode-select", Env::Exact(minimal_env(None))).arg("-p"),
        true,
        log,
    )?;
    if out.ok() {
        let dd = PathBuf::from(out.stdout_str().trim());
        if valid(&dd, log) {
            return Ok(Xcode {
                developer_dir: dd,
                source: "xcode-select",
            });
        }
        tried.push(format!("{} (xcode-select)", dd.display()));
    }
    Err(not_found(tried))
}

fn not_found(tried: Vec<String>) -> CliError {
    let mut choices = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/Applications") {
        let mut apps: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name().is_some_and(|n| {
                    n.to_string_lossy().starts_with("Xcode")
                        && n.to_string_lossy().ends_with(".app")
                })
            })
            .collect();
        apps.sort();
        for a in apps {
            choices.push(Choice {
                id: a.display().to_string(),
                label: a.file_name().unwrap().to_string_lossy().into_owned(),
            });
        }
    }
    let e = CliError::new(
        "E_XCODE_NOT_FOUND",
        "no usable Xcode (it must not be in /nix/store or the Command Line Tools, and must have the iOS Simulator SDK)",
    );
    let e = match choices.first() {
        Some(c) => e.hint(format!("rmp doctor --xcode {}", c.id)),
        None => e.fix("install Xcode from the App Store or with Xcodes.app"),
    };
    e.choices(choices).detail("tried", tried)
}

impl Xcode {
    pub fn env(&self) -> EnvMap {
        minimal_env(Some(&self.developer_dir))
    }

    /// (`26.2`, `17C52`).
    pub fn version(&self, log: &Log) -> Result<(String, String)> {
        let out = run(
            &Cmd::new("/usr/bin/xcrun", Env::Exact(self.env())).args(["xcodebuild", "-version"]),
            true,
            log,
        )?;
        let s = out.stdout_str();
        let ver = s
            .lines()
            .find_map(|l| l.strip_prefix("Xcode "))
            .unwrap_or("")
            .trim()
            .to_owned();
        let build = s
            .lines()
            .find_map(|l| l.strip_prefix("Build version "))
            .unwrap_or("")
            .trim()
            .to_owned();
        if ver.is_empty() {
            return Err(
                CliError::new("E_XCODE_NOT_FOUND", "xcodebuild -version printed nothing")
                    .log(log.path.display().to_string()),
            );
        }
        Ok((ver, build))
    }

    pub fn sdk_path(&self, sdk: &str, log: &Log) -> Result<PathBuf> {
        let out = run(
            &Cmd::new("/usr/bin/xcrun", Env::Exact(self.env())).args([
                "--sdk",
                sdk,
                "--show-sdk-path",
            ]),
            true,
            log,
        )?;
        let p = PathBuf::from(out.stdout_str().trim());
        if !out.ok() || !p.is_dir() {
            return Err(CliError::new("E_XCODE_SDK_MISSING", format!("Xcode at {} has no {sdk} SDK", self.developer_dir.display()))
                .hint("xcodebuild -downloadPlatform iOS   # or install the platform in Xcode > Settings > Components")
                .excerpt(out.stderr_tail));
        }
        Ok(p)
    }

    pub fn is_tested(ver: &str, build: &str) -> bool {
        TESTED.iter().any(|(v, b)| *v == ver && *b == build)
    }
}
