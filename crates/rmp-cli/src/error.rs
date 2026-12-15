//! Errors carry a stable code (M1-SPEC 8.2), a next command (`hint`), and optional choices, log, excerpt,
//! details and a partial result.

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, Serialize)]
pub struct Choice {
    pub id: String,
    pub label: String,
}

#[derive(Debug)]
pub struct CliError {
    pub code: &'static str,
    pub message: String,
    pub hint: Option<String>,
    pub choices: Vec<Choice>,
    pub log: Option<String>,
    pub excerpt: Vec<String>,
    pub details: Value,
    /// A report produced before failing (`doctor`, `check`, `gen --check`, `bindings --check`).
    pub result: Option<Value>,
}

pub type Result<T> = std::result::Result<T, CliError>;

impl CliError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        CliError {
            code,
            message: message.into(),
            hint: None,
            choices: Vec::new(),
            log: None,
            excerpt: Vec::new(),
            details: Value::Object(Default::default()),
            result: None,
        }
    }
    pub fn hint(mut self, h: impl Into<String>) -> Self {
        self.hint = Some(h.into());
        self
    }
    /// Advice that is not a command (spec 8.1: `hint` is a command or null). Goes to `details.fix`.
    pub fn fix(self, text: impl Into<String>) -> Self {
        self.detail("fix", text.into())
    }
    pub fn choices(mut self, c: Vec<Choice>) -> Self {
        self.choices = c;
        self
    }
    pub fn log(mut self, path: impl Into<String>) -> Self {
        self.log = Some(path.into());
        self
    }
    pub fn excerpt(mut self, lines: Vec<String>) -> Self {
        self.excerpt = lines;
        self
    }
    pub fn details(mut self, d: Value) -> Self {
        self.details = d;
        self
    }
    pub fn detail(mut self, key: &str, v: impl Into<Value>) -> Self {
        if let Value::Object(m) = &mut self.details {
            m.insert(key.to_owned(), v.into());
        }
        self
    }
    pub fn result(mut self, r: Value) -> Self {
        self.result = Some(r);
        self
    }

    pub fn exit_code(&self) -> u8 {
        exit_code(self.code)
    }

    pub fn io(context: impl std::fmt::Display, e: std::io::Error) -> Self {
        CliError::new("E_IO", format!("{context}: {e}"))
    }
}

pub fn exit_code(code: &str) -> u8 {
    match code {
        "E_USAGE"
        | "E_NOT_A_PROJECT"
        | "E_CONFIG_INVALID"
        | "E_NAME_INVALID"
        | "E_DIR_EXISTS"
        | "E_PLATFORM_UNSUPPORTED"
        | "E_DEVICE_AMBIGUOUS"
        | "E_DEVICE_NOT_FOUND"
        | "E_VERSION_MISMATCH"
        | "E_NOT_IMPLEMENTED"
        | "E_DRIVE_BAD_INPUT" => 2,
        "E_NOT_MACOS"
        | "E_NIX_MISSING"
        | "E_DEVENV_FAILED"
        | "E_XCODE_NOT_FOUND"
        | "E_XCODE_SDK_MISSING"
        | "E_TOOL_MISSING"
        | "E_RUST_TARGET_MISSING"
        | "E_SIM_RUNTIME_MISSING"
        | "E_DOCTOR_FAILED" => 4,
        "E_GEN_DRIFT" | "E_BINDINGS_DRIFT" | "E_CHECK_FAILED" => 3,
        _ => 1,
    }
}

/// Every code the CLI can return (kept in one place so docs and schemas can list them).
#[cfg(test)]
pub const ALL_CODES: &[&str] = &[
    "E_USAGE",
    "E_NOT_A_PROJECT",
    "E_CONFIG_INVALID",
    "E_NAME_INVALID",
    "E_DIR_EXISTS",
    "E_PLATFORM_UNSUPPORTED",
    "E_DEVICE_AMBIGUOUS",
    "E_DEVICE_NOT_FOUND",
    "E_VERSION_MISMATCH",
    "E_NOT_IMPLEMENTED",
    "E_DRIVE_BAD_INPUT",
    "E_NOT_MACOS",
    "E_NIX_MISSING",
    "E_DEVENV_FAILED",
    "E_XCODE_NOT_FOUND",
    "E_XCODE_SDK_MISSING",
    "E_TOOL_MISSING",
    "E_RUST_TARGET_MISSING",
    "E_SIM_RUNTIME_MISSING",
    "E_DOCTOR_FAILED",
    "E_CARGO_FAILED",
    "E_BINDGEN_FAILED",
    "E_XCFRAMEWORK_FAILED",
    "E_XCODEGEN_FAILED",
    "E_XCODEBUILD_FAILED",
    "E_SWIFT_TEST_FAILED",
    "E_SIM_CREATE_FAILED",
    "E_SIM_BOOT_FAILED",
    "E_INSTALL_FAILED",
    "E_LAUNCH_FAILED",
    "E_APP_NOT_READY",
    "E_APP_FAULTED",
    "E_STALE_CORE",
    "E_NO_APP_DATA",
    "E_SHOT_FAILED",
    "E_BOOTSTRAP_FAILED",
    "E_LOCKED",
    "E_TIMEOUT",
    "E_IO",
    "E_INTERNAL",
    "E_GEN_DRIFT",
    "E_BINDINGS_DRIFT",
    "E_CHECK_FAILED",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    /// Every `"E_…"` literal in the CLI is a listed, stable code (M1-SPEC 8.2: add, never rename).
    #[test]
    fn every_code_used_is_listed() {
        let mut files = Vec::new();
        walk(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let mut unknown = Vec::new();
        for f in files {
            let text = std::fs::read_to_string(&f).unwrap();
            for part in text.split('"').skip(1).step_by(2) {
                let is_code = part.len() > 2
                    && part.starts_with("E_")
                    && part.chars().all(|c| c.is_ascii_uppercase() || c == '_');
                if is_code && !ALL_CODES.contains(&part) {
                    unknown.push(format!("{}: {part}", f.display()));
                }
            }
        }
        assert!(unknown.is_empty(), "codes not in ALL_CODES: {unknown:?}");
    }

    #[test]
    fn exit_codes_follow_the_table() {
        assert_eq!(exit_code("E_USAGE"), 2);
        assert_eq!(exit_code("E_NIX_MISSING"), 4);
        assert_eq!(exit_code("E_GEN_DRIFT"), 3);
        assert_eq!(exit_code("E_CARGO_FAILED"), 1);
        assert!(ALL_CODES.iter().all(|c| exit_code(c) != 0));
    }
}
