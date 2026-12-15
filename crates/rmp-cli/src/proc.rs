//! The one way rmp spawns a child process (M1-SPEC 10): an argv vector (never a shell string), an
//! explicit environment, a timeout, and output that goes to the command's log file (and to stderr with
//! `-v`), with stdout optionally captured.

use crate::error::{CliError, Result};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type EnvMap = BTreeMap<String, String>;

#[derive(Debug, Clone)]
pub enum Env {
    /// The inherited environment, unchanged (only for `nix`, and on Linux).
    Inherit,
    /// Exactly these variables (`env_clear` first).
    Exact(EnvMap),
}

#[derive(Debug, Clone)]
pub struct Cmd {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Env,
    pub cwd: Option<PathBuf>,
    pub timeout: Duration,
    pub stdin: Option<Vec<u8>>,
}

impl Cmd {
    pub fn new(program: impl Into<PathBuf>, env: Env) -> Self {
        Cmd {
            program: program.into(),
            args: Vec::new(),
            env,
            cwd: None,
            timeout: Duration::from_secs(600),
            stdin: None,
        }
    }
    pub fn arg(mut self, a: impl Into<OsString>) -> Self {
        self.args.push(a.into());
        self
    }
    pub fn args<I, S>(mut self, it: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(it.into_iter().map(Into::into));
        self
    }
    pub fn cwd(mut self, d: impl Into<PathBuf>) -> Self {
        self.cwd = Some(d.into());
        self
    }
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }
    #[cfg(test)]
    pub fn stdin(mut self, bytes: Vec<u8>) -> Self {
        self.stdin = Some(bytes);
        self
    }

    pub fn display(&self) -> String {
        let mut s = self.program.display().to_string();
        for a in &self.args {
            s.push(' ');
            s.push_str(&a.to_string_lossy());
        }
        s
    }
}

#[derive(Debug)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr_tail: Vec<String>,
    pub timed_out: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    pub elapsed: Duration,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == Some(0) && !self.timed_out
    }
    pub fn stdout_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// Where child output goes for one rmp invocation.
#[derive(Clone)]
pub struct Log {
    pub path: PathBuf,
    file: Arc<Mutex<Option<std::fs::File>>>,
    pub verbose: bool,
}

impl Log {
    pub fn new(path: PathBuf, verbose: bool) -> Log {
        Log {
            path,
            file: Arc::new(Mutex::new(None)),
            verbose,
        }
    }

    pub fn write(&self, bytes: &[u8]) {
        let mut g = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.is_none() {
            if let Some(d) = self.path.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            *g = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .ok();
        }
        if let Some(f) = g.as_mut() {
            let _ = f.write_all(bytes);
        }
        if self.verbose {
            let _ = std::io::stderr().write_all(bytes);
        }
    }

    pub fn note(&self, line: &str) {
        self.write(format!("\n### {line}\n").as_bytes());
    }

    /// The log path as shown to agents: relative to `root` when inside it.
    pub fn shown(&self, root: Option<&Path>) -> String {
        match root.and_then(|r| self.path.strip_prefix(r).ok()) {
            Some(rel) => rel.display().to_string(),
            None => self.path.display().to_string(),
        }
    }
}

/// Run `cmd`. Stdout is captured when `capture` is true, otherwise logged; stderr is always logged.
pub fn run(cmd: &Cmd, capture: bool, log: &Log) -> Result<Output> {
    log.note(&format!("$ {}", cmd.display()));
    let mut c = Command::new(&cmd.program);
    c.args(&cmd.args);
    if let Env::Exact(env) = &cmd.env {
        c.env_clear();
        c.envs(env);
    }
    if let Some(d) = &cmd.cwd {
        c.current_dir(d);
    }
    c.stdin(if cmd.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    c.stdout(Stdio::piped());
    c.stderr(Stdio::piped());
    let started = Instant::now();
    let mut child = c.spawn().map_err(|e| {
        CliError::new(
            if e.kind() == std::io::ErrorKind::NotFound {
                "E_TOOL_MISSING"
            } else {
                "E_IO"
            },
            format!("cannot run {}: {e}", cmd.program.display()),
        )
    })?;
    if let Some(input) = cmd.stdin.clone()
        && let Some(mut sin) = child.stdin.take()
    {
        std::thread::spawn(move || {
            let _ = sin.write_all(&input);
        });
    }
    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let log_o = log.clone();
    let out_thread = std::thread::spawn(move || {
        let mut captured = Vec::new();
        if let Some(mut p) = out_pipe {
            let mut buf = [0u8; 16384];
            loop {
                match p.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if capture {
                            captured.extend_from_slice(&buf[..n]);
                        } else {
                            log_o.write(&buf[..n]);
                        }
                    }
                }
            }
        }
        captured
    });
    let log_e = log.clone();
    let err_thread = std::thread::spawn(move || {
        let mut tail: Vec<u8> = Vec::new();
        if let Some(mut p) = err_pipe {
            let mut buf = [0u8; 16384];
            loop {
                match p.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        log_e.write(&buf[..n]);
                        tail.extend_from_slice(&buf[..n]);
                        if tail.len() > 65536 {
                            tail.drain(..tail.len() - 32768);
                        }
                    }
                }
            }
        }
        tail
    });
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if started.elapsed() >= cmd.timeout {
                    // Grandchildren (rustc under cargo, compilers under xcodebuild) hold the pipes open:
                    // kill the whole tree, not just the direct child.
                    kill_tree(child.id());
                    let _ = child.kill();
                    timed_out = true;
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break None,
        }
    };
    // After a timeout, a descendant that escaped the kill may still hold a pipe: don't wait on it forever.
    let grace = if timed_out {
        Duration::from_secs(5)
    } else {
        Duration::MAX
    };
    let stdout = join_within(out_thread, grace);
    let tail = join_within(err_thread, grace);
    let stderr_tail: Vec<String> = String::from_utf8_lossy(&tail)
        .lines()
        .rev()
        .take(40)
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let elapsed = started.elapsed();
    let code = status.and_then(|s| s.code());
    log.note(&format!(
        "exit {} in {:.1}s{}",
        code.map(|c| c.to_string())
            .unwrap_or_else(|| "signal".into()),
        elapsed.as_secs_f64(),
        if timed_out { " (timed out)" } else { "" }
    ));
    Ok(Output {
        code,
        stdout,
        stderr_tail,
        timed_out,
        elapsed,
    })
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// UTC timestamp for file names: `20261207T164501Z`.
pub fn utc_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (y, m, d) = civil(days);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}

