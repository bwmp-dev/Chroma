use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixListener;
#[cfg(test)]
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::util::log;
use anyhow::{Context, Result, bail};
use chroma_core::Service;

pub enum Bind {
    Listening(Listener),
    AlreadyRunning,
}
pub struct Listener {
    socket: UnixListener,
    _lock: File,
    path: std::path::PathBuf,
}

pub fn bind() -> Result<Bind> {
    bind_at(protocol::socket_path())
}

fn bind_at(path: std::path::PathBuf) -> Result<Bind> {
    let parent = path.parent().context("IPC socket has no directory")?;
    std::fs::create_dir_all(parent)?;
    if std::fs::symlink_metadata(parent)?.uid() != unsafe { libc::geteuid() } {
        bail!("IPC directory belongs to another user");
    }
    if std::fs::symlink_metadata(parent)?.file_type().is_symlink() {
        bail!("IPC directory must not be a symbolic link");
    }
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(parent.join("recorder.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Ok(Bind::AlreadyRunning);
        }
        return Err(error.into());
    }
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_socket() => std::fs::remove_file(&path)?,
        Ok(_) => bail!("IPC socket path is occupied by a regular file"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let socket = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    socket.set_nonblocking(true)?;
    Ok(Bind::Listening(Listener {
        socket,
        _lock: lock,
        path,
    }))
}

impl Listener {
    pub fn serve(self, service: Arc<Service>, stop: Arc<AtomicBool>) -> Result<()> {
        while !stop.load(Ordering::Relaxed) {
            match self.socket.accept() {
                Ok((stream, _)) => {
                    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
                    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
                    let service = service.clone();
                    let writer = stream.try_clone()?;
                    std::thread::spawn(move || {
                        if let Err(error) = service.serve(stream, writer) {
                            log(&format!("ipc: {error:#}"));
                        }
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(25))
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            log(&format!("removing IPC socket: {error}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{Request, read_message, write_message};
    use std::io::BufReader;

    /// Another test may be starting a process, which holds a copy of the released lock until it
    /// runs its own program.
    fn bind_released(path: &std::path::Path) -> Result<Bind> {
        let started = std::time::Instant::now();
        loop {
            match bind_at(path.into()) {
                Ok(Bind::AlreadyRunning) if started.elapsed() < Duration::from_secs(5) => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                result => return result,
            }
        }
    }

    #[test]
    fn claims_a_private_socket_and_recovers_stale_sockets_without_removing_files() {
        let directory =
            std::env::temp_dir().join(format!("chroma-ipc-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("recorder.sock");
        let first = match bind_at(path.clone()).unwrap() {
            Bind::Listening(listener) => listener,
            Bind::AlreadyRunning => panic!("unexpected recorder"),
        };
        assert!(matches!(
            bind_at(path.clone()).unwrap(),
            Bind::AlreadyRunning
        ));
        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mut stream = UnixStream::connect(&path).unwrap();
        write_message(&mut stream, &Request::Status).unwrap();
        let (accepted, _) = first.socket.accept().unwrap();
        assert!(matches!(
            read_message::<Request>(&mut BufReader::new(accepted)).unwrap(),
            Some(Request::Status)
        ));
        drop(first);
        assert!(!path.exists());
        drop(UnixListener::bind(&path).unwrap());
        let recovered = bind_released(&path).unwrap();
        assert!(matches!(recovered, Bind::Listening(_)));
        drop(recovered);
        std::fs::write(&path, "preserve this file").unwrap();
        assert!(bind_released(&path).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "preserve this file"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}
