//! Permanent storage. Existing boards must keep their settings, so the format stays.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StorageError;

pub trait Storage: Send + Sync {
    /// `None` when nothing is stored under this name.
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, StorageError>;
    /// An empty value removes the entry.
    fn save(&self, name: &str, value: &[u8]) -> Result<(), StorageError>;
    fn names(&self) -> Result<Vec<String>, StorageError>;
}

/// Keeps everything in memory; for tests.
#[derive(Default)]
pub struct MemoryStorage {
    pub entries: std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>,
    pub broken: std::sync::atomic::AtomicBool,
}

impl MemoryStorage {
    fn check(&self) -> Result<(), StorageError> {
        if self.broken.load(std::sync::atomic::Ordering::Relaxed) { Err(StorageError) } else { Ok(()) }
    }
}

impl Storage for MemoryStorage {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.check()?;
        Ok(crate::lock(&self.entries).get(name).cloned())
    }

    fn save(&self, name: &str, value: &[u8]) -> Result<(), StorageError> {
        self.check()?;
        let mut entries = crate::lock(&self.entries);
        if value.is_empty() {
            entries.remove(name)
        } else {
            entries.insert(name.into(), value.into())
        };
        Ok(())
    }

    fn names(&self) -> Result<Vec<String>, StorageError> {
        self.check()?;
        Ok(crate::lock(&self.entries).keys().cloned().collect())
    }
}
