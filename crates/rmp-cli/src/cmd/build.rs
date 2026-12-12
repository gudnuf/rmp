//! `rmp build <ios-sim|ios-device|macos>` (M1-SPEC 8.8). Also the build half of `run` and `check --full`.

use crate::cargo::{self, Diagnostic};
use crate::error::{CliError, Result};
use crate::output::{step, warn};
use crate::proc::{Cmd, Env, EnvMap, run, write_if_changed};
use crate::project::{Ctx, Project};
use crate::state::{ProjectState, Slice};
use crate::template::Link;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    IosSim,
    IosDevice,
    Macos,
}

impl Target {
    pub fn parse(s: &str) -> Option<Target> {
        match s {
            "ios-sim" => Some(Target::IosSim),
            "ios-device" => Some(Target::IosDevice),
            "macos" => Some(Target::Macos),
            _ => None,
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            Target::IosSim => "ios-sim",
            Target::IosDevice => "ios-device",
            Target::Macos => "macos",
        }
    }
    pub fn triple(self) -> &'static str {
        match self {
            Target::IosSim => "aarch64-apple-ios-sim",
            Target::IosDevice => "aarch64-apple-ios",
            Target::Macos => "aarch64-apple-darwin",
        }
    }
    pub fn sdk(self) -> &'static str {
        match self {
            Target::IosSim => "iphonesimulator",
            Target::IosDevice => "iphoneos",
            Target::Macos => "macosx",
        }
    }
    pub fn platform(self) -> &'static str {
        match self {
            Target::Macos => "macos",
            _ => "ios",
        }
    }
    const ALL: [Target; 3] = [Target::IosSim, Target::IosDevice, Target::Macos];
}

pub struct Options {
    pub target: Target,
    pub release: bool,
    pub core_only: bool,
    /// xcodebuild destination override (a simulator chosen by `run`).
    pub destination: Option<String>,
    pub locked: bool,
}

pub struct Built {
    pub app: Option<PathBuf>,
    pub result: Value,
}

struct Steps(Vec<Value>);

impl Steps {
    fn push(&mut self, name: &str, status: &str, t: Instant) {
        self.0
            .push(json!({"name": name, "status": status, "ms": t.elapsed().as_millis() as u64}));
        step("build", name, status, Some(t));
    }
}

fn profile(release: bool) -> &'static str {
    if release { "release" } else { "debug" }
}

fn hash_file(p: &Path) -> String {
    std::fs::read(p)
        .map(|b| blake3::hash(&b).to_hex().to_string())
        .unwrap_or_default()
}

fn hash_dir(dir: &Path) -> String {
    let mut h = blake3::Hasher::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for e in entries {
        h.update(e.file_name().unwrap_or_default().as_encoded_bytes());
        h.update(&std::fs::read(&e).unwrap_or_default());
    }
    h.finalize().to_hex().to_string()
}

fn rust_target_present(p: &Project, env: &EnvMap, triple: &str) -> Result<()> {
    let tools = p.tools();
    let rustc = crate::devenv::need(&tools.rustc, "rustc", &tools.search_path)?;
    let out = run(
        &Cmd::new(rustc, Env::Exact(env.clone())).args(["--print", "sysroot"]),
        true,
        &p.log,
    )?;
    let sysroot = PathBuf::from(out.stdout_str().trim());
    if !sysroot.join("lib/rustlib").join(triple).is_dir() {
        return Err(CliError::new("E_RUST_TARGET_MISSING", format!("the Rust toolchain at {} has no {triple} standard library", sysroot.display()))
            .hint("use rmp's devshell (rmp.lib.mkAppShell) in flake.nix, which includes the Apple targets"));
    }
    Ok(())
}

/// Parse `native-static-libs:` flags into frameworks and libraries, minus what every Apple binary links.
pub fn parse_native(s: &str) -> Link {
    let mut fw = BTreeSet::new();
    let mut libs = BTreeSet::new();
    let mut it = s.split_whitespace();
    while let Some(tok) = it.next() {
        if tok == "-framework" {
            if let Some(f) = it.next() {
                fw.insert(f.to_owned());
            }
        } else if let Some(l) = tok.strip_prefix("-l")
            && !["System", "c", "m"].contains(&l)
        {
            libs.insert(l.to_owned());
        }
    }
    Link {
        frameworks: fw.into_iter().collect(),
        libraries: libs.into_iter().collect(),
    }
}

