//! `rmp new <name>` (M1-SPEC 8.3): render, git init, bootstrap (devshell, Cargo.lock, bindings), one commit.

use crate::config::{CONFIG_FILE, Names, RmpToml, valid_bundle_id, valid_name};
use crate::error::{CliError, Result};
use crate::output::{step, warn};
use crate::proc::{Cmd, Env, EnvMap, Log, run, which_in, write_if_changed};
use crate::project::{Ctx, Project};
use crate::template::{self, Class, Link, Source};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub struct NewArgs {
    pub name: String,
    pub bundle_id: Option<String>,
    pub display_name: Option<String>,
    pub dir: Option<PathBuf>,
    pub platforms: Vec<String>,
    pub no_git: bool,
    pub no_bootstrap: bool,
    pub rmp_source: Option<PathBuf>,
    pub rmp_rev: Option<String>,
}

fn git_env() -> (PathBuf, EnvMap) {
    let inherited = std::env::var("PATH").unwrap_or_default();
    let git = which_in(&inherited, "git").unwrap_or_else(|| PathBuf::from("/usr/bin/git"));
    let mut env = EnvMap::new();
    let mut path = String::from("/usr/bin:/bin:/usr/sbin:/sbin");
    if let Some(d) = git.parent() {
        path = format!("{}:{path}", d.display());
    }
    env.insert("PATH".into(), path);
    for k in [
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "TMPDIR",
        "SSH_AUTH_SOCK",
        "GIT_CONFIG_GLOBAL",
        "XDG_CONFIG_HOME",
    ] {
        if let Ok(v) = std::env::var(k) {
            env.insert(k.into(), v);
        }
    }
    (git, env)
}

fn git(dir: &Path, args: &[&str], log: &Log) -> Result<String> {
    let (bin, env) = git_env();
    let out = run(
        &Cmd::new(bin, Env::Exact(env)).args(args).cwd(dir),
        true,
        log,
    )?;
    if !out.ok() {
        return Err(CliError::new(
            "E_BOOTSTRAP_FAILED",
            format!("git {} failed", args.join(" ")),
        )
        .excerpt(out.stderr_tail)
        .log(log.path.display().to_string())
        .detail("step", "git"));
    }
    Ok(out.stdout_str())
}

