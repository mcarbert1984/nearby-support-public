use std::{
    fmt,
    io::{Read, Write},
    str::FromStr,
};

use anyhow::{ensure, Context, Result};

pub const MAX_INSTALLER_SIZE: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Package {
    WindowsX64,
    LinuxAmd64,
}

impl Package {
    pub fn manifest(self) -> &'static str {
        match self {
            Self::WindowsX64 => "windows-x64.txt",
            Self::LinuxAmd64 => "linux-amd64.txt",
        }
    }

    pub fn filename(self, version: Version) -> String {
        match self {
            Self::WindowsX64 => format!("nearby-support-{version}-windows-x64.exe"),
            Self::LinuxAmd64 => format!("nearby-support-{version}-linux-amd64.deb"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Version([u32; 3]);

impl FromStr for Version {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let mut parts = text.split('.');
        let mut version = [0; 3];
        for part in &mut version {
            let digits = parts
                .next()
                .context("Expected a three-part update version.")?;
            ensure!(
                !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
                "Invalid update version."
            );
            *part = digits.parse()?;
        }
        ensure!(
            parts.next().is_none(),
            "Expected a three-part update version."
        );
        Ok(Self(version))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Release {
    pub version: Version,
    pub size: u64,
    pub sha256: [u8; 32],
}

impl Release {
    pub fn read_from(reader: &mut impl Read) -> Result<Self> {
        let mut versions = [0; 12];
        let mut size = [0; 8];
        let mut sha256 = [0; 32];
        reader.read_exact(&mut versions)?;
        reader.read_exact(&mut size)?;
        reader.read_exact(&mut sha256)?;
        let [major, minor, patch] = *versions.as_chunks::<4>().0 else {
            unreachable!("a release has three version components");
        };
        Self::new(
            Version([major, minor, patch].map(u32::from_be_bytes)),
            u64::from_be_bytes(size),
            sha256,
        )
    }

    pub fn write_to(self, writer: &mut impl Write) -> Result<()> {
        for component in self.version.0 {
            writer.write_all(&component.to_be_bytes())?;
        }
        writer.write_all(&self.size.to_be_bytes())?;
        writer.write_all(&self.sha256)?;
        Ok(())
    }

    fn new(version: Version, size: u64, sha256: [u8; 32]) -> Result<Self> {
        ensure!(
            (1..=MAX_INSTALLER_SIZE).contains(&size),
            "Invalid update installer size."
        );
        Ok(Self {
            version,
            size,
            sha256,
        })
    }
}

impl FromStr for Release {
    type Err = anyhow::Error;

    fn from_str(manifest: &str) -> Result<Self> {
        let mut fields = manifest.split_ascii_whitespace();
        let version = fields.next().context("Missing update version.")?.parse()?;
        let size = fields.next().context("Missing installer size.")?.parse()?;
        let digest = fields.next().context("Missing installer checksum.")?;
        ensure!(
            fields.next().is_none() && digest.len() == 64 && digest.is_ascii(),
            "Invalid update manifest."
        );
        let mut sha256 = [0; 32];
        for (index, byte) in sha256.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&digest[index * 2..index * 2 + 2], 16)?;
        }
        Self::new(version, size, sha256)
    }
}