/// Swift/clang diagnostics from an xcodebuild log: `<path>:<line>:<col>: error: <msg>` plus following notes.
pub fn swift_diagnostics(log: &str, root: &Path, is_gen: &dyn Fn(&str) -> bool) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = Vec::new();
    let mut last: Option<usize> = None;
    for line in log.lines() {
        let parsed = ["error", "warning", "note"].iter().find_map(|sev| {
            let pat = format!(": {sev}: ");
            let i = line.find(&pat)?;
            let (loc, msg) = (&line[..i], &line[i + pat.len()..]);
            let mut parts = loc.rsplitn(3, ':');
            let col = parts.next()?.parse::<u64>().ok()?;
            let ln = parts.next()?.parse::<u64>().ok()?;
            let file = parts.next()?;
            Some((*sev, file.to_owned(), ln, col, msg.to_owned()))
        });
        match parsed {
            Some(("note", file, ln, _, msg)) => {
                if let Some(i) = last {
                    out[i].notes.push(format!(
                        "note: {msg} ({}:{ln})",
                        Path::new(&file)
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    ));
                }
            }
            Some((sev, file, ln, col, msg)) if sev == "error" => {
                let rel = Path::new(&file)
                    .strip_prefix(root)
                    .map(|p| p.display().to_string())
                    .unwrap_or(file.clone());
                let d = Diagnostic {
                    generated: is_gen(&rel),
                    file: rel,
                    line: ln,
                    column: col,
                    severity: sev.into(),
                    message: msg,
                    notes: vec![],
                };
                if let Some(i) = out
                    .iter()
                    .position(|x| x.file == d.file && x.line == d.line && x.message == d.message)
                {
                    last = Some(i);
                } else {
                    out.push(d);
                    last = Some(out.len() - 1);
                }
            }
            Some(_) => last = None,
            None => {}
        }
    }
    out.truncate(50);
    out
}

pub fn app_path(p: &Project, target: Target, release: bool) -> PathBuf {
    let cfg = if release { "Release" } else { "Debug" };
    let dir = match target {
        Target::Macos => cfg.to_owned(),
        Target::IosSim => format!("{cfg}-iphonesimulator"),
        Target::IosDevice => format!("{cfg}-iphoneos"),
    };
    p.root
        .join(".rmp/dd")
        .join(target.platform())
        .join("Build/Products")
        .join(dir)
        .join(format!("{}.app", p.names.pascal))
}

