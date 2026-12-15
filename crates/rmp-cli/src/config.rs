//! `rmp.toml` (M1-SPEC 5.1) and the names derived from `[app] name` (computed here, used everywhere).

use crate::error::{CliError, Result};
use heck::{ToLowerCamelCase, ToSnakeCase, ToUpperCamelCase};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE: &str = "rmp.toml";

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RmpToml {
    pub schema: u32,
    pub app: AppSection,
    #[serde(default)]
    pub core: CoreSection,
    #[serde(default)]
    pub apple: AppleSection,
    #[serde(default)]
    pub targets: BTreeMap<String, TargetSection>,
    #[serde(default)]
    pub sim: SimSection,
    #[serde(default)]
    pub env: EnvSection,
    #[serde(default)]
    pub kits: toml::Table,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AppSection {
    pub name: String,
    pub display_name: Option<String>,
    pub bundle_id: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default = "default_build")]
    pub build: u32,
}

fn default_version() -> String {
    "0.1.0".into()
}
fn default_build() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CoreSection {
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default = "yes")]
    pub default_features: bool,
}
impl Default for CoreSection {
    fn default() -> Self {
        CoreSection {
            features: vec![],
            default_features: true,
        }
    }
}
fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AppleSection {
    #[serde(default = "default_platforms")]
    pub platforms: Vec<String>,
    #[serde(default = "default_ios")]
    pub ios_deployment_target: String,
    #[serde(default = "default_macos")]
    pub macos_deployment_target: String,
    #[serde(default = "default_swift")]
    pub swift_version: String,
    #[serde(default)]
    pub frameworks: Vec<String>,
    #[serde(default)]
    pub libraries: Vec<String>,
    pub xcode: Option<PathBuf>,
    #[serde(default)]
    pub info_plist: toml::Table,
    #[serde(default)]
    pub entitlements: toml::Table,
    #[serde(default)]
    pub build_settings: toml::Table,
}
impl Default for AppleSection {
    fn default() -> Self {
        AppleSection {
            platforms: default_platforms(),
            ios_deployment_target: default_ios(),
            macos_deployment_target: default_macos(),
            swift_version: default_swift(),
            frameworks: vec![],
            libraries: vec![],
            xcode: None,
            info_plist: Default::default(),
            entitlements: Default::default(),
            build_settings: Default::default(),
        }
    }
}
fn default_platforms() -> Vec<String> {
    vec!["ios".into(), "macos".into()]
}
fn default_ios() -> String {
    "17.0".into()
}
fn default_macos() -> String {
    "14.0".into()
}
fn default_swift() -> String {
    "6.0".into()
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct TargetSection {
    #[serde(default)]
    pub features: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SimSection {
    #[serde(default = "default_device_type")]
    pub device_type: String,
}
impl Default for SimSection {
    fn default() -> Self {
        SimSection {
            device_type: default_device_type(),
        }
    }
}
fn default_device_type() -> String {
    "iPhone 17".into()
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct EnvSection {
    #[serde(default)]
    pub pass: Vec<String>,
    #[serde(default)]
    pub path_tools: Vec<String>,
}

pub fn valid_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    let mut chars = name.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_lowercase()) {
        return false;
    }
    let mut prev_hyphen = false;
    for c in name.chars().skip(1) {
        if c == '-' {
            if prev_hyphen {
                return false;
            }
            prev_hyphen = true;
        } else if c.is_ascii_lowercase() || c.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            return false;
        }
    }
    !prev_hyphen
}

pub fn valid_bundle_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// "my-app" → "My App".
/// The display name is pasted into a TOML string, a Swift string literal and a Rust doc comment when the
/// project is created, so it must not contain quotes, backslashes or control characters.
pub fn check_display_name(d: &str) -> std::result::Result<(), String> {
    if d.trim().is_empty() {
        return Err("must not be empty".into());
    }
    if let Some(c) = d
        .chars()
        .find(|c| c.is_control() || *c == '"' || *c == '\\')
    {
        return Err(format!(
            "{d:?} must not contain quotes, backslashes or control characters (found {c:?})"
        ));
    }
    Ok(())
}

