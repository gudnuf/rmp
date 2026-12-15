//! `rmp run`, `rmp stop`, `rmp diag`, `rmp shot`, `rmp devices` (M1-SPEC 8.9–8.12).

use super::build::{self, Target};
use crate::cli::RunArgs;
use crate::error::{CliError, Result};
use crate::output::{step, warn};
use crate::proc::{Cmd, Env, run};
use crate::project::{Ctx, Project};
use crate::sim::{self, Device};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}
#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn proc_pidpath(pid: i32, buf: *mut u8, size: u32) -> i32;
}
const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;

pub fn alive(pid: i64) -> bool {
    pid > 0 && unsafe { kill(pid as i32, 0) } == 0
}

#[cfg(not(target_os = "macos"))]
fn pid_path(pid: i64) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(target_os = "macos")]
fn pid_path(pid: i64) -> Option<PathBuf> {
    let mut buf = vec![0u8; 4096];
    let n = unsafe { proc_pidpath(pid as i32, buf.as_mut_ptr(), buf.len() as u32) };
    (n > 0).then(|| PathBuf::from(String::from_utf8_lossy(&buf[..n as usize]).into_owned()))
}

fn read_json(p: &Path) -> Option<Value> {
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

fn sidecar(data_dir: &Path) -> PathBuf {
    data_dir.join("rmp")
}

fn macos_data_dir(p: &Project, release: bool) -> PathBuf {
    p.root
        .join(".rmp/run/macos")
        .join(if release { "release" } else { "debug" })
        .join("data")
}

fn ios_container(p: &Project, x: &crate::xcode::Xcode, udid: &str) -> Option<PathBuf> {
    let out = sim::simctl(
        x,
        &["get_app_container", udid, &p.cfg.app.bundle_id, "data"],
        &p.log,
        Duration::from_secs(60),
    )
    .ok()?;
    out.ok().then(|| PathBuf::from(out.stdout_str().trim()))
}

fn ios_data_dir(p: &Project, container: &Path) -> PathBuf {
    container
        .join("Library/Application Support")
        .join(&p.cfg.app.bundle_id)
}

/// The contract hash inside the xcframework slice for `target`.
fn xcf_contract(p: &Project, target: Target) -> Option<String> {
    let xcf = p.root.join(p.names.xcframework());
    for e in std::fs::read_dir(&xcf).ok()?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        let hit = match target {
            Target::Macos => n.starts_with("macos"),
            Target::IosSim => n.starts_with("ios") && n.contains("simulator"),
            Target::IosDevice => n.starts_with("ios") && !n.contains("simulator"),
        };
        if hit {
            let h = std::fs::read_to_string(e.path().join("Headers/rmp_contract.h")).ok()?;
            return h.split('"').nth(1).map(str::to_owned);
        }
    }
    None
}

fn stale_check(p: &Project, target: Target) -> Result<()> {
    let committed = std::fs::read(p.root.join(p.names.bindings_swift()))
        .ok()
        .map(|b| super::bindings::contract_of(&b))
        .unwrap_or_default();
    let built = xcf_contract(p, target).unwrap_or_default();
    if committed != built {
        let plat = target.platform();
        return Err(CliError::new(
            "E_STALE_CORE",
            "the xcframework was built from different bindings than the committed Swift",
        )
        .hint(format!("rmp run {plat}"))
        .details(json!({"bindings": committed, "xcframework": built})));
    }
    Ok(())
}

struct Waited {
    ready: Option<Value>,
    settled: Value,
    state: Value,
}

impl Waited {
    fn skipped() -> Self {
        Waited {
            ready: None,
            settled: Value::Null,
            state: Value::Null,
        }
    }
}

