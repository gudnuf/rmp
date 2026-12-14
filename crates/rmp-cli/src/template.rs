//! The embedded `app` template (templates/app), rendered with minijinja. `template.toml` lists every file
//! and its ownership class. Rendering is deterministic: same inputs, same bytes.

use crate::config::{Names, RmpToml};
use crate::error::{CliError, Result};
use crate::statefields::Field;
use include_dir::{Dir, include_dir};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

static APP: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/../../templates/app");

pub const TEMPLATE: &str = "app";
pub const UNIFFI_VERSION: &str = "0.33.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum Class {
    S,
    G,
    D,
}

#[derive(Debug, Deserialize)]
struct Manifest {
    file: Vec<Entry>,
}

#[derive(Debug, Deserialize)]
struct Entry {
    src: String,
    out: String,
    class: Class,
}

#[derive(Debug, Clone)]
pub struct Rendered {
    pub path: String,
    pub class: Class,
    pub bytes: Vec<u8>,
}

/// Where the new app gets rmp from (`rmp new --rmp-source / --rmp-rev`, else the CLI's tag).
#[derive(Debug, Clone)]
pub enum Source {
    Tag(String),
    Rev(String),
    Checkout(std::path::PathBuf),
}

pub const REPO: &str = "https://github.com/gudnuf/rmp";

impl Source {
    pub fn cargo_dep(&self) -> String {
        let q = |s: &str| toml::Value::String(s.to_owned()).to_string();
        match self {
            Source::Tag(t) => format!("{{ git = {}, tag = {} }}", q(REPO), q(t)),
            Source::Rev(r) => format!("{{ git = {}, rev = {} }}", q(REPO), q(r)),
            Source::Checkout(p) => format!(
                "{{ path = {} }}",
                q(&p.join("crates/rmp-runtime").display().to_string())
            ),
        }
    }

