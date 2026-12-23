use std::{
    fmt, fs, io,
    net::{IpAddr, SocketAddr},
    num::NonZeroU32,
    path::PathBuf,
};

use anyhow::{anyhow, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::{
    pbkdf2,
    rand::{SecureRandom, SystemRandom},
    signature::Ed25519KeyPair,
};
use zeroize::Zeroizing;

use crate::{
    relay_protocol::{DeviceId, ROUTE_LEN},
    settings::{config_dir, save_file, write_settings},
};

pub const MAX_PASSWORD: usize = 128;
const MIN_PASSWORD: usize = 8;
pub const PASSWORD_RULE: &str =
    "Use at least 8 characters, including a number and a special character.";
const ITERATIONS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();
const FORMAT: &str = "nearby-password-1";
const RELAY_FORMAT: &str = "nearby-password-2";
const CREDENTIAL_SERVICE: &str = "Nearby Support";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ComputerAddress {
    Direct(SocketAddr),
    Relay(DeviceId),
}

impl ComputerAddress {
    pub fn parse(value: &str) -> Result<Self> {
        if let Ok(id) = value.parse::<DeviceId>() {
            Ok(Self::Relay(id))
        } else {
            Ok(Self::Direct(socket_address(value)?))
        }
    }

    fn storage_key(self) -> String {
        match self {
            Self::Direct(address) => address.to_string(),
            Self::Relay(id) => format!("relay-{id}"),
        }
    }
}

impl fmt::Display for ComputerAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct(address) => address.fmt(formatter),
            Self::Relay(id) => write!(formatter, "Device ID {id}"),
        }
    }
}

pub struct RelayIdentity {
    pub key: Zeroizing<Vec<u8>>,
    pub owner: Zeroizing<[u8; ROUTE_LEN]>,
}