pub fn title_case(name: &str) -> String {
    name.split('-')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every name derived from `[app] name`.
#[derive(Debug, Clone, Serialize)]
pub struct Names {
    pub name: String,
    pub core_pkg: String,
    pub core_lib: String,
    pub pascal: String,
    pub swift_module: String,
    pub ffi_module: String,
    pub xcode: String,
}

impl Names {
    pub fn new(name: &str) -> Names {
        let pascal = name.to_upper_camel_case();
        Names {
            name: name.to_owned(),
            core_pkg: format!("{name}-core"),
            core_lib: format!("{}_core", name.to_snake_case()),
            swift_module: format!("{pascal}Core"),
            ffi_module: format!("{pascal}CoreFFI"),
            xcode: pascal.clone(),
            pascal,
        }
    }

    /// `rmp-<name>-<first 8 hex of blake3(project path)>`.
    pub fn simulator(&self, project_root: &Path) -> String {
        let h = blake3::hash(project_root.as_os_str().as_encoded_bytes()).to_hex();
        format!("rmp-{}-{}", self.name, &h[..8])
    }

    pub fn package_dir(&self) -> String {
        format!("apple/Packages/{}", self.swift_module)
    }
    pub fn bindings_swift(&self) -> String {
        format!(
            "{}/Sources/{}/{}.swift",
            self.package_dir(),
            self.swift_module,
            self.swift_module
        )
    }
    pub fn contract_swift(&self) -> String {
        format!(
            "{}/Sources/{}/Contract.swift",
            self.package_dir(),
            self.swift_module
        )
    }
    pub fn xcframework(&self) -> String {
        format!(
            "{}/Artifacts/{}.xcframework",
            self.package_dir(),
            self.ffi_module
        )
    }
    pub fn staticlib_file(&self) -> String {
        format!("lib{}.a", self.core_lib)
    }
}

/// Swift's name for a Rust field, as UniFFI computes it.
pub fn swift_field_name(rust: &str) -> String {
    rust.to_lower_camel_case()
}

impl RmpToml {
    pub fn parse(text: &str, path: &Path) -> Result<RmpToml> {
        let cfg: RmpToml = toml::from_str(text).map_err(|e| {
            CliError::new(
                "E_CONFIG_INVALID",
                format!("{}: {}", path.display(), e.message().trim()),
            )
            .detail("file", path.display().to_string())
            .detail("span", format!("{:?}", e.span()))
        })?;
        cfg.validate(path)?;
        Ok(cfg)
    }

    pub fn load(root: &Path) -> Result<RmpToml> {
        let p = root.join(CONFIG_FILE);
        let text = std::fs::read_to_string(&p).map_err(|e| CliError::io(p.display(), e))?;
        Self::parse(&text, &p)
    }

    fn validate(&self, path: &Path) -> Result<()> {
        let bad = |m: String| {
            Err(CliError::new(
                "E_CONFIG_INVALID",
                format!("{}: {m}", path.display()),
            ))
        };
        if self.schema != 1 {
            return bad(format!(
                "schema = {} is not supported by rmp {} (expected 1)",
                self.schema,
                crate::output::VERSION
            ));
        }
        if !valid_name(&self.app.name) {
            return bad(format!(
                "[app] name {:?} must match ^[a-z][a-z0-9]*(-[a-z0-9]+)*$ and be at most 32 characters",
                self.app.name
            ));
        }
        if !valid_bundle_id(&self.app.bundle_id) {
            return bad(format!(
                "[app] bundle_id {:?} is not a reverse-DNS identifier",
                self.app.bundle_id
            ));
        }
        if let Some(d) = &self.app.display_name
            && let Err(why) = check_display_name(d)
        {
            return bad(format!("[app] display_name {why}"));
        }
        if self.apple.platforms.is_empty() {
            return bad("[apple] platforms must list at least one of \"ios\", \"macos\"".into());
        }
        for p in &self.apple.platforms {
            if p != "ios" && p != "macos" {
                return bad(format!(
                    "[apple] platforms: unknown platform {p:?} (M1 supports \"ios\" and \"macos\")"
                ));
            }
        }
        for t in self.targets.keys() {
            if !["ios-sim", "ios-device", "macos"].contains(&t.as_str()) {
                return bad(format!(
                    "[targets.{t}]: unknown target (expected ios-sim, ios-device, macos)"
                ));
            }
        }
        if !self.kits.is_empty() {
            return bad("[kits] is reserved and must be empty in rmp 0.1".into());
        }
        Ok(())
    }

    pub fn names(&self) -> Names {
        Names::new(&self.app.name)
    }

    pub fn display_name(&self) -> String {
        self.app
            .display_name
            .clone()
            .unwrap_or_else(|| title_case(&self.app.name))
    }

    pub fn has_platform(&self, p: &str) -> bool {
        self.apple.platforms.iter().any(|x| x == p)
    }

    pub fn target_features(&self, target: &str) -> Vec<String> {
        let mut f = self.core.features.clone();
        if let Some(t) = self.targets.get(target) {
            f.extend(t.features.iter().cloned());
        }
        f
    }
}

/// Nearest ancestor of `start` (inclusive) that holds `rmp.toml`.
pub fn find_root(start: &Path) -> Option<PathBuf> {
    let mut d = Some(start);
    while let Some(dir) = d {
        if dir.join(CONFIG_FILE).is_file() {
            return Some(dir.to_path_buf());
        }
        d = dir.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_for_hyphenated_app() {
        let n = Names::new("my-app");
        assert_eq!(n.core_pkg, "my-app-core");
        assert_eq!(n.core_lib, "my_app_core");
        assert_eq!(n.pascal, "MyApp");
        assert_eq!(n.swift_module, "MyAppCore");
        assert_eq!(n.ffi_module, "MyAppCoreFFI");
        assert_eq!(n.xcode, "MyApp");
        assert!(n.simulator(Path::new("/x/y")).starts_with("rmp-my-app-"));
        assert_eq!(
            n.simulator(Path::new("/x/y")).len(),
            "rmp-my-app-".len() + 8
        );
        assert_eq!(title_case("my-app"), "My App");
        assert_eq!(swift_field_name("item_total"), "itemTotal");
    }

    #[test]
    fn name_rules() {
        for ok in ["demo", "my-app", "a1", "a-1-b"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in [
            "",
            "Demo",
            "1a",
            "my_app",
            "a--b",
            "a-",
            "-a",
            &"a".repeat(33),
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(valid_bundle_id("dev.example.demo"));
        assert!(!valid_bundle_id("demo"));
        assert!(!valid_bundle_id("com..x"));
    }

    #[test]
    fn config_defaults_and_errors() {
        let c = RmpToml::parse(
            "schema = 1\n[app]\nname = \"demo\"\nbundle_id = \"com.x.demo\"\n",
            Path::new("rmp.toml"),
        )
        .unwrap();
        assert_eq!(c.display_name(), "Demo");
        assert_eq!(c.apple.platforms, vec!["ios", "macos"]);
        assert_eq!(c.sim.device_type, "iPhone 17");
        let e = RmpToml::parse(
            "schema = 2\n[app]\nname = \"demo\"\nbundle_id = \"com.x.demo\"\n",
            Path::new("rmp.toml"),
        )
        .unwrap_err();
        assert_eq!(e.code, "E_CONFIG_INVALID");
        let e = RmpToml::parse(
            "schema = 1\n[app]\nname = \"demo\"\nbundle_id = \"com.x.demo\"\n[kits]\nsync = true\n",
            Path::new("rmp.toml"),
        )
        .unwrap_err();
        assert!(e.message.contains("[kits]"));
        let e = RmpToml::parse(
            "schema = 1\nbogus = 1\n[app]\nname = \"demo\"\nbundle_id = \"com.x.demo\"\n",
            Path::new("rmp.toml"),
        )
        .unwrap_err();
        assert_eq!(e.code, "E_CONFIG_INVALID");
    }
}
