//! The identity seam. M1 ships only an in-memory store; the native Keychain bridge arrives in M2.

use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SecretError(pub String);

pub trait SecretStore: Send + Sync + 'static {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, SecretError>;
    fn set(&self, key: &str, value: &[u8]) -> Result<(), SecretError>;
    fn delete(&self, key: &str) -> Result<(), SecretError>;
}

/// Values vanish when the process exits.
#[derive(Default)]
pub struct MemorySecretStore {
    values: Mutex<HashMap<String, Vec<u8>>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, SecretError> {
        Ok(crate::lock(&self.values).get(key).cloned())
    }
    fn set(&self, key: &str, value: &[u8]) -> Result<(), SecretError> {
        crate::lock(&self.values).insert(key.to_owned(), value.to_vec());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<(), SecretError> {
        crate::lock(&self.values).remove(key);
        Ok(())
    }
}
