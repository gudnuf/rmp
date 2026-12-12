//! iOS simulators through `xcrun simctl` (M1-SPEC 8.9 step 1–2, 8.12). rmp only ever creates, boots or
//! deletes the project simulator; any other simulator is used only when `--device` names it.

use crate::error::{Choice, CliError, Result};
use crate::proc::{Cmd, Env, Log, Output, run};
use crate::project::Project;
use crate::xcode::Xcode;
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
pub struct Device {
    pub udid: String,
    pub name: String,
    pub runtime: String,
    pub state: String,
    pub kind: &'static str,
    pub owned: bool,
    #[serde(skip)]
    pub available: bool,
}

pub fn simctl(x: &Xcode, args: &[&str], log: &Log, timeout: Duration) -> Result<Output> {
    run(
        &Cmd::new("/usr/bin/xcrun", Env::Exact(x.env()))
            .arg("simctl")
            .args(args)
            .timeout(timeout),
        true,
        log,
    )
}

fn json(x: &Xcode, what: &str, log: &Log) -> Result<Value> {
    let out = simctl(x, &["list", what, "--json"], log, Duration::from_secs(60))?;
    serde_json::from_slice(&out.stdout).map_err(|e| {
        CliError::new("E_INTERNAL", format!("simctl list {what}: {e}")).excerpt(out.stderr_tail)
    })
}

pub struct Runtime {
    pub identifier: String,
    pub name: String,
    pub version: Vec<u32>,
    pub device_types: Vec<(String, String)>,
}

