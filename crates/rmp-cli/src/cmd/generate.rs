//! `rmp gen [--check] [--prune-link]` (M1-SPEC 8.5). Also called by `new`, `bindings`, `build`, `run`, `check`.

use crate::config::{Names, RmpToml};
use crate::error::{CliError, Result};
use crate::output::VERSION;
use crate::proc::write_if_changed;
use crate::statefields;
use crate::template::{self, Class, Link, RmpLock, TEMPLATE};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Default, Serialize)]
pub struct Drift {
    pub path: String,
    pub kind: &'static str,
    pub advice: Option<&'static str>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub written: Vec<String>,
    pub removed: Vec<String>,
    pub unchanged: usize,
    pub drift: Vec<Drift>,
}

impl Report {
    pub fn json(&self) -> Value {
        json!({"written": self.written, "removed": self.removed, "unchanged": self.unchanged})
    }
}

/// Render G and D files. With `check`, compare only.
pub fn run(
    root: &Path,
    cfg: &RmpToml,
    names: &Names,
    check: bool,
    prune_link: bool,
) -> Result<Report> {
    let fields = statefields::read(root)?;
    let old = RmpLock::load(root);
    let link = match (&old, prune_link) {
        (Some(l), false) => l.link.clone(),
        _ => Link::default(),
    };
    let ctx = template::context(cfg, names, &fields, &link, None);
    let files = template::render(&[Class::G, Class::D], &ctx)?;
    let generated: BTreeSet<String> = files.iter().map(|f| f.path.clone()).collect();
    let lock = RmpLock {
        rmp: VERSION.to_owned(),
        template: TEMPLATE.to_owned(),
        generated: generated.iter().cloned().collect(),
        link,
    };
    let stale: Vec<String> = old
        .as_ref()
        .map(|o| {
            o.generated
                .iter()
                .filter(|p| !generated.contains(*p) && root.join(p).exists())
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let mut r = Report::default();
    if check {
        for f in &files {
            match std::fs::read(root.join(&f.path)) {
                Err(_) => r.drift.push(Drift {
                    path: f.path.clone(),
                    kind: "missing",
                    advice: Some("run rmp gen"),
                }),
                Ok(b) if b != f.bytes => r.drift.push(Drift {
                    path: f.path.clone(),
                    kind: "modified",
                    advice: template::drift_advice(&f.path, f.class),
                }),
                Ok(_) => r.unchanged += 1,
            }
        }
        match &old {
            None => r.drift.push(Drift {
                path: "rmp.lock".into(),
                kind: "missing",
                advice: Some("run rmp gen"),
            }),
            Some(o) if o != &lock => r.drift.push(Drift {
                path: "rmp.lock".into(),
                kind: "modified",
                advice: None,
            }),
            Some(_) => r.unchanged += 1,
        }
        for p in stale {
            r.drift.push(Drift {
                path: p,
                kind: "stale",
                advice: Some("no longer generated; run rmp gen to remove it"),
            });
        }
        return Ok(r);
    }
    for f in &files {
        if write_if_changed(&root.join(&f.path), &f.bytes)? {
            r.written.push(f.path.clone());
        } else {
            r.unchanged += 1;
        }
    }
    for p in stale {
        std::fs::remove_file(root.join(&p)).map_err(|e| CliError::io(&p, e))?;
        r.removed.push(p);
    }
    if write_if_changed(&root.join("rmp.lock"), &lock.bytes())? {
        r.written.push("rmp.lock".into());
    } else {
        r.unchanged += 1;
    }
    Ok(r)
}

/// Rewrite only the derived (D) files: they follow `state.rs` without a manual step (M1-SPEC 7.1).
pub fn write_derived(root: &Path, cfg: &RmpToml, names: &Names) -> Result<Vec<String>> {
    let fields = statefields::read(root)?;
    let link = RmpLock::load(root).map(|l| l.link).unwrap_or_default();
    let ctx = template::context(cfg, names, &fields, &link, None);
    let mut written = Vec::new();
    for f in template::render(&[Class::D], &ctx)? {
        if write_if_changed(&root.join(&f.path), &f.bytes)? {
            written.push(f.path);
        }
    }
    Ok(written)
}

/// Record native link requirements found by a build. Returns true if they changed.
pub fn set_link(root: &Path, cfg: &RmpToml, names: &Names, link: Link) -> Result<bool> {
    let mut lock = RmpLock::load(root).unwrap_or_default();
    if lock.link == link {
        return Ok(false);
    }
    lock.link = link;
    if lock.rmp.is_empty() {
        lock.rmp = VERSION.to_owned();
        lock.template = TEMPLATE.to_owned();
    }
    write_if_changed(&root.join("rmp.lock"), &lock.bytes())?;
    run(root, cfg, names, false, false)?;
    Ok(true)
}

pub fn command(p: &crate::project::Project, check: bool, prune_link: bool) -> Result<Value> {
    let r = run(&p.root, &p.cfg, &p.names, check, prune_link)?;
    if check {
        let result = json!({"drift": r.drift, "unchanged": r.unchanged});
        if !r.drift.is_empty() {
            let first = &r.drift[0];
            return Err(CliError::new(
                "E_GEN_DRIFT",
                format!(
                    "{} generated file(s) differ from a fresh render (first: {} {})",
                    r.drift.len(),
                    first.path,
                    first.kind
                ),
            )
            .hint("rmp gen")
            .result(result));
        }
        return Ok(result);
    }
    Ok(r.json())
}
