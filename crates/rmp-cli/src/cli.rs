//! Command line (M1-SPEC 8). Parse errors become an `E_USAGE` envelope; reserved names parse and return
//! `E_NOT_IMPLEMENTED` with `details.milestone`.

use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "rmp",
    version,
    about = "Build, run and inspect Rust multi-platform apps",
    disable_help_subcommand = true
)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub cmd: Command,
}

#[derive(Debug, Args)]
pub struct Global {
    /// JSON on stdout (default when stdout is not a terminal).
    #[arg(long, global = true, conflicts_with = "human")]
    pub json: bool,
    /// Human-readable output.
    #[arg(long, global = true)]
    pub human: bool,
    /// Stream child process output to stderr.
    #[arg(short, long, global = true)]
    pub verbose: bool,
    /// Project directory (default: nearest ancestor with rmp.toml).
    #[arg(long, global = true, value_name = "DIR")]
    pub cwd: Option<PathBuf>,
    /// Use this Xcode (an .app or its Contents/Developer).
    #[arg(long, global = true, value_name = "PATH")]
    pub xcode: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create an app.
    New(NewArgs),
    /// Check the machine and the project; changes nothing.
    Doctor {
        #[arg(long, value_parser = ["ios", "macos"])]
        platform: Option<String>,
    },
    /// Render generated and derived files.
    Gen {
        #[arg(long)]
        check: bool,
        #[arg(long)]
        prune_link: bool,
    },
    /// Regenerate the Swift bindings.
    Bindings {
        #[arg(long)]
        check: bool,
    },
    /// Run the core headless from JSON Lines.
    Drive(DriveArgs),
    /// Build the core and the app.
    Build {
        #[arg(value_parser = ["ios-sim", "ios-device", "macos"])]
        target: String,
        #[arg(long)]
        release: bool,
        #[arg(long)]
        core_only: bool,
    },
    /// Build, launch, act, and report the app's state.
    Run(RunArgs),
    /// Stop the app.
    Stop {
        #[arg(value_parser = ["ios", "macos"])]
        platform: String,
        #[arg(long)]
        device: Option<String>,
    },
    /// Read the app's sidecar files.
    Diag {
        #[arg(value_parser = ["ios", "macos"])]
        platform: String,
        #[arg(long)]
        device: Option<String>,
        /// macOS: the Finder-launched data dir instead of the project's.
        #[arg(long)]
        installed: bool,
    },
    /// fmt, clippy, tests, drift and rules; --full also compiles both app targets.
    Check(CheckArgs),
    /// Screenshot.
    Shot {
        #[arg(value_parser = ["ios", "macos"])]
        platform: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// List simulators.
    Devices {
        #[arg(long, value_parser = ["ios"])]
        platform: Option<String>,
        #[arg(long)]
        delete_project_sim: bool,
    },
    /// Print versions.
    Version,
    // Reserved for later milestones.
    #[command(hide = true)]
    Dev(Rest),
    #[command(hide = true)]
    Logs(Rest),
    #[command(hide = true)]
    Upgrade(Rest),
    #[command(hide = true)]
    Release(Rest),
    #[command(hide = true)]
    Asc(Rest),
    #[command(hide = true)]
    Icon(Rest),
    #[command(hide = true)]
    Kit(Rest),
    #[command(hide = true)]
    Org(Rest),
    #[command(hide = true)]
    Agent(Rest),
}

#[derive(Debug, Args)]
pub struct Rest {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

#[derive(Debug, Args)]
pub struct NewArgs {
    pub name: String,
    #[arg(long)]
    pub bundle_id: Option<String>,
    #[arg(long)]
    pub display_name: Option<String>,
    #[arg(long)]
    pub dir: Option<PathBuf>,
    #[arg(long, value_delimiter = ',')]
    pub platforms: Vec<String>,
    #[arg(long)]
    pub no_git: bool,
    #[arg(long)]
    pub no_bootstrap: bool,
    #[arg(long, conflicts_with = "rmp_rev")]
    pub rmp_source: Option<PathBuf>,
    #[arg(long)]
    pub rmp_rev: Option<String>,
}

#[derive(Debug, Args)]
pub struct DriveArgs {
    #[arg(long)]
    pub script: Option<PathBuf>,
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    #[arg(long = "arg")]
    pub args: Vec<String>,
    #[arg(long)]
    pub final_only: bool,
    #[arg(long)]
    pub settle_ms: Option<u64>,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    #[arg(value_parser = ["ios", "macos"])]
    pub platform: String,
    #[arg(long)]
    pub device: Option<String>,
    #[arg(long)]
    pub release: bool,
    #[arg(long)]
    pub fresh: bool,
    #[arg(long)]
    pub ephemeral: bool,
    #[arg(long = "dispatch")]
    pub dispatch: Vec<String>,
    #[arg(long = "arg")]
    pub args: Vec<String>,
    #[arg(long)]
    pub no_build: bool,
    /// Seconds to wait for ready.json (default 30).
    #[arg(long)]
    pub wait_ready: Option<u64>,
}

#[derive(Debug, Args)]
pub struct CheckArgs {
    #[arg(long)]
    pub full: bool,
    #[arg(long)]
    pub locked: bool,
    #[arg(long, value_delimiter = ',')]
    pub only: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    pub skip: Vec<String>,
}

impl Command {
    pub fn name(&self) -> String {
        match self {
            Command::New(_) => "new".into(),
            Command::Doctor { .. } => "doctor".into(),
            Command::Gen { .. } => "gen".into(),
            Command::Bindings { .. } => "bindings".into(),
            Command::Drive(_) => "drive".into(),
            Command::Build { .. } => "build".into(),
            Command::Run(_) => "run".into(),
            Command::Stop { .. } => "stop".into(),
            Command::Diag { .. } => "diag".into(),
            Command::Check(_) => "check".into(),
            Command::Shot { .. } => "shot".into(),
            Command::Devices { .. } => "devices".into(),
            Command::Version => "version".into(),
            Command::Dev(_) => "dev".into(),
            Command::Logs(_) => "logs".into(),
            Command::Upgrade(_) => "upgrade".into(),
            Command::Release(_) => "release".into(),
            Command::Asc(_) => "asc".into(),
            Command::Icon(_) => "icon".into(),
            Command::Kit(_) => "kit".into(),
            Command::Org(_) => "org".into(),
            Command::Agent(_) => "agent".into(),
        }
    }

    /// Milestone for reserved names.
    pub fn reserved(&self) -> Option<&'static str> {
        match self {
            Command::Dev(_) | Command::Logs(_) => Some("M2"),
            Command::Upgrade(_)
            | Command::Release(_)
            | Command::Asc(_)
            | Command::Icon(_)
            | Command::Kit(_)
            | Command::Org(_)
            | Command::Agent(_) => Some("M3"),
            _ => None,
        }
    }
}

/// The command word from raw args, for envelopes of parse errors.
pub fn guess_command(args: &[String]) -> String {
    let mut skip = false;
    for a in args.iter().skip(1) {
        if skip {
            skip = false;
            continue;
        }
        if a == "--cwd" || a == "--xcode" {
            skip = true;
            continue;
        }
        if !a.starts_with('-') {
            return a.clone();
        }
    }
    String::new()
}