pub fn build(p: &mut Project, ctx: &Ctx, o: &Options) -> Result<Built> {
    let target = o.target;
    let platform = target.platform();
    if !p.cfg.has_platform(platform) {
        return Err(CliError::new(
            "E_PLATFORM_UNSUPPORTED",
            format!("{platform} is not in rmp.toml [apple] platforms"),
        ));
    }
    if target == Target::IosDevice && !o.core_only {
        return Err(CliError::new("E_NOT_IMPLEMENTED", "building the iOS device app needs signing, planned for M2; M1 builds the device core only")
            .hint("rmp build ios-device --core-only")
            .detail("milestone", "M2"));
    }
    p.load_dev()?;
    p.load_xcode(ctx.xcode_flag.as_deref())?;
    let xcode = p.xcode.clone().expect("xcode");
    if let Ok((v, b)) = xcode.version(&p.log)
        && !crate::xcode::Xcode::is_tested(&v, &b)
    {
        warn(
            "W_XCODE_UNTESTED",
            format!("Xcode {v} ({b}) is not in rmp's tested list"),
        );
    }
    let base = p.base_env();
    let prof = profile(o.release);
    let mut st = ProjectState::load(&p.root);
    let mut steps = Steps(Vec::new());

    // 1. gen
    let t = Instant::now();
    let g = super::generate::run(&p.root, &p.cfg, &p.names, false, false)?;
    steps.push(
        "gen",
        if g.written.is_empty() && g.removed.is_empty() {
            "unchanged"
        } else {
            "ok"
        },
        t,
    );

    // 2. cargo
    let t = Instant::now();
    rust_target_present(p, &base, target.triple())?;
    let sdk = xcode.sdk_path(target.sdk(), &p.log)?;
    let mut env = base.clone();
    let dep = match target {
        Target::Macos => (
            "MACOSX_DEPLOYMENT_TARGET",
            p.cfg.apple.macos_deployment_target.clone(),
        ),
        _ => (
            "IPHONEOS_DEPLOYMENT_TARGET",
            p.cfg.apple.ios_deployment_target.clone(),
        ),
    };
    env.extend(crate::env::target_vars(
        target.triple(),
        (dep.0, &dep.1),
        &sdk,
    ));
    let features = p.cfg.target_features(target.id());
    let lib = cargo::build_lib(
        p,
        env,
        Some(target.triple()),
        o.release,
        &features,
        o.locked,
    )?;
    steps.push("cargo", if lib.fresh { "cached" } else { "ok" }, t);

    // 3. link
    let t = Instant::now();
    let old_link = crate::template::RmpLock::load(&p.root)
        .map(|l| l.link)
        .unwrap_or_default();
    let mut link = old_link.clone();
    if let Some(n) = &lib.native_static_libs {
        let found = parse_native(n);
        let mut fw: BTreeSet<String> = link.frameworks.iter().cloned().collect();
        let mut libs: BTreeSet<String> = link.libraries.iter().cloned().collect();
        let added: Vec<String> = found
            .frameworks
            .iter()
            .filter(|f| fw.insert((*f).clone()))
            .map(|f| format!("framework {f}"))
            .chain(
                found
                    .libraries
                    .iter()
                    .filter(|l| libs.insert((*l).clone()))
                    .map(|l| format!("library {l}")),
            )
            .collect();
        link = Link {
            frameworks: fw.into_iter().collect(),
            libraries: libs.into_iter().collect(),
        };
        if !added.is_empty() {
            super::generate::set_link(&p.root, &p.cfg, &p.names, link.clone())?;
            warn(
                "W_LINK_CHANGED",
                format!(
                    "rmp.lock [link] gained {} (commit rmp.lock)",
                    added.join(", ")
                ),
            );
        }
    }
    steps.push("link", if link != old_link { "ok" } else { "unchanged" }, t);

    // 4. bindings (from this library) and 5. xcframework
    let t = Instant::now();
    let slice_dir = p
        .root
        .join(".rmp/build/slices")
        .join(target.id())
        .join(prof);
    let headers = slice_dir.join("headers");
    let lib_hash = hash_file(&lib.lib);
    let prev = st.slices.get(&format!("{}/{prof}", target.id())).cloned();
    let committed = std::fs::read(p.root.join(p.names.bindings_swift())).ok();
    let committed_contract = committed
        .as_deref()
        .map(super::bindings::contract_of)
        .unwrap_or_default();
    let reuse = prev.as_ref().is_some_and(|s| {
        s.lib_blake3 == lib_hash
            && s.contract == committed_contract
            && headers.join("rmp_contract.h").is_file()
    });
    let contract = if reuse {
        steps.push("bindings", "unchanged", t);
        committed_contract
    } else {
        let bg = super::bindings::generate(p, &base, &lib.lib)?;
        let changed = super::bindings::write_swift(p, &bg)?;
        super::bindings::stage_headers(p, &bg, &headers)?;
        steps.push("bindings", if changed { "ok" } else { "unchanged" }, t);
        bg.contract
    };

    let t = Instant::now();
    std::fs::create_dir_all(&slice_dir).map_err(|e| CliError::io(slice_dir.display(), e))?;
    let slice_lib = slice_dir.join(p.names.staticlib_file());
    let mut slice_changed = false;
    if hash_file(&slice_lib) != lib_hash {
        std::fs::copy(&lib.lib, &slice_lib).map_err(|e| CliError::io(slice_lib.display(), e))?;
        slice_changed = true;
    }
    let headers_hash = hash_dir(&headers);
    let key = format!("{}/{prof}", target.id());
    let slice = Slice {
        target: target.id().into(),
        profile: prof.into(),
        lib_blake3: lib_hash,
        headers_blake3: headers_hash,
        contract: contract.clone(),
    };
    slice_changed |= prev.as_ref() != Some(&slice);
    st.slices.insert(key, slice);
    let last_before = st.last_target.insert(target.id().into(), prof.into());
    slice_changed |= last_before.as_deref() != Some(prof);
    let xcf = p.root.join(p.names.xcframework());
    if slice_changed || !xcf.is_dir() {
        assemble_xcframework(p, &xcode, &st, &xcf)?;
        steps.push("xcframework", "ok", t);
    } else {
        steps.push("xcframework", "unchanged", t);
    }
    st.save(&p.root);

    let mut result = json!({
        "target": target.id(),
        "profile": prof,
        "artifacts": {"staticlib": p.rel(&lib.lib), "xcframework": p.names.xcframework(), "app": Value::Null},
        "link": link,
    });
    if o.core_only {
        result["steps"] = json!(steps.0);
        return Ok(Built { app: None, result });
    }

    // 6. xcodegen
    let t = Instant::now();
    let apple = p.root.join("apple");
    let mut h = blake3::Hasher::new();
    h.update(&std::fs::read(apple.join("project.yml")).unwrap_or_default());
    let mut files = Vec::new();
    collect_files(&apple.join("App"), &mut files);
    files.sort();
    for f in &files {
        h.update(f.as_bytes());
        h.update(b"\n");
    }
    let xg_key = h.finalize().to_hex().to_string();
    let proj = apple.join(format!("{}.xcodeproj", p.names.pascal));
    if st.steps.get("xcodegen") == Some(&xg_key) && proj.is_dir() {
        steps.push("xcodegen", "cached", t);
    } else {
        let tools = p.tools().clone();
        let xg = crate::devenv::need(&tools.xcodegen, "xcodegen", &tools.search_path)?;
        let out = run(
            &Cmd::new(xg, Env::Exact(base.clone()))
                .args(["generate", "--spec", "project.yml", "--quiet"])
                .cwd(&apple),
            false,
            &p.log,
        )?;
        if !out.ok() {
            return Err(
                CliError::new("E_XCODEGEN_FAILED", "xcodegen generate failed")
                    .excerpt(out.stderr_tail)
                    .log(p.log_shown())
                    .hint("rmp gen"),
            );
        }
        // Re-hash: xcodegen writes Info.plist/entitlements under apple/App.
        let mut files = Vec::new();
        collect_files(&apple.join("App"), &mut files);
        files.sort();
        let mut h = blake3::Hasher::new();
        h.update(&std::fs::read(apple.join("project.yml")).unwrap_or_default());
        for f in &files {
            h.update(f.as_bytes());
            h.update(b"\n");
        }
        st.steps
            .insert("xcodegen".into(), h.finalize().to_hex().to_string());
        st.save(&p.root);
        steps.push("xcodegen", "ok", t);
    }

    // 7. xcodebuild
    let t = Instant::now();
    let config = if o.release { "Release" } else { "Debug" };
    let dest = o.destination.clone().unwrap_or_else(|| match target {
        Target::Macos => "platform=macOS,arch=arm64".into(),
        _ => "generic/platform=iOS Simulator".into(),
    });
    let dd = p.root.join(".rmp/dd").join(platform);
    let out = run(
        &Cmd::new("/usr/bin/xcrun", Env::Exact(base.clone()))
            .arg("xcodebuild")
            .arg("-project")
            .arg(proj.as_os_str())
            .args([
                "-scheme",
                &p.names.pascal,
                "-configuration",
                config,
                "-destination",
                &dest,
                "-derivedDataPath",
            ])
            .arg(dd.as_os_str())
            .args([
                "ARCHS=arm64",
                "ONLY_ACTIVE_ARCH=YES",
                "COMPILER_INDEX_STORE_ENABLE=NO",
                "build",
            ])
            .cwd(&apple)
            .timeout(Duration::from_secs(1800)),
        true,
        &p.log,
    )?;
    p.log.write(&out.stdout);
    if !out.ok() {
        let text = out.stdout_str();
        let is_gen = |f: &str| cargo::is_generated(p, f);
        let diags = swift_diagnostics(&text, &p.root, &is_gen);
        let link_fail = text.contains("Undefined symbols")
            || text.contains("framework not found")
            || text.contains("library not found");
        let excerpt: Vec<String> = text
            .lines()
            .filter(|l| l.contains("error:") || l.contains("Undefined symbols"))
            .take(40)
            .map(str::to_owned)
            .collect();
        let msg = match (diags.first(), excerpt.iter().find(|l| l.contains("error:"))) {
            (Some(d), _) => format!("xcodebuild failed: {}:{}: {}", d.file, d.line, d.message),
            (None, Some(l)) => format!("xcodebuild failed: {}", l.trim()),
            (None, None) => "xcodebuild failed".to_owned(),
        };
        let mut e = CliError::new("E_XCODEBUILD_FAILED", msg)
            .log(p.log_shown())
            .excerpt(excerpt);
        if link_fail {
            e = e.hint("add it to rmp.toml [apple] frameworks or libraries, then rmp gen");
        } else if diags.iter().any(|d| d.generated) {
            e = e.hint(
                "rmp gen   # the error is in a generated file; regenerate it, do not edit it",
            );
        }
        return Err(e.detail(
            "diagnostics",
            serde_json::to_value(diags).unwrap_or_default(),
        ));
    }
    steps.push("xcodebuild", "ok", t);
    let app = app_path(p, target, o.release);
    result["artifacts"]["app"] = json!(p.rel(&app));
    result["steps"] = json!(steps.0);
    Ok(Built {
        app: Some(app),
        result,
    })
}

