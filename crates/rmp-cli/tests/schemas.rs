//! Every command's JSON is checked against `schemas/` (M1-SPEC 12 step 5). Commands that need no Xcode run
//! here for real (Linux CI included); the Apple-only ones are checked through outputs recorded by the
//! acceptance run in `tests/acceptance/samples/`.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn schema(name: &str) -> jsonschema::Validator {
    let text = std::fs::read_to_string(repo().join("schemas").join(name))
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    let v: Value = serde_json::from_str(&text).unwrap();
    jsonschema::validator_for(&v).unwrap_or_else(|e| panic!("{name} is not a valid schema: {e}"))
}

fn errors(validator: &jsonschema::Validator, v: &Value) -> Vec<String> {
    validator
        .iter_errors(v)
        .map(|e| format!("{} at {}", e, e.instance_path()))
        .collect()
}

/// Validate one envelope and, when present, its result against the command's schema.
fn check_envelope(v: &Value, origin: &str) {
    let errs = errors(&schema("envelope.json"), v);
    assert!(errs.is_empty(), "{origin}: envelope: {errs:?}\n{v}");
    let command = v["command"].as_str().unwrap_or("");
    let file = repo().join("schemas").join(format!("{command}.json"));
    if v.get("result").is_some_and(|r| !r.is_null()) && file.is_file() {
        let errs = errors(&schema(&format!("{command}.json")), &v["result"]);
        assert!(
            errs.is_empty(),
            "{origin}: {command} result: {errs:?}\n{}",
            v["result"]
        );
    }
}

fn rmp(args: &[&str], cwd: &Path) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_rmp"))
        .args(args)
        .current_dir(cwd)
        .env("RMP_ORG_CONFIG", cwd.join("no-org.toml"))
        .env_remove("RMP_OUTPUT")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(
        text.lines().count(),
        1,
        "stdout must be one JSON line: {text}"
    );
    serde_json::from_str(&text).unwrap()
}

#[test]
fn live_outputs_match_their_schemas() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    for args in [
        vec!["version"],
        vec![
            "new",
            "my-app",
            "--bundle-id",
            "dev.example.myapp",
            "--no-bootstrap",
            "--no-git",
        ],
        vec!["bogus-command"],
        vec!["release", "ios"],
        vec!["gen", "--cwd", "nowhere"],
    ] {
        let v = rmp(&args, d);
        check_envelope(&v, &args.join(" "));
    }
    let app = d.join("my-app");
    let v = rmp(&["gen", "--check"], &app);
    assert_eq!(v["ok"], true, "{v}");
    check_envelope(&v, "gen --check");
    std::fs::write(app.join("apple/project.yml"), "edited: true\n").unwrap();
    let v = rmp(&["gen", "--check"], &app);
    assert_eq!(v["error"]["code"], "E_GEN_DRIFT");
    check_envelope(&v, "gen --check (drift)");
    let v = rmp(&["gen"], &app);
    check_envelope(&v, "gen");
}

#[test]
fn recorded_acceptance_outputs_match_their_schemas() {
    let dir = repo().join("tests/acceptance/samples");
    let mut n = 0;
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "json") {
            let text = std::fs::read_to_string(&p).unwrap();
            let v: Value = serde_json::from_str(&text).unwrap();
            check_envelope(&v, &p.display().to_string());
            n += 1;
        }
    }
    eprintln!("validated {n} recorded outputs");
}
