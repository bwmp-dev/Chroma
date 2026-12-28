use anyhow::{Context, Result, ensure};
use std::{
    mem::{ManuallyDrop, size_of},
    sync::mpsc,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_NO_MORE_FILES},
        Media::Audio::*,
        System::{
            Com::{
                BLOB,
                StructuredStorage::{
                    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
                },
            },
            Diagnostics::ToolHelp::*,
            RemoteDesktop::ProcessIdToSessionId,
            Variant::VT_BLOB,
        },
    },
    core::{HRESULT, Interface, Ref, implement},
};

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

pub fn activate(pid: u32, exclude: bool) -> Result<IAudioClient> {
    ensure!(pid != 0, "Missing process ID");
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: if exclude {
                    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                } else {
                    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                },
            },
        },
    };
    // The blob borrows the activation parameters. PropVariantClear would free stack memory.
    let blob = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: std::ptr::from_mut(&mut params).cast(),
                    },
                },
                ..Default::default()
            }),
        },
    });
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Completion(tx).into();
    unsafe {
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*blob),
            &handler,
        )?;
        rx.recv_timeout(Duration::from_secs(2))
            .context("audio activation timed out")?;
        let mut code = HRESULT::default();
        let mut object = None;
        operation.GetActivateResult(&mut code, &mut object)?;
        code.ok()?;
        Ok(object.context("missing process audio client")?.cast()?)
    }
}

fn session(pid: u32) -> Option<u32> {
    let mut id = 0;
    unsafe { ProcessIdToSessionId(pid, &mut id).ok()? };
    Some(id)
}

// One process tree covers Chromium's renderer and audio children. Do not choose
// an arbitrary instance when several unrelated roots share an executable name.
fn root(matches: &[(u32, u32)]) -> Option<u32> {
    let mut roots = matches
        .iter()
        .filter(|(_, parent)| !matches.iter().any(|(pid, _)| pid == parent));
    let pid = roots.next()?.0;
    roots.next().is_none().then_some(pid)
}

pub fn find(exe: &str) -> Result<Option<u32>> {
    let current = session(std::process::id()).context("missing session")?;
    let mut matches = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut item = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut next = Process32FirstW(snapshot, &mut item);
        while next.is_ok() {
            let end = item
                .szExeFile
                .iter()
                .position(|c| *c == 0)
                .unwrap_or(item.szExeFile.len());
            if String::from_utf16_lossy(&item.szExeFile[..end]).eq_ignore_ascii_case(exe)
                && session(item.th32ProcessID) == Some(current)
            {
                matches.push((item.th32ProcessID, item.th32ParentProcessID));
            }
            next = Process32NextW(snapshot, &mut item);
        }
        CloseHandle(snapshot)?;
        if let Err(e) = next
            && e.code() != ERROR_NO_MORE_FILES.to_hresult()
        {
            return Err(e.into());
        }
    }
    Ok(root(&matches))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selects_one_tree_and_rejects_ambiguous_instances() {
        assert_eq!(root(&[(12, 11), (11, 10), (10, 2)]), Some(10));
        assert_eq!(root(&[(12, 11), (10, 2)]), None);
        assert_eq!(root(&[]), None);
    }
}
