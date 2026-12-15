//! The environment of every child process (M1-SPEC 10). On macOS every child except `nix` starts from an
//! EMPTY environment and gets only the allow-list below; nothing from the devshell reaches it except the
//! resolved tool directories and the `[env] pass` variables.

use crate::proc::EnvMap;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Tools resolved once per invocation (from the devshell PATH, or the inherited one).
#[derive(Debug, Clone, Default)]
pub struct Tools {
    pub cargo: Option<PathBuf>,
    pub rustc: Option<PathBuf>,
    pub cargo_clippy: Option<PathBuf>,
    pub cargo_fmt: Option<PathBuf>,
    pub rustfmt: Option<PathBuf>,
    pub xcodegen: Option<PathBuf>,
    /// Directories of `[env] path_tools`, in order.
    pub path_tool_dirs: Vec<PathBuf>,
    /// The PATH the tools were resolved from.
    pub search_path: String,
    /// Values for `[env] pass` names found in the devshell.
    pub devshell_vars: BTreeMap<String, String>,
}

/// Inherited variables that are always passed when set.
const INHERIT_IF_SET: &[&str] = &[
    "CARGO_HOME",
    "CARGO_NET_GIT_FETCH_WITH_CLI",
    "GIT_SSH_COMMAND",
    "GIT_CONFIG_GLOBAL",
    "SSH_AUTH_SOCK",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "NIX_SSL_CERT_FILE",
    "LC_ALL",
    "TERM",
];
const INHERIT_PREFIX_IF_SET: &[&str] = &["CARGO_REGISTRIES_"];

/// Variables that are known to break Xcode or cross builds. Listed (when set) as "scrubbed".
pub const POISON: &[&str] = &[
    "SDKROOT",
    "DEVELOPER_DIR",
    "CC",
    "CXX",
    "LD",
    "AR",
    "RANLIB",
    "LIBRARY_PATH",
    "CPATH",
    "CFLAGS",
    "CXXFLAGS",
    "LDFLAGS",
    "MACOSX_DEPLOYMENT_TARGET",
    "IPHONEOS_DEPLOYMENT_TARGET",
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "CARGO_BUILD_TARGET",
    "CARGO_TARGET_DIR",
    "RUSTC_WRAPPER",
    "RUSTC",
    "IN_NIX_SHELL",
    "NIX_CFLAGS_COMPILE",
    "NIX_LDFLAGS",
    "NIX_CC",
    "NIX_BINTOOLS",
    "LIBCLANG_PATH",
];

pub fn host_triple() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    }
}

fn t_lower(triple: &str) -> String {
    triple.replace('-', "_")
}
fn t_upper(triple: &str) -> String {
    t_lower(triple).to_uppercase()
}

/// Does `name` match a `[env] pass` entry (exact, or prefix with a trailing `*`)?
pub fn pass_matches(patterns: &[String], name: &str) -> bool {
    patterns.iter().any(|p| match p.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => p == name,
    })
}

/// The environment-dependent inputs to `base`, gathered once (so tests can inject a poisoned parent).
pub struct EnvInputs<'a> {
    pub parent: &'a BTreeMap<String, String>,
    pub tools: &'a Tools,
    pub pass: &'a [String],
    pub developer_dir: Option<&'a Path>,
    pub macos: bool,
}

