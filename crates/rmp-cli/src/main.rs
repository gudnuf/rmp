//! rmp: build, run and inspect Rust multi-platform apps. See docs/cli.md and M1-SPEC section 8.

// CliError is deliberately rich (hint, choices, log, excerpt, details) and only built on the failure path.
#![allow(clippy::result_large_err)]

mod cargo;
mod cli;
mod cmd;
mod config;
mod devenv;
mod env;
mod error;
mod lock;
mod org;
mod output;
mod proc;
mod project;
mod sim;
mod state;
mod statefields;
mod template;
mod xcode;

use clap::Parser;
use cli::{Cli, Command};
use error::{CliError, Result};
use project::Ctx;
use serde_json::{Value, json};
use std::process::ExitCode;
use std::time::{Duration, Instant};

fn main() -> ExitCode {
    let started = Instant::now();
    let raw: Vec<String> = std::env::args().collect();
    let cli = match Cli::try_parse_from(&raw) {
        Ok(c) => c,
        Err(e) => {
            use clap::error::ErrorKind;
            let json = output::json_mode(
                raw.iter().any(|a| a == "--json"),
                raw.iter().any(|a| a == "--human"),
            );
            if matches!(
                e.kind(),
                ErrorKind::DisplayHelp
                    | ErrorKind::DisplayVersion
                    | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            ) && !(e.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand && json)
            {
                if json {
                    // JSON mode: still exactly one object on stdout (spec 8.1).
                    let command = if e.kind() == ErrorKind::DisplayVersion {
                        "--version"
                    } else {
                        "--help"
                    };
                    let text = e.render().to_string();
                    output::print(
                        true,
                        &output::envelope_ok(
                            command,
                            started,
                            json!({"text": text.trim_end(), "version": output::VERSION}),
                        ),
                    );
                    return ExitCode::SUCCESS;
                }
                let _ = e.print();
                return ExitCode::SUCCESS;
            }
            let msg = e.render().to_string();
            let first = msg
                .lines()
                .next()
                .unwrap_or("")
                .trim_start_matches("error: ")
                .to_owned();
            let err = CliError::new("E_USAGE", first)
                .hint("rmp --help")
                .detail("usage", msg);
            output::print(
                json,
                &output::envelope_err(&cli::guess_command(&raw), started, &err),
            );
            return ExitCode::from(2);
        }
    };
    let json = output::json_mode(cli.global.json, cli.global.human);
    let name = cli.cmd.name();
    let ctx = Ctx {
        command: name.clone(),
        verbose: cli.global.verbose,
        cwd: cli.global.cwd.clone(),
        xcode_flag: cli.global.xcode.clone(),
    };
    let outcome =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch(&ctx, cli.cmd)));
    let outcome = outcome.unwrap_or_else(|p| {
        let m = p
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        Err(CliError::new("E_INTERNAL", format!("rmp panicked: {m}"))
            .fix("please report this at https://github.com/gudnuf/rmp/issues"))
    });
    match outcome {
        Ok(result) => {
            output::print(json, &output::envelope_ok(&name, started, result));
            ExitCode::SUCCESS
        }
        Err(e) => {
            output::print(json, &output::envelope_err(&name, started, &e));
            ExitCode::from(e.exit_code())
        }
    }
}

pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(600);

fn dispatch(ctx: &Ctx, cmd: Command) -> Result<Value> {
    if let Some(m) = cmd.reserved() {
        return Err(not_implemented(&cmd.name(), m));
    }
    match cmd {
        Command::Version => Ok(cmd::version::command()),
        Command::New(a) => cmd::new::command(
            ctx,
            cmd::new::NewArgs {
                name: a.name,
                bundle_id: a.bundle_id,
                display_name: a.display_name,
                dir: a.dir,
                platforms: a.platforms,
                no_git: a.no_git,
                no_bootstrap: a.no_bootstrap,
                rmp_source: a.rmp_source,
                rmp_rev: a.rmp_rev,
            },
        ),
        Command::Gen { check, prune_link } => {
            let p = ctx.project()?;
            let _l = lock::acquire(&p.root, "gen", LOCK_WAIT)?;
            cmd::generate::command(&p, check, prune_link)
        }
        Command::Bindings { check } => {
            let mut p = ctx.project()?;
            p.load_dev()?;
            let _l = lock::acquire(&p.root, "bindings", LOCK_WAIT)?;
            cmd::bindings::run(&mut p, ctx, check)
        }
        Command::Build { target, release, core_only } => {
            let mut p = ctx.project()?;
            p.load_dev()?;
            let _l = lock::acquire(&p.root, "build", LOCK_WAIT)?;
            cmd::build::command(&mut p, ctx, &target, release, core_only)
        }
        Command::Drive(a) => {
            let mut p = ctx.project()?;
            cmd::drive::command(&mut p, ctx, a)
        }
        Command::Doctor { platform } => cmd::doctor::command(ctx, platform.as_deref()),
        Command::Check(a) => {
            let mut p = ctx.project().map_err(cmd::check::config_failed)?;
            cmd::check::command(&mut p, ctx, a)
        }
        Command::Run(a) => {
            let mut p = ctx.project()?;
            cmd::run::run_cmd(&mut p, ctx, a)
        }
        Command::Stop { platform, device } => {
            let mut p = ctx.project()?;
            cmd::run::stop_cmd(&mut p, ctx, &platform, device.as_deref())
        }
        Command::Diag { platform, device, installed } => {
            let mut p = ctx.project()?;
            cmd::run::diag_cmd(&mut p, ctx, &platform, device.as_deref(), installed)
        }
        Command::Shot { platform, device, out } if platform == "ios" => {
            let mut p = ctx.project()?;
            cmd::run::shot_cmd(&mut p, ctx, device.as_deref(), out.as_deref())
        }
        Command::Devices { delete_project_sim, .. } => cmd::run::devices_cmd(ctx, delete_project_sim),
        Command::Shot { platform, .. } if platform == "macos" => Err(not_implemented("shot macos", "M2")
            .hint("rmp shot ios")
            .detail("reason", "window capture on macOS needs the Screen Recording permission, which an agent cannot grant itself")),
        other => Err(CliError::new("E_INTERNAL", format!("rmp {} is not built yet", other.name()))),
    }
}

fn not_implemented(name: &str, milestone: &str) -> CliError {
    CliError::new(
        "E_NOT_IMPLEMENTED",
        format!("rmp {name} is planned for {milestone}"),
    )
    .details(json!({"milestone": milestone}))
}
