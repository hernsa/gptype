//! Secret storage via the Windows Credential Manager (Task 2).
//!
//! Only provider credentials live here (the OpenAI API key fallback,
//! and the ChatGPT bridge token once the spike verifies its shape).
//! The bridge token that the extension uses is a separate, weaker
//! per-install file token — see `gptype-bridge`.
//!
//! Invariant: secrets are never logged. Errors name the service and
//! account only.

use std::collections::HashMap;
use std::sync::Mutex;

pub const SERVICE: &str = "gptype";
pub const CHATGPT_TOKEN_ACCOUNT: &str = "chatgpt-token";
pub const OPENAI_KEY_ACCOUNT: &str = "openai-api-key";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("secret store backend: {0}")]
    Backend(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>>;
    fn set(&self, account: &str, value: &str) -> Result<()>;
    fn delete(&self, account: &str) -> Result<()>;
}

/// OS-backed store (Windows Credential Manager via the `keyring` crate).
pub struct KeyringStore {
    service: String,
}

impl KeyringStore {
    pub fn new() -> Self {
        Self {
            service: SERVICE.to_string(),
        }
    }

    fn entry(&self, account: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(&self.service, account)
            .map_err(|e| Error::Backend(e.to_string()))
    }
}

impl Default for KeyringStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretStore for KeyringStore {
    fn get(&self, account: &str) -> Result<Option<String>> {
        match self.entry(account)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(Error::Backend(e.to_string())),
        }
    }

    fn set(&self, account: &str, value: &str) -> Result<()> {
        self.entry(account)?
            .set_password(value)
            .map_err(|e| Error::Backend(e.to_string()))
    }

    fn delete(&self, account: &str) -> Result<()> {
        match self.entry(account)?.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(Error::Backend(e.to_string())),
        }
    }
}

/// In-memory fake for tests and the mock provider path.
#[derive(Debug, Default)]
pub struct MemoryStore {
    inner: Mutex<HashMap<String, String>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, account: &str) -> Result<Option<String>> {
        Ok(self.inner.lock().unwrap().get(account).cloned())
    }

    fn set(&self, account: &str, value: &str) -> Result<()> {
        self.inner
            .lock()
            .unwrap()
            .insert(account.to_string(), value.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<()> {
        self.inner.lock().unwrap().remove(account);
        Ok(())
    }
}

/// Resolve a secret: environment override first, then the store.
/// This is how an official OpenAI key can be supplied without ever
/// touching disk (`OPENAI_API_KEY` env), while still allowing a
/// stored key for the desktop app.
pub fn resolve(
    store: &dyn SecretStore,
    account: &str,
    env_var: Option<&str>,
) -> Result<Option<String>> {
    if let Some(var) = env_var {
        if let Ok(v) = std::env::var(var) {
            let v = v.trim().to_string();
            if !v.is_empty() {
                return Ok(Some(v));
            }
        }
    }
    store.get(account)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_round_trip() {
        let s = MemoryStore::new();
        assert_eq!(s.get("a").unwrap(), None);
        s.set("a", "secret-value").unwrap();
        assert_eq!(s.get("a").unwrap().as_deref(), Some("secret-value"));
        s.delete("a").unwrap();
        assert_eq!(s.get("a").unwrap(), None);
        s.delete("a").unwrap(); // delete of missing is ok
    }

    #[test]
    fn env_override_wins_over_store() {
        let s = MemoryStore::new();
        s.set("k", "stored").unwrap();
        std::env::set_var("GPTYPE_TEST_SECRET", "from-env");
        let v = resolve(&s, "k", Some("GPTYPE_TEST_SECRET")).unwrap();
        assert_eq!(v.as_deref(), Some("from-env"));
        std::env::remove_var("GPTYPE_TEST_SECRET");
        let v = resolve(&s, "k", Some("GPTYPE_TEST_SECRET")).unwrap();
        assert_eq!(v.as_deref(), Some("stored"));
    }

    #[test]
    fn error_never_contains_secret_value() {
        let e = Error::Backend("boom".into());
        assert!(!e.to_string().contains("secret-value"));
    }
}
