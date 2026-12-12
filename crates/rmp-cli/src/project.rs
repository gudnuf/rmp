//! Per-invocation context: global flags, the project (if any), its log file, tools and Xcode.

use crate::config::{Names, RmpToml, find_root};
use crate::devenv::{self, DevEnv};
use crate::env::{self, EnvInputs};
use crate::error::{CliError, Result};
use crate::org::{self, Org};
use crate::proc::{EnvMap, Log, utc_stamp};
use crate::xcode::{self, Xcode};
use std::path::{Path, PathBuf};

pub struct Ctx {
    pub command: String,
    pub verbose: bool,
    pub cwd: Option<PathBuf>,
    pub xcode_flag: Option<PathBuf>,
}

pub struct Project {
    pub root: PathBuf,
    pub cfg: RmpToml,
    pub names: Names,
    pub org: Org,
    pub log: Log,
    pub dev: Option<DevEnv>,
    pub xcode: Option<Xcode>,
}

impl Ctx {
    pub fn start_dir(&self) -> PathBuf {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        match &self.cwd {
            Some(d) if d.is_absolute() => d.clone(),
            Some(d) => cwd.join(d),
            None => cwd,
        }
    }

    pub fn log_for(&self, root: Option<&Path>) -> Log {
        let dir = match root {
            Some(r) => r.join(".rmp/logs"),
            None => std::env::temp_dir().join("rmp-logs"),
        };
        Log::new(
            dir.join(format!(
                "{}-{}.log",
                self.command.replace(' ', "-"),
                utc_stamp()
            )),
            self.verbose,
        )
    }

    pub fn project(&self) -> Result<Project> {
        let start = self.start_dir();
        let root = find_root(&start).ok_or_else(|| {
            CliError::new(
                "E_NOT_A_PROJECT",
                format!("no rmp.toml in {} or any parent directory", start.display()),
            )
            .hint("rmp new <name>   # or pass --cwd <project dir>")
        })?;
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        let cfg = RmpToml::load(&root)?;
        let org = org::load()?;
        let log = self.log_for(Some(&root));
        Ok(Project {
            names: cfg.names(),
            root,
            cfg,
            org,
            log,
            dev: None,
            xcode: None,
        })
    }
}

impl Project {
    pub fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.root)
            .map(|r| r.display().to_string())
            .unwrap_or_else(|_| p.display().to_string())
    }

    pub fn log_shown(&self) -> String {
        self.log.shown(Some(&self.root))
    }

    /// Load the devshell (8.1) and maybe re-exec the devshell's rmp.
    pub fn load_dev(&mut self) -> Result<&DevEnv> {
        if self.dev.is_none() {
            let d = devenv::load(
                &self.root,
                &self.cfg.env.pass,
                &self.cfg.env.path_tools,
                &self.log,
            )?;
            devenv::maybe_reexec(&d)?;
            self.dev = Some(d);
        }
        Ok(self.dev.as_ref().unwrap())
    }

    pub fn load_xcode(&mut self, flag: Option<&Path>) -> Result<&Xcode> {
        if !cfg!(target_os = "macos") {
            return Err(CliError::new(
                "E_NOT_MACOS",
                "this command needs macOS with Xcode",
            ));
        }
        if self.xcode.is_none() {
            let x = xcode::resolve(
                flag,
                self.cfg.apple.xcode.as_deref(),
                self.org.xcode.as_deref(),
                &self.log,
            )?;
            self.xcode = Some(x);
        }
        Ok(self.xcode.as_ref().unwrap())
    }

    /// The base child environment (10.1). Requires `load_dev` (and on macOS `load_xcode`) first.
    pub fn base_env(&self) -> EnvMap {
        let parent = env::parent_env();
        let tools = self
            .dev
            .as_ref()
            .map(|d| d.tools.clone())
            .unwrap_or_default();
        let dd = self.xcode.as_ref().map(|x| x.developer_dir.clone());
        let e = env::base(&EnvInputs {
            parent: &parent,
            tools: &tools,
            pass: &self.cfg.env.pass,
            developer_dir: dd.as_deref(),
            macos: cfg!(target_os = "macos"),
        });
        let scrubbed = env::scrubbed(&parent, &self.cfg.env.pass);
        if cfg!(target_os = "macos") && !scrubbed.is_empty() {
            crate::output::warn(
                "W_ENV_SCRUBBED",
                format!("removed from child environments: {}", scrubbed.join(" ")),
            );
        }
        e
    }

    pub fn tools(&self) -> &crate::env::Tools {
        &self.dev.as_ref().expect("load_dev first").tools
    }
}
