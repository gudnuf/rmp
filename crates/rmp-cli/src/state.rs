//! `.rmp/state.json`: what rmp remembers between runs (input hashes of skipped steps, what each
//! xcframework slice holds, the project simulator).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectState {
    #[serde(default)]
    pub steps: BTreeMap<String, String>,
    /// target → slice info
    #[serde(default)]
    pub slices: BTreeMap<String, Slice>,
    #[serde(default)]
    pub simulator: Option<String>,
    #[serde(default)]
    pub last_target: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Slice {
    pub target: String,
    pub profile: String,
    pub lib_blake3: String,
    pub headers_blake3: String,
    pub contract: String,
}

impl ProjectState {
    pub fn load(root: &Path) -> ProjectState {
        std::fs::read(root.join(".rmp/state.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, root: &Path) {
        let p = root.join(".rmp/state.json");
        let _ = std::fs::create_dir_all(root.join(".rmp"));
        let _ =
            crate::proc::write_if_changed(&p, &serde_json::to_vec_pretty(self).unwrap_or_default());
    }
}