impl RelayIdentity {
    pub fn load_or_create(existing: Option<&HostAccess>) -> Result<Self> {
        let path = config_dir()?.join("relay-device-identity");
        match fs::read_to_string(&path) {
            Ok(data) => {
                let data = Zeroizing::new(data);
                let mut lines = data.lines();
                let key = Zeroizing::new(decode_field(lines.next())?);
                let owner = Zeroizing::new(decode_field(lines.next())?);
                ensure!(lines.next().is_none(), "Invalid relay device identity.");
                return Ok(Self {
                    key,
                    owner: Zeroizing::new(
                        owner
                            .as_slice()
                            .try_into()
                            .context("Invalid relay registration secret.")?,
                    ),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("Could not read the relay device identity."),
        }
        let identity = if let Some((access, owner)) =
            existing.and_then(|access| access.relay_owner.as_ref().map(|owner| (access, owner)))
        {
            Self {
                key: access.key.clone(),
                owner: owner.clone(),
            }
        } else {
            let mut owner = Zeroizing::new([0; ROUTE_LEN]);
            SystemRandom::new()
                .fill(owner.as_mut())
                .map_err(|_| anyhow!("Could not create a relay registration."))?;
            Self {
                key: Zeroizing::new(nearby_support::secure_transport::generate_key()?),
                owner,
            }
        };
        let mut data = Zeroizing::new(URL_SAFE_NO_PAD.encode(identity.key.as_slice()));
        data.push('\n');
        URL_SAFE_NO_PAD.encode_string(identity.owner.as_ref(), &mut data);
        write_settings(&path, data.as_bytes())?;
        Ok(identity)
    }
}

pub struct HostAccess {
    pub address: SocketAddr,
    pub use_relay: bool,
    pub relay_owner: Option<Zeroizing<[u8; ROUTE_LEN]>>,
    pub key: Zeroizing<Vec<u8>>,
    salt: [u8; 16],
    verifier: [u8; 32],
}

impl HostAccess {
    pub fn load() -> Result<Option<Self>> {
        let path = host_path()?;
        let data = match fs::read_to_string(path) {
            Ok(data) => Zeroizing::new(data),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("Could not read password access settings."),
        };
        let mut lines = data.lines();
        let format = lines.next().context("Invalid password access settings.")?;
        ensure!(
            matches!(format, FORMAT | RELAY_FORMAT),
            "Invalid password access settings."
        );
        let address = socket_address(lines.next().unwrap_or_default())?;
        let key = Zeroizing::new(decode_field(lines.next())?);
        let salt = decode_field(lines.next())?
            .try_into()
            .map_err(|_| anyhow!("Invalid password salt."))?;
        let verifier = decode_field(lines.next())?
            .try_into()
            .map_err(|_| anyhow!("Invalid password verifier."))?;
        let (use_relay, relay_owner) = if format == RELAY_FORMAT {
            let mode = lines.next().context("Missing password access mode.")?;
            ensure!(
                matches!(mode, "relay" | "direct"),
                "Invalid password access mode."
            );
            let owner = Zeroizing::new(decode_field(lines.next())?);
            let owner: [u8; ROUTE_LEN] = owner
                .as_slice()
                .try_into()
                .context("Invalid relay registration secret.")?;
            (mode == "relay", Some(Zeroizing::new(owner)))
        } else {
            (false, None)
        };
        ensure!(lines.next().is_none(), "Invalid password access settings.");
        Ok(Some(Self {
            address,
            use_relay,
            relay_owner,
            key,
            salt,
            verifier,
        }))
    }

    pub fn save(address: SocketAddr, password: &str, use_relay: bool) -> Result<Self> {
        let existing = Self::load()?;
        let identity = if use_relay {
            validate_password(password)?;
            Some(RelayIdentity::load_or_create(existing.as_ref())?)
        } else {
            None
        };
        let (key, owner) = match identity {
            Some(identity) => (Some(identity.key), Some(identity.owner)),
            None => existing.map_or((None, None), |access| {
                (Some(access.key), access.relay_owner)
            }),
        };
        let mut access = Self::new(address, password, key)?;
        access.use_relay = use_relay;
        access.relay_owner = owner;
        let encoded_key = Zeroizing::new(URL_SAFE_NO_PAD.encode(&*access.key));
        let format = if access.relay_owner.is_some() {
            RELAY_FORMAT
        } else {
            FORMAT
        };
        let mut data = Zeroizing::new(format!(
            "{format}\n{address}\n{}\n{}\n{}",
            encoded_key.as_str(),
            URL_SAFE_NO_PAD.encode(access.salt),
            URL_SAFE_NO_PAD.encode(access.verifier)
        ));
        if let Some(owner) = &access.relay_owner {
            use fmt::Write as _;
            let mode = if use_relay { "relay" } else { "direct" };
            let encoded = Zeroizing::new(URL_SAFE_NO_PAD.encode(owner.as_ref()));
            write!(data, "\n{mode}\n{}", encoded.as_str())?;
        }
        save_file("password-access", data.as_bytes())?;
        Ok(access)
    }

    pub(crate) fn new(
        address: SocketAddr,
        password: &str,
        existing_key: Option<Zeroizing<Vec<u8>>>,
    ) -> Result<Self> {
        validate_password(password)?;
        let rng = SystemRandom::new();
        let key = match existing_key {
            Some(key) => key,
            None => Zeroizing::new(
                Ed25519KeyPair::generate_pkcs8(&rng)
                    .map_err(|_| anyhow!("Could not generate the host identity."))?
                    .as_ref()
                    .to_vec(),
            ),
        };
        let mut salt = [0; 16];
        rng.fill(&mut salt)
            .map_err(|_| anyhow!("Could not generate the password salt."))?;
        let mut verifier = [0; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            ITERATIONS,
            &salt,
            password.as_bytes(),
            &mut verifier,
        );
        Ok(Self {
            address,
            use_relay: false,
            relay_owner: None,
            key,
            salt,
            verifier,
        })
    }

    pub fn verify(&self, password: &[u8]) -> bool {
        pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            ITERATIONS,
            &self.salt,
            password,
            &self.verifier,
        )
        .is_ok()
    }

    pub fn disable() -> Result<()> {
        if let Some(access) = Self::load()? {
            if access.relay_owner.is_some() {
                RelayIdentity::load_or_create(Some(&access))?;
            }
        }
        match fs::remove_file(host_path()?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("Could not disable password access."),
        }
    }
}

fn validate_password(password: &str) -> Result<()> {
    ensure!(
        password.chars().count() >= MIN_PASSWORD
            && password.bytes().any(|byte| byte.is_ascii_digit())
            && password.bytes().any(|byte| byte.is_ascii_punctuation()),
        "{PASSWORD_RULE}"
    );
    ensure!(
        password.len() <= MAX_PASSWORD,
        "Use at most {MAX_PASSWORD} bytes."
    );
    Ok(())
}

pub struct SavedComputer {
    pub address: ComputerAddress,
    pub name: String,
}

impl SavedComputer {
    pub fn load_all() -> Result<Vec<Self>> {
        let entries = match fs::read_dir(config_dir()?.join("saved-computers")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).context("Could not load saved computers."),
        };
        let mut computers = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("computer")
                || !entry.file_type()?.is_file()
            {
                continue;
            }
            let contents = fs::read_to_string(path)?;
            let (address, name) = contents
                .split_once('\t')
                .context("Invalid saved computer.")?;
            computers.push(Self {
                address: match address.strip_prefix("relay-") {
                    Some(id) => ComputerAddress::Relay(id.parse()?),
                    None => ComputerAddress::Direct(socket_address(address)?),
                },
                name: name.to_owned(),
            });
        }
        computers.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then(left.address.cmp(&right.address))
        });
        Ok(computers)
    }

    pub fn save(&self) -> Result<()> {
        ensure!(
            !self.name.chars().any(char::is_control),
            "Invalid saved computer name."
        );
        let contents = format!("{}\t{}", self.address.storage_key(), self.name);
        write_settings(&Self::path(self.address)?, contents.as_bytes())
    }

    pub fn forget(address: ComputerAddress) -> Result<()> {
        match fs::remove_file(Self::path(address)?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("Could not remove the saved computer."),
        }
    }

    fn path(address: ComputerAddress) -> Result<PathBuf> {
        let filename = URL_SAFE_NO_PAD.encode(address.storage_key());
        Ok(config_dir()?
            .join("saved-computers")
            .join(format!("{filename}.computer")))
    }
}

