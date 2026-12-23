use std::{
    io::{Read, Write},
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use eframe::egui;
use nearby_support::{
    relay_protocol::OK,
    update_protocol::{Release, Version},
};
use ring::digest;
use tempfile::NamedTempFile;

const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
#[cfg(target_os = "linux")]
use nearby_support::relay_protocol::{
    CHECK_LINUX_UPDATE as CHECK_UPDATE, DOWNLOAD_LINUX_UPDATE as DOWNLOAD_UPDATE,
};
#[cfg(windows)]
use nearby_support::relay_protocol::{
    CHECK_WINDOWS_UPDATE as CHECK_UPDATE, DOWNLOAD_WINDOWS_UPDATE as DOWNLOAD_UPDATE,
};
#[cfg(windows)]
const INSTALLER_NAME: &str = "Nearby-Support-Setup-x64.exe";
#[cfg(target_os = "linux")]
const INSTALLER_NAME: &str = "nearby-support-amd64.deb";
#[cfg(windows)]
const INSTALLER_MAGIC: &[u8] = b"MZ";
#[cfg(target_os = "linux")]
const INSTALLER_MAGIC: &[u8] = b"!<arch>\n";

#[cfg(target_os = "linux")]
#[path = "updates_linux.rs"]
mod linux;

enum Outcome {
    Checked(Option<Release>),
    Downloaded(NamedTempFile, Release),
}

pub struct Updates {
    next_check: Instant,
    pending: Option<Receiver<Result<Outcome>>>,
    available: Option<Release>,
    ready: Option<(NamedTempFile, Release)>,
    prompt: bool,
    report_check: bool,
    downloading: bool,
    pub closing: bool,
    status: String,
}

impl Default for Updates {
    fn default() -> Self {
        Self {
            next_check: Instant::now(),
            pending: None,
            available: None,
            ready: None,
            prompt: false,
            report_check: false,
            downloading: false,
            closing: false,
            status: String::new(),
        }
    }
}

impl Updates {
    fn start(
        &mut self,
        ctx: &egui::Context,
        task: impl FnOnce() -> Result<Outcome> + Send + 'static,
    ) {
        let (send, receive) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = send.send(task());
            ctx.request_repaint();
        });
        self.pending = Some(receive);
    }

    fn check(&mut self, ctx: &egui::Context, manual: bool) {
        self.next_check = Instant::now() + CHECK_INTERVAL;
        self.report_check = manual;
        if manual {
            self.status = "Checking the relay for updates…".into();
        }
        self.start(ctx, || {
            let mut stream = crate::session::connect_for_update()?;
            stream.write_all(&[CHECK_UPDATE])?;
            stream.flush()?;
            let mut status = [0];
            stream.read_exact(&mut status)?;
            if status[0] == 0 {
                return Ok(Outcome::Checked(None));
            }
            ensure!(
                status[0] == OK,
                "The relay returned an invalid update response."
            );
            let release = Release::read_from(&mut stream)?;
            let current: Version = env!("CARGO_PKG_VERSION").parse()?;
            Ok(Outcome::Checked(
                (release.version > current).then_some(release),
            ))
        });
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some(pending) = &self.pending {
            let outcome = match pending.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    Err(anyhow::anyhow!("The update check ended unexpectedly."))
                }
            };
            self.pending = None;
            let downloading = std::mem::take(&mut self.downloading);
            match outcome {
                Ok(Outcome::Checked(release)) => {
                    self.prompt =
                        release.is_some() && (self.report_check || release != self.available);
                    self.available = release;
                    self.status = match release {
                        Some(release) => format!("Version {} is available.", release.version),
                        None if self.report_check => "No newer release is available.".into(),
                        None => String::new(),
                    };
                }
                Ok(Outcome::Downloaded(installer, release)) => {
                    self.ready = Some((installer, release));
                    self.status =
                        "The installer is ready. Setup starts when the support session ends."
                            .into();
                }
                Err(error) if self.report_check => {
                    self.status = error.to_string();
                    self.prompt = downloading;
                }
                Err(_) => {}
            }
        }
        if self.ready.is_none() && Instant::now() >= self.next_check {
            self.check(ctx, false);
        }
        ctx.request_repaint_after(
            self.next_check
                .saturating_duration_since(Instant::now())
                .max(Duration::from_secs(1)),
        );
    }

    pub fn controls(&mut self, ui: &mut egui::Ui) {
        if !self.status.is_empty() {
            ui.label(&self.status);
        }
        ui.horizontal(|ui| {
            let idle = self.ready.is_none() && self.pending.is_none();
            if ui
                .add_enabled(idle, egui::Button::new("Check for updates"))
                .clicked()
            {
                self.check(ui.ctx(), true);
            }
            if let Some(release) = self.available.filter(|_| idle) {
                if ui.add(crate::primary("Update")).clicked() {
                    self.download(ui.ctx(), release);
                }
            }
        });
    }

    pub fn show_prompt(&mut self, ctx: &egui::Context) {
        if self.downloading {
            egui::Modal::new(egui::Id::new("relay update download")).show(ctx, |ui| {
                ui.spinner();
                ui.label(&self.status);
            });
            return;
        }
        let Some(release) = self
            .available
            .filter(|_| self.prompt && self.pending.is_none())
        else {
            return;
        };
        let dialog = egui::Modal::new(egui::Id::new("relay update")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading("Nearby Support update available");
            ui.label(format!(
                "Version {} is available. Update downloads and opens the installer.",
                release.version
            ));
            if !self.status.starts_with("Version ") && !self.status.is_empty() {
                ui.label(&self.status);
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                (
                    ui.add(crate::primary("Update")).clicked(),
                    ui.button("Later").clicked(),
                )
            })
            .inner
        });
        if dialog.inner.0 {
            self.download(ctx, release);
        } else if dialog.inner.1 || dialog.should_close() {
            self.prompt = false;
        }
    }

    fn download(&mut self, ctx: &egui::Context, release: Release) {
        self.prompt = false;
        self.report_check = true;
        self.downloading = true;
        self.status = format!("Downloading Nearby Support {}…", release.version);
        self.start(ctx, move || {
            let mut stream = crate::session::connect_for_update()?;
            stream.write_all(&[DOWNLOAD_UPDATE])?;
            release.write_to(&mut stream)?;
            stream.flush()?;
            let mut status = [0];
            stream.read_exact(&mut status)?;
            ensure!(
                status[0] == OK,
                "The installer is unavailable. Check for updates and try again."
            );
            let folder = crate::settings::config_dir()?.join("updates");
            std::fs::create_dir_all(&folder)?;
            let installer = NamedTempFile::new_in(folder)?;
            receive_installer(stream, installer, release)
                .map(|installer| Outcome::Downloaded(installer, release))
        });
    }

    pub fn launch_if_ready(&mut self) -> bool {
        let Some((installer, release)) = self.ready.take() else {
            return false;
        };
        let result = (|| -> Result<()> {
            let path = installer.path().with_file_name(INSTALLER_NAME);
            let saved = installer
                .persist(&path)
                .context("Could not save the verified installer.")?;
            drop(saved);
            open_installer(&path, release)
        })();
        match result {
            Ok(()) => {
                self.closing = true;
                true
            }
            Err(error) => {
                self.status = error.to_string();
                self.prompt = true;
                false
            }
        }
    }
}