pub fn command(ctx: &Ctx, a: NewArgs) -> Result<Value> {
    if !valid_name(&a.name) {
        return Err(CliError::new(
            "E_NAME_INVALID",
            format!("{:?} is not a valid app name: lowercase letters, digits and single hyphens, starting with a letter, at most 32 characters", a.name),
        )
        .hint("rmp new my-app --bundle-id com.example.myapp"));
    }
    let mut platforms = Vec::new();
    for p in a
        .platforms
        .iter()
        .flat_map(|p| p.split(','))
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        if p != "ios" && p != "macos" {
            return Err(CliError::new(
                "E_PLATFORM_UNSUPPORTED",
                format!("platform {p:?} is not supported (M1: ios, macos)"),
            ));
        }
        if !platforms.iter().any(|x| x == p) {
            platforms.push(p.to_owned());
        }
    }
    if platforms.is_empty() {
        platforms = vec!["ios".into(), "macos".into()];
    }
    let org = crate::org::load()?;
    let bundle_id = match (&a.bundle_id, &org.bundle_id_prefix) {
        (Some(b), _) => b.clone(),
        (None, Some(prefix)) => format!("{prefix}.{}", a.name.replace('-', "")),
        (None, None) => {
            return Err(CliError::new(
                "E_USAGE",
                "--bundle-id is required (no org.bundle_id_prefix in the org profile)",
            )
            .hint(format!(
                "rmp new {} --bundle-id com.example.{}",
                a.name,
                a.name.replace('-', "")
            )));
        }
    };
    if !valid_bundle_id(&bundle_id) {
        return Err(CliError::new(
            "E_USAGE",
            format!("{bundle_id:?} is not a reverse-DNS bundle id"),
        ));
    }
    if a.rmp_source.is_some() && a.rmp_rev.is_some() {
        return Err(CliError::new(
            "E_USAGE",
            "--rmp-source and --rmp-rev are mutually exclusive",
        ));
    }
    let source = match (&a.rmp_source, &a.rmp_rev) {
        (Some(p), _) => {
            let abs = std::fs::canonicalize(p).map_err(|e| {
                CliError::new("E_USAGE", format!("--rmp-source {}: {e}", p.display()))
            })?;
            if !abs.join("crates/rmp-runtime/Cargo.toml").is_file() {
                return Err(CliError::new(
                    "E_USAGE",
                    format!("--rmp-source {} is not an rmp checkout", abs.display()),
                ));
            }
            Source::Checkout(abs)
        }
        (None, Some(r)) => Source::Rev(r.clone()),
        (None, None) => Source::Tag(format!("v{}", crate::output::VERSION)),
    };

    let base = ctx.start_dir();
    let dir = match &a.dir {
        Some(d) if d.is_absolute() => d.clone(),
        Some(d) => base.join(d),
        None => base.join(&a.name),
    };
    if dir.exists() {
        return Err(
            CliError::new("E_DIR_EXISTS", format!("{} already exists", dir.display()))
                .hint(format!("rmp new {} --dir <another directory>", a.name))
                .detail("path", dir.display().to_string()),
        );
    }
    if let Some(d) = &a.display_name
        && let Err(why) = crate::config::check_display_name(d)
    {
        return Err(
            CliError::new("E_USAGE", format!("--display-name {why}")).hint(format!(
                "rmp new {} --display-name \"{}\"",
                a.name,
                crate::config::title_case(&a.name)
            )),
        );
    }
    std::fs::create_dir_all(&dir).map_err(|e| CliError::io(dir.display(), e))?;
    let dir = std::fs::canonicalize(&dir).unwrap_or(dir);
    // A failure before the bootstrap leaves nothing behind, so the corrected command can simply be re-run.
    // (A bootstrap failure keeps the project: spec 8.3.)
    let mut cleanup = RemoveOnError(Some(dir.clone()));
    let log = ctx.log_for(Some(&dir));

    // rmp.toml first: everything else renders from the parsed config.
    let names = Names::new(&a.name);
    let display = a
        .display_name
        .clone()
        .unwrap_or_else(|| crate::config::title_case(&a.name));
    let seed = json!({"name": a.name, "display_name": display, "bundle_id": bundle_id, "platforms": platforms});
    let toml_text = minijinja_one("rmp.toml.j2", &seed)?;
    let cfg = RmpToml::parse(&toml_text, &dir.join(CONFIG_FILE))?;

    if !a.no_git {
        git(&dir, &["init", "-q"], &log)?;
    }
    let ctx_vals = template::context(&cfg, &names, &[], &Link::default(), Some(&source));
    let mut written = 0usize;
    for f in template::render(&[Class::S], &ctx_vals)? {
        write_if_changed(&dir.join(&f.path), &f.bytes)?;
        written += 1;
    }
    std::os::unix::fs::symlink("AGENTS.md", dir.join("CLAUDE.md"))
        .map_err(|e| CliError::io("CLAUDE.md", e))?;
    written += 1;
    let g = super::generate::run(&dir, &cfg, &names, false, false)?;
    written += g.written.len();
    if !a.no_git {
        git(&dir, &["add", "-A"], &log)?;
    }

    cleanup.0 = None;
    let mut bootstrap = json!({"devenv": "skipped", "flake_lock": "skipped", "cargo_lock": "skipped", "bindings": "skipped"});
    let mut failure = None;
    if a.no_bootstrap {
        warn(
            "W_BOOTSTRAP_SKIPPED",
            "Cargo.lock, flake.lock and the bindings were not created; run `rmp bindings` in the project",
        );
    } else {
        let mut p = Project {
            root: dir.clone(),
            cfg,
            names,
            org,
            log,
            dev: None,
            xcode: None,
        };
        if let Err(e) = run_bootstrap(&mut p, ctx, &mut bootstrap) {
            failure = Some(e);
        }
    }
    let mut git_ok = !a.no_git;
    if git_ok {
        let log = ctx.log_for(Some(&dir));
        let committed = git(&dir, &["add", "-A"], &log).and_then(|_| commit(&dir, &log));
        if let Err(ge) = committed {
            // A bootstrap failure is the error to report; a git failure after it must not hide it.
            if failure.is_none() {
                return Err(ge);
            }
            git_ok = false;
        }
    }
    let rel = pathdiff(&dir, &base);
    let result = json!({
        "path": dir.display().to_string(),
        "name": a.name,
        "bundle_id": bundle_id,
        "files_written": written,
        "git": git_ok,
        "bootstrap": bootstrap,
        "next": [format!("rmp doctor --cwd {rel}"), format!("rmp run macos --cwd {rel}")],
    });
    if let Some(e) = failure {
        let step = bootstrap
            .as_object()
            .and_then(|m| {
                m.iter()
                    .find(|(_, v)| *v == "failed")
                    .map(|(k, _)| k.clone())
            })
            .unwrap_or_default();
        let mut out = CliError::new(
            "E_BOOTSTRAP_FAILED",
            format!("bootstrap failed at {step}: {}", e.message),
        )
        .hint(format!("rmp bindings --cwd {rel}"))
        .excerpt(e.excerpt)
        .detail("step", step)
        .detail("cause", e.code)
        .result(result);
        if let Some(l) = e.log {
            out = out.log(l);
        }
        return Err(out);
    }
    Ok(result)
}