fn wait_ready(
    data: &Path,
    launch_id: &str,
    launched_at: SystemTime,
    ready_timeout: Duration,
    release: bool,
    diag: &str,
    steps: &mut Vec<Value>,
) -> Result<Waited> {
    let rmp = sidecar(data);
    let t = Instant::now();
    let mut ready = None;
    while t.elapsed() < ready_timeout {
        if let Some(r) = read_json(&rmp.join("ready.json"))
            && r["launch_id"] == launch_id
        {
            ready = Some(r);
            break;
        }
        if let Some(fault) = fresh_panic(&rmp, launched_at) {
            return Err(faulted(fault, None, diag));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some(r) = ready else {
        return Err(CliError::new(
            "E_APP_NOT_READY",
            format!(
                "the app did not write ready.json within {}s",
                ready_timeout.as_secs()
            ),
        )
        .hint(format!(
            "{diag}   # then look at last_panic and the process"
        ))
        .detail("data_dir", data.display().to_string()));
    };
    steps.push(json!({"name": "ready", "status": "ok", "ms": t.elapsed().as_millis() as u64}));
    if !r["fault"].is_null() {
        let panic = read_json(&rmp.join("last_panic.json")).unwrap_or_else(|| r["fault"].clone());
        return Err(faulted(panic, Some(&r), diag));
    }
    let t = Instant::now();
    let mut cur = r;
    while t.elapsed() < Duration::from_secs(60) {
        if let Some(x) = read_json(&rmp.join("ready.json"))
            && x["launch_id"] == launch_id
        {
            cur = x;
        }
        if !cur["fault"].is_null() {
            let panic =
                read_json(&rmp.join("last_panic.json")).unwrap_or_else(|| cur["fault"].clone());
            return Err(faulted(panic, Some(&cur), diag));
        }
        if cur["settled"] == true || cur["settled"] == "timeout" {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let settled = cur["settled"].clone();
    steps.push(json!({"name": "settled", "status": if settled == true { "ok" } else { "timeout" }, "ms": t.elapsed().as_millis() as u64}));
    if settled != true {
        warn(
            "W_NOT_SETTLED",
            "the app was still busy (a foreground effect) when the settle timeout passed",
        );
    }
    let state = if release {
        Value::Null
    } else {
        // state.json is written at the settled revision (or later).
        let want = cur["rev"].as_u64().unwrap_or(0);
        let t = Instant::now();
        loop {
            let s = read_json(&rmp.join("state.json"));
            if let Some(s) = &s
                && s["rev"].as_u64().unwrap_or(0) >= want
            {
                break s["state"].clone();
            }
            if t.elapsed() > Duration::from_secs(3) {
                break s.map(|s| s["state"].clone()).unwrap_or(Value::Null);
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    };
    Ok(Waited {
        ready: Some(cur),
        settled,
        state,
    })
}

fn fresh_panic(rmp: &Path, since: SystemTime) -> Option<Value> {
    let f = rmp.join("last_panic.json");
    let m = std::fs::metadata(&f).ok()?.modified().ok()?;
    (m >= since).then(|| read_json(&f)).flatten()
}

/// The `rmp diag` command for this launch (spec 8.1: hints are runnable commands).
fn diag_hint(platform: &str, device: Option<&str>) -> String {
    match device {
        Some(d) => format!("rmp diag {platform} --device {d}"),
        None => format!("rmp diag {platform}"),
    }
}

fn faulted(panic: Value, ready: Option<&Value>, diag: &str) -> CliError {
    let msg = panic["message"].as_str().unwrap_or("panic").to_owned();
    let loc = panic["location"].as_str().unwrap_or("").to_owned();
    CliError::new("E_APP_FAULTED", format!("the core faulted: {msg} at {loc}"))
        .hint(format!(
            "{diag}   # the app is still running and shows its fault screen"
        ))
        .details(json!({"panic": panic, "ready": ready}))
}

fn launch_args(a: &RunArgs, launch_id: &str, release: bool) -> Vec<String> {
    let mut v = Vec::new();
    if a.ephemeral {
        v.push("rmp-ephemeral=1".into());
    }
    for d in &a.dispatch {
        v.push(format!("rmp-dispatch={d}"));
    }
    v.extend(a.args.iter().cloned());
    v.push(format!("rmp-launch-id={launch_id}"));
    if !release {
        v.push("rmp-dump-state=1".into());
    }
    v
}

pub fn run_cmd(p: &mut Project, ctx: &Ctx, a: RunArgs) -> Result<Value> {
    p.load_dev()?;
    p.load_xcode(ctx.xcode_flag.as_deref())?;
    let x = p.xcode.clone().expect("xcode");
    let _lock = crate::lock::acquire(&p.root, "run", Duration::from_secs(600))?;
    let launch_id = uuid::Uuid::new_v4().to_string();
    let args = launch_args(&a, &launch_id, a.release);
    let mut steps: Vec<Value> = Vec::new();
    let ready_timeout = Duration::from_secs(a.wait_ready.unwrap_or(30));
    // `--wait-ready 0`: launch and return; ready, settled and state are null (spec 8.9).
    let no_wait = a.wait_ready == Some(0);

    if a.platform == "macos" {
        let target = Target::Macos;
        let app = if a.no_build {
            stale_check(p, target)?;
            build::app_path(p, target, a.release)
        } else {
            let t = Instant::now();
            let b = build::build(
                p,
                ctx,
                &build::Options {
                    target,
                    release: a.release,
                    core_only: false,
                    destination: None,
                    locked: false,
                },
            )?;
            steps.push(
                json!({"name": "build", "status": "ok", "ms": t.elapsed().as_millis() as u64}),
            );
            b.app.expect("app")
        };
        if !app.is_dir() {
            return Err(CliError::new(
                "E_LAUNCH_FAILED",
                format!("{} does not exist", p.rel(&app)),
            )
            .hint("rmp run macos"));
        }
        let data = macos_data_dir(p, a.release);
        stop_macos(p, &data, &app);
        if a.fresh && data.exists() {
            std::fs::remove_dir_all(&data).map_err(|e| CliError::io(data.display(), e))?;
        }
        std::fs::create_dir_all(sidecar(&data)).map_err(|e| CliError::io(data.display(), e))?;
        let _ = std::fs::remove_file(sidecar(&data).join("ready.json"));
        let t = Instant::now();
        let launched_at = SystemTime::now();
        let out = run(
            &Cmd::new("/usr/bin/open", Env::Exact(x.env()))
                .args(["-n", "-g"])
                .arg(app.as_os_str())
                .arg("--args")
                .arg(format!("rmp-data-dir={}", data.display()))
                .args(&args),
            true,
            &p.log,
        )?;
        if !out.ok() {
            return Err(CliError::new("E_LAUNCH_FAILED", "open failed")
                .excerpt(out.stderr_tail)
                .log(p.log_shown()));
        }
        steps.push(json!({"name": "launch", "status": "ok", "ms": t.elapsed().as_millis() as u64}));
        step("run", "launch macos", "ok", Some(t));
        let w = if no_wait {
            Waited::skipped()
        } else {
            wait_ready(
                &data,
                &launch_id,
                launched_at,
                ready_timeout,
                a.release,
                &diag_hint("macos", None),
                &mut steps,
            )?
        };
        let ready = w.ready.is_some();
        let r = w.ready.unwrap_or_default();
        let mut all_args = vec![format!("rmp-data-dir={}", data.display())];
        all_args.extend(args);
        return Ok(json!({
            "platform": "macos", "bundle_id": p.cfg.app.bundle_id, "pid": r["pid"], "launched": true,
            "ready": if ready { json!(true) } else { Value::Null },
            "settled": w.settled, "rev": r["rev"], "init_ms": r["init_ms"], "state": w.state,
            "data_dir": data.display().to_string(), "app": p.rel(&app), "launch_args": all_args, "steps": steps,
        }));
    }

    // iOS simulator.
    let t = Instant::now();
    let (dev, created) = sim::resolve(p, &x, a.device.as_deref(), true)?;
    sim::boot(p, &x, &dev)?;
    steps.push(json!({"name": "device", "status": "ok", "ms": t.elapsed().as_millis() as u64}));
    step("run", &format!("simulator {}", dev.name), "ok", Some(t));
    let target = Target::IosSim;
    let app = if a.no_build {
        stale_check(p, target)?;
        build::app_path(p, target, a.release)
    } else {
        let t = Instant::now();
        let dest = format!("platform=iOS Simulator,id={}", dev.udid);
        let b = build::build(
            p,
            ctx,
            &build::Options {
                target,
                release: a.release,
                core_only: false,
                destination: Some(dest),
                locked: false,
            },
        )?;
        steps.push(json!({"name": "build", "status": "ok", "ms": t.elapsed().as_millis() as u64}));
        b.app.expect("app")
    };
    let bundle = p.cfg.app.bundle_id.clone();
    let _ = sim::simctl(
        &x,
        &["terminate", &dev.udid, &bundle],
        &p.log,
        Duration::from_secs(30),
    );
    if a.fresh {
        let _ = sim::simctl(
            &x,
            &["uninstall", &dev.udid, &bundle],
            &p.log,
            Duration::from_secs(60),
        );
    }
    let t = Instant::now();
    let out = sim::simctl(
        &x,
        &["install", &dev.udid, &app.display().to_string()],
        &p.log,
        Duration::from_secs(300),
    )?;
    if !out.ok() {
        return Err(CliError::new("E_INSTALL_FAILED", "simctl install failed")
            .excerpt(out.stderr_tail)
            .log(p.log_shown()));
    }
    steps.push(json!({"name": "install", "status": "ok", "ms": t.elapsed().as_millis() as u64}));
    let container = ios_container(p, &x, &dev.udid).ok_or_else(|| {
        CliError::new(
            "E_INSTALL_FAILED",
            "simctl get_app_container found no data container",
        )
    })?;
    let data = ios_data_dir(p, &container);
    let _ = std::fs::remove_file(sidecar(&data).join("ready.json"));
    let t = Instant::now();
    let launched_at = SystemTime::now();
    let mut largs: Vec<&str> = vec!["launch", &dev.udid, &bundle];
    largs.extend(args.iter().map(String::as_str));
    let out = sim::simctl(&x, &largs, &p.log, Duration::from_secs(120))?;
    if !out.ok() {
        return Err(CliError::new("E_LAUNCH_FAILED", "simctl launch failed")
            .excerpt(out.stderr_tail)
            .log(p.log_shown()));
    }
    let pid: Option<i64> = out
        .stdout_str()
        .rsplit(':')
        .next()
        .and_then(|s| s.trim().parse().ok());
    steps.push(json!({"name": "launch", "status": "ok", "ms": t.elapsed().as_millis() as u64}));
    step("run", "launch ios", "ok", Some(t));
    let w = if no_wait {
        Waited::skipped()
    } else {
        wait_ready(
            &data,
            &launch_id,
            launched_at,
            ready_timeout,
            a.release,
            &diag_hint("ios", Some(&dev.udid)),
            &mut steps,
        )?
    };
    let ready = w.ready.is_some();
    let r = w.ready.unwrap_or_default();
    Ok(json!({
        "platform": "ios", "bundle_id": bundle, "pid": r["pid"].as_i64().or(pid),
        "device": {"udid": dev.udid, "name": dev.name, "runtime": dev.runtime, "created": created},
        "launched": true, "ready": if ready { json!(true) } else { Value::Null }, "settled": w.settled, "rev": r["rev"], "init_ms": r["init_ms"],
        "state": w.state, "data_dir": data.display().to_string(), "launch_args": args, "steps": steps,
    }))
}

/// Stop the macOS instance recorded in `data`, only if its executable is this project's app binary.
fn stop_macos(p: &Project, data: &Path, app: &Path) -> (bool, Option<i64>) {
    let Some(r) = read_json(&sidecar(data).join("ready.json")) else {
        return (false, None);
    };
    let Some(pid) = r["pid"].as_i64() else {
        return (false, None);
    };
    if !alive(pid) {
        return (false, Some(pid));
    }
    let exe = app.join("Contents/MacOS").join(&p.names.pascal);
    let canon = |x: &Path| std::fs::canonicalize(x).unwrap_or_else(|_| x.to_path_buf());
    if pid_path(pid).map(|x| canon(&x)) != Some(canon(&exe)) {
        return (false, Some(pid));
    }
    // Guard against pid reuse (spec 8.9): the recorded app started before it wrote ready.json; a process
    // that started after the file was written is someone else's, even with the same executable.
    let written = std::fs::metadata(sidecar(data).join("ready.json"))
        .and_then(|m| m.modified())
        .ok();
    if let (Some(written), Some(started)) = (written, process_started(p, pid))
        && started > written + Duration::from_secs(2)
    {
        return (false, Some(pid));
    }
    unsafe { kill(pid as i32, SIGTERM) };
    let t = Instant::now();
    while alive(pid) && t.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
    }
    if alive(pid) {
        unsafe { kill(pid as i32, SIGKILL) };
    }
    (true, Some(pid))
}

/// When `pid` started, from `ps -o etime=` (elapsed `[[dd-]hh:]mm:ss`). None if ps can't say.
fn process_started(p: &Project, pid: i64) -> Option<SystemTime> {
    let out = run(
        &Cmd::new("/bin/ps", Env::Exact(p.base_env()))
            .args(["-o", "etime=", "-p"])
            .arg(pid.to_string())
            .timeout(Duration::from_secs(5)),
        true,
        &p.log,
    )
    .ok()?;
    let secs = parse_etime(out.stdout_str().trim())?;
    SystemTime::now().checked_sub(Duration::from_secs(secs))
}

fn parse_etime(s: &str) -> Option<u64> {
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, s),
    };
    let mut secs = 0u64;
    for part in rest.split(':') {
        secs = secs * 60 + part.parse::<u64>().ok()?;
    }
    Some(days * 86_400 + secs)
}

pub fn stop_cmd(p: &mut Project, ctx: &Ctx, platform: &str, device: Option<&str>) -> Result<Value> {
    p.load_xcode(ctx.xcode_flag.as_deref())?;
    let x = p.xcode.clone().expect("xcode");
    if platform == "macos" {
        let mut out = json!({"stopped": false, "pid": null});
        for release in [false, true] {
            let (stopped, pid) = stop_macos(
                p,
                &macos_data_dir(p, release),
                &build::app_path(p, Target::Macos, release),
            );
            if stopped || out["pid"].is_null() {
                out = json!({"stopped": stopped, "pid": pid});
            }
        }
        return Ok(out);
    }
    let (dev, _) = sim::resolve(p, &x, device, false)?;
    let pid = ios_container(p, &x, &dev.udid)
        .and_then(|c| read_json(&sidecar(&ios_data_dir(p, &c)).join("ready.json")))
        .and_then(|r| r["pid"].as_i64());
    let was = pid.is_some_and(alive);
    let _ = sim::simctl(
        &x,
        &["terminate", &dev.udid, &p.cfg.app.bundle_id],
        &p.log,
        Duration::from_secs(30),
    );
    Ok(json!({"stopped": was, "pid": pid}))
}

pub fn diag_cmd(
    p: &mut Project,
    ctx: &Ctx,
    platform: &str,
    device: Option<&str>,
    installed: bool,
) -> Result<Value> {
    let data = if platform == "macos" {
        if installed {
            crate::proc::home()
                .join("Library/Application Support")
                .join(&p.cfg.app.bundle_id)
        } else {
            // The most recently run profile.
            let d = macos_data_dir(p, false);
            let r = macos_data_dir(p, true);
            let m = |x: &Path| {
                std::fs::metadata(sidecar(x).join("ready.json"))
                    .and_then(|m| m.modified())
                    .ok()
            };
            if m(&r) > m(&d) { r } else { d }
        }
    } else {
        p.load_xcode(ctx.xcode_flag.as_deref())?;
        let x = p.xcode.clone().expect("xcode");
        let (dev, _) = sim::resolve(p, &x, device, false)?;
        let c = ios_container(p, &x, &dev.udid).ok_or_else(|| {
            CliError::new("E_NO_APP_DATA", "the app is not installed on the simulator")
                .hint("rmp run ios")
        })?;
        ios_data_dir(p, &c)
    };
    let rmp = sidecar(&data);
    if !rmp.is_dir() {
        return Err(CliError::new(
            "E_NO_APP_DATA",
            format!("no rmp sidecar in {}", data.display()),
        )
        .hint(format!("rmp run {platform}")));
    }
    let ready = read_json(&rmp.join("ready.json"));
    let pid = ready.as_ref().and_then(|r| r["pid"].as_i64());
    let mut state = read_json(&rmp.join("state.json"));
    if let Some(s) = state.as_mut()
        && let Ok(m) = std::fs::metadata(rmp.join("state.json")).and_then(|m| m.modified())
    {
        s["age_ms"] = json!(
            SystemTime::now()
                .duration_since(m)
                .unwrap_or_default()
                .as_millis() as u64
        );
    }
    Ok(json!({
        "data_dir": data.display().to_string(),
        "process": {"pid": pid, "alive": pid.is_some_and(alive)},
        "ready": ready,
        "last_panic": read_json(&rmp.join("last_panic.json")),
        "state": state,
        "diagnostics": read_json(&rmp.join("diag.json")),
        "device": read_json(&rmp.join("device.json")),
    }))
}

fn png_size(path: &Path) -> Option<(u32, u32)> {
    let b = std::fs::read(path).ok()?;
    if b.len() < 24 || &b[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    Some((
        u32::from_be_bytes(b[16..20].try_into().ok()?),
        u32::from_be_bytes(b[20..24].try_into().ok()?),
    ))
}

pub fn shot_cmd(
    p: &mut Project,
    ctx: &Ctx,
    device: Option<&str>,
    out: Option<&Path>,
) -> Result<Value> {
    p.load_xcode(ctx.xcode_flag.as_deref())?;
    let x = p.xcode.clone().expect("xcode");
    let (dev, _) = sim::resolve(p, &x, device, false)?;
    if dev.state != "Booted" {
        return Err(
            CliError::new("E_SHOT_FAILED", format!("{} is not booted", dev.name))
                .hint("rmp run ios"),
        );
    }
    let path = match out {
        Some(o) if o.is_absolute() => o.to_path_buf(),
        Some(o) => p.root.join(o),
        None => p
            .root
            .join(".rmp/shots")
            .join(format!("{}.png", crate::proc::utc_stamp())),
    };
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| CliError::io(d.display(), e))?;
    }
    let o = sim::simctl(
        &x,
        &[
            "io",
            &dev.udid,
            "screenshot",
            "--type=png",
            &path.display().to_string(),
        ],
        &p.log,
        Duration::from_secs(60),
    )?;
    let (w, h) = png_size(&path).filter(|_| o.ok()).ok_or_else(|| {
        CliError::new("E_SHOT_FAILED", "simctl io screenshot failed").excerpt(o.stderr_tail.clone())
    })?;
    let rev = ios_container(p, &x, &dev.udid)
        .and_then(|c| read_json(&sidecar(&ios_data_dir(p, &c)).join("state.json")))
        .map(|s| s["rev"].clone())
        .unwrap_or(Value::Null);
    Ok(
        json!({"path": path.display().to_string(), "width": w, "height": h, "device": dev.udid, "rev": rev}),
    )
}

pub fn devices_cmd(ctx: &Ctx, delete_project_sim: bool) -> Result<Value> {
    let mut p = ctx.project()?;
    p.load_xcode(ctx.xcode_flag.as_deref())?;
    let x = p.xcode.clone().expect("xcode");
    let name = p.names.simulator(&p.root);
    let all = sim::devices(&x, &name, &p.log)?;
    let project: Option<Device> = sim::project_existing(&p, &all);
    if delete_project_sim {
        let Some(d) = project else {
            return Ok(json!({"deleted": null}));
        };
        let _ = sim::simctl(&x, &["shutdown", &d.udid], &p.log, Duration::from_secs(60));
        let out = sim::simctl(&x, &["delete", &d.udid], &p.log, Duration::from_secs(60))?;
        if !out.ok() {
            return Err(CliError::new("E_IO", "simctl delete failed").excerpt(out.stderr_tail));
        }
        let mut st = crate::state::ProjectState::load(&p.root);
        st.simulator = None;
        st.save(&p.root);
        return Ok(json!({"deleted": d.udid}));
    }
    let list: Vec<&Device> = all.iter().filter(|d| d.available).collect();
    Ok(json!({"devices": list, "project": project.map(|d| d.udid)}))
}

#[cfg(test)]
mod etime_tests {
    #[test]
    fn parses_ps_elapsed_time() {
        assert_eq!(super::parse_etime("00:07"), Some(7));
        assert_eq!(super::parse_etime("01:02:03"), Some(3723));
        assert_eq!(super::parse_etime("2-00:00:01"), Some(172_801));
        assert_eq!(super::parse_etime(""), None);
    }
}
