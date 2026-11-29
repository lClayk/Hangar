//! API key secrets in Windows Credential Manager, one generic credential per key id
//! (target `Hangar/key/<id>`). Tests use `HangarTest/key/<id>` so they never touch real entries.

use std::fmt;

use zeroize::Zeroize;

/// An Open Cloud API key. Debug is redacted, there is no Display or Serialize, and the memory is
/// zeroed on drop. Only this crate reads the secret, to send it to Roblox or the credential store.
pub struct ApiKey(String);

impl ApiKey {
    /// Wraps a pasted key, trimming the whitespace a paste tends to carry.
    pub fn new(secret: impl Into<String>) -> Self {
        let mut secret = secret.into();
        let trimmed = secret.trim();
        if trimmed.len() == secret.len() {
            return ApiKey(secret);
        }
        let key = ApiKey(trimmed.to_owned());
        secret.zeroize();
        key
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(redacted)")
    }
}

impl Drop for ApiKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretError {
    /// The key id is empty or contains a NUL.
    InvalidId,
    /// The stored secret is not UTF-8, so something else wrote it.
    Corrupt,
    /// Credential Manager failed with this HRESULT.
    Os(i32),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretError::InvalidId => f.write_str("Invalid key id"),
            SecretError::Corrupt => f.write_str("The stored key is unreadable"),
            SecretError::Os(code) => write!(f, "Credential Manager error 0x{code:08X}"),
        }
    }
}

impl std::error::Error for SecretError {}

const PREFIX: &str = if cfg!(test) { "HangarTest/key/" } else { "Hangar/key/" };

#[cfg(windows)]
pub use windows_store::{delete, load, store};

#[cfg(windows)]
mod windows_store {
    use std::ptr;

    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
    };
    use windows::core::{PCWSTR, PWSTR};
    use zeroize::Zeroize;

    use super::{ApiKey, PREFIX, SecretError};

    fn target(id: &str) -> Result<Vec<u16>, SecretError> {
        if id.is_empty() || id.contains('\0') {
            return Err(SecretError::InvalidId);
        }
        Ok(format!("{PREFIX}{id}").encode_utf16().chain([0]).collect())
    }

    fn os(error: windows::core::Error) -> SecretError {
        SecretError::Os(error.code().0)
    }

    /// Saves `key` under `id`, replacing any secret already there.
    pub fn store(id: &str, key: &ApiKey) -> Result<(), SecretError> {
        let mut target = target(id)?;
        let secret = key.expose().as_bytes();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_mut_ptr()),
            CredentialBlobSize: secret.len() as u32,
            // CredWriteW only reads the blob; the field is `*mut` because the struct is shared with CredReadW.
            CredentialBlob: secret.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        unsafe { CredWriteW(&credential, 0) }.map_err(os)
    }

    /// The key saved under `id`, or `None` when there is none.
    pub fn load(id: &str) -> Result<Option<ApiKey>, SecretError> {
        let target = target(id)?;
        let mut credential: *mut CREDENTIALW = ptr::null_mut();
        match unsafe { CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut credential) } {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
            Err(error) => return Err(os(error)),
        }
        // Copy the blob out, then wipe Windows' copy before freeing it.
        let bytes = unsafe {
            let blob = (*credential).CredentialBlob;
            let size = (*credential).CredentialBlobSize as usize;
            let bytes = if blob.is_null() { Vec::new() } else { std::slice::from_raw_parts(blob, size).to_vec() };
            if !blob.is_null() {
                ptr::write_bytes(blob, 0, size);
            }
            CredFree(credential.cast());
            bytes
        };
        match String::from_utf8(bytes) {
            Ok(secret) => Ok(Some(ApiKey(secret))),
            Err(error) => {
                error.into_bytes().zeroize();
                Err(SecretError::Corrupt)
            }
        }
    }

    /// Removes the key saved under `id`. Removing a missing key is not an error.
    pub fn delete(id: &str) -> Result<(), SecretError> {
        let target = target(id)?;
        match unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) } {
            Err(error) if error.code() != ERROR_NOT_FOUND.to_hresult() => Err(os(error)),
            _ => Ok(()),
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn store_load_replace_delete() {
        // Removes the test entry even when an assert fails.
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = delete(&self.0);
            }
        }
        let id = format!("roundtrip-{}", std::process::id());
        let _cleanup = Cleanup(id.clone());
        assert!(load(&id).unwrap().is_none());

        store(&id, &ApiKey::new("FAKE-KEY-ONE")).unwrap();
        store(&id, &ApiKey::new("  FAKE-KEY-TWO\n")).unwrap();
        assert_eq!(load(&id).unwrap().unwrap().expose(), "FAKE-KEY-TWO");

        delete(&id).unwrap();
        assert!(load(&id).unwrap().is_none());
        delete(&id).unwrap();
        assert_eq!(store("", &ApiKey::new("FAKE")), Err(SecretError::InvalidId));
    }
}
