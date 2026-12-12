use crate::template::{TEMPLATE, UNIFFI_VERSION};
use serde_json::{Value, json};

pub fn command() -> Value {
    json!({
        "rmp": crate::devenv::own_version(),
        "runtime": crate::output::VERSION,
        "uniffi": UNIFFI_VERSION,
        "template": TEMPLATE,
    })
}
