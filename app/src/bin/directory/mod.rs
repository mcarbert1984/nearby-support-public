use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use nearby_support::{
    relay_protocol::{
        DeviceId, RegisterResponse, CHECK_LINUX_UPDATE, CHECK_WINDOWS_UPDATE,
        DOWNLOAD_LINUX_UPDATE, DOWNLOAD_WINDOWS_UPDATE, IDENTITY_LEN, LOOK_UP_DEVICE, OK,
        REGISTER_DEVICE, ROUTE_LEN,
    },
    secure_transport::{generate_key, server_config_with_key},
    update_protocol::{Package, Release},
};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use zeroize::Zeroizing;

type Route = [u8; ROUTE_LEN];
const MAX_DEVICES: usize = 1024;
const TICKET_LIFETIME: Duration = Duration::from_secs(15);
const MAX_UPDATE_DOWNLOADS: usize = 4;

pub(super) struct Directory {
    config: Arc<ServerConfig>,
    file: PathBuf,
    state: Mutex<State>,
    updates: PathBuf,
    active_downloads: AtomicUsize,
}

struct State {
    devices: BTreeMap<DeviceId, Device>,
    tickets: HashMap<Route, (Route, Instant)>,
}

struct Device {
    route: Route,
    identity: [u8; IDENTITY_LEN],
}

