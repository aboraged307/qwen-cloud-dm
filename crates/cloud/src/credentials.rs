//! All credentials live exclusively in the OS credential store (Linux
//! Secret Service via `keyring`). Nothing here ever touches a config file.
//!
//! The startup self-test writes a sentinel, reads it back, and deletes it.
//! A cross-process probe (see `crates/app/tests/keyring_persistence.rs`)
//! additionally proves the store is persistent rather than the in-memory
//! mock that `keyring` falls back to when no backend feature is enabled.

use serde::{Deserialize, Serialize};

use crate::CloudError;

pub const SERVICE: &str = "qwen-cloud-dm";
const SENTINEL_ACCOUNT: &str = "__startup_selftest__";

/// iCloud is a Basic-credential provider; the other three are OAuth.
/// The OpenDAL `Operator` abstraction hides this difference from callers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Credential {
    OAuth {
        access_token: String,
        refresh_token: Option<String>,
        /// Unix seconds; `None` means the provider did not state an expiry.
        expires_at: Option<i64>,
    },
    Basic {
        username: String,
        password: String,
    },
}

fn entry(account_key: &str) -> Result<keyring::Entry, CloudError> {
    keyring::Entry::new(SERVICE, account_key).map_err(map_keyring_err)
}

fn map_keyring_err(err: keyring::Error) -> CloudError {
    match err {
        keyring::Error::NoEntry => CloudError::Auth("no credential stored for this account".into()),
        keyring::Error::PlatformFailure(e) => CloudError::CredentialStore(format!(
            "Secret Service platform failure: {e}. Is a Secret Service provider (gnome-keyring, KWallet) running and unlocked?"
        )),
        keyring::Error::NoStorageAccess(e) => CloudError::CredentialStore(format!(
            "no Secret Service provider available: {e}. Start gnome-keyring-daemon or KWallet and unlock the default collection."
        )),
        other => CloudError::CredentialStore(other.to_string()),
    }
}

/// Write/read/delete a sentinel credential. Refuse to start if the
/// round-trip fails: a mock or unavailable store would silently lose tokens.
pub fn startup_self_test() -> Result<(), CloudError> {
    let sentinel = format!("sentinel-{}", std::process::id());
    let e = entry(SENTINEL_ACCOUNT)?;
    e.set_password(&sentinel).map_err(map_keyring_err)?;
    let read_back = e.get_password().map_err(map_keyring_err)?;
    if read_back != sentinel {
        return Err(CloudError::CredentialStore(
            "sentinel round-trip mismatch: credential store is not reliable (mock store?)".into(),
        ));
    }
    e.delete_credential().map_err(map_keyring_err)?;
    tracing::info!("credential store self-test passed (Secret Service round-trip ok)");
    Ok(())
}

pub fn save_credential(account_id: &str, credential: &Credential) -> Result<(), CloudError> {
    let json = serde_json::to_string(credential).map_err(|e| CloudError::Permanent(e.to_string()))?;
    entry(account_id)?.set_password(&json).map_err(map_keyring_err)
}

pub fn load_credential(account_id: &str) -> Result<Credential, CloudError> {
    let json = entry(account_id)?.get_password().map_err(map_keyring_err)?;
    serde_json::from_str(&json).map_err(|e| CloudError::Permanent(format!("corrupt credential record: {e}")))
}

pub fn delete_credential(account_id: &str) -> Result<(), CloudError> {
    entry(account_id)?.delete_credential().map_err(map_keyring_err)
}

/// Client secrets are credentials too: keyring only, never config files.
pub fn save_client_secret(provider: &str, secret: &str) -> Result<(), CloudError> {
    entry(&format!("{provider}/client-secret"))?.set_password(secret).map_err(map_keyring_err)
}

pub fn load_client_secret(provider: &str) -> Result<String, CloudError> {
    entry(&format!("{provider}/client-secret"))?.get_password().map_err(map_keyring_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_test_round_trip() {
        startup_self_test().expect("Secret Service must be available for tests");
    }

    #[test]
    fn credential_round_trip_and_delete() {
        let account = "test-account-roundtrip";
        let cred = Credential::OAuth {
            access_token: "at".into(),
            refresh_token: Some("rt".into()),
            expires_at: Some(1_800_000_000),
        };
        save_credential(account, &cred).unwrap();
        let loaded = load_credential(account).unwrap();
        assert!(matches!(loaded, Credential::OAuth { refresh_token: Some(rt), .. } if rt == "rt"));
        delete_credential(account).unwrap();
        assert!(load_credential(account).is_err());
    }
}