/// The base environment for every child except `nix` (10.1).
pub fn base(i: &EnvInputs) -> EnvMap {
    let parent = i.parent;
    if !i.macos {
        // Linux: the inherited environment, with the tool directories in front.
        let mut env = parent.clone();
        let mut path = tool_path(i.tools);
        if let Some(p) = parent.get("PATH") {
            path.push(':');
            path.push_str(p);
        }
        env.insert("PATH".into(), path);
        env.insert("RMP_INSIDE".into(), "1".into());
        return env;
    }
    let mut env = EnvMap::new();
    for k in ["HOME", "USER", "LOGNAME"] {
        if let Some(v) = parent.get(k) {
            env.insert(k.into(), v.clone());
        }
    }
    env.insert(
        "TMPDIR".into(),
        parent
            .get("TMPDIR")
            .cloned()
            .unwrap_or_else(|| "/tmp".into()),
    );
    env.insert(
        "LANG".into(),
        parent
            .get("LANG")
            .cloned()
            .unwrap_or_else(|| "en_US.UTF-8".into()),
    );
    for k in INHERIT_IF_SET {
        if let Some(v) = parent.get(*k) {
            env.insert((*k).into(), v.clone());
        }
    }
    for (k, v) in parent {
        if INHERIT_PREFIX_IF_SET.iter().any(|p| k.starts_with(p)) {
            env.insert(k.clone(), v.clone());
        }
    }
    let mut path = String::from("/usr/bin:/bin:/usr/sbin:/sbin");
    let tp = tool_path(i.tools);
    if !tp.is_empty() {
        path.push(':');
        path.push_str(&tp);
    }
    env.insert("PATH".into(), path);
    if let Some(dd) = i.developer_dir {
        env.insert("DEVELOPER_DIR".into(), dd.display().to_string());
    }
    // Xcode's libclang, unless the project passes its own LIBCLANG_PATH through (spec 10.1).
    if let Some(dd) = i.developer_dir
        && !pass_matches(i.pass, "LIBCLANG_PATH")
    {
        env.insert(
            "LIBCLANG_PATH".into(),
            dd.join("Toolchains/XcodeDefault.xctoolchain/usr/lib")
                .display()
                .to_string(),
        );
    }
    let h = host_triple();
    env.insert(format!("CC_{}", t_lower(h)), "/usr/bin/clang".into());
    env.insert(format!("CXX_{}", t_lower(h)), "/usr/bin/clang++".into());
    env.insert(format!("AR_{}", t_lower(h)), "/usr/bin/ar".into());
    env.insert(
        format!("CARGO_TARGET_{}_LINKER", t_upper(h)),
        "/usr/bin/clang".into(),
    );
    // cargo looks up subcommands and rustc through $CARGO_HOME/bin (rustup proxies) before PATH; pin rustc.
    if let Some(r) = &i.tools.rustc {
        env.insert("RUSTC".into(), r.display().to_string());
    }
    if let Some(r) = &i.tools.rustfmt {
        env.insert("RUSTFMT".into(), r.display().to_string());
    }
    env.insert("RMP_INSIDE".into(), "1".into());
    // [env] pass: the devshell's value wins, else inherited.
    for (k, v) in parent {
        if pass_matches(i.pass, k) {
            env.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in &i.tools.devshell_vars {
        if pass_matches(i.pass, k) {
            env.insert(k.clone(), v.clone());
        }
    }
    env
}

fn tool_path(t: &Tools) -> String {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut add = |p: &Option<PathBuf>| {
        if let Some(d) = p.as_ref().and_then(|p| p.parent()) {
            let d = d.to_path_buf();
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    };
    add(&t.cargo);
    add(&t.xcodegen);
    for d in &t.path_tool_dirs {
        if !dirs.contains(d) {
            dirs.push(d.clone());
        }
    }
    dirs.iter()
        .map(|d| d.display().to_string())
        .collect::<Vec<_>>()
        .join(":")
}

/// Extra variables for `cargo rustc --target <triple>` (10.2). `sdk_path` is the checked output of
/// `xcrun --sdk … --show-sdk-path`. No SDKROOT, ever.
pub fn target_vars(triple: &str, deployment: (&str, &str), sdk_path: &Path) -> EnvMap {
    let mut env = EnvMap::new();
    let t = t_lower(triple);
    env.insert(deployment.0.into(), deployment.1.into());
    env.insert(format!("CC_{t}"), "/usr/bin/clang".into());
    env.insert(format!("CXX_{t}"), "/usr/bin/clang++".into());
    env.insert(format!("AR_{t}"), "/usr/bin/ar".into());
    env.insert(
        format!("CARGO_TARGET_{}_LINKER", t_upper(triple)),
        "/usr/bin/clang".into(),
    );
    env.insert(
        format!("BINDGEN_EXTRA_CLANG_ARGS_{t}"),
        format!("-isysroot {}", sdk_path.display()),
    );
    env
}

/// Names of inherited variables that the base environment drops and that are known to matter.
pub fn scrubbed(parent: &BTreeMap<String, String>, pass: &[String]) -> Vec<String> {
    let mut v: Vec<String> = parent
        .keys()
        .filter(|k| POISON.contains(&k.as_str()) && !pass_matches(pass, k))
        .cloned()
        .collect();
    v.sort();
    v
}

pub fn parent_env() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc::{Cmd, Env, Log, run};

    fn poisoned() -> BTreeMap<String, String> {
        let mut p = BTreeMap::new();
        for (k, v) in [
            ("HOME", "/Users/x"),
            ("USER", "x"),
            ("PATH", "/nix/store/aaa-clang-wrapper/bin:/usr/bin"),
            ("SDKROOT", "/nix/store/sdk"),
            ("DEVELOPER_DIR", "/nix/store/apple-sdk"),
            ("CC", "clang"),
            ("CXX", "clang++"),
            ("LD", "ld"),
            ("AR", "ar"),
            ("LIBRARY_PATH", "/nix/store/lib"),
            ("RUSTFLAGS", "-Cbogus"),
            ("NIX_CFLAGS_COMPILE", "-isystem /nix"),
            ("NIX_LDFLAGS", "-L/nix"),
            ("IN_NIX_SHELL", "impure"),
            ("MACOSX_DEPLOYMENT_TARGET", "11.0"),
            ("CARGO_TARGET_DIR", "/tmp/elsewhere"),
            ("RUSTC_WRAPPER", "sccache"),
            ("GGML_METAL", "1"),
            ("GGMLX", "nope"),
            ("WHISPER_X", "nope"),
            ("SSH_AUTH_SOCK", "/tmp/agent"),
        ] {
            p.insert(k.to_string(), v.to_string());
        }
        p
    }

    fn tools() -> Tools {
        Tools {
            cargo: Some("/nix/store/rust/bin/cargo".into()),
            rustc: Some("/nix/store/rust/bin/rustc".into()),
            xcodegen: Some("/nix/store/xcodegen/bin/xcodegen".into()),
            ..Default::default()
        }
    }

    fn clean_parent() -> BTreeMap<String, String> {
        poisoned()
            .into_iter()
            .filter(|(k, _)| ["HOME", "USER", "PATH", "SSH_AUTH_SOCK"].contains(&k.as_str()))
            .collect()
    }

    #[test]
    fn child_sees_exactly_the_allow_list() {
        let parent = poisoned();
        let t = tools();
        let pass = vec!["GGML_*".to_string()];
        let env = base(&EnvInputs {
            parent: &parent,
            tools: &t,
            pass: &pass,
            developer_dir: Some(Path::new("/Applications/Xcode.app/Contents/Developer")),
            macos: true,
        });
        // Spawn /usr/bin/env through the runner and compare what the child really sees.
        let dir = tempfile::tempdir().unwrap();
        let out = run(
            &Cmd::new("/usr/bin/env", Env::Exact(env.clone())),
            true,
            &Log::new(dir.path().join("l"), false),
        )
        .unwrap();
        let seen: BTreeMap<String, String> = out
            .stdout_str()
            .lines()
            .filter_map(|l| {
                l.split_once('=')
                    .map(|(k, v)| (k.to_string(), v.to_string()))
            })
            .collect();
        assert_eq!(seen, env);
        let mut keys: Vec<&str> = seen.keys().map(|s| s.as_str()).collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "AR_aarch64_apple_darwin",
                "CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER",
                "CC_aarch64_apple_darwin",
                "CXX_aarch64_apple_darwin",
                "DEVELOPER_DIR",
                "GGML_METAL",
                "HOME",
                "LANG",
                "LIBCLANG_PATH",
                "PATH",
                "RMP_INSIDE",
                "RUSTC",
                "SSH_AUTH_SOCK",
                "TMPDIR",
                "USER",
            ]
        );
        assert_eq!(
            seen["PATH"],
            "/usr/bin:/bin:/usr/sbin:/sbin:/nix/store/rust/bin:/nix/store/xcodegen/bin"
        );
        assert_eq!(
            seen["DEVELOPER_DIR"],
            "/Applications/Xcode.app/Contents/Developer"
        );
        assert!(
            !seen.contains_key("GGMLX"),
            "the GGML_* pattern needs the underscore"
        );
    }

    #[test]
    fn same_env_with_and_without_poison() {
        let t = tools();
        let pass: Vec<String> = vec![];
        let dd = Path::new("/Applications/Xcode.app/Contents/Developer");
        let a = base(&EnvInputs {
            parent: &poisoned(),
            tools: &t,
            pass: &pass,
            developer_dir: Some(dd),
            macos: true,
        });
        let b = base(&EnvInputs {
            parent: &clean_parent(),
            tools: &t,
            pass: &pass,
            developer_dir: Some(dd),
            macos: true,
        });
        assert_eq!(a, b, "poison leaked into the child environment");
        let mut ta = a.clone();
        ta.extend(target_vars(
            "aarch64-apple-ios-sim",
            ("IPHONEOS_DEPLOYMENT_TARGET", "17.0"),
            Path::new("/sdk"),
        ));
        assert!(!ta.contains_key("SDKROOT"));
        assert_eq!(ta["CC_aarch64_apple_ios_sim"], "/usr/bin/clang");
        assert_eq!(
            ta["CARGO_TARGET_AARCH64_APPLE_IOS_SIM_LINKER"],
            "/usr/bin/clang"
        );
        assert_eq!(
            ta["BINDGEN_EXTRA_CLANG_ARGS_aarch64_apple_ios_sim"],
            "-isysroot /sdk"
        );
    }

    #[test]
    fn nix_children_get_the_inherited_environment() {
        // `nix` is spawned with Env::Inherit: the runner must not clear anything.
        let dir = tempfile::tempdir().unwrap();
        let out = run(
            &Cmd::new("/usr/bin/env", Env::Inherit).arg("-0"),
            true,
            &Log::new(dir.path().join("l"), false),
        )
        .unwrap();
        let mut seen: Vec<String> = out
            .stdout
            .split(|b| *b == 0)
            .filter(|kv| !kv.is_empty())
            .map(|kv| {
                String::from_utf8_lossy(kv)
                    .split('=')
                    .next()
                    .unwrap_or("")
                    .to_owned()
            })
            .collect();
        let mut want: Vec<String> = std::env::vars_os()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        // SIP strips DYLD_* when exec'ing a system binary such as /usr/bin/env.
        seen.retain(|k| !k.starts_with("DYLD_"));
        want.retain(|k| !k.starts_with("DYLD_"));
        seen.sort();
        want.sort();
        assert_eq!(seen, want);
    }

    #[test]
    fn scrubbed_lists_known_poison_only() {
        let s = scrubbed(&poisoned(), &[]);
        for k in [
            "CC",
            "DEVELOPER_DIR",
            "LD",
            "NIX_CFLAGS_COMPILE",
            "NIX_LDFLAGS",
            "SDKROOT",
            "RUSTFLAGS",
        ] {
            assert!(s.contains(&k.to_string()), "{k}");
        }
        assert!(!s.contains(&"HOME".to_string()));
        assert!(
            scrubbed(&poisoned(), &["RUSTC_WRAPPER".into()])
                .iter()
                .all(|k| k != "RUSTC_WRAPPER")
        );
    }
}