impl Directory {
    pub(super) fn open(directory: &Path) -> Result<Self> {
        let (config, _) = load_identity(directory)?;
        let file = directory.join("devices.txt");
        let mut devices = BTreeMap::new();
        match fs::read_to_string(&file) {
            Ok(saved) => {
                for line in saved.lines() {
                    let mut fields = line.split_ascii_whitespace();
                    let id: DeviceId = fields.next().context("Missing device ID.")?.parse()?;
                    let route = decode(fields.next())?;
                    let identity = decode(fields.next())?;
                    ensure!(fields.next().is_none(), "Invalid directory record.");
                    ensure!(
                        devices.insert(id, Device { route, identity }).is_none(),
                        "Duplicate device ID."
                    );
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(Self {
            config,
            file,
            updates: directory.join("updates"),
            active_downloads: AtomicUsize::new(0),
            state: Mutex::new(State {
                devices,
                tickets: HashMap::new(),
            }),
        })
    }

    pub(super) fn serve(&self, stream: TcpStream) -> Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut stream = StreamOwned::new(ServerConnection::new(self.config.clone())?, stream);
        let mut command = [0];
        stream.read_exact(&mut command)?;
        match command[0] {
            REGISTER_DEVICE => {
                let mut owner = Zeroizing::new([0; ROUTE_LEN]);
                let mut identity = [0; IDENTITY_LEN];
                stream.read_exact(owner.as_mut())?;
                stream.read_exact(&mut identity)?;
                let (id, ticket) = self.register(&owner, identity)?;
                RegisterResponse { id, ticket }.write_to(&mut stream)?;
            }
            LOOK_UP_DEVICE => {
                let mut id = [0; 8];
                stream.read_exact(&mut id)?;
                let id = DeviceId::new(u64::from_be_bytes(id))?;
                let state = self.state.lock().expect("directory state poisoned");
                let Some(device) = state.devices.get(&id) else {
                    drop(state);
                    stream.write_all(&[0])?;
                    return Ok(());
                };
                let (route, identity) = (device.route, device.identity);
                drop(state);
                stream.write_all(&[OK])?;
                stream.write_all(&route)?;
                stream.write_all(&identity)?;
            }
            CHECK_WINDOWS_UPDATE => self.serve_update(&mut stream, Package::WindowsX64, None)?,
            CHECK_LINUX_UPDATE => self.serve_update(&mut stream, Package::LinuxAmd64, None)?,
            DOWNLOAD_WINDOWS_UPDATE | DOWNLOAD_LINUX_UPDATE => {
                let expected = Release::read_from(&mut stream)?;
                let package = if command[0] == DOWNLOAD_WINDOWS_UPDATE {
                    Package::WindowsX64
                } else {
                    Package::LinuxAmd64
                };
                self.serve_update(&mut stream, package, Some(expected))?;
            }
            _ => anyhow::bail!("Invalid directory command."),
        }
        stream.flush()?;
        Ok(())
    }

    fn open_update(&self, package: Package) -> Result<Option<(Release, fs::File)>> {
        let manifest = match fs::File::open(self.updates.join(package.manifest())) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut text = String::new();
        manifest.take(129).read_to_string(&mut text)?;
        ensure!(text.len() <= 128, "Update manifest is too long.");
        let release: Release = text.parse()?;
        let file = fs::File::open(self.updates.join(package.filename(release.version)))?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() == release.size,
            "Invalid update file."
        );
        Ok(Some((release, file)))
    }

    fn serve_update(
        &self,
        stream: &mut impl Write,
        package: Package,
        requested: Option<Release>,
    ) -> Result<()> {
        let Some((release, file)) = self.open_update(package)? else {
            return Ok(stream.write_all(&[0])?);
        };
        let Some(requested) = requested else {
            stream.write_all(&[OK])?;
            return release.write_to(stream);
        };
        if requested != release {
            return Ok(stream.write_all(&[0])?);
        }
        if self.active_downloads.fetch_add(1, Relaxed) >= MAX_UPDATE_DOWNLOADS {
            self.active_downloads.fetch_sub(1, Relaxed);
            return Ok(stream.write_all(&[0])?);
        }
        let result = (|| {
            stream.write_all(&[OK])?;
            let size = io::copy(&mut file.take(release.size), stream)?;
            ensure!(
                size == release.size,
                "The update file changed during download."
            );
            stream.flush()?;
            Ok(())
        })();
        self.active_downloads.fetch_sub(1, Relaxed);
        result
    }

    fn register(&self, owner: &Route, identity: [u8; IDENTITY_LEN]) -> Result<(DeviceId, Route)> {
        let route: Route = digest::digest(&digest::SHA256, owner).as_ref().try_into()?;
        let mut state = self.state.lock().expect("directory state poisoned");
        let id = if let Some((&id, device)) = state
            .devices
            .iter()
            .find(|(_, device)| device.route == route)
        {
            ensure!(
                device.identity == identity,
                "The registered device identity changed."
            );
            id
        } else {
            ensure!(
                state.devices.len() < MAX_DEVICES,
                "The relay directory is full."
            );
            let id = loop {
                let number = u64::from_be_bytes(random()?);
                let candidate = DeviceId::new(1_000_000_000 + number % 9_000_000_000)?;
                if !state.devices.contains_key(&candidate) {
                    break candidate;
                }
            };
            state.devices.insert(id, Device { route, identity });
            if let Err(error) = self.persist(&state.devices) {
                state.devices.remove(&id);
                return Err(error);
            }
            id
        };
        let ticket = random()?;
        let now = Instant::now();
        state
            .tickets
            .retain(|_, (existing, expiry)| *expiry > now && *existing != route);
        state.tickets.insert(ticket, (route, now + TICKET_LIFETIME));
        Ok((id, ticket))
    }

    pub(super) fn redeem(&self, ticket: Route) -> Option<Route> {
        let (route, expires) = self
            .state
            .lock()
            .expect("directory state poisoned")
            .tickets
            .remove(&ticket)?;
        (expires > Instant::now()).then_some(route)
    }

    fn persist(&self, devices: &BTreeMap<DeviceId, Device>) -> Result<()> {
        let directory = self.file.parent().context("Directory has no parent.")?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        for (id, device) in devices {
            writeln!(
                file,
                "{id} {} {}",
                URL_SAFE_NO_PAD.encode(device.route),
                URL_SAFE_NO_PAD.encode(device.identity)
            )?;
        }
        file.as_file().sync_all()?;
        file.persist(&self.file)
            .context("Could not save the relay directory.")?;
        Ok(())
    }
}

pub(super) fn load_identity(directory: &Path) -> Result<(Arc<ServerConfig>, Vec<u8>)> {
    fs::create_dir_all(directory)?;
    let path = directory.join("directory-key.pk8");
    let key = match fs::read(&path) {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let key = Zeroizing::new(generate_key()?);
            let mut file = tempfile::NamedTempFile::new_in(directory)?;
            file.write_all(&key)?;
            file.as_file().sync_all()?;
            file.persist_noclobber(path)?;
            key
        }
        Err(error) => return Err(error.into()),
    };
    server_config_with_key(&key)
}

