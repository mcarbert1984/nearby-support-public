use std::{
    fs::{self, File},
    io::{self, Read, Seek},
    path::Path,
    process::Command,
};

use anyhow::{ensure, Context, Result};
use nearby_support::update_protocol::Version;
use tempfile::{tempdir, NamedTempFile};

const DESKTOP_SERVICE: &str = "nearby-support-desktop.service";

pub(super) fn open_installer(package: &Path, version: Version) -> Result<()> {
    let fields = Command::new("dpkg-deb")
        .arg("--field")
        .arg(package)
        .args(["Package", "Version", "Architecture"])
        .output()
        .context("Could not inspect the Debian package.")?;
    let fields_text = std::str::from_utf8(&fields.stdout)?;
    let expected_version = format!("Version: {version}");
    ensure!(
        fields.status.success()
            && [
                "Package: nearby-support",
                "Architecture: amd64",
                &expected_version
            ]
            .iter()
            .all(|expected| fields_text.lines().any(|line| line == *expected)),
        "The package metadata does not match the Nearby Support release."
    );

    let current = std::env::current_exe()?;
    let in_desktop_service = fs::read_to_string("/proc/self/cgroup").is_ok_and(|cgroups| {
        cgroups
            .lines()
            .any(|line| line.ends_with("/nearby-support-desktop.service"))
    });
    if in_desktop_service
        && std::env::var_os("HOME")
            .is_some_and(|home| Path::new(&home).join(".local/bin/nearby-support") == current)
    {
        return update_user_service(package, &current);
    }

    let status = Command::new("xdg-open")
        .arg(package)
        .status()
        .context("Could not open the Debian package installer.")?;
    ensure!(
        status.success(),
        "The desktop could not open the Debian package installer."
    );
    Ok(())
}

fn update_user_service(package: &Path, current: &Path) -> Result<()> {
    let unpacked = tempdir()?;
    let status = Command::new("dpkg-deb")
        .arg("--extract")
        .arg(package)
        .arg(unpacked.path())
        .status()
        .context("Could not extract the Nearby Support package.")?;
    ensure!(
        status.success(),
        "Could not extract the Nearby Support package."
    );

    let payload = unpacked
        .path()
        .join("usr/lib/nearby-support/nearby-support");
    ensure!(
        payload.symlink_metadata()?.is_file(),
        "The package is missing its desktop executable."
    );
    let mut source = File::open(payload)?;
    let mut magic = [0; 4];
    source.read_exact(&mut magic)?;
    ensure!(
        &magic == b"\x7fELF",
        "The package does not contain a Linux executable."
    );
    source.rewind()?;

    let bin = current
        .parent()
        .context("The current installation has no parent directory.")?;
    let mut staged = NamedTempFile::new_in(bin)?;
    io::copy(&mut source, staged.as_file_mut())?;
    staged
        .as_file()
        .set_permissions(fs::metadata(current)?.permissions())?;
    staged.as_file().sync_all()?;
    let backup = NamedTempFile::new_in(bin)?;
    fs::copy(current, backup.path())?;
    staged.persist(current)?;

    let restart = Command::new("systemctl")
        .args(["--user", "--no-block", "restart", DESKTOP_SERVICE])
        .status();
    if !restart.is_ok_and(|status| status.success()) {
        backup
            .persist(current)
            .context("Could not restore the previous desktop executable.")?;
        anyhow::bail!("Could not restart the Nearby Support desktop service. The previous version was restored.");
    }
    Ok(())
}
