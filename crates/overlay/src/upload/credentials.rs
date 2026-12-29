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
    save(b"synthetic-test-only".to_vec()).unwrap();
    let loaded = load();
    forget().unwrap();
    assert_eq!(loaded.unwrap().unwrap(), "synthetic-test-only");
    assert!(load().unwrap().is_none());
}

pub(super) fn save(mut bytes: Vec<u8>) -> Result<()> {
    ensure!(
        bytes.len() <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize,
        "The uploader's key and settings are too long to save."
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
        "Could not save the uploader in Windows Credential Manager."
    );
    Ok(())
}

pub(super) fn load() -> Result<Option<String>> {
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
            Err(anyhow!("The saved uploader is empty."))
        } else {
            let bytes = std::slice::from_raw_parts_mut(
                (*entry).CredentialBlob,
                (*entry).CredentialBlobSize as usize,
            );
            let result = std::str::from_utf8(bytes)
                .map(str::to_owned)
                .map_err(|_| anyhow!("The saved uploader is damaged. Connect it again."));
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
            "Could not remove the uploader from Windows Credential Manager."
        );
    }
    Ok(())
}
