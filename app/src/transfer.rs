use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};

pub const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_NAME_BYTES: usize = 240;

pub struct Attachment {
    pub name: String,
    pub content: Vec<u8>,
}

impl Attachment {
    pub fn load(path: &Path) -> Result<Self> {
        let mut file = File::open(path).context("Could not open the selected file.")?;
        let information = file.metadata()?;
        ensure!(
            information.is_file() && information.len() <= MAX_BYTES as u64,
            "Choose a file of 16 MB or less."
        );
        let name = path
            .file_name()
            .and_then(OsStr::to_str)
            .context("This file name is not supported.")?;
        ensure!(valid_name(name), "This file name is not supported.");
        let mut content = Vec::new();
        Read::by_ref(&mut file)
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut content)?;
        ensure!(
            content.len() <= MAX_BYTES,
            "Choose a file of 16 MB or less."
        );
        Ok(Self {
            name: name.into(),
            content,
        })
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .context("Could not create that file. Choose a new name or location.")?;
        if let Err(error) = file.write_all(&self.content) {
            drop(file);
            let _ = std::fs::remove_file(path);
            return Err(error).context("Could not save the file.");
        }
        Ok(())
    }
}

pub fn send(stream: &mut impl Write, attachment: Option<Attachment>) -> Result<()> {
    if let Some(attachment) = attachment {
        let name = attachment.name.as_bytes();
        stream.write_all(&(name.len() as u16).to_be_bytes())?;
        stream.write_all(&(attachment.content.len() as u32).to_be_bytes())?;
        stream.write_all(name)?;
        stream.write_all(&attachment.content)?;
    } else {
        stream.write_all(&[0, 0])?;
    }
    Ok(())
}

pub enum Received {
    NoFile,
    Busy,
    Staged(Attachment),
}

pub fn receive(stream: &mut impl Read, available: bool) -> Result<Received> {
    let mut name_size = [0; 2];
    stream.read_exact(&mut name_size)?;
    let name_size = u16::from_be_bytes(name_size) as usize;
    if name_size == 0 {
        return Ok(Received::NoFile);
    }
    ensure!(
        name_size <= MAX_NAME_BYTES,
        "The other PC sent an invalid file name."
    );
    let mut size = [0; 4];
    stream.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    ensure!(size <= MAX_BYTES, "The other PC sent an oversized file.");
    let mut bytes = vec![0; name_size];
    stream.read_exact(&mut bytes)?;
    let name = String::from_utf8(bytes)?;
    ensure!(valid_name(&name), "The other PC sent an invalid file name.");
    if !available {
        let copied = io::copy(&mut stream.take(size as u64), &mut io::sink())?;
        ensure!(copied == size as u64, "The file transfer ended early.");
        return Ok(Received::Busy);
    }
    let mut content = vec![0; size];
    stream.read_exact(&mut content)?;
    Ok(Received::Staged(Attachment { name, content }))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && !matches!(name, "." | "..")
        && !name
            .chars()
            .any(|c| c.is_control() || "\\/<>:\"|?*".contains(c))
}

#[cfg(windows)]
pub fn choose(save_as: Option<&str>) -> Result<Option<PathBuf>> {
    use std::{
        ffi::OsString,
        mem::{size_of, zeroed},
        os::windows::ffi::{OsStrExt, OsStringExt},
    };
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let mut buffer = vec![0u16; 32768];
    if let Some(name) = save_as {
        for (target, character) in buffer.iter_mut().zip(OsStr::new(name).encode_wide()) {
            *target = character;
        }
    }
    let filter: Vec<u16> = "All files\0*.*\0\0".encode_utf16().collect();
    unsafe {
        let mut dialog: OPENFILENAMEW = zeroed();
        dialog.lStructSize = size_of::<OPENFILENAMEW>() as u32;
        dialog.lpstrFilter = filter.as_ptr();
        dialog.lpstrFile = buffer.as_mut_ptr();
        dialog.nMaxFile = buffer.len() as u32;
        dialog.Flags = OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_NODEREFERENCELINKS;
        let result = if save_as.is_some() {
            GetSaveFileNameW(&mut dialog)
        } else {
            dialog.Flags |= OFN_FILEMUSTEXIST;
            GetOpenFileNameW(&mut dialog)
        };
        if result == 0 {
            if CommDlgExtendedError() != 0 {
                bail!("Windows could not open the file picker.");
            }
            return Ok(None);
        }
        let end = buffer
            .iter()
            .position(|character| *character == 0)
            .unwrap_or(buffer.len());
        Ok(Some(OsString::from_wide(&buffer[..end]).into()))
    }
}

#[cfg(not(windows))]
pub fn choose(_: Option<&str>) -> Result<Option<PathBuf>> {
    bail!("The file picker is available on Windows.")
}
