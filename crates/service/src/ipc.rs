use std::fs::File;
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::sync::Arc;
use std::thread;

use anyhow::{Result, anyhow};
use chroma_core::Service;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE,
    LocalFree,
};
use windows::Win32::Security::{
    Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
    PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::*;
use windows::core::HSTRING;

use crate::util::log;

pub const WM_CONFIG_CHANGED: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

pub enum Bind {
    Listening(Listener),
    AlreadyRunning,
}

pub struct Listener {
    first: HANDLE,
}

// A pipe HANDLE is a process-wide kernel handle; it is only ever used by one thread at a time.
unsafe impl Send for Listener {}

fn create_instance(first: bool) -> windows::core::Result<HANDLE> {
    let mut open_mode = PIPE_ACCESS_DUPLEX;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    // Only the owner may read screen pixels, write commands or create more instances.
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            windows::core::w!("D:P(A;;GA;;;OW)"),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?
    };
    let security = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    let handle = unsafe {
        CreateNamedPipeW(
            &HSTRING::from(protocol::PIPE_NAME),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            Some(&security),
        )
    };
    let result = if handle == INVALID_HANDLE_VALUE {
        Err(windows::core::Error::from_win32())
    } else {
        Ok(handle)
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
    }
    result
}

/// Claims the pipe name; a second recorder instance finds it taken and exits.
pub fn bind() -> Result<Bind> {
    match create_instance(true) {
        Ok(first) => Ok(Bind::Listening(Listener { first })),
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => Ok(Bind::AlreadyRunning),
        Err(e) => Err(anyhow!("creating IPC pipe: {e}")),
    }
}

impl Listener {
    pub fn serve(self, service: Arc<Service>) {
        let mut next = Some(self.first);
        loop {
            let handle = match next.take().map_or_else(|| create_instance(false), Ok) {
                Ok(handle) => handle,
                Err(e) => {
                    log(&format!("ipc: creating pipe instance failed: {e}"));
                    return;
                }
            };
            match unsafe { ConnectNamedPipe(handle, None) } {
                Err(e) if e.code() != ERROR_PIPE_CONNECTED.to_hresult() => {
                    log(&format!("ipc: connect failed: {e}"));
                    let _ = unsafe { CloseHandle(handle) };
                    continue;
                }
                _ => {}
            }
            let service = service.clone();
            // The File takes ownership of the handle and closes it when the client is done.
            let pipe = unsafe { File::from_raw_handle(handle.0 as RawHandle) };
            thread::spawn(move || {
                if let Err(e) = pipe
                    .try_clone()
                    .and_then(|writer| service.serve(pipe, writer))
                {
                    log(&format!("ipc: client error: {e}"));
                }
            });
        }
    }
}
