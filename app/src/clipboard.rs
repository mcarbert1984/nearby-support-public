use std::{
    io,
    sync::{
        mpsc::{self, RecvTimeoutError, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

use arboard::{Clipboard, Error};

pub const MAX_TEXT: usize = 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(180);

type WriteRequest = (String, SyncSender<bool>);

enum Snapshot {
    Unknown,
    Empty,
    Text(String),
}

pub struct ClipboardSync {
    changed: Arc<Mutex<Option<String>>>,
    write: SyncSender<WriteRequest>,
}

impl ClipboardSync {
    pub fn start() -> io::Result<Self> {
        let mut system = Clipboard::new().map_err(io::Error::other)?;
        let changed = Arc::new(Mutex::new(None));
        let observed = changed.clone();
        let (write, writes) = mpsc::sync_channel::<WriteRequest>(1);
        thread::Builder::new()
            .name("clipboard-sync".into())
            .spawn(move || {
                // The session starts with an observation only. A prior clipboard value
                // is shared if the user pastes it, or when the clipboard next changes.
                let mut last = match system.get_text() {
                    Ok(value) => Snapshot::Text(value),
                    Err(Error::ContentNotAvailable) => Snapshot::Empty,
                    Err(_) => Snapshot::Unknown,
                };
                loop {
                    match writes.recv_timeout(POLL_INTERVAL) {
                        Ok((value, reply)) => {
                            let success = system.set_text(value.clone()).is_ok();
                            if success {
                                last = Snapshot::Text(value);
                                observed.lock().expect("clipboard state poisoned").take();
                            }
                            let _ = reply.send(success);
                        }
                        Err(RecvTimeoutError::Timeout) => match system.get_text() {
                            Ok(value) if !matches!(&last, Snapshot::Text(previous) if previous == &value) => {
                                if !matches!(&last, Snapshot::Unknown) {
                                    *observed.lock().expect("clipboard state poisoned") =
                                        valid_text(&value).then(|| value.clone());
                                }
                                last = Snapshot::Text(value);
                            }
                            Err(Error::ContentNotAvailable) => {
                                last = Snapshot::Empty;
                                observed.lock().expect("clipboard state poisoned").take();
                            }
                            _ => {}
                        },
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        Ok(Self { changed, write })
    }

    pub fn take_text(&self) -> Option<String> {
        self.changed
            .lock()
            .expect("clipboard state poisoned")
            .take()
    }

    pub fn apply_text(&self, text: String) -> bool {
        let (done, result) = mpsc::sync_channel(1);
        self.write.try_send((text, done)).is_ok()
            && result.recv_timeout(Duration::from_secs(1)).unwrap_or(false)
    }
}

pub fn valid_text(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_TEXT
}