fn collect_files(dir: &Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_files(&p, out);
        } else {
            out.push(p.display().to_string());
        }
    }
}

fn assemble_xcframework(
    p: &Project,
    xcode: &crate::xcode::Xcode,
    st: &ProjectState,
    dest: &Path,
) -> Result<()> {
    let mut args: Vec<String> = vec!["xcodebuild".into(), "-create-xcframework".into()];
    for t in Target::ALL {
        let Some(prof) = st.last_target.get(t.id()) else {
            continue;
        };
        let dir = p.root.join(".rmp/build/slices").join(t.id()).join(prof);
        let lib = dir.join(p.names.staticlib_file());
        if lib.is_file() && dir.join("headers").is_dir() {
            args.extend([
                "-library".into(),
                lib.display().to_string(),
                "-headers".into(),
                dir.join("headers").display().to_string(),
            ]);
        }
    }
    let tmp = p.root.join(".rmp/build/xcf-tmp");
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp).map_err(|e| CliError::io(tmp.display(), e))?;
    }
    let out_path = tmp.join(dest.file_name().unwrap());
    args.extend(["-output".into(), out_path.display().to_string()]);
    let out = run(
        &Cmd::new("/usr/bin/xcrun", Env::Exact(xcode.env())).args(&args),
        false,
        &p.log,
    )?;
    if !out.ok() {
        return Err(CliError::new(
            "E_XCFRAMEWORK_FAILED",
            "xcodebuild -create-xcframework failed",
        )
        .excerpt(out.stderr_tail)
        .log(p.log_shown()));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| CliError::io(parent.display(), e))?;
    }
    if dest.exists() {
        let old = tmp.join("old");
        std::fs::rename(dest, &old).map_err(|e| CliError::io(dest.display(), e))?;
    }
    std::fs::rename(&out_path, dest).map_err(|e| CliError::io(dest.display(), e))?;
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = write_if_changed;
    Ok(())
}