    /// The flake input. A git checkout is referenced as `git+file:` so Nix copies only tracked files
    /// (including uncommitted edits) and never `target/`; a plain directory falls back to `path:`.
    pub fn flake_url(&self) -> String {
        match self {
            Source::Tag(t) => format!("github:gudnuf/rmp/{t}"),
            Source::Rev(r) => format!("github:gudnuf/rmp/{r}"),
            Source::Checkout(p) if p.join(".git").exists() => format!("git+file://{}", p.display()),
            Source::Checkout(p) => format!("path:{}", p.display()),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Link {
    #[serde(default)]
    pub frameworks: Vec<String>,
    #[serde(default)]
    pub libraries: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RmpLock {
    pub rmp: String,
    pub template: String,
    #[serde(default)]
    pub generated: Vec<String>,
    #[serde(default)]
    pub link: Link,
}

impl RmpLock {
    pub fn load(root: &std::path::Path) -> Option<RmpLock> {
        std::fs::read(root.join("rmp.lock"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
    }
    pub fn bytes(&self) -> Vec<u8> {
        let mut b = serde_json::to_vec_pretty(self).expect("lock json");
        b.push(b'\n');
        b
    }
}

/// A template file's raw text.
pub fn raw(src: &str) -> Option<&'static str> {
    APP.get_file(src).and_then(|f| f.contents_utf8())
}

fn manifest() -> Manifest {
    let text = APP
        .get_file("template.toml")
        .and_then(|f| f.contents_utf8())
        .expect("template.toml embedded");
    toml::from_str(text).expect("template.toml parses")
}

pub fn env() -> minijinja::Environment<'static> {
    let mut e = minijinja::Environment::new();
    e.set_syntax(
        minijinja::syntax::SyntaxConfig::builder()
            .keep_trailing_newline(true)
            .build()
            .expect("syntax"),
    );
    e.set_undefined_behavior(minijinja::UndefinedBehavior::Strict);
    e.set_auto_escape_callback(|_| minijinja::AutoEscape::None);
    e
}

fn json_inline(v: &Value) -> String {
    serde_json::to_string(v).expect("json")
}

fn table_json(t: &toml::Table) -> Value {
    serde_json::to_value(t).unwrap_or(Value::Null)
}

/// Variables for every file. `source` matters only for scaffold files (Cargo.toml, flake.nix).
pub fn context(
    cfg: &RmpToml,
    names: &Names,
    fields: &[Field],
    link: &Link,
    source: Option<&Source>,
) -> Value {
    let a = &cfg.apple;
    let ios = cfg.has_platform("ios");
    let macos = cfg.has_platform("macos");
    let display = cfg.display_name();
    let bundle_prefix = cfg
        .app
        .bundle_id
        .rsplit_once('.')
        .map(|(p, _)| p.to_owned())
        .unwrap_or_default();

    let mut info = json!({
        "CFBundleDisplayName": display,
        "CFBundleName": "$(PRODUCT_NAME)",
        "CFBundleShortVersionString": "$(MARKETING_VERSION)",
        "CFBundleVersion": "$(CURRENT_PROJECT_VERSION)",
        "UILaunchScreen": {},
        "UIApplicationSceneManifest": {"UIApplicationSupportsMultipleScenes": true},
        "ITSAppUsesNonExemptEncryption": false,
    });
    if let (Some(m), Value::Object(user)) = (info.as_object_mut(), table_json(&a.info_plist)) {
        m.extend(user);
    }
    let mut settings = json!({
        "PRODUCT_BUNDLE_IDENTIFIER": cfg.app.bundle_id,
        "PRODUCT_NAME": names.pascal,
        "MARKETING_VERSION": cfg.app.version,
        "CURRENT_PROJECT_VERSION": cfg.app.build.to_string(),
        "SWIFT_VERSION": a.swift_version,
        "SWIFT_DEFAULT_ACTOR_ISOLATION": "nonisolated",
        "CODE_SIGNING_ALLOWED": "NO",
        "CODE_SIGN_IDENTITY": "",
        "ENABLE_USER_SCRIPT_SANDBOXING": "YES",
        "ASSETCATALOG_COMPILER_APPICON_NAME": "AppIcon",
        "ASSETCATALOG_COMPILER_GLOBAL_ACCENT_COLOR_NAME": "AccentColor",
    });
    if let (Some(m), Value::Object(user)) =
        (settings.as_object_mut(), table_json(&a.build_settings))
    {
        m.extend(user);
    }
    let entitlements = if a.entitlements.is_empty() {
        String::new()
    } else {
        json_inline(&table_json(&a.entitlements))
    };

    let mut frameworks: BTreeSet<String> = link.frameworks.iter().cloned().collect();
    frameworks.extend(a.frameworks.iter().cloned());
    let mut libraries: BTreeSet<String> = link.libraries.iter().cloned().collect();
    libraries.extend(a.libraries.iter().cloned());

    let mut destinations = Vec::new();
    if ios {
        destinations.push("iOS");
    }
    if macos {
        destinations.push("macOS");
    }

    json!({
        "name": names.name,
        "display_name": display,
        "bundle_id": cfg.app.bundle_id,
        "bundle_prefix": bundle_prefix,
        "platforms": a.platforms,
        "ios": ios,
        "macos": macos,
        "ios_target": a.ios_deployment_target,
        "macos_target": a.macos_deployment_target,
        "destinations": destinations.join(", "),
        "core_pkg": names.core_pkg,
        "core_lib": names.core_lib,
        "pascal": names.pascal,
        "swift_module": names.swift_module,
        "ffi_module": names.ffi_module,
        "uniffi_version": UNIFFI_VERSION,
        "rmp_runtime_dep": source.map(Source::cargo_dep).unwrap_or_default(),
        "rmp_flake_url": source.map(Source::flake_url).unwrap_or_default(),
        "info_plist_json": json_inline(&info),
        "entitlements_json": entitlements,
        "build_settings_json": json_inline(&settings),
        "link_frameworks": frameworks,
        "link_libraries": libraries,
        "fields": fields,
    })
}

/// Render the files of the given classes.
pub fn render(classes: &[Class], ctx: &Value) -> Result<Vec<Rendered>> {
    let env = env();
    let mut out = Vec::new();
    for e in manifest().file {
        if !classes.contains(&e.class) {
            continue;
        }
        let src = APP
            .get_file(&e.src)
            .and_then(|f| f.contents_utf8())
            .ok_or_else(|| {
                CliError::new("E_INTERNAL", format!("template file {} missing", e.src))
            })?;
        let r = |name: &str, text: &str| {
            env.render_str(text, minijinja::value::Serde(ctx))
                .map_err(|err| CliError::new("E_INTERNAL", format!("template {name}: {err:#}")))
        };
        let path = r(&e.out, &e.out)?;
        let mut text = r(&e.src, src)?;
        if !text.ends_with('\n') {
            text.push('\n');
        }
        out.push(Rendered {
            path,
            class: e.class,
            bytes: text.into_bytes(),
        });
    }
    Ok(out)
}

/// Advice for drift in a generated file (M1-SPEC 8.5).
pub fn drift_advice(path: &str, class: Class) -> Option<&'static str> {
    if path.ends_with("project.yml") || path.ends_with("Package.swift") {
        Some(
            "put Info.plist keys, entitlements, frameworks and build settings in rmp.toml [apple.*], then run rmp gen",
        )
    } else if class == Class::D {
        Some("AppState changed; run rmp gen")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::statefields;

    fn sample() -> (RmpToml, Names, Vec<Field>) {
        let names = Names::new("my-app");
        let ctx = json!({"name": "my-app", "display_name": "My App", "bundle_id": "dev.rmptest.myapp", "platforms": ["ios", "macos"], "rmp_flake_url": "path:/x", "rmp_runtime_dep": "{ path = \"/x\" }", "uniffi_version": UNIFFI_VERSION});
        let rendered = env()
            .render_str(
                APP.get_file("rmp.toml.j2")
                    .unwrap()
                    .contents_utf8()
                    .unwrap(),
                minijinja::value::Serde(&ctx),
            )
            .unwrap();
        let cfg = RmpToml::parse(&rendered, std::path::Path::new("rmp.toml")).unwrap();
        let state = env()
            .render_str(
                APP.get_file("crates/core/src/state.rs.j2")
                    .unwrap()
                    .contents_utf8()
                    .unwrap(),
                minijinja::value::Serde(&ctx),
            )
            .unwrap();
        let fields = statefields::parse(&state, "state.rs").unwrap();
        (cfg, names, fields)
    }

    #[test]
    fn renders_every_file_without_leftovers() {
        let (cfg, names, fields) = sample();
        let src = Source::Checkout("/abs/rmp".into());
        let ctx = context(&cfg, &names, &fields, &Link::default(), Some(&src));
        let files = render(&[Class::S, Class::G, Class::D], &ctx).unwrap();
        assert!(files.len() >= 25);
        for f in &files {
            let text = String::from_utf8_lossy(&f.bytes);
            assert!(
                !text.contains("{{") && !text.contains("{%"),
                "{} has template syntax left",
                f.path
            );
            assert!(!text.contains("demo"), "{} mentions demo", f.path);
            if f.class != Class::S {
                assert!(
                    text.contains("@generated by rmp"),
                    "{} lacks the @generated marker",
                    f.path
                );
            }
        }
        let paths: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"apple/App/Sources/MyAppApp.swift"));
        assert!(paths.contains(&"apple/Packages/MyAppCore/Sources/MyAppCore/CoreStore.swift"));
        let ffi = files.iter().find(|f| f.path.ends_with("ffi.rs")).unwrap();
        let ffi = String::from_utf8_lossy(&ffi.bytes);
        assert!(ffi.contains("pub item_total: Option<u32>,"));
        assert!(ffi.contains("let AppState { route, count, items, item_total, ticker } = &state;"));
    }

    #[test]
    fn deterministic() {
        let (cfg, names, fields) = sample();
        let ctx = context(
            &cfg,
            &names,
            &fields,
            &Link::default(),
            Some(&Source::Tag("v0.1.0".into())),
        );
        let a = render(&[Class::S, Class::G, Class::D], &ctx).unwrap();
        let b = render(&[Class::S, Class::G, Class::D], &ctx).unwrap();
        assert_eq!(
            a.iter().map(|f| &f.bytes).collect::<Vec<_>>(),
            b.iter().map(|f| &f.bytes).collect::<Vec<_>>()
        );
    }

    #[test]
    fn config_flows_into_project_yml() {
        let (mut cfg, names, fields) = sample();
        cfg.apple.info_plist.insert(
            "NSMicrophoneUsageDescription".into(),
            toml::Value::String("x".into()),
        );
        cfg.apple.frameworks.push("AVFoundation".into());
        let link = Link {
            frameworks: vec!["Security".into()],
            libraries: vec!["c++".into()],
        };
        let ctx = context(&cfg, &names, &fields, &link, None);
        let files = render(&[Class::G], &ctx).unwrap();
        let yml = String::from_utf8_lossy(
            &files
                .iter()
                .find(|f| f.path == "apple/project.yml")
                .unwrap()
                .bytes,
        )
        .into_owned();
        assert!(yml.contains("\"NSMicrophoneUsageDescription\":\"x\""));
        assert!(!yml.contains("entitlements:"));
        let pkg = String::from_utf8_lossy(
            &files
                .iter()
                .find(|f| f.path.ends_with("Package.swift"))
                .unwrap()
                .bytes,
        )
        .into_owned();
        assert!(
            pkg.contains(".linkedFramework(\"AVFoundation\")")
                && pkg.contains(".linkedFramework(\"Security\")")
        );
        assert!(pkg.contains(".linkedLibrary(\"c++\")"));
    }
}