fn minijinja_one(src: &str, ctx: &Value) -> Result<String> {
    let env = template::env();
    let text = template::raw(src)
        .ok_or_else(|| CliError::new("E_INTERNAL", format!("template {src} missing")))?;
    env.render_str(text, minijinja::value::Serde(ctx))
        .map_err(|e| CliError::new("E_INTERNAL", format!("template {src}: {e:#}")))
}

fn run_bootstrap(p: &mut Project, ctx: &Ctx, status: &mut Value) -> Result<()> {
    let started = Instant::now();
    status["devenv"] = "failed".into();
    let dev = crate::devenv::load(&p.root, &p.cfg.env.pass, &p.cfg.env.path_tools, &p.log)?;
    p.dev = Some(dev);
    status["devenv"] = "ok".into();
    status["flake_lock"] = if p.root.join("flake.lock").is_file() {
        "ok"
    } else {
        "failed"
    }
    .into();
    step("new", "devshell", "ok", Some(started));

    status["cargo_lock"] = "failed".into();
    if cfg!(target_os = "macos") {
        p.load_xcode(ctx.xcode_flag.as_deref())?;
    }
    let env = p.base_env();
    let tools = p.tools().clone();
    let cargo = crate::devenv::need(&tools.cargo, "cargo", &tools.search_path)?;
    let t = Instant::now();
    let out = run(
        &Cmd::new(cargo, Env::Exact(env))
            .arg("generate-lockfile")
            .cwd(&p.root),
        false,
        &p.log,
    )?;
    if !out.ok() {
        return Err(
            CliError::new("E_CARGO_FAILED", "cargo generate-lockfile failed")
                .excerpt(out.stderr_tail)
                .log(p.log_shown()),
        );
    }
    status["cargo_lock"] = "ok".into();
    step("new", "cargo generate-lockfile", "ok", Some(t));

    status["bindings"] = "failed".into();
    super::generate::run(&p.root, &p.cfg, &p.names, false, false)?;
    super::bindings::run(p, ctx, false)?;
    status["bindings"] = "ok".into();
    Ok(())
}

fn commit(dir: &Path, log: &Log) -> Result<()> {
    let has_identity = git(dir, &["config", "user.email"], log)
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let mut args = vec![];
    if !has_identity {
        args.extend(["-c", "user.name=rmp", "-c", "user.email=rmp@localhost"]);
    }
    args.extend([
        "commit",
        "-q",
        "--no-verify",
        "-m",
        "Initial app from rmp new",
    ]);
    git(dir, &args, log).map(|_| ())
}

fn pathdiff(dir: &Path, base: &Path) -> String {
    dir.strip_prefix(base)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| dir.display().to_string())
}

/// Removes a directory `rmp new` created unless disarmed (set to `None`).
struct RemoveOnError(Option<PathBuf>);
impl Drop for RemoveOnError {
    fn drop(&mut self) {
        if let Some(d) = self.0.take() {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}
