//! The org profile (M1-SPEC 5.2). Optional. M1 reads `org.bundle_id_prefix` and `apple.xcode`; unknown
//! keys are a warning, not an error.

use crate::error::{CliError, Result};
use crate::output::warn;
use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct Org {
    pub bundle_id_prefix: Option<String>,
    pub xcode: Option<PathBuf>,
}

const KNOWN: &[(&str, &[&str])] = &[
    ("org", &["name", "bundle_id_prefix"]),
    (
        "apple",
        &[
            "xcode",
            "team_id",
            "asc_key_id",
            "asc_issuer_id",
            "asc_key_path",
        ],
    ),
    ("secrets", &["dir"]),
    ("ci", &["provider", "macos_minutes_budget"]),
    ("sync", &["relays", "blossom"]),
];

pub fn org_path() -> PathBuf {
    if let Ok(p) = std::env::var("RMP_ORG_CONFIG") {
        return PathBuf::from(p);
    }
    if let Ok(x) = std::env::var("XDG_CONFIG_HOME")
        && !x.is_empty()
    {
        return PathBuf::from(x).join("rmp/org.toml");
    }
    crate::proc::home().join(".config/rmp/org.toml")
}

pub fn load() -> Result<Org> {
    let path = org_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(Org::default());
    };
    let t: toml::Table = toml::from_str(&text).map_err(|e| {
        CliError::new(
            "E_CONFIG_INVALID",
            format!("{}: {}", path.display(), e.message().trim()),
        )
    })?;
    for (k, v) in &t {
        if k == "schema" {
            if v.as_integer() != Some(1) {
                return Err(CliError::new(
                    "E_CONFIG_INVALID",
                    format!("{}: schema must be 1", path.display()),
                ));
            }
            continue;
        }
        match (KNOWN.iter().find(|(s, _)| s == k), v.as_table()) {
            (Some((_, keys)), Some(tab)) => {
                for kk in tab.keys() {
                    if !keys.contains(&kk.as_str()) {
                        warn(
                            "W_ORG_UNKNOWN_KEY",
                            format!("{}: unknown key [{k}] {kk}", path.display()),
                        );
                    }
                }
            }
            _ => warn(
                "W_ORG_UNKNOWN_KEY",
                format!("{}: unknown key {k}", path.display()),
            ),
        }
    }
    let get = |sec: &str, key: &str| {
        t.get(sec)
            .and_then(|s| s.get(key))
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    Ok(Org {
        bundle_id_prefix: get("org", "bundle_id_prefix").filter(|s| !s.is_empty()),
        xcode: get("apple", "xcode")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from),
    })
}
