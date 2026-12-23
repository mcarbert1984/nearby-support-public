use std::{
    collections::BTreeSet,
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use if_addrs::IfAddr;
use ring::rand::{SecureRandom, SystemRandom};

use crate::{password_access::ComputerAddress, relay_protocol::DeviceId};

const PORT: u16 = 47687;
const QUERY: &[u8; 4] = b"NSQ1";
const REPLY: &[u8; 4] = b"NSA1";
const WINDOW: Duration = Duration::from_millis(700);

fn interfaces() -> Vec<if_addrs::Ifv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.addr {
            IfAddr::V4(address)
                if !address.ip.is_loopback() && !address.netmask.is_unspecified() =>
            {
                Some(address)
            }
            _ => None,
        })
        .collect()
}

fn same_network(local: &if_addrs::Ifv4Addr, peer: Ipv4Addr) -> bool {
    let mask = u32::from(local.netmask);
    u32::from(local.ip) & mask == u32::from(peer) & mask
}

pub fn find() -> io::Result<Vec<ComputerAddress>> {
    let interfaces = interfaces();
    if interfaces.is_empty() {
        return Ok(Vec::new());
    }
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    let mut query = [0; 12];
    query[..4].copy_from_slice(QUERY);
    SystemRandom::new()
        .fill(&mut query[4..])
        .map_err(|_| io::Error::other("Secure randomness is unavailable."))?;
    for broadcast in interfaces
        .iter()
        .filter_map(|interface| interface.broadcast)
    {
        let _ = socket.send_to(&query, (broadcast, PORT));
    }
    let deadline = Instant::now() + WINDOW;
    let mut sockets = BTreeSet::new();
    let mut bytes = [0; 32];
    while sockets.len() < 32 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(remaining))?;
        let (length, peer) = match socket.recv_from(&mut bytes) {
            Ok(received) => received,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let SocketAddr::V4(peer) = peer else {
            continue;
        };
        if peer.port() != PORT
            || interfaces
                .iter()
                .any(|interface| interface.ip == *peer.ip())
            || !interfaces
                .iter()
                .any(|interface| same_network(interface, *peer.ip()))
            || length < 13
            || &bytes[..4] != REPLY
            || bytes[4..12] != query[4..]
        {
            continue;
        }
        match (bytes[12], length) {
            (1, 15) => {
                let port = u16::from_be_bytes([bytes[13], bytes[14]]);
                if port != 0 {
                    sockets.insert(ComputerAddress::Direct(SocketAddr::V4(SocketAddrV4::new(
                        *peer.ip(),
                        port,
                    ))));
                }
            }
            (2, 21) => {
                let number =
                    u64::from_be_bytes(bytes[13..21].try_into().expect("checked discovery size"));
                if let Ok(id) = DeviceId::new(number) {
                    sockets.insert(ComputerAddress::Relay(id));
                }
            }
            _ => {}
        }
    }
    Ok(sockets.into_iter().collect())
}

pub struct Responder {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Responder {
    pub fn start(address: ComputerAddress) -> io::Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT))?;
        socket.set_read_timeout(Some(Duration::from_millis(200)))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let worker = thread::Builder::new()
            .name("nearby-discovery".into())
            .spawn(move || {
                let mut query = [0; 32];
                let mut reply = [0; 21];
                reply[..4].copy_from_slice(REPLY);
                let (length, ip) = match address {
                    ComputerAddress::Direct(SocketAddr::V4(address)) => {
                        reply[12] = 1;
                        reply[13..15].copy_from_slice(&address.port().to_be_bytes());
                        (15, Some(*address.ip()))
                    }
                    ComputerAddress::Relay(id) => {
                        reply[12] = 2;
                        reply[13..21].copy_from_slice(&id.to_bytes());
                        (21, None)
                    }
                    ComputerAddress::Direct(SocketAddr::V6(_)) => return,
                };
                while !stopping.load(Relaxed) {
                    match socket.recv_from(&mut query) {
                        Ok((12, SocketAddr::V4(peer))) if &query[..4] == QUERY => {
                            if interfaces().iter().any(|interface| {
                                ip.is_none_or(|ip| interface.ip == ip)
                                    && same_network(interface, *peer.ip())
                            }) {
                                reply[4..12].copy_from_slice(&query[4..12]);
                                let _ = socket.send_to(&reply[..length], peer);
                            }
                        }
                        Ok(_) => {}
                        Err(error)
                            if matches!(
                                error.kind(),
                                io::ErrorKind::WouldBlock
                                    | io::ErrorKind::TimedOut
                                    | io::ErrorKind::Interrupted
                            ) => {}
                        Err(_) => break,
                    }
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
