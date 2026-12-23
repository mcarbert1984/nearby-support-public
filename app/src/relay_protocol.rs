use std::{
    fmt,
    io::{Read, Write},
    str::FromStr,
    time::Duration,
};

use anyhow::{ensure, Result};

pub const MAGIC: &[u8; 4] = b"NSR1";
pub const HOST: u8 = 1;
pub const HELPER: u8 = 2;
pub const DIRECTORY: u8 = 3;
pub const PASSWORD_HOST: u8 = 4;
pub const PASSWORD_HELPER: u8 = 5;
pub const REGISTER_DEVICE: u8 = 1;
pub const LOOK_UP_DEVICE: u8 = 2;
pub const CHECK_WINDOWS_UPDATE: u8 = 3;
pub const DOWNLOAD_WINDOWS_UPDATE: u8 = 4;
pub const CHECK_LINUX_UPDATE: u8 = 5;
pub const DOWNLOAD_LINUX_UPDATE: u8 = 6;
pub const OK: u8 = 1;
pub const ROUTE_LEN: usize = 32;
pub const IDENTITY_LEN: usize = 44;
pub const INVITE_LIFETIME: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(u64);

impl DeviceId {
    pub fn new(number: u64) -> Result<Self> {
        ensure!(
            (1_000_000_000..=9_999_999_999).contains(&number),
            "Enter a 10-digit device ID."
        );
        Ok(Self(number))
    }

    pub fn to_bytes(self) -> [u8; 8] {
        self.0.to_be_bytes()
    }
}

impl FromStr for DeviceId {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let value: String = value
            .trim()
            .chars()
            .filter(|character| *character != ' ')
            .collect();
        ensure!(
            value.len() == 10 && value.bytes().all(|byte| byte.is_ascii_digit()),
            "Enter a 10-digit device ID."
        );
        Self::new(value.parse()?)
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

pub struct RegisterResponse {
    pub id: DeviceId,
    pub ticket: [u8; ROUTE_LEN],
}

impl RegisterResponse {
    pub fn read_from(stream: &mut impl Read) -> Result<Self> {
        let mut status = [0];
        let mut id = [0; 8];
        let mut ticket = [0; ROUTE_LEN];
        stream.read_exact(&mut status)?;
        ensure!(status[0] == OK, "The relay could not register this device.");
        stream.read_exact(&mut id)?;
        stream.read_exact(&mut ticket)?;
        Ok(Self {
            id: DeviceId::new(u64::from_be_bytes(id))?,
            ticket,
        })
    }

    pub fn write_to(&self, stream: &mut impl Write) -> Result<()> {
        stream.write_all(&[OK])?;
        stream.write_all(&self.id.to_bytes())?;
        stream.write_all(&self.ticket)?;
        Ok(())
    }
}