pub struct Login {
    pub address: ComputerAddress,
    pub identity: String,
    pub password: Zeroizing<String>,
    pub remember: bool,
}

impl Login {
    pub fn load(address: ComputerAddress) -> (Self, Option<String>) {
        let mut login = Self {
            address,
            identity: String::new(),
            password: Zeroizing::new(String::new()),
            remember: false,
        };
        let warning = match keyring::Entry::new(CREDENTIAL_SERVICE, &address.storage_key())
            .and_then(|entry| entry.get_password())
        {
            Ok(data) => {
                let data = Zeroizing::new(data);
                if let Some((identity, password)) = data.split_once('\n') {
                    login.identity = identity.to_owned();
                    login.password.push_str(password);
                    login.remember = !password.is_empty();
                }
                None
            }
            Err(keyring::Error::NoEntry) => None,
            Err(_) => Some("The system credential store is unavailable.".into()),
        };
        (login, warning)
    }

    pub fn save(&self) -> Result<()> {
        let password = if self.remember {
            self.password.as_str()
        } else {
            ""
        };
        let entry = keyring::Entry::new(CREDENTIAL_SERVICE, &self.address.storage_key())?;
        let data = Zeroizing::new(format!("{}\n{password}", self.identity.trim()));
        entry.set_password(&data)?;
        Ok(())
    }

    pub fn forget(address: ComputerAddress) -> Result<()> {
        match keyring::Entry::new(CREDENTIAL_SERVICE, &address.storage_key())?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

pub fn socket_address(value: &str) -> Result<SocketAddr> {
    let value = value.trim();
    let address = value
        .parse::<SocketAddr>()
        .or_else(|_| {
            value
                .parse::<IpAddr>()
                .map(|ip| SocketAddr::new(ip, crate::session::PORT))
        })
        .context("Enter an IP address or IP address and port.")?;
    ensure!(
        !address.ip().is_unspecified() && !address.ip().is_multicast() && address.port() != 0,
        "Enter a specific IP address and a nonzero port."
    );
    Ok(address)
}

fn host_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("password-access"))
}

fn decode_field(value: Option<&str>) -> Result<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(value.context("Incomplete password access settings.")?)
        .context("Invalid password access settings.")
}

#[cfg(test)]
mod tests {
    use super::validate_password;

    #[test]
    fn password_requires_eight_characters_a_number_and_punctuation() {
        assert!(validate_password("seven1!").is_err());
        assert!(validate_password("nosymbol8").is_err());
        assert!(validate_password("no-number!").is_err());
        assert!(validate_password("desk123!").is_ok());
    }
}
