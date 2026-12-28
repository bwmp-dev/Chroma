use super::*;
use windows_sys::Win32::{
    Foundation::{ERROR_NOT_FOUND, GetLastError},
    Security::Credentials::*,
};

#[cfg(test)]
const TARGET: *const u16 = windows_sys::core::w!("Chroma-test/twink.forsale/credential-roundtrip");
#[cfg(not(test))]
const TARGET: *const u16 = windows_sys::core::w!("Chroma/twink.forsale");

#[test]
fn temporary_test_key_round_trips_and_is_forgotten() {
    assert!(load().unwrap().is_none());
    let header = bearer("Bearer synthetic-test-only").unwrap();
    save(&header).unwrap();
    let loaded = load();
    forget().unwrap();
    let loaded = loaded.unwrap().unwrap();
    assert!(loaded.is_sensitive());
    assert_eq!(loaded, header);
    assert!(load().unwrap().is_none());
}

pub(super) fn save(header: &HeaderValue) -> Result<()> {
    let mut bytes = header.as_bytes().to_vec();
    ensure!(
        bytes.len() <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize,
        "The API key is too long."
    );
    let entry = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: TARGET.cast_mut(),
        UserName: windows_sys::core::w!("Chroma").cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        CredentialBlob: bytes.as_mut_ptr(),
        CredentialBlobSize: bytes.len() as u32,
        ..Default::default()
    };
    let saved = unsafe { CredWriteW(&entry, 0) };
    bytes.fill(0);
    ensure!(
        saved != 0,
        "Could not save the key in Windows Credential Manager."
    );
    Ok(())
}

pub(super) fn load() -> Result<Option<HeaderValue>> {
    let mut entry = std::ptr::null_mut();
    unsafe {
        if CredReadW(TARGET, CRED_TYPE_GENERIC, 0, &mut entry) == 0 {
            ensure!(
                GetLastError() == ERROR_NOT_FOUND,
                "Could not access Windows Credential Manager."
            );
            return Ok(None);
        }
        // The credential and its blob are owned by one CredReadW allocation.
        let result = if (*entry).CredentialBlob.is_null() {
            Err(anyhow!("The saved twink.forsale key is empty."))
        } else {
            let bytes = std::slice::from_raw_parts_mut(
                (*entry).CredentialBlob,
                (*entry).CredentialBlobSize as usize,
            );
            let result = bearer(std::str::from_utf8(bytes).unwrap_or_default());
            bytes.fill(0);
            result
        };
        CredFree(entry.cast());
        result.map(Some)
    }
}

pub(super) fn forget() -> Result<()> {
    unsafe {
        ensure!(
            CredDeleteW(TARGET, CRED_TYPE_GENERIC, 0) != 0 || GetLastError() == ERROR_NOT_FOUND,
            "Could not remove the key from Windows Credential Manager."
        );
    }
    Ok(())
}