fn decode<const N: usize>(field: Option<&str>) -> Result<[u8; N]> {
    URL_SAFE_NO_PAD
        .decode(field.context("Missing directory field.")?)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("Invalid directory field size."))
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("Secure randomness is unavailable."))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_download_requires_the_current_release_and_preserves_the_directory() {
        let path = tempfile::tempdir().unwrap();
        let directory = Directory::open(path.path()).unwrap();
        let mut response = Vec::new();
        directory
            .serve_update(&mut response, Package::WindowsX64, None)
            .unwrap();
        assert_eq!(response, [0]);

        fs::create_dir(&directory.updates).unwrap();
        let manifest = format!("0.2.10 5 {}", "00".repeat(32));
        fs::write(directory.updates.join("windows-x64.txt"), &manifest).unwrap();
        fs::write(
            directory
                .updates
                .join("nearby-support-0.2.10-windows-x64.exe"),
            b"MZexe",
        )
        .unwrap();

        response.clear();
        directory
            .serve_update(&mut response, Package::WindowsX64, None)
            .unwrap();
        let release = Release::read_from(&mut &response[1..]).unwrap();
        assert_eq!(response[0], OK);
        assert_eq!(release.version.to_string(), "0.2.10");

        response.clear();
        directory
            .serve_update(&mut response, Package::WindowsX64, Some(release))
            .unwrap();
        assert_eq!(&response, b"\x01MZexe");

        response.clear();
        let previous = Release {
            version: "0.2.9".parse().unwrap(),
            ..release
        };
        directory
            .serve_update(&mut response, Package::WindowsX64, Some(previous))
            .unwrap();
        assert_eq!(response, [0]);
        response.clear();
        directory
            .serve_update(&mut response, Package::LinuxAmd64, None)
            .unwrap();
        assert_eq!(response, [0]);
        let deb = b"!<arch>\n";
        let linux_manifest = format!("0.2.11 {} {}", deb.len(), "00".repeat(32));
        fs::write(directory.updates.join("linux-amd64.txt"), &linux_manifest).unwrap();
        fs::write(
            directory
                .updates
                .join("nearby-support-0.2.11-linux-amd64.deb"),
            deb,
        )
        .unwrap();
        response.clear();
        directory
            .serve_update(
                &mut response,
                Package::LinuxAmd64,
                Some(linux_manifest.parse().unwrap()),
            )
            .unwrap();
        assert_eq!(&response[1..], deb);

        let (_, ticket) = directory
            .register(&[0; ROUTE_LEN], [0; IDENTITY_LEN])
            .unwrap();
        assert!(directory.redeem(ticket).is_some());
    }

    #[test]
    fn directory_preserves_device_id_and_redeems_each_ticket_once() {
        let storage = tempfile::tempdir().unwrap();
        let pin = load_identity(storage.path()).unwrap().1;
        let directory = Directory::open(storage.path()).unwrap();
        let (id, ticket) = directory
            .register(&[3; ROUTE_LEN], [7; IDENTITY_LEN])
            .unwrap();
        assert!(directory.redeem(ticket).is_some());
        assert!(directory.redeem(ticket).is_none());
        assert!(directory
            .register(&[3; ROUTE_LEN], [8; IDENTITY_LEN])
            .is_err());
        drop(directory);
        let reopened = Directory::open(storage.path()).unwrap();
        assert_eq!(load_identity(storage.path()).unwrap().1, pin);
        assert_eq!(
            reopened
                .register(&[3; ROUTE_LEN], [7; IDENTITY_LEN])
                .unwrap()
                .0,
            id
        );
    }
}