#[cfg(windows)]
fn open_installer(path: &Path, _release: Release) -> Result<()> {
    use std::{os::windows::ffi::OsStrExt, ptr::null};
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

    ensure!(path.is_absolute(), "The installer path must be absolute.");
    let mut zone_path = path.as_os_str().to_os_string();
    zone_path.push(":Zone.Identifier");
    std::fs::write(zone_path, b"[ZoneTransfer]\r\nZoneId=3\r\n")
        .context("Could not mark the installer as a download.")?;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: The absolute installer path is a live, NUL-terminated UTF-16 buffer.
    // The other arguments are documented optional pointers, and no pointer outlives the call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            null(),
            path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    ensure!(
        result > 32,
        "Windows did not start the installer (code {result})."
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn open_installer(path: &Path, release: Release) -> Result<()> {
    linux::open_installer(path, release.version)
}

fn receive_installer(
    mut stream: impl Read,
    mut installer: NamedTempFile,
    release: Release,
) -> Result<NamedTempFile> {
    let mut remaining = release.size;
    let mut checksum = digest::Context::new(&digest::SHA256);
    let mut buffer = [0; 16 * 1024];
    while remaining > 0 {
        let length = buffer.len().min(remaining as usize);
        stream
            .read_exact(&mut buffer[..length])
            .context("The installer download was interrupted.")?;
        if remaining == release.size {
            ensure!(
                buffer[..length].starts_with(INSTALLER_MAGIC),
                "The relay did not provide the expected installer format."
            );
        }
        checksum.update(&buffer[..length]);
        installer.write_all(&buffer[..length])?;
        remaining -= length as u64;
    }
    ensure!(
        checksum.finish().as_ref() == release.sha256,
        "The installer checksum did not match the relay release."
    );
    installer.as_file().sync_all()?;
    Ok(installer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_accepts_only_the_complete_verified_installer() {
        let bytes = [INSTALLER_MAGIC, b"test payload"].concat();
        let release = Release {
            version: "0.2.10".parse().unwrap(),
            size: bytes.len() as u64,
            sha256: digest::digest(&digest::SHA256, &bytes)
                .as_ref()
                .try_into()
                .unwrap(),
        };
        assert!(release.version > "0.2.9".parse().unwrap());
        let installer =
            receive_installer(bytes.as_slice(), NamedTempFile::new().unwrap(), release).unwrap();
        assert_eq!(std::fs::read(installer.path()).unwrap(), bytes);
        assert!(receive_installer(
            &bytes[..bytes.len() - 1],
            NamedTempFile::new().unwrap(),
            release
        )
        .is_err());
        let mut changed = bytes.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(
            receive_installer(changed.as_slice(), NamedTempFile::new().unwrap(), release).is_err()
        );
    }
}