/// Write `bytes` to `path` only if they differ (mtimes are preserved otherwise). Returns true if written.
pub fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<bool> {
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(false);
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| CliError::io(d.display(), e))?;
    }
    let tmp = path.with_extension(format!("rmp-tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| CliError::io(tmp.display(), e))?;
    std::fs::rename(&tmp, path).map_err(|e| CliError::io(path.display(), e))?;
    Ok(true)
}

/// Find an executable named `name` in a PATH-style string.
pub fn which_in(path_var: &str, name: &str) -> Option<PathBuf> {
    for dir in path_var.split(':').filter(|d| !d.is_empty()) {
        let p = Path::new(dir).join(name);
        if is_executable(&p) {
            return Some(p);
        }
    }
    None
}

pub fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// SIGKILL every descendant of `root` (deepest first), found with `ps`. Best effort.
fn kill_tree(root: u32) {
    let Ok(out) = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "pid=,ppid="])
        .env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return;
    };
    let pairs: Vec<(u32, u32)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace().map(|x| x.parse::<u32>().ok());
            Some((it.next()??, it.next()??))
        })
        .collect();
    let mut order = Vec::new();
    let mut frontier = vec![root];
    while let Some(p) = frontier.pop() {
        for &(pid, ppid) in &pairs {
            if ppid == p && pid != root && !order.contains(&pid) {
                order.push(pid);
                frontier.push(pid);
            }
        }
    }
    for pid in order.into_iter().rev() {
        // SAFETY: plain syscall; 9 is SIGKILL on macOS and Linux.
        unsafe {
            kill(pid as i32, 9);
        }
    }
}

/// Join a reader thread, giving up (and leaving it detached) after `grace`.
fn join_within<T: Default + Send + 'static>(h: std::thread::JoinHandle<T>, grace: Duration) -> T {
    if grace == Duration::MAX {
        return h.join().unwrap_or_default();
    }
    let deadline = Instant::now() + grace;
    while !h.is_finished() {
        if Instant::now() >= deadline {
            return T::default();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    h.join().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_with_exact_env_and_captures() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path().join("t.log"), false);
        let mut env = EnvMap::new();
        env.insert("ONLY".into(), "1".into());
        let out = run(&Cmd::new("/usr/bin/env", Env::Exact(env)), true, &log).unwrap();
        assert!(out.ok());
        assert_eq!(out.stdout_str().trim(), "ONLY=1");
    }

    #[test]
    fn timeout_kills() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path().join("t.log"), false);
        let out = run(
            &Cmd::new("/bin/sleep", Env::Inherit)
                .arg("5")
                .timeout(Duration::from_millis(200)),
            false,
            &log,
        )
        .unwrap();
        assert!(out.timed_out && !out.ok());
        assert!(out.elapsed < Duration::from_secs(2));
    }

    #[test]
    fn timeout_kills_grandchildren_holding_the_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path().join("t.log"), false);
        let t = Instant::now();
        // The shell's child `sleep` inherits stdout; killing only the shell would leave the reader blocked.
        let out = run(
            &Cmd::new("/bin/sh", Env::Inherit)
                .args(["-c", "/bin/sleep 30; echo done"])
                .timeout(Duration::from_millis(300)),
            true,
            &log,
        )
        .unwrap();
        assert!(out.timed_out);
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "took {:?}",
            t.elapsed()
        );
    }

    #[test]
    fn stdin_is_fed() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path().join("t.log"), false);
        let out = run(
            &Cmd::new("/bin/cat", Env::Inherit).stdin(b"hello".to_vec()),
            true,
            &log,
        )
        .unwrap();
        assert_eq!(out.stdout_str(), "hello");
    }

    #[test]
    fn stamp_shape() {
        let s = utc_stamp();
        assert_eq!(s.len(), 16);
        assert!(s.ends_with('Z') && s.as_bytes()[8] == b'T');
    }
}
