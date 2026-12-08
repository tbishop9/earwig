//! Keep the API key in the current Windows user's Credential Manager.

use anyhow::Result;

#[cfg(windows)]
mod platform {
    use std::io;
    use std::ptr;

    use anyhow::{Context, Result};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    const ERROR_NOT_FOUND: i32 = 1168;

    fn target() -> Vec<u16> {
        "Earwig/OpenRouter".encode_utf16().chain([0]).collect()
    }

    pub fn read() -> Result<Option<String>> {
        let mut raw = ptr::null_mut();
        // CredReadW allocates the credential, including its blob, until CredFree.
        if unsafe { CredReadW(target().as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) } == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NOT_FOUND) {
                Ok(None)
            } else {
                Err(error).context("Couldn't read the OpenRouter key from Credential Manager")
            };
        }
        let bytes = unsafe {
            let credential = &*raw;
            let bytes = if credential.CredentialBlobSize == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(
                    credential.CredentialBlob,
                    credential.CredentialBlobSize as usize,
                )
                .to_vec()
            };
            CredFree(raw.cast());
            bytes
        };
        Ok(Some(
            String::from_utf8(bytes).context("Invalid saved OpenRouter key")?,
        ))
    }

    pub fn write(key: &str) -> Result<()> {
        let mut target = target();
        let mut bytes = key.as_bytes().to_vec();
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: bytes.len() as u32,
            CredentialBlob: bytes.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        if unsafe { CredWriteW(&credential, 0) } == 0 {
            return Err(io::Error::last_os_error())
                .context("Couldn't save the OpenRouter key in Credential Manager");
        }
        Ok(())
    }

    pub fn remove() -> Result<()> {
        if unsafe { CredDeleteW(target().as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_NOT_FOUND) {
                return Err(error)
                    .context("Couldn't remove the OpenRouter key from Credential Manager");
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
pub use platform::{read, remove, write};

#[cfg(not(windows))]
pub fn read() -> Result<Option<String>> {
    Ok(None)
}

#[cfg(not(windows))]
pub fn write(_: &str) -> Result<()> {
    anyhow::bail!("OpenRouter key storage requires Windows")
}

#[cfg(not(windows))]
pub fn remove() -> Result<()> {
    Ok(())
}

pub fn set(key: &str) -> Result<()> {
    let key = key.trim();
    if key.is_empty() {
        return remove();
    }
    anyhow::ensure!(
        key.len() <= 512 && key.bytes().all(|c| c.is_ascii_graphic()),
        "Enter a valid OpenRouter API key"
    );
    write(key)
}
