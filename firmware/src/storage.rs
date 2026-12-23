//! Permanent storage in the flash area `nvs`.
use anyhow::Result;
use esp_idf_svc::{
    handle::RawHandle,
    nvs::{EspDefaultNvs, EspDefaultNvsPartition, NvsDataType},
    sys::{esp, nvs_commit, nvs_set_blob},
};
use zaehlerfunk::storage::{Storage, StorageError};

#[cfg(not(feature = "test-storage"))]
const NAMESPACE: &str = "meter_gateway";
#[cfg(feature = "test-storage")]
const NAMESPACE: &str = "gateway_test";

pub struct Flash(std::sync::Mutex<EspDefaultNvs>);

impl Flash {
    pub fn open() -> Result<Self> {
        // `false`: a damaged area is reported and never erased, it holds the keys.
        let flash = EspDefaultNvs::new(EspDefaultNvsPartition::take_with(false)?, NAMESPACE, true)?;
        #[cfg(feature = "erase-test-storage")]
        {
            flash.erase_all()?;
            log::info!("Test storage erased");
        }
        Ok(Self(flash.into()))
    }
}

impl Storage for Flash {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let flash = zaehlerfunk::lock(&self.0);
        let Some(length) = flash.blob_len(name).map_err(|_| StorageError)? else { return Ok(None) };
        let mut value = vec![0; length];
        let read = flash.get_blob(name, &mut value).map_err(|_| StorageError)?.map(<[u8]>::len);
        value.truncate(read.unwrap_or_default());
        Ok(Some(value))
    }

    fn save(&self, name: &str, value: &[u8]) -> Result<(), StorageError> {
        let flash = zaehlerfunk::lock(&self.0);
        if value.is_empty() {
            return flash.remove(name).map(|_| ()).map_err(|_| StorageError);
        }
        let name = std::ffi::CString::new(name).map_err(|_| StorageError)?;
        // `EspNvs::set_blob` erases the old value first, so a power cut could lose the password and
        // the board would look like new. The plain call replaces the value in one step.
        // SAFETY: the handle is open as long as `flash`, name and value outlive the calls.
        esp!(unsafe { nvs_set_blob(flash.handle(), name.as_ptr(), value.as_ptr().cast(), value.len()) }).map_err(|_| StorageError)?;
        // SAFETY: as above.
        esp!(unsafe { nvs_commit(flash.handle()) }).map_err(|_| StorageError)
    }

    fn names(&self) -> Result<Vec<String>, StorageError> {
        let flash = zaehlerfunk::lock(&self.0);
        let mut keys = flash.keys(Some(NvsDataType::Blob)).map_err(|_| StorageError)?;
        let mut names = Vec::new();
        while let Some((name, _)) = keys.next_key() {
            names.push(name.to_owned());
        }
        Ok(names)
    }
}
