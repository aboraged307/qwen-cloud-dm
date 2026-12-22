//! Durable local metadata: computed SHA-256 hashes for files whose provider
//! did not supply a verifiable hash, so future integrity checks are possible.
//! Stored as JSON next to the download state (never credentials).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Default)]
pub struct MetadataStore {
    path: PathBuf,
    cache: Mutex<HashMap<String, String>>,
}

impl MetadataStore {
    pub fn open(path: impl Into<PathBuf>) -> std::io::Result<Self> {
        let path = path.into();
        let cache = if path.exists() {
            let data = std::fs::read_to_string(&path)?;
            serde_json::from_str(&data).unwrap_or_default()
        } else {
            HashMap::new()
        };
        Ok(Self { path, cache: Mutex::new(cache) })
    }

    pub fn record(&self, file: &Path, sha256: &str) -> std::io::Result<()> {
        let mut cache = self.cache.lock().unwrap();
        cache.insert(file.to_string_lossy().into_owned(), sha256.to_string());
        let data = serde_json::to_string_pretty(&*cache)?;
        std::fs::write(&self.path, data)
    }

    pub fn lookup(&self, file: &Path) -> Option<String> {
        self.cache.lock().unwrap().get(&file.to_string_lossy().into_owned()).cloned()
    }
}
