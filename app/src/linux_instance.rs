use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io,
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{ensure, Result};
use rustix::{
    fs::{flock, FlockOperation},
    io::Errno,
};

pub struct Instance {
    _lock: File,
    socket: PathBuf,
    listener: Option<UnixListener>,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Instance {
    pub fn acquire() -> Result<Option<Self>> {
        let directory = match std::env::var_os("XDG_RUNTIME_DIR").filter(|path| !path.is_empty()) {
            Some(path) => PathBuf::from(path).join("nearby-support"),
            None => crate::settings::config_dir()?.join("runtime"),
        };
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)?;
        ensure!(
            directory.symlink_metadata()?.is_dir()
                && directory.metadata()?.permissions().mode() & 0o077 == 0,
            "Nearby Support needs a private directory for desktop activation."
        );
        let socket = directory.join("activate.sock");
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(directory.join("desktop.lock"))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match flock(&lock, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => break,
                Err(Errno::WOULDBLOCK) => {
                    if UnixStream::connect(&socket).is_ok() {
                        return Ok(None);
                    }
                    ensure!(
                        Instant::now() < deadline,
                        "Could not reopen the existing Nearby Support window."
                    );
                    thread::sleep(Duration::from_millis(50));
                }
                Err(Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        match fs::remove_file(&socket) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let listener = UnixListener::bind(&socket)?;
        listener.set_nonblocking(true)?;
        Ok(Some(Self {
            _lock: lock,
            socket,
            listener: Some(listener),
            stopping: Arc::new(AtomicBool::new(false)),
            worker: None,
        }))
    }

    pub fn listen(&mut self, reopen: impl Fn() + Send + 'static) -> io::Result<()> {
        let Some(listener) = self.listener.take() else {
            return Ok(());
        };
        let stopping = self.stopping.clone();
        self.worker = Some(
            thread::Builder::new()
                .name("desktop-activation".into())
                .spawn(move || {
                    while !stopping.load(Relaxed) {
                        match listener.accept() {
                            Ok(_) => reopen(),
                            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                thread::park_timeout(Duration::from_millis(150));
                            }
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                            Err(error) => {
                                eprintln!(
                                    "Could not listen for Nearby Support activation: {error}"
                                );
                                break;
                            }
                        }
                    }
                })?,
        );
        Ok(())
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.stopping.store(true, Relaxed);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
        let _ = fs::remove_file(&self.socket);
    }
}