pub fn command(
    p: &mut Project,
    ctx: &Ctx,
    target: &str,
    release: bool,
    core_only: bool,
) -> Result<Value> {
    let target = Target::parse(target)
        .ok_or_else(|| CliError::new("E_USAGE", format!("unknown target {target}")))?;
    let b = build(
        p,
        ctx,
        &Options {
            target,
            release,
            core_only,
            destination: None,
            locked: false,
        },
    )?;
    Ok(b.result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_libs() {
        let l = parse_native(
            "-framework Security -framework CoreFoundation -lc++ -liconv -lSystem -lc -lm",
        );
        assert_eq!(l.frameworks, ["CoreFoundation", "Security"]);
        assert_eq!(l.libraries, ["c++", "iconv"]);
    }

    #[test]
    fn swift_errors_with_notes() {
        let log = "/p/apple/App/Sources/RootView.swift:40:31: error: value of type 'StateStore' has no dynamic member 'items'\n/p/apple/App/Sources/RootView.swift:40:31: note: did you mean 'entries'? \n/p/apple/App/Sources/RootView.swift:40:31: error: value of type 'StateStore' has no dynamic member 'items'\n";
        let d = swift_diagnostics(log, Path::new("/p"), &|_| false);
        assert_eq!(d.len(), 1);
        assert_eq!(
            (d[0].file.as_str(), d[0].line, d[0].column),
            ("apple/App/Sources/RootView.swift", 40, 31)
        );
        assert_eq!(d[0].notes.len(), 1);
        assert!(!d[0].generated);
    }
}
