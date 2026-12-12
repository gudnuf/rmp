//! `rmp doctor [--platform ios|macos]` (M1-SPEC 8.4). Never builds, never changes anything; runs every check.

use crate::error::{CliError, Result};
use crate::proc::{Cmd, Env, run};
use crate::project::Ctx;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Report {
    checks: Vec<Value>,
}

impl Report {
    fn add(&mut self, id: &str, status: &str, detail: impl Into<String>, fix: Option<String>) {
        self.checks
            .push(json!({"id": id, "status": status, "detail": detail.into(), "fix": fix}));
    }
    fn ok(&mut self, id: &str, detail: impl Into<String>) {
        self.add(id, "ok", detail, None);
    }
    fn warn(&mut self, id: &str, detail: impl Into<String>, fix: Option<String>) {
        self.add(id, "warn", detail, fix);
    }
    fn fail(&mut self, id: &str, detail: impl Into<String>, fix: Option<String>) {
        self.add(id, "fail", detail, fix);
    }
}

fn ver(s: &str) -> Vec<u32> {
    s.split(|c: char| !c.is_ascii_digit())
        .filter(|x| !x.is_empty())
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

pub fn command(ctx: &Ctx, platform: Option<&str>) -> Result<Value> {
    let mut r = Report::default();
    let project = ctx.project().ok();
    let mut p = project;
    let want = |plat: &str| match (platform, &p) {
        (Some(x), _) => x == plat,
        (None, Some(p)) => p.cfg.has_platform(plat),
        (None, None) => true,
    };
    let want_ios = want("ios");
    let want_macos = want("macos");

    // Host.
    if cfg!(target_os = "macos") {
        r.ok("host.macos", "macOS");
    } else {
        r.fail("host.macos", "Apple builds need macOS", None);
    }
    if cfg!(target_arch = "aarch64") {
        r.ok("host.arch", "arm64");
    } else {
        r.fail(
            "host.arch",
            format!("{} is not supported in M1", std::env::consts::ARCH),
            None,
        );
    }

    // Nix and the devshell.
    let nix = crate::devenv::find_nix();
    match &nix {
        Some(n) => r.ok("nix.present", n.display().to_string()),
        None => r.fail(
            "nix.present",
            "nix not found",
            Some("install Nix: https://nixos.org/download".into()),
        ),
    }
    let mut devenv_source = "none";
    let log = match &p {
        Some(p) => p.log.clone(),
        None => ctx.log_for(None),
    };
    let tools = match p.as_mut() {
        Some(p) => match p.load_dev() {
            Ok(d) => {
                devenv_source = d.source;
                let pinned = d
                    .rmp
                    .as_ref()
                    .map(|x| x.display().to_string())
                    .unwrap_or_else(|| "no rmp in the devshell".into());
                r.ok("nix.devenv", format!("{}; pins {pinned}", d.source));
                Some(d.tools.clone())
            }
            Err(e) => {
                r.fail("nix.devenv", e.message.clone(), e.hint.clone());
                None
            }
        },
        None => {
            r.ok(
                "nix.devenv",
                "not in a project; tools from the inherited PATH",
            );
            let path = std::env::var("PATH").unwrap_or_default();
            Some(crate::env::Tools {
                cargo: crate::proc::which_in(&path, "cargo"),
                rustc: crate::proc::which_in(&path, "rustc"),
                xcodegen: crate::proc::which_in(&path, "xcodegen"),
                search_path: path,
                ..Default::default()
            })
        }
    };
    let tools = tools.unwrap_or_default();
    match &tools.cargo {
        Some(c) => r.ok("cargo.present", c.display().to_string()),
        None => r.fail(
            "cargo.present",
            "cargo not found in the devshell",
            Some("rmp.lib.mkAppShell in flake.nix provides it".into()),
        ),
    }

    // Xcode.
    let xcode = if cfg!(target_os = "macos") {
        let flag = ctx.xcode_flag.as_deref();
        let res = match p.as_mut() {
            Some(p) => p.load_xcode(flag).cloned(),
            None => crate::xcode::resolve(
                flag,
                None,
                crate::org::load().ok().and_then(|o| o.xcode).as_deref(),
                &log,
            ),
        };
        match res {
            Ok(x) => {
                r.ok(
                    "xcode.developer_dir",
                    format!("{} ({})", x.developer_dir.display(), x.source),
                );
                Some(x)
            }
            Err(e) => {
                r.fail("xcode.developer_dir", e.message.clone(), e.hint.clone());
                None
            }
        }
    } else {
        None
    };
    // The child environment (needs tools and Xcode).
    let env = match &p {
        Some(p) => p.base_env(),
        None => {
            let parent = crate::env::parent_env();
            let dd = xcode.as_ref().map(|x| x.developer_dir.clone());
            crate::env::base(&crate::env::EnvInputs {
                parent: &parent,
                tools: &tools,
                pass: &[],
                developer_dir: dd.as_deref(),
                macos: cfg!(target_os = "macos"),
            })
        }
    };

    // Rust.
    match &tools.rustc {
        Some(rustc) => {
            let out = run(
                &Cmd::new(rustc, Env::Exact(env.clone())).arg("--version"),
                true,
                &log,
            )
            .ok();
            let v = out.as_ref().map(|o| o.stdout_str()).unwrap_or_default();
            let found = v.split_whitespace().nth(1).unwrap_or("").to_owned();
            if ver(&found) >= vec![1, 100] {
                r.ok("rust.version", v.trim());
            } else {
                r.fail(
                    "rust.version",
                    format!("rustc {found} is older than 1.100"),
                    Some("nix flake update rmp".into()),
                );
            }
            let sysroot = run(
                &Cmd::new(rustc, Env::Exact(env.clone())).args(["--print", "sysroot"]),
                true,
                &log,
            )
            .map(|o| PathBuf::from(o.stdout_str().trim()))
            .unwrap_or_default();
            for (triple, plat) in [
                ("aarch64-apple-ios-sim", "ios"),
                ("aarch64-apple-ios", "ios"),
                ("aarch64-apple-darwin", "macos"),
            ] {
                if (plat == "ios" && !want_ios) || (plat == "macos" && !want_macos) {
                    continue;
                }
                let id = format!("rust.target.{triple}");
                if sysroot.join("lib/rustlib").join(triple).is_dir() {
                    r.ok(&id, "installed");
                } else {
                    r.fail(
                        &id,
                        format!("no {triple} standard library in {}", sysroot.display()),
                        Some("use rmp.lib.mkAppShell in flake.nix".into()),
                    );
                }
            }
        }
        None => r.fail("rust.version", "rustc not found", None),
    }

    if let Some(x) = &xcode {
        match x.version(&log) {
            Ok((v, b)) => {
                if ver(&v) < vec![26] {
                    r.fail(
                        "xcode.version",
                        format!("Xcode {v} ({b}) is older than 26.0"),
                        Some("install Xcode 26 or newer".into()),
                    );
                } else if crate::xcode::Xcode::is_tested(&v, &b) {
                    r.ok("xcode.version", format!("{v} ({b})"));
                } else {
                    crate::output::warn(
                        "W_XCODE_UNTESTED",
                        format!("Xcode {v} ({b}) is not in rmp's tested list"),
                    );
                    r.warn(
                        "xcode.version",
                        format!("{v} ({b}) is not in the tested list"),
                        None,
                    );
                }
            }
            Err(e) => r.fail("xcode.version", e.message, None),
        }
        let fl = run(
            &Cmd::new("/usr/bin/xcrun", Env::Exact(x.env()))
                .args(["xcodebuild", "-checkFirstLaunchStatus"]),
            true,
            &log,
        );
        match fl {
            Ok(o) if o.ok() => r.ok("xcode.first_launch", "done"),
            _ => r.fail(
                "xcode.first_launch",
                "Xcode's first-launch setup has not run",
                Some("sudo xcodebuild -runFirstLaunch".into()),
            ),
        }
        for (sdk, need) in [
            ("iphonesimulator", want_ios),
            ("iphoneos", want_ios),
            ("macosx", want_macos),
        ] {
            if !need {
                continue;
            }
            let id = format!("xcode.sdk.{sdk}");
            match x.sdk_path(sdk, &log) {
                Ok(path) => r.ok(&id, path.display().to_string()),
                Err(e) => r.fail(&id, e.message, e.hint),
            }
        }
        let lc = x
            .developer_dir
            .join("Toolchains/XcodeDefault.xctoolchain/usr/lib/libclang.dylib");
        if lc.is_file() {
            r.ok("xcode.libclang", lc.display().to_string());
        } else {
            r.fail(
                "xcode.libclang",
                format!("{} is missing", lc.display()),
                None,
            );
        }
    }
    match &tools.xcodegen {
        Some(x) => r.ok("xcodegen.present", x.display().to_string()),
        None => r.fail(
            "xcodegen.present",
            "xcodegen not found in the devshell",
            Some("rmp.lib.mkAppShell in flake.nix provides it".into()),
        ),
    }

    // Simulators.
    if let (Some(x), true) = (&xcode, want_ios) {
        let min = p
            .as_ref()
            .map(|p| p.cfg.apple.ios_deployment_target.clone())
            .unwrap_or_else(|| "17.0".into());
        match crate::sim::runtimes(x, &log) {
            Ok(rts) => {
                match rts.iter().find(|rt| rt.version >= ver(&min)) {
                    Some(rt) => {
                        r.ok("sim.runtime", rt.name.clone());
                        let dt = p
                            .as_ref()
                            .map(|p| p.cfg.sim.device_type.clone())
                            .unwrap_or_else(|| "iPhone 17".into());
                        if rt.device_types.iter().any(|(_, n)| *n == dt) {
                            r.ok("sim.device_type", dt);
                        } else {
                            r.warn("sim.device_type", format!("{dt:?} is not available for {}; rmp will use the newest iPhone", rt.name), Some("set [sim] device_type in rmp.toml".into()));
                        }
                    }
                    None => r.fail(
                        "sim.runtime",
                        format!("no iOS simulator runtime at or above {min}"),
                        Some("xcodebuild -downloadPlatform iOS".into()),
                    ),
                }
            }
            Err(e) => r.fail("sim.runtime", e.message, None),
        }
        if let Some(p) = &p {
            let name = p.names.simulator(&p.root);
            let d = crate::sim::devices(x, &name, &log)
                .ok()
                .and_then(|all| crate::sim::project_existing(p, &all));
            r.ok(
                "sim.project_device",
                match d {
                    Some(d) => format!("{} {} ({})", d.name, d.udid, d.state),
                    None => format!("{name} will be created by rmp run ios"),
                },
            );
        }
    }

    // Project.
    if let Some(p) = &p {
        r.ok(
            "project.config",
            format!("{} ({})", p.cfg.app.name, p.cfg.app.bundle_id),
        );
        match super::generate::run(&p.root, &p.cfg, &p.names, true, false) {
            Ok(g) if g.drift.is_empty() => r.ok("project.gen", "no drift"),
            Ok(g) => r.fail(
                "project.gen",
                format!(
                    "{} file(s) drifted, first {}",
                    g.drift.len(),
                    g.drift[0].path
                ),
                Some("rmp gen".into()),
            ),
            Err(e) => r.fail("project.gen", e.message, Some("rmp gen".into())),
        }
        let rules = super::check::rules(p);
        let rule = |id: &str| {
            rules
                .iter()
                .find(|f| f["name"] == format!("rules.{id}"))
                .and_then(|f| f["message"].as_str().map(str::to_owned))
        };
        match rule("runtime_pin") {
            None => r.ok(
                "project.runtime_version",
                format!("matches rmp {}", crate::output::VERSION),
            ),
            Some(m) => r.fail(
                "project.runtime_version",
                m,
                Some("edit [workspace.dependencies] rmp-runtime in Cargo.toml".into()),
            ),
        }
        match rule("panic_abort") {
            None => r.ok("project.profiles", "no panic = \"abort\""),
            Some(m) => r.fail("project.profiles", m, None),
        }
        match rule("cargo_config") {
            Some(m) => r.fail("cargo.config_overrides", m, None),
            None => {
                let ch = std::env::var("CARGO_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| crate::proc::home().join(".cargo"));
                let home_cfg = [ch.join("config.toml"), ch.join("config")]
                    .into_iter()
                    .find(|f| overrides(f));
                match home_cfg {
                    Some(f) => r.warn(
                        "cargo.config_overrides",
                        format!("{} sets a linker, rustflags or a target", f.display()),
                        None,
                    ),
                    None => r.ok("cargo.config_overrides", "none"),
                }
            }
        }
        if p.cfg.apple.entitlements.is_empty() {
            r.ok("apple.entitlements", "none");
        } else {
            crate::output::warn(
                "W_ENTITLEMENTS_UNSIGNED",
                "entitlements are set but M1 builds are unsigned, so they have no effect",
            );
            r.warn(
                "apple.entitlements",
                "entitlements are set; M1 builds unsigned, so they do not apply",
                None,
            );
        }
    }
    let pass = p
        .as_ref()
        .map(|p| p.cfg.env.pass.clone())
        .unwrap_or_default();
    let scrubbed = crate::env::scrubbed(&crate::env::parent_env(), &pass);
    r.ok(
        "env.scrub",
        if scrubbed.is_empty() {
            "nothing to remove".into()
        } else {
            format!("removed from child environments: {}", scrubbed.join(" "))
        },
    );

    let count = |s: &str| r.checks.iter().filter(|c| c["status"] == s).count();
    let summary = json!({"ok": count("ok"), "warn": count("warn"), "fail": count("fail")});
    let result = json!({
        "checks": r.checks,
        "summary": summary,
        "env": {
            "devenv": devenv_source,
            "nix": nix.map(|n| n.display().to_string()),
            "org_config": crate::org::org_path().display().to_string(),
            "scrubbed": scrubbed,
        },
    });
    let fails: Vec<String> = r
        .checks
        .iter()
        .filter(|c| c["status"] == "fail")
        .filter_map(|c| c["id"].as_str().map(str::to_owned))
        .collect();
    if !fails.is_empty() {
        let first_fix = r
            .checks
            .iter()
            .find(|c| c["status"] == "fail")
            .and_then(|c| c["fix"].as_str().map(str::to_owned));
        let mut e = CliError::new(
            "E_DOCTOR_FAILED",
            format!("{} check(s) failed: {}", fails.len(), fails.join(", ")),
        )
        .result(result);
        if let Some(f) = first_fix {
            e = e.hint(f);
        }
        return Err(e);
    }
    Ok(result)
}

fn overrides(f: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(f) else {
        return false;
    };
    let t: toml::Table = toml::from_str(&text).unwrap_or_default();
    let b = t.get("build");
    b.and_then(|b| b.get("target")).is_some()
        || b.and_then(|b| b.get("rustflags")).is_some()
        || t.get("target")
            .and_then(|v| v.as_table())
            .into_iter()
            .flatten()
            .any(|(_, v)| v.get("linker").is_some() || v.get("rustflags").is_some())
}
