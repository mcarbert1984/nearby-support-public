use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

pub(crate) fn config_dir() -> Result<PathBuf> {
    let base = if cfg!(windows) {
        env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env::var_os("HOME").map(|path| PathBuf::from(path).join(".config")))
    };
    Ok(base
        .context("Could not find the user settings directory.")?
        .join("Nearby Support"))
}

pub(crate) fn read_file(name: &str) -> Option<String> {
    fs::read_to_string(config_dir().ok()?.join(name)).ok()
}

pub(crate) fn save_file(name: &str, data: &[u8]) -> Result<()> {
    write_settings(&config_dir()?.join(name), data)
}

pub(crate) fn write_settings(path: &Path, data: &[u8]) -> Result<()> {
    let directory = path.parent().context("No settings directory.")?;
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(data)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .context("Could not save Nearby Support settings.")?;
    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
const START_IN_TRAY_FILE: &str = "start-in-tray.txt";

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn start_in_tray() -> bool {
    read_file(START_IN_TRAY_FILE).as_deref().map(str::trim) != Some("false")
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn save_start_in_tray(enabled: bool) -> Result<()> {
    save_file(START_IN_TRAY_FILE, if enabled { b"true" } else { b"false" })
}