fn ver(s: &str) -> Vec<u32> {
    s.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

pub fn runtimes(x: &Xcode, log: &Log) -> Result<Vec<Runtime>> {
    let v = json(x, "runtimes", log)?;
    let mut out: Vec<Runtime> = v["runtimes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["platform"] == "iOS" && r["isAvailable"] == true)
        .map(|r| Runtime {
            identifier: r["identifier"].as_str().unwrap_or("").into(),
            name: r["name"].as_str().unwrap_or("").into(),
            version: ver(r["version"].as_str().unwrap_or("0")),
            device_types: r["supportedDeviceTypes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| {
                    (
                        d["identifier"].as_str().unwrap_or("").to_owned(),
                        d["name"].as_str().unwrap_or("").to_owned(),
                    )
                })
                .collect(),
        })
        .collect();
    out.sort_by(|a, b| b.version.cmp(&a.version));
    Ok(out)
}

pub fn devices(x: &Xcode, project_name: &str, log: &Log) -> Result<Vec<Device>> {
    let rts = json(x, "runtimes", log)?;
    let rt_name = |id: &str| {
        rts["runtimes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["identifier"] == id)
            .and_then(|r| r["name"].as_str())
            .unwrap_or(id)
            .to_owned()
    };
    let v = json(x, "devices", log)?;
    let mut out = Vec::new();
    for (rt, list) in v["devices"].as_object().into_iter().flatten() {
        if !rt.contains("iOS") {
            continue;
        }
        for d in list.as_array().into_iter().flatten() {
            let name = d["name"].as_str().unwrap_or("").to_owned();
            out.push(Device {
                udid: d["udid"].as_str().unwrap_or("").into(),
                owned: name == project_name,
                name,
                runtime: rt_name(rt),
                state: d["state"].as_str().unwrap_or("").into(),
                kind: "simulator",
                available: d["isAvailable"] != false,
            });
        }
    }
    out.sort_by(|a, b| (&a.name, &a.runtime).cmp(&(&b.name, &b.runtime)));
    Ok(out)
}

fn choices(list: &[&Device]) -> Vec<Choice> {
    list.iter()
        .map(|d| Choice {
            id: d.udid.clone(),
            label: format!("{} ({}, {})", d.name, d.runtime, d.state),
        })
        .collect()
}

/// `--device` given: by UDID, else by exact name.
pub fn by_flag(all: &[Device], flag: &str) -> Result<Device> {
    if let Some(d) = all.iter().find(|d| d.udid.eq_ignore_ascii_case(flag)) {
        return Ok(d.clone());
    }
    let named: Vec<&Device> = all
        .iter()
        .filter(|d| d.name == flag && d.available)
        .collect();
    match named.len() {
        1 => Ok(named[0].clone()),
        0 => Err(CliError::new(
            "E_DEVICE_NOT_FOUND",
            format!("no simulator named or with UDID {flag:?}"),
        )
        .hint("rmp devices")
        .choices(choices(
            &all.iter().filter(|d| d.available).collect::<Vec<_>>(),
        ))),
        n => Err(
            CliError::new("E_DEVICE_AMBIGUOUS", format!("{n} simulators named {flag}"))
                .hint("rmp run ios --device <udid>")
                .choices(choices(&named)),
        ),
    }
}

/// The project simulator if it exists (never creates).
pub fn project_existing(p: &Project, all: &[Device]) -> Option<Device> {
    let st = crate::state::ProjectState::load(&p.root);
    if let Some(u) = st.simulator.as_deref()
        && let Some(d) = all.iter().find(|d| d.udid == u)
    {
        return Some(d.clone());
    }
    let name = p.names.simulator(&p.root);
    all.iter().find(|d| d.name == name && d.available).cloned()
}

/// The project simulator, created if needed. Returns (device, created).
pub fn project_device(p: &Project, x: &Xcode) -> Result<(Device, bool)> {
    let name = p.names.simulator(&p.root);
    let all = devices(x, &name, &p.log)?;
    if let Some(d) = project_existing(p, &all) {
        remember(p, &d.udid);
        return Ok((d, false));
    }
    let min = ver(&p.cfg.apple.ios_deployment_target);
    let rts = runtimes(x, &p.log)?;
    let rt = rts.iter().find(|r| r.version >= min).ok_or_else(|| {
        CliError::new(
            "E_SIM_RUNTIME_MISSING",
            format!(
                "no iOS simulator runtime at or above {}",
                p.cfg.apple.ios_deployment_target
            ),
        )
        .hint("xcodebuild -downloadPlatform iOS")
    })?;
    let wanted = &p.cfg.sim.device_type;
    let dt = match rt.device_types.iter().find(|(_, n)| n == wanted) {
        Some((id, _)) => id.clone(),
        None => {
            let (id, n) = rt
                .device_types
                .iter()
                .rev()
                .find(|(_, n)| n.starts_with("iPhone"))
                .cloned()
                .ok_or_else(|| {
                    CliError::new(
                        "E_SIM_CREATE_FAILED",
                        format!("{} supports no iPhone device type", rt.name),
                    )
                })?;
            crate::output::warn(
                "W_SIM_DEVICE_TYPE",
                format!(
                    "device type {wanted:?} is not available for {}; using {n}",
                    rt.name
                ),
            );
            id
        }
    };
    let out = simctl(
        x,
        &["create", &name, &dt, &rt.identifier],
        &p.log,
        Duration::from_secs(120),
    )?;
    if !out.ok() {
        return Err(CliError::new(
            "E_SIM_CREATE_FAILED",
            format!("simctl create {name} failed"),
        )
        .excerpt(out.stderr_tail)
        .log(p.log_shown()));
    }
    let udid = out.stdout_str().trim().to_owned();
    remember(p, &udid);
    Ok((
        Device {
            udid,
            name: name.clone(),
            runtime: rt.name.clone(),
            state: "Shutdown".into(),
            kind: "simulator",
            owned: true,
            available: true,
        },
        true,
    ))
}

fn remember(p: &Project, udid: &str) {
    let mut st = crate::state::ProjectState::load(&p.root);
    if st.simulator.as_deref() != Some(udid) {
        st.simulator = Some(udid.to_owned());
        st.save(&p.root);
    }
}

pub fn boot(p: &Project, x: &Xcode, d: &Device) -> Result<()> {
    if d.state != "Booted" {
        let out = simctl(x, &["boot", &d.udid], &p.log, Duration::from_secs(120))?;
        let already = out
            .stderr_tail
            .iter()
            .any(|l| l.contains("current state: Booted"));
        if !out.ok() && !already {
            return Err(CliError::new(
                "E_SIM_BOOT_FAILED",
                format!("simctl boot {} failed", d.name),
            )
            .excerpt(out.stderr_tail)
            .log(p.log_shown()));
        }
    }
    let out = simctl(
        x,
        &["bootstatus", &d.udid, "-b"],
        &p.log,
        Duration::from_secs(180),
    )?;
    if !out.ok() {
        return Err(CliError::new(
            "E_SIM_BOOT_FAILED",
            format!("{} did not finish booting", d.name),
        )
        .excerpt(out.stderr_tail)
        .log(p.log_shown()));
    }
    Ok(())
}

/// Resolve the device for a command: `--device`, else the project simulator.
pub fn resolve(p: &Project, x: &Xcode, flag: Option<&str>, create: bool) -> Result<(Device, bool)> {
    match flag {
        Some(f) => {
            let all = devices(x, &p.names.simulator(&p.root), &p.log)?;
            Ok((by_flag(&all, f)?, false))
        }
        None if create => project_device(p, x),
        None => {
            let all = devices(x, &p.names.simulator(&p.root), &p.log)?;
            project_existing(p, &all)
                .map(|d| (d, false))
                .ok_or_else(|| {
                    CliError::new("E_NO_APP_DATA", "this project has no simulator yet")
                        .hint("rmp run ios")
                })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(udid: &str, name: &str) -> Device {
        Device {
            udid: udid.into(),
            name: name.into(),
            runtime: "iOS 26.2".into(),
            state: "Shutdown".into(),
            kind: "simulator",
            owned: false,
            available: true,
        }
    }

    #[test]
    fn flag_resolution() {
        let all = [
            dev("A1", "rmp-dup"),
            dev("B2", "rmp-dup"),
            dev("C3", "solo"),
        ];
        assert_eq!(by_flag(&all, "solo").unwrap().udid, "C3");
        assert_eq!(by_flag(&all, "a1").unwrap().udid, "A1");
        let e = by_flag(&all, "rmp-dup").unwrap_err();
        assert_eq!(e.code, "E_DEVICE_AMBIGUOUS");
        assert_eq!(e.choices.len(), 2);
        assert_eq!(
            by_flag(&all, "nope").unwrap_err().code,
            "E_DEVICE_NOT_FOUND"
        );
    }
}
