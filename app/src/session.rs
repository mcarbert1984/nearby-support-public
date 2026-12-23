use std::{
    collections::VecDeque,
    io::{Read, Write},
    net::{
        IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket,
    },
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, Receiver, Sender, SyncSender, TryRecvError},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    clipboard::{self, ClipboardSync},
    desktop::{self, Display, DisplayLayout, FrameDetail, LayoutStatus, ScreenFrame, MAX_DISPLAYS},
    password_access::{ComputerAddress, HostAccess, Login, RelayIdentity, MAX_PASSWORD},
    relay_protocol as relay,
    transfer::{self, Attachment, Received},
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use nearby_support::secure_transport::{self, server_config, server_config_with_key};
use ring::rand::{SecureRandom, SystemRandom};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use zeroize::Zeroizing;

pub const PORT: u16 = 47685;
use relay::INVITE_LIFETIME;
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(45);
const FRAME_INTERVAL: Duration = Duration::from_millis(42);
const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FRAME: usize = 4 * 1024 * 1024;
const DETAIL_REQUEST: [u8; desktop::COMMAND_SIZE] =
    desktop::command(desktop::VIDEO_DETAIL, 0, 0, 1);
const CLIPBOARD_REQUEST: [u8; desktop::COMMAND_SIZE] =
    desktop::command(desktop::CLIPBOARD_SYNC, 0, 0, 1);
const CLIPBOARD_EXCHANGE: [u8; desktop::COMMAND_SIZE] =
    desktop::command(desktop::CLIPBOARD_SYNC, 0, 0, 2);
const MAX_INPUT: usize = 2048;
const MAX_QUEUED_INPUT: usize = 8192;
const TOKEN_LEN: usize = 24;
const MAGIC: &[u8; 4] = b"NSP2";
const PASSWORD_MAGIC: &[u8; 4] = b"NSPW";
const REQUEST_MAGIC: &[u8; 4] = b"NSRQ";
const PASSWORD_DISABLED: u8 = 4;

pub enum Event {
    Ready {
        invitation: String,
        mode: InvitationMode,
    },
    PasswordReady {
        address: SocketAddr,
        identity: String,
        device_id: Option<relay::DeviceId>,
    },
    PasswordRelayOffline,
    Incoming(Option<SocketAddr>, SyncSender<Decision>),
    Active(bool),
    TransferStatus(&'static str),
    CredentialWarning,
    Finished(String),
}

pub enum InvitationMode {
    Standard,
    LanFallback,
}

pub enum Decision {
    Control,
    Decline,
}

type InputCommand = [u8; desktop::COMMAND_SIZE];

#[derive(Default)]
struct InputQueue {
    commands: VecDeque<InputCommand>,
}

impl InputQueue {
    fn push(&mut self, commands: impl IntoIterator<Item = InputCommand>) -> bool {
        for command in commands {
            if command[0] == desktop::MOVE {
                if let Some(previous) = self.commands.back_mut().filter(|c| c[0] == desktop::MOVE) {
                    *previous = command;
                    continue;
                }
                if self.commands.len() == MAX_QUEUED_INPUT {
                    continue;
                }
            } else if self.commands.len() == MAX_QUEUED_INPUT {
                self.commands.retain(|c| c[0] != desktop::MOVE);
                if self.commands.len() == MAX_QUEUED_INPUT {
                    // An incomplete key or button sequence must never stay held.
                    self.release();
                    return false;
                }
            }
            self.commands.push_back(command);
        }
        true
    }

    fn release(&mut self) {
        let layout = self
            .commands
            .iter()
            .rfind(|c| c[0] == desktop::DISPLAY_LAYOUT)
            .copied();
        self.commands.clear();
        self.commands
            .push_back(desktop::command(desktop::RELEASE, 0, 0, 0));
        self.commands.extend(layout);
    }

    fn drain_packet(&mut self, packet: &mut Vec<u8>) {
        let room = (MAX_INPUT - packet.len()) / desktop::COMMAND_SIZE;
        let count = room.min(self.commands.len());
        packet.extend(self.commands.drain(..count).flatten());
    }
}

pub struct Session {
    pub events: Receiver<Event>,
    pub frame: Arc<Mutex<Option<ScreenFrame>>>,
    input: Arc<Mutex<InputQueue>>,
    pub send_file: SyncSender<Attachment>,
    pub received_file: Arc<Mutex<Option<Attachment>>>,
    paste_text: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    socket: Arc<Mutex<Option<TcpStream>>>,
}

impl Session {
    pub fn offer_paste_text(&self, text: String) {
        if clipboard::valid_text(&text) {
            *self.paste_text.lock().unwrap() = Some(text);
        }
    }

    pub fn release_input(&self) {
        if let Ok(mut input) = self.input.lock() {
            input.release();
        }
        if let Ok(mut clipboard) = self.paste_text.lock() {
            clipboard.take();
        }
    }

    /// Returns false when the queue had to reset after exhausting its capacity.
    pub fn queue_input(&self, commands: impl IntoIterator<Item = InputCommand>) -> bool {
        self.input
            .lock()
            .is_ok_and(|mut input| input.push(commands))
    }

    pub fn disconnect_peer(&self) {
        if let Some(socket) = self.socket.lock().unwrap().take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        self.disconnect_peer();
    }
}

struct Worker {
    events: Sender<Event>,
    frame: Arc<Mutex<Option<ScreenFrame>>>,
    input: Arc<Mutex<InputQueue>>,
    send_file: Receiver<Attachment>,
    received_file: Arc<Mutex<Option<Attachment>>>,
    paste_text: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    socket: Arc<Mutex<Option<TcpStream>>>,
    notify_request: Option<Box<dyn Fn() + Send>>,
}

impl Worker {
    fn track_socket(&self, socket: &TcpStream) -> Result<()> {
        let mut tracked = self.socket.lock().unwrap();
        ensure!(!self.stop.load(Relaxed), "Connection cancelled.");
        *tracked = Some(socket.try_clone()?);
        Ok(())
    }

    fn send_attachment(&self, stream: &mut (impl Read + Write)) -> Result<()> {
        let attachment = self.send_file.try_recv().ok();
        let waiting = attachment.is_some();
        transfer::send(stream, attachment)?;
        if waiting {
            let mut receipt = [0];
            stream.read_exact(&mut receipt)?;
            let message = if receipt[0] == 1 {
                "File delivered. Your partner can choose where to save it."
            } else {
                "Your partner has a file awaiting review. Ask them to save or discard it and try again."
            };
            let _ = self.events.send(Event::TransferStatus(message));
        }
        Ok(())
    }

    fn receive_attachment(&self, stream: &mut (impl Read + Write)) -> Result<()> {
        let available = self.received_file.lock().unwrap().is_none();
        match transfer::receive(stream, available)? {
            Received::NoFile => {}
            Received::Busy => stream.write_all(&[0])?,
            Received::Staged(file) => {
                *self.received_file.lock().unwrap() = Some(file);
                stream.write_all(&[1])?;
            }
        }
        Ok(())
    }
}

fn spawn(run: impl FnOnce(&Worker) -> Result<String> + Send + 'static) -> Session {
    spawn_with_notification(None, run)
}

pub type NotifyRequest = Option<Box<dyn Fn() + Send>>;

fn spawn_with_notification(
    notify_request: NotifyRequest,
    run: impl FnOnce(&Worker) -> Result<String> + Send + 'static,
) -> Session {
    let (events, receive_events) = mpsc::channel();
    let input = Arc::new(Mutex::new(InputQueue::default()));
    let (send_file, files) = mpsc::sync_channel(1);
    let received_file = Arc::new(Mutex::new(None));
    let paste_text = Arc::new(Mutex::new(None));
    let frame = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    let socket = Arc::new(Mutex::new(None));
    let worker = Worker {
        events,
        frame: frame.clone(),
        input: input.clone(),
        send_file: files,
        received_file: received_file.clone(),
        paste_text: paste_text.clone(),
        stop: stop.clone(),
        socket: socket.clone(),
        notify_request,
    };
    thread::spawn(move || {
        let message = run(&worker).unwrap_or_else(|error| {
            #[cfg(test)]
            eprintln!("{error:#}");
            error.to_string()
        });
        worker.socket.lock().unwrap().take();
        let _ = worker.events.send(Event::Finished(message));
    });
    Session {
        events: receive_events,
        frame,
        input,
        send_file,
        received_file,
        paste_text,
        stop,
        socket,
    }
}

pub fn suggested_address() -> IpAddr {
    let routed = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|socket| {
            socket.connect("192.0.2.1:80")?;
            socket.local_addr()
        })
        .ok()
        .map(|address| address.ip())
        .filter(|address| !address.is_loopback());
    if let Some(address) = routed {
        return address;
    }
    #[cfg(any(windows, target_os = "linux"))]
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        if let Some(address) = interfaces
            .into_iter()
            .map(|interface| interface.ip())
            .filter(|address| {
                address.is_ipv4() && !address.is_loopback() && !address.is_unspecified()
            })
            .min_by_key(|address| matches!(address, IpAddr::V4(ip) if ip.is_link_local()))
        {
            return address;
        }
    }
    Ipv4Addr::LOCALHOST.into()
}

pub fn share(
    address: IpAddr,
    invitation_address: Option<SocketAddr>,
    notify_request: NotifyRequest,
) -> Session {
    spawn_with_notification(notify_request, move |worker| {
        host(
            worker,
            SocketAddr::new(address, PORT),
            invitation_address,
            crate::desktop::screen_capture(),
        )
    })
}

pub fn join(invitation: String) -> Session {
    spawn(move |worker| viewer(worker, invitation))
}

pub fn join_with_password(login: Login) -> Session {
    spawn(move |worker| password_viewer(worker, login, DirectoryServer::configured))
}

pub fn join_with_approval(id: relay::DeviceId, identity: String) -> Session {
    spawn(move |worker| approval_viewer(worker, id, &identity, DirectoryServer::configured()?))
}

fn approval_viewer(
    worker: &Worker,
    id: relay::DeviceId,
    identity: &str,
    directory: DirectoryServer,
) -> Result<String> {
    let (endpoint, pin) = relay_device_endpoint(worker, directory, id, identity)?;
    connect_viewer(worker, endpoint, pin, ViewerAuth::Approval)
}

fn relay_device_endpoint(
    worker: &Worker,
    directory: DirectoryServer,
    id: relay::DeviceId,
    expected_identity: &str,
) -> Result<(Endpoint, Vec<u8>)> {
    let (route, identity) = directory.lookup(worker, id)?;
    ensure!(
        expected_identity.is_empty() || expected_identity == URL_SAFE_NO_PAD.encode(identity),
        "The relay returned a different identity for this saved device."
    );
    Ok((
        Endpoint::PasswordRelay {
            address: directory.address,
            route,
        },
        identity.to_vec(),
    ))
}

fn password_viewer(
    worker: &Worker,
    mut login: Login,
    directory: impl FnOnce() -> Result<DirectoryServer>,
) -> Result<String> {
    let (endpoint, pin) = match login.address {
        ComputerAddress::Direct(address) => {
            let pin = URL_SAFE_NO_PAD
                .decode(login.identity.trim())
                .context("Enter the host identity shown in Settings on the sharing computer.")?;
            ensure!(!pin.is_empty(), "Enter the host identity.");
            (Endpoint::Direct(address), pin)
        }
        ComputerAddress::Relay(id) => {
            let (endpoint, pin) = relay_device_endpoint(worker, directory()?, id, &login.identity)?;
            login.identity = URL_SAFE_NO_PAD.encode(&pin);
            (endpoint, pin)
        }
    };
    connect_viewer(worker, endpoint, pin, ViewerAuth::Password(login))
}

pub fn password_host(access: HostAccess) -> Session {
    spawn(move |worker| {
        let capture = crate::desktop::screen_capture();
        if access.use_relay {
            let host = RelayHost::password_only(access)?;
            serve_device_relay(worker, host, DirectoryServer::configured()?, capture)
        } else {
            serve_password_host(worker, access, capture)
        }
    })
}

pub fn device_host(
    address: SocketAddr,
    password: Option<HostAccess>,
    notify_request: NotifyRequest,
) -> Result<Session> {
    let identity = RelayIdentity::load_or_create(password.as_ref())?;
    let directory = DirectoryServer::configured()?;
    Ok(spawn_with_notification(notify_request, move |worker| {
        let host = RelayHost {
            address,
            identity,
            password,
            approve_requests: true,
        };
        serve_device_relay(worker, host, directory, crate::desktop::screen_capture())
    }))
}

pub fn share_via_relay(
    endpoint: String,
    local_address: Option<IpAddr>,
    notify_request: NotifyRequest,
) -> Session {
    spawn_with_notification(notify_request, move |worker| {
        let local_address = local_address
            .filter(|address| !address.is_loopback())
            .map(|address| SocketAddr::new(address, PORT));
        relay_host(
            worker,
            endpoint,
            local_address,
            crate::desktop::screen_capture(),
        )
    })
}

fn relay_host(
    worker: &Worker,
    endpoint: String,
    local_address: Option<SocketAddr>,
    capture: impl FnMut(FrameDetail) -> Result<ScreenFrame>,
) -> Result<String> {
    let (config, key) = server_config()?;
    let (transport, route) = match connect_relay(worker, &endpoint, relay::HOST, &key) {
        Ok(socket) => (
            HostTransport::Relay(Some(socket)),
            InvitationRoute::Relay(endpoint),
        ),
        Err(_) => {
            worker.socket.lock().unwrap().take();
            if worker.stop.load(Relaxed) {
                return Ok("Sharing stopped.".into());
            }
            let address = local_address.context(
                "The relay is unavailable. Enter this PC’s network address in Network settings to share locally.",
            )?;
            let listener = direct_listener(address)
                .context("The relay is unavailable and the app could not start local sharing. Check this PC’s network address in Network settings.")?;
            let address = listener.local_addr()?;
            (
                HostTransport::Direct(listener),
                InvitationRoute::LanFallback(address),
            )
        }
    };
    serve_session(worker, transport, route, config, &key, capture)
}

enum HostTransport {
    Direct(TcpListener),
    Relay(Option<TcpStream>),
}

impl HostTransport {
    fn accept(&mut self) -> Result<Option<(TcpStream, Option<SocketAddr>)>> {
        match self {
            Self::Direct(listener) => match listener.accept() {
                Ok((socket, peer)) => Ok(Some((socket, Some(peer)))),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(30));
                    Ok(None)
                }
                Err(error) => Err(error.into()),
            },
            Self::Relay(socket) => {
                let stream = socket
                    .as_mut()
                    .context("The relay invitation has expired.")?;
                stream.set_read_timeout(Some(Duration::from_secs(1)))?;
                let mut status = [0];
                match stream.read_exact(&mut status) {
                    Ok(()) if status[0] == relay::OK => Ok(socket.take().map(|s| (s, None))),
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        Ok(None)
                    }
                    _ => bail!("The relay disconnected. Start sharing again for a new invitation."),
                }
            }
        }
    }
}

fn host(
    worker: &Worker,
    bind_address: SocketAddr,
    invitation_address: Option<SocketAddr>,
    capture: impl FnMut(FrameDetail) -> Result<ScreenFrame>,
) -> Result<String> {
    let listener = direct_listener(bind_address)?;
    let (config, public_key) = server_config()?;
    let endpoint = invitation_address.unwrap_or(listener.local_addr()?);
    serve_session(
        worker,
        HostTransport::Direct(listener),
        InvitationRoute::Direct(endpoint),
        config,
        &public_key,
        capture,
    )
}

fn direct_listener(bind_address: SocketAddr) -> Result<TcpListener> {
    ensure!(
        !bind_address.ip().is_unspecified() && !bind_address.ip().is_multicast(),
        "Enter this PC’s network address."
    );
    let listener = TcpListener::bind(bind_address).context(
        "Could not listen on this address. Check the address and whether sharing is already open.",
    )?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

enum InvitationRoute {
    Direct(SocketAddr),
    Relay(String),
    LanFallback(SocketAddr),
}

fn serve_session(
    worker: &Worker,
    mut transport: HostTransport,
    route: InvitationRoute,
    config: Arc<ServerConfig>,
    public_key: &[u8],
    mut capture: impl FnMut(FrameDetail) -> Result<ScreenFrame>,
) -> Result<String> {
    if worker.stop.load(Relaxed) {
        return Ok("Sharing stopped.".into());
    }
    let (invitation_prefix, mode) = match route {
        InvitationRoute::Direct(address) => {
            (format!("nearby1.{address}"), InvitationMode::Standard)
        }
        InvitationRoute::Relay(address) => (
            format!("nearby2.{}", URL_SAFE_NO_PAD.encode(address)),
            InvitationMode::Standard,
        ),
        InvitationRoute::LanFallback(address) => {
            (format!("nearby1.{address}"), InvitationMode::LanFallback)
        }
    };
    let mut token = [0; TOKEN_LEN];
    SystemRandom::new()
        .fill(&mut token)
        .map_err(|_| anyhow!("Secure randomness is unavailable."))?;
    let invite = format!(
        "{invitation_prefix}.{}.{}",
        URL_SAFE_NO_PAD.encode(public_key),
        URL_SAFE_NO_PAD.encode(token)
    );
    worker.events.send(Event::Ready {
        invitation: invite,
        mode,
    })?;
    let started = Instant::now();
    while !worker.stop.load(Relaxed) && started.elapsed() < INVITE_LIFETIME {
        let Some((socket, peer)) = transport.accept()? else {
            continue;
        };
        prepare_socket(&socket)?;
        worker.track_socket(&socket)?;
        let mut stream = StreamOwned::new(ServerConnection::new(config.clone())?, socket);
        let mut supplied = [0; TOKEN_LEN + 4];
        let authentication = stream.read_exact(&mut supplied);
        #[cfg(test)]
        if let Err(error) = &authentication {
            eprintln!("host TLS: {error}");
        }
        if authentication.is_err()
            || &supplied[..4] != MAGIC
            || !constant_time_equal(&supplied[4..], &token)
        {
            worker.socket.lock().unwrap().take();
            ensure!(peer.is_some(), "The relay invitation could not be verified. Start sharing again for a new invitation.");
            continue;
        }
        if started.elapsed() >= INVITE_LIFETIME || worker.stop.load(Relaxed) {
            break;
        }
        let allowed = if peer.is_some_and(|peer| auto_approve(&stream.sock, peer)) {
            Decision::Control
        } else {
            request_approval(worker, peer, &mut stream)?
        };
        if matches!(allowed, Decision::Decline) {
            let _ = stream.write_all(&[0]);
            return Ok(
                "Request declined or expired. Start sharing again for a new invitation.".into(),
            );
        }
        if worker.stop.load(Relaxed) {
            return Ok("Sharing stopped.".into());
        }
        drop(transport);
        return share_frames(worker, &mut stream, &mut capture);
    }
    Ok("Invitation expired or sharing stopped.".into())
}

fn serve_password_host(
    worker: &Worker,
    access: HostAccess,
    mut capture: impl FnMut(FrameDetail) -> Result<ScreenFrame>,
) -> Result<String> {
    let listener = TcpListener::bind(access.address)
        .context("Could not listen at the password access address.")?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    #[cfg(any(windows, target_os = "linux"))]
    let _discovery = if !address.ip().is_loopback() {
        crate::lan_discovery::Responder::start(ComputerAddress::Direct(address)).ok()
    } else {
        None
    };
    let (config, public_key) = server_config_with_key(&access.key)?;
    let identity = URL_SAFE_NO_PAD.encode(public_key);
    let mut transport = HostTransport::Direct(listener);
    let ready = || {
        worker.events.send(Event::PasswordReady {
            address,
            identity: identity.clone(),
            device_id: None,
        })
    };
    ready()?;
    while !worker.stop.load(Relaxed) {
        let Some((socket, _)) = transport.accept()? else {
            continue;
        };
        let shared =
            serve_device_peer(worker, Some(&access), false, &config, socket, &mut capture)?;
        if shared && !worker.stop.load(Relaxed) {
            ready()?;
        }
    }
    Ok("Password access stopped.".into())
}

struct RelayHost {
    address: SocketAddr,
    identity: RelayIdentity,
    password: Option<HostAccess>,
    approve_requests: bool,
}

impl RelayHost {
    fn password_only(access: HostAccess) -> Result<Self> {
        let owner = access
            .relay_owner
            .clone()
            .context("Save relay password access in Settings first.")?;
        let key = access.key.clone();
        Ok(Self {
            address: access.address,
            identity: RelayIdentity { key, owner },
            password: Some(access),
            approve_requests: false,
        })
    }
}

fn serve_device_relay(
    worker: &Worker,
    host: RelayHost,
    directory: DirectoryServer,
    mut capture: impl FnMut(FrameDetail) -> Result<ScreenFrame>,
) -> Result<String> {
    let (config, public_key) = server_config_with_key(&host.identity.key)?;
    let identity = URL_SAFE_NO_PAD.encode(&public_key);
    #[cfg(any(windows, target_os = "linux"))]
    let mut discovery = None;
    let mut rejected = 0_u32;
    while !worker.stop.load(Relaxed) {
        let registration = (|| {
            let registration = directory.register(worker, &host.identity.owner, &public_key)?;
            let socket = connect_relay_route(
                worker,
                &directory.address,
                relay::PASSWORD_HOST,
                &registration.ticket,
            )?;
            Ok::<_, anyhow::Error>((registration.id, socket))
        })();
        let (id, socket) = match registration {
            Ok(result) => result,
            Err(_) => {
                worker.socket.lock().unwrap().take();
                worker.events.send(Event::PasswordRelayOffline)?;
                thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        #[cfg(any(windows, target_os = "linux"))]
        if discovery.is_none() {
            discovery = crate::lan_discovery::Responder::start(ComputerAddress::Relay(id)).ok();
        }
        worker.events.send(Event::PasswordReady {
            address: host.address,
            identity: identity.clone(),
            device_id: Some(id),
        })?;
        let mut transport = HostTransport::Relay(Some(socket));
        // Renew idle outbound connections before common NAT idle timeouts.
        let deadline = Instant::now() + Duration::from_secs(60);
        while !worker.stop.load(Relaxed) && Instant::now() < deadline {
            match transport.accept() {
                Ok(Some((socket, _))) => {
                    match serve_device_peer(
                        worker,
                        host.password.as_ref(),
                        host.approve_requests,
                        &config,
                        socket,
                        &mut capture,
                    ) {
                        Ok(true) => rejected = 0,
                        Ok(false) => {
                            rejected = rejected.saturating_add(1);
                            if rejected >= 3 {
                                let delay = Duration::from_secs(1 << (rejected - 3).min(3));
                                let retry = Instant::now() + delay;
                                while !worker.stop.load(Relaxed) && Instant::now() < retry {
                                    thread::sleep(Duration::from_millis(200));
                                }
                            }
                        }
                        Err(_) => {}
                    }
                    break;
                }
                Ok(None) => {}
                Err(_) => break,
            }
        }
        drop(transport);
        worker.socket.lock().unwrap().take();
    }
    Ok("Password access stopped.".into())
}

fn serve_device_peer(
    worker: &Worker,
    password: Option<&HostAccess>,
    approve_requests: bool,
    config: &Arc<ServerConfig>,
    socket: TcpStream,
    capture: &mut impl FnMut(FrameDetail) -> Result<ScreenFrame>,
) -> Result<bool> {
    prepare_socket(&socket)?;
    worker.track_socket(&socket)?;
    let mut stream = StreamOwned::new(ServerConnection::new(config.clone())?, socket);
    let mut magic = [0; 4];
    let response = match stream.read_exact(&mut magic) {
        Ok(()) if &magic == PASSWORD_MAGIC => match password {
            Some(access) if verify_received_password(&mut stream, access).unwrap_or(false) => None,
            Some(_) => Some(0),
            None => {
                // Consume the framed password before replying so older viewers can read the status.
                let _ = read_packet(&mut stream, MAX_PASSWORD).map(Zeroizing::new);
                Some(PASSWORD_DISABLED)
            }
        },
        Ok(()) if &magic == REQUEST_MAGIC && approve_requests => {
            match request_approval(worker, None, &mut stream) {
                Ok(Decision::Control) => None,
                _ => Some(0),
            }
        }
        _ => Some(0),
    };
    let mut shared = false;
    if !worker.stop.load(Relaxed) {
        if let Some(status) = response {
            let _ = stream.write_all(&[status]);
            thread::sleep(Duration::from_millis(700));
        } else {
            // Queued transfers must not carry over from a previous peer.
            let _ = worker.send_file.try_recv();
            worker.received_file.lock().unwrap().take();
            let _ = share_frames(worker, &mut stream, capture);
            shared = true;
        }
    }
    worker.socket.lock().unwrap().take();
    Ok(shared)
}

fn verify_received_password(stream: &mut impl Read, access: &HostAccess) -> Result<bool> {
    let password = Zeroizing::new(read_packet(stream, MAX_PASSWORD)?);
    Ok(access.verify(&password))
}

fn share_frames(
    worker: &Worker,
    stream: &mut (impl Read + Write),
    capture: &mut impl FnMut(FrameDetail) -> Result<ScreenFrame>,
) -> Result<String> {
    stream.write_all(&[2])?;
    worker.events.send(Event::Active(true))?;
    let mut desktop_input = crate::desktop::InputState::default();
    let mut previous_frame: Option<ScreenFrame> = None;
    let mut layout = None::<DisplayLayout>;
    let mut layout_failed = false;
    let mut jpeg = Vec::new();
    let mut detail = FrameDetail::Standard;
    let mut clipboard = None;
    while !worker.stop.load(Relaxed) {
        let input = read_packet(stream, MAX_INPUT).context("The helper disconnected.")?;
        // Older helpers omit this command. New helpers can read larger JPEGs and
        // retain the last image when an unchanged frame is sent as an empty packet.
        let input = match input.strip_prefix(&DETAIL_REQUEST) {
            Some(controls) => {
                detail = FrameDetail::Detailed;
                controls
            }
            None => input.as_slice(),
        };
        let input = if let Some(controls) = input.strip_prefix(&CLIPBOARD_REQUEST) {
            clipboard = ClipboardSync::start().ok();
            controls
        } else {
            input
        };
        let (input, exchange) = if let Some(controls) = input.strip_prefix(&CLIPBOARD_EXCHANGE) {
            let clipboard = clipboard
                .as_ref()
                .context("Clipboard sharing is unavailable.")?;
            (controls, Some(clipboard))
        } else {
            (input, None)
        };
        let clipboard_applied =
            exchange.map_or(Ok(true), |clipboard| receive_clipboard(stream, clipboard))?;
        worker.receive_attachment(stream)?;
        if worker.stop.load(Relaxed) || crate::desktop::emergency_stop() {
            break;
        }
        if clipboard_applied {
            desktop_input.apply(input)?;
        } else {
            // If the OS couldn't accept new clipboard text, don't paste stale text.
            desktop_input.apply(&desktop::command(desktop::RELEASE, 0, 0, 0))?;
        }
        if let Some(request) = input
            .as_chunks::<{ desktop::COMMAND_SIZE }>()
            .0
            .iter()
            .rfind(|command| command[0] == desktop::DISPLAY_LAYOUT)
        {
            desktop_input.apply(&desktop::command(desktop::RELEASE, 0, 0, 0))?;
            let result = match (request[5], &mut layout, &previous_frame) {
                (0, Some(original), _) => original.restore().map(|()| layout = None),
                (0, None, _) | (1, Some(_), _) => Ok(()),
                (1, None, Some(frame)) if frame.displays.len() > 1 => {
                    let index = usize::from(u16::from_le_bytes([request[1], request[2]]));
                    frame
                        .displays
                        .get(index)
                        .context("The selected display is unavailable.")
                        .and_then(|&display| {
                            DisplayLayout::isolate(
                                display,
                                frame.pixels.width(),
                                frame.pixels.height(),
                            )
                        })
                        .map(|original| layout = Some(original))
                }
                _ => Err(anyhow!("The requested display change is unavailable.")),
            };
            layout_failed = result.is_err();
            if let Err(error) = result {
                eprintln!("Display layout change failed: {error:#}");
            }
        }
        let mut frame = capture(detail)?;
        frame.layout = LayoutStatus {
            isolated: layout.is_some(),
            failed: layout_failed,
        };
        let changed = previous_frame.as_ref() != Some(&frame);
        if changed {
            encode_frame(&frame, &mut jpeg, detail, clipboard.is_some())?;
            previous_frame = Some(frame);
        }
        if worker.stop.load(Relaxed) {
            break;
        }
        let payload = if changed || detail == FrameDetail::Standard {
            jpeg.as_slice()
        } else {
            &[]
        };
        write_packet(stream, payload).context("The helper disconnected.")?;
        if let Some(clipboard) = exchange {
            send_clipboard(stream, clipboard.take_text())?;
        }
        worker.send_attachment(stream)?;
    }
    Ok("Sharing stopped.".into())
}

const DISPLAY_MARKER: &[u8] = b"NearbyDisplays\x02";
const DISPLAY_SEGMENT: u8 = 15;

fn send_clipboard(stream: &mut impl Write, text: Option<String>) -> Result<()> {
    write_packet(stream, text.as_deref().unwrap_or_default().as_bytes())
        .context("Could not send the clipboard update.")
}

fn receive_clipboard(stream: &mut impl Read, clipboard: &ClipboardSync) -> Result<bool> {
    let bytes =
        read_packet(stream, clipboard::MAX_TEXT).context("Could not read the clipboard update.")?;
    if bytes.is_empty() {
        return Ok(true);
    }
    let text = String::from_utf8(bytes).context("The clipboard update was not text.")?;
    Ok(clipboard.apply_text(text))
}

fn encode_frame(
    frame: &ScreenFrame,
    output: &mut Vec<u8>,
    detail: FrameDetail,
    clipboard: bool,
) -> Result<()> {
    use jpeg_encoder::SamplingFactor::{F_1_1, F_2_1};

    let width = u16::try_from(frame.pixels.width())?;
    let height = u16::try_from(frame.pixels.height())?;
    // JPEG decoders that predate display selection ignore this application segment.
    let layout = (frame.displays.len() > 1 || frame.layout != LayoutStatus::default() || clipboard)
        .then(|| {
            let mut data = DISPLAY_MARKER.to_vec();
            data.push(
                u8::from(frame.layout.isolated)
                    | (u8::from(frame.layout.failed) << 1)
                    | (u8::from(clipboard) << 2),
            );
            for display in frame.displays.iter().take(MAX_DISPLAYS) {
                for edge in [display.left, display.top, display.right, display.bottom] {
                    data.extend_from_slice(&edge.to_be_bytes());
                }
            }
            data
        });
    let attempts: &[_] = if detail == FrameDetail::Detailed && frame.displays.len() > 1 {
        &[(88, F_1_1), (80, F_2_1), (72, F_2_1), (55, F_2_1)]
    } else {
        &[(88, F_2_1), (80, F_2_1), (72, F_2_1)]
    };
    for &(quality, sampling) in attempts {
        output.clear();
        let mut encoder = jpeg_encoder::Encoder::new(&mut *output, quality);
        encoder.set_sampling_factor(sampling);
        if let Some(layout) = &layout {
            encoder.add_app_segment(DISPLAY_SEGMENT, layout.clone())?;
        }
        encoder.encode(
            frame.pixels.as_raw(),
            width,
            height,
            jpeg_encoder::ColorType::Rgb,
        )?;
        if output.len() <= MAX_FRAME {
            return Ok(());
        }
    }
    bail!("The compressed screen image exceeds the session frame limit.")
}

fn jpeg_displays(jpeg: &[u8], width: u32, height: u32) -> (Vec<Display>, LayoutStatus, bool) {
    let Some(mut segments) = jpeg.strip_prefix(&[0xff, 0xd8]) else {
        return (Vec::new(), LayoutStatus::default(), false);
    };
    while let Some([0xff, marker, high, low, ..]) = segments.get(..4) {
        if *marker == 0xda || *marker == 0xd9 {
            break;
        }
        let length = usize::from(u16::from_be_bytes([*high, *low]));
        let Some(data) = segments.get(4..length + 2) else {
            break;
        };
        if *marker == 0xe0 + DISPLAY_SEGMENT {
            if let Some((&flags, layout)) = data
                .strip_prefix(DISPLAY_MARKER)
                .and_then(<[u8]>::split_first)
            {
                let (rectangles, remainder) = layout.as_chunks::<8>();
                if !remainder.is_empty() || rectangles.len() > MAX_DISPLAYS {
                    break;
                }
                let displays = rectangles
                    .iter()
                    .map(|&[a, b, c, d, e, f, g, h]| Display {
                        left: u16::from_be_bytes([a, b]),
                        top: u16::from_be_bytes([c, d]),
                        right: u16::from_be_bytes([e, f]),
                        bottom: u16::from_be_bytes([g, h]),
                    })
                    .filter(|display| display.fits(width, height))
                    .collect();
                return (
                    displays,
                    LayoutStatus {
                        isolated: flags & 1 != 0,
                        failed: flags & 2 != 0,
                    },
                    flags & 4 != 0,
                );
            }
        }
        segments = &segments[length + 2..];
    }
    (Vec::new(), LayoutStatus::default(), false)
}

fn request_approval(
    worker: &Worker,
    peer: Option<SocketAddr>,
    stream: &mut impl Write,
) -> Result<Decision> {
    let (send, decision) = mpsc::sync_channel(1);
    worker.events.send(Event::Incoming(peer, send))?;
    if let Some(notify) = &worker.notify_request {
        notify();
    }
    let start = Instant::now();
    while !worker.stop.load(Relaxed) && start.elapsed() < APPROVAL_TIMEOUT {
        match decision.try_recv() {
            Ok(decision) => return Ok(decision),
            Err(TryRecvError::Disconnected) => break,
            Err(TryRecvError::Empty) => {
                // Keep the waiting viewer from timing out while the host decides.
                stream.write_all(&[3]).context("The helper disconnected.")?;
                thread::sleep(Duration::from_millis(250));
            }
        }
    }
    Ok(Decision::Decline)
}

pub fn auto_approval_enabled() -> bool {
    cfg!(target_os = "linux") && std::env::var("NEARBY_AUTO_APPROVE_LOCAL").as_deref() == Ok("1")
}

#[cfg(target_os = "linux")]
fn auto_approve(socket: &TcpStream, peer: SocketAddr) -> bool {
    use if_addrs::IfAddr;

    if !auto_approval_enabled() {
        return false;
    }
    let Ok(local) = socket.local_addr() else {
        return false;
    };
    if peer.ip().is_loopback() {
        return local.ip().is_loopback();
    }
    if_addrs::get_if_addrs().is_ok_and(|interfaces| {
        interfaces
            .into_iter()
            .any(|interface| match (interface.addr, local.ip(), peer.ip()) {
                (IfAddr::V4(address), IpAddr::V4(local), IpAddr::V4(peer))
                    if address.ip == local =>
                {
                    let mask = u32::from(address.netmask);
                    mask != 0 && (u32::from(local) & mask) == (u32::from(peer) & mask)
                }
                (IfAddr::V6(address), IpAddr::V6(local), IpAddr::V6(peer))
                    if address.ip == local =>
                {
                    let mask = u128::from(address.netmask);
                    mask != 0 && (u128::from(local) & mask) == (u128::from(peer) & mask)
                }
                _ => false,
            })
    })
}

#[cfg(not(target_os = "linux"))]
fn auto_approve(_: &TcpStream, _: SocketAddr) -> bool {
    false
}

fn viewer(worker: &Worker, invitation: String) -> Result<String> {
    let (endpoint, pin, token) = parse_invite(&invitation)?;
    connect_viewer(worker, endpoint, pin, ViewerAuth::Invitation(token))
}

enum ViewerAuth {
    Invitation([u8; TOKEN_LEN]),
    Password(Login),
    Approval,
}

fn connect_viewer(
    worker: &Worker,
    endpoint: Endpoint,
    pin: Vec<u8>,
    auth: ViewerAuth,
) -> Result<String> {
    let socket = match endpoint {
        Endpoint::Direct(address) => TcpStream::connect_timeout(&address, TIMEOUT).context(
            "Could not reach the other PC. Check the invitation and network connection.",
        )?,
        Endpoint::Relay(address) => connect_relay(worker, &address, relay::HELPER, &pin)?,
        Endpoint::PasswordRelay { address, route } => {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                match connect_relay_route(worker, &address, relay::PASSWORD_HELPER, &route) {
                    Ok(socket) => break socket,
                    Err(error) if !worker.stop.load(Relaxed) && Instant::now() < deadline => {
                        worker.socket.lock().unwrap().take();
                        drop(error);
                        thread::sleep(Duration::from_millis(450));
                    }
                    Err(error) => {
                        return Err(error).context("The device is unavailable through the relay.")
                    }
                }
            }
        }
    };
    prepare_socket(&socket)?;
    worker.track_socket(&socket)?;
    let mut stream = secure_transport::connect(socket, pin)?;
    match &auth {
        ViewerAuth::Invitation(token) => {
            let mut hello = MAGIC.to_vec();
            hello.extend_from_slice(token);
            stream
                .write_all(&hello)
                .context("The invitation could not be verified.")?;
        }
        ViewerAuth::Password(login) => {
            ensure!(
                login.password.len() <= MAX_PASSWORD,
                "The password is too long."
            );
            stream
                .write_all(PASSWORD_MAGIC)
                .context("Could not verify the host identity or reach password access.")?;
            write_packet(&mut stream, login.password.as_bytes())
                .context("Could not send the password.")?;
        }
        ViewerAuth::Approval => stream
            .write_all(REQUEST_MAGIC)
            .context("Could not send the access request.")?,
    }
    let started = Instant::now();
    let control = loop {
        if worker.stop.load(Relaxed) {
            return Ok("Connection cancelled.".into());
        }
        if started.elapsed() >= APPROVAL_TIMEOUT + TIMEOUT {
            bail!("The request expired before it was accepted.");
        }
        let mut response = [0];
        stream
            .read_exact(&mut response)
            .context("The other PC closed the request.")?;
        match response[0] {
            0 if matches!(&auth, ViewerAuth::Password(_)) => {
                bail!("The host rejected the password.")
            }
            0 => bail!("The request was declined or expired."),
            1 => break false,
            2 => break true,
            3 => {}
            PASSWORD_DISABLED if matches!(&auth, ViewerAuth::Password(_)) => {
                bail!("Password access is off. Use Request access to ask the sharing computer to approve.")
            }
            _ => bail!("The other PC uses an incompatible version."),
        }
    };
    if let ViewerAuth::Password(login) = auth {
        let events = worker.events.clone();
        thread::spawn(move || {
            if login.save().is_err() {
                let _ = events.send(Event::CredentialWarning);
            }
        });
    }
    worker.events.send(Event::Active(control))?;
    let mut previous_jpeg = None;
    let mut advertise_detail = true;
    let clipboard = if control {
        ClipboardSync::start().ok()
    } else {
        None
    };
    let mut clipboard_negotiated = false;
    while !worker.stop.load(Relaxed) {
        let start = Instant::now();
        let mut input = Vec::new();
        if std::mem::take(&mut advertise_detail) {
            input.extend_from_slice(&DETAIL_REQUEST);
            if clipboard.is_some() {
                input.extend_from_slice(&CLIPBOARD_REQUEST);
            }
        }
        let exchange = clipboard.as_ref().filter(|_| clipboard_negotiated);
        if exchange.is_some() {
            input.extend_from_slice(&CLIPBOARD_EXCHANGE);
        }
        if control {
            worker
                .input
                .lock()
                .map_err(|_| anyhow!("Could not read queued input."))?
                .drain_packet(&mut input);
        }
        write_packet(&mut stream, &input).context("The shared session ended.")?;
        if let Some(clipboard) = exchange {
            let observed = clipboard.take_text();
            let pasted = worker.paste_text.lock().unwrap().take();
            send_clipboard(&mut stream, pasted.or(observed))?;
        }
        worker.send_attachment(&mut stream)?;
        let jpeg = read_packet(&mut stream, MAX_FRAME).context("The shared session ended.")?;
        if let Some(clipboard) = exchange {
            receive_clipboard(&mut stream, clipboard)?;
        }
        worker.receive_attachment(&mut stream)?;
        if !jpeg.is_empty() && previous_jpeg.as_ref() != Some(&jpeg) {
            use image::ImageDecoder as _;

            let mut reader = image::ImageReader::with_format(
                std::io::Cursor::new(jpeg.as_slice()),
                image::ImageFormat::Jpeg,
            );
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(desktop::DETAILED_FRAME_EDGE);
            limits.max_image_height = Some(desktop::DETAILED_FRAME_EDGE);
            limits.max_alloc = Some(64 * 1024 * 1024);
            reader.limits(limits);
            let decoder = reader.into_decoder()?;
            let (width, height) = decoder.dimensions();
            ensure!(
                u64::from(width) * u64::from(height) <= u64::from(desktop::DETAILED_FRAME_PIXELS),
                "The shared screen exceeds the maximum frame size."
            );
            let pixels = image::DynamicImage::from_decoder(decoder)?.into_rgb8();
            let (displays, layout, clipboard_acknowledged) =
                jpeg_displays(&jpeg, pixels.width(), pixels.height());
            clipboard_negotiated |= clipboard_acknowledged;
            *worker.frame.lock().unwrap() = Some(ScreenFrame {
                pixels,
                displays,
                layout,
            });
            previous_jpeg = Some(jpeg);
        }
        thread::sleep(FRAME_INTERVAL.saturating_sub(start.elapsed()));
    }
    Ok("Disconnected.".into())
}

fn prepare_socket(socket: &TcpStream) -> Result<()> {
    socket.set_nonblocking(false)?;
    socket.set_nodelay(true)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Endpoint {
    Direct(SocketAddr),
    Relay(String),
    PasswordRelay {
        address: String,
        route: [u8; relay::ROUTE_LEN],
    },
}

pub const INVITE_MAX: usize = 512;
type Invite = (Endpoint, Vec<u8>, [u8; TOKEN_LEN]);

fn parse_invite(invitation: &str) -> Result<Invite> {
    fn parse(invitation: &str) -> Option<Invite> {
        if invitation.len() > INVITE_MAX {
            return None;
        }
        // The address contains dots for IPv4 and can contain colons for IPv6.
        let (address_and_key, token) = invitation.trim().rsplit_once('.')?;
        let (prefix, address_and_key) = address_and_key.split_once('.')?;
        let (address, key) = address_and_key.rsplit_once('.')?;
        let endpoint = match prefix {
            "nearby1" => {
                let address = address.parse::<SocketAddr>().ok()?;
                if address.port() == 0 {
                    return None;
                }
                Endpoint::Direct(address)
            }
            "nearby2" => {
                let address = String::from_utf8(URL_SAFE_NO_PAD.decode(address).ok()?).ok()?;
                if !valid_relay_endpoint(&address) {
                    return None;
                }
                Endpoint::Relay(address)
            }
            _ => return None,
        };
        let key = URL_SAFE_NO_PAD.decode(key).ok()?;
        let token = URL_SAFE_NO_PAD.decode(token).ok()?.try_into().ok()?;
        (key.len() == 44).then_some((endpoint, key, token))
    }
    parse(invitation).context("Paste the full invitation from the other PC.")
}

pub fn valid_relay_endpoint(endpoint: &str) -> bool {
    if let Ok(address) = endpoint.parse::<SocketAddr>() {
        return address.port() != 0
            && !address.ip().is_unspecified()
            && !address.ip().is_multicast();
    }
    let Some((name, port)) = endpoint.rsplit_once(':') else {
        return false;
    };
    port.parse::<u16>().is_ok_and(|port| port != 0)
        && name.len() <= 253
        && name.trim_end_matches('.').split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

fn connect_relay(worker: &Worker, endpoint: &str, role: u8, pin: &[u8]) -> Result<TcpStream> {
    let route = ring::digest::digest(&ring::digest::SHA256, pin);
    connect_relay_route(worker, endpoint, role, route.as_ref().try_into()?)
}

fn relay_socket(worker: &Worker, endpoint: &str) -> Result<TcpStream> {
    let socket = dial_relay(endpoint, || worker.stop.load(Relaxed))?;
    worker.track_socket(&socket)?;
    Ok(socket)
}

fn dial_relay(endpoint: &str, cancelled: impl Fn() -> bool) -> Result<TcpStream> {
    let addresses = endpoint
        .to_socket_addrs()
        .context("Could not find the relay server.")?;
    let deadline = Instant::now() + TIMEOUT;
    let mut connected = None;
    for address in addresses {
        ensure!(!cancelled(), "Connection cancelled.");
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if let Ok(socket) =
            TcpStream::connect_timeout(&address, remaining.min(Duration::from_secs(2)))
        {
            connected = Some(socket);
            break;
        }
    }
    let socket = connected
        .context("Could not reach the relay server. Check its address and that it is running.")?;
    prepare_socket(&socket)?;
    Ok(socket)
}

fn relay_header(socket: &mut TcpStream, role: u8, route: &[u8; relay::ROUTE_LEN]) -> Result<()> {
    let mut header = [0; 5 + relay::ROUTE_LEN];
    header[..4].copy_from_slice(relay::MAGIC);
    header[4] = role;
    header[5..].copy_from_slice(route);
    socket
        .write_all(&header)
        .context("Could not contact the relay server.")
}

fn connect_relay_route(
    worker: &Worker,
    endpoint: &str,
    role: u8,
    route: &[u8; relay::ROUTE_LEN],
) -> Result<TcpStream> {
    let mut socket = relay_socket(worker, endpoint)?;
    relay_header(&mut socket, role, route)?;
    let mut status = [0];
    socket
        .read_exact(&mut status)
        .context("The relay server did not confirm the connection.")?;
    ensure!(
        status[0] == relay::OK,
        "No sharing computer responded at this relay address."
    );
    Ok(socket)
}

struct DirectoryServer {
    address: String,
    pin: Vec<u8>,
}

#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
pub fn connect_for_update() -> Result<impl Read + Write> {
    let directory = DirectoryServer::configured()?;
    directory.secure_stream(dial_relay(&directory.address, || false)?)
}

impl DirectoryServer {
    fn configured() -> Result<Self> {
        Self::from_settings(
            crate::DEFAULT_RELAY_ADDRESS,
            option_env!("NEARBY_DIRECTORY_PIN"),
        )
    }

    fn from_settings(address: &str, pin: Option<&str>) -> Result<Self> {
        let address = address.trim();
        ensure!(
            valid_relay_endpoint(address),
            "No relay directory address is configured."
        );
        let encoded = pin
            .context("No trusted relay directory identity is configured.")?
            .trim();
        let pin = URL_SAFE_NO_PAD
            .decode(encoded)
            .context("Invalid relay directory identity.")?;
        ensure!(
            pin.len() == relay::IDENTITY_LEN,
            "Invalid relay directory identity."
        );
        Ok(Self {
            address: address.into(),
            pin,
        })
    }

    fn connect(&self, worker: &Worker) -> Result<StreamOwned<rustls::ClientConnection, TcpStream>> {
        self.secure_stream(relay_socket(worker, &self.address)?)
    }

    fn secure_stream(
        &self,
        mut socket: TcpStream,
    ) -> Result<StreamOwned<rustls::ClientConnection, TcpStream>> {
        relay_header(&mut socket, relay::DIRECTORY, &[0; relay::ROUTE_LEN])?;
        secure_transport::connect(socket, self.pin.clone())
    }

    fn register(
        &self,
        worker: &Worker,
        owner: &[u8; relay::ROUTE_LEN],
        identity: &[u8],
    ) -> Result<relay::RegisterResponse> {
        ensure!(
            identity.len() == relay::IDENTITY_LEN,
            "Invalid device identity."
        );
        let mut stream = self.connect(worker)?;
        stream.write_all(&[relay::REGISTER_DEVICE])?;
        stream.write_all(owner)?;
        stream.write_all(identity)?;
        stream.flush()?;
        relay::RegisterResponse::read_from(&mut stream)
    }

    fn lookup(
        &self,
        worker: &Worker,
        id: relay::DeviceId,
    ) -> Result<([u8; relay::ROUTE_LEN], [u8; relay::IDENTITY_LEN])> {
        let mut stream = self.connect(worker)?;
        stream.write_all(&[relay::LOOK_UP_DEVICE])?;
        stream.write_all(&id.to_bytes())?;
        stream.flush()?;
        let mut status = [0];
        stream.read_exact(&mut status)?;
        ensure!(
            status[0] == relay::OK,
            "Device ID {id} was not found in the relay directory."
        );
        let mut route = [0; relay::ROUTE_LEN];
        let mut identity = [0; relay::IDENTITY_LEN];
        stream.read_exact(&mut route)?;
        stream.read_exact(&mut identity)?;
        Ok((route, identity))
    }
}

pub fn directory_available() -> bool {
    DirectoryServer::configured().is_ok()
}

fn read_packet(stream: &mut impl Read, max: usize) -> Result<Vec<u8>> {
    let mut size = [0; 4];
    stream.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    ensure!(size <= max, "The other PC sent an oversized message.");
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn write_packet(stream: &mut impl Write, bytes: &[u8]) -> Result<()> {
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(bytes)?;
    Ok(())
}

#[allow(deprecated)]
fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    ring::constant_time::verify_slices_are_equal(left, right).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_directory_requires_an_explicit_address_and_pin() {
        let pin = URL_SAFE_NO_PAD.encode([0; relay::IDENTITY_LEN]);
        assert!(DirectoryServer::from_settings("", Some(&pin)).is_err());
        assert!(DirectoryServer::from_settings("relay.example.com:47686", None).is_err());
        assert!(
            DirectoryServer::from_settings("relay.example.com:47686", Some("invalid")).is_err()
        );
        let directory =
            DirectoryServer::from_settings("relay.example.com:47686", Some(&pin)).unwrap();
        assert_eq!(directory.address, "relay.example.com:47686");
    }

    #[test]
    fn queued_motion_keeps_the_latest_position_between_button_events() {
        let mut input = InputQueue::default();
        let count = u16::try_from(MAX_QUEUED_INPUT + 100).unwrap();
        let press = desktop::command(desktop::BUTTON, 100, 100, 0);
        let release = desktop::command(desktop::BUTTON, 200, 100, 1);
        let motion = |x| desktop::command(desktop::MOVE, x, 100, 0);
        assert!(input.push((0..count).map(motion)));
        assert!(input.push([press]));
        assert!(input.push((0..count).map(motion)));
        assert!(input.push([release]));
        let mut packet = Vec::new();
        input.drain_packet(&mut packet);
        assert_eq!(
            packet,
            [motion(count - 1), press, motion(count - 1), release].concat()
        );
    }

    #[test]
    fn queued_input_spans_packets_and_overflow_releases_held_inputs() {
        let mut input = InputQueue::default();
        let key = desktop::command(desktop::KEY, 65, 0, 0);
        let count = MAX_INPUT / desktop::COMMAND_SIZE;
        assert!(input.push(std::iter::repeat_n(key, count + 1)));
        let mut first = DETAIL_REQUEST.to_vec();
        input.drain_packet(&mut first);
        assert_eq!(first.len(), count * desktop::COMMAND_SIZE);
        assert_eq!(&first[desktop::COMMAND_SIZE..], key.repeat(count - 1));
        let mut second = Vec::new();
        input.drain_packet(&mut second);
        assert_eq!(second, [key, key].concat());

        let layout = desktop::command(desktop::DISPLAY_LAYOUT, 0, 0, 1);
        assert!(input.push([layout]));
        assert!(!input.push(std::iter::repeat_n(key, MAX_QUEUED_INPUT)));
        let mut recovery = Vec::new();
        input.drain_packet(&mut recovery);
        assert_eq!(
            recovery,
            [desktop::command(desktop::RELEASE, 0, 0, 0), layout].concat()
        );
    }
    use std::sync::atomic::AtomicUsize;

    fn next(session: &Session) -> Event {
        session
            .events
            .recv_timeout(Duration::from_secs(7))
            .expect("session event")
    }

    fn start(
        mut capture: impl FnMut(FrameDetail) -> Result<ScreenFrame> + Send + 'static,
    ) -> (Session, String) {
        let host =
            spawn(move |worker| host(worker, (Ipv4Addr::LOCALHOST, 0).into(), None, &mut capture));
        let Event::Ready { invitation, .. } = next(&host) else {
            panic!("missing invitation")
        };
        (host, invitation)
    }

    fn frame(_: FrameDetail) -> Result<ScreenFrame> {
        Ok(ScreenFrame {
            pixels: image::RgbImage::from_pixel(32, 16, image::Rgb([15, 105, 190])),
            displays: vec![
                Display {
                    left: 0,
                    top: 0,
                    right: 16,
                    bottom: 16,
                },
                Display {
                    left: 16,
                    top: 0,
                    right: 32,
                    bottom: 16,
                },
            ],
            layout: LayoutStatus::default(),
        })
    }

    #[test]
    fn monitor_switch_survives_input_flood_while_waiting_for_a_frame() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let (config, pin) = server_config().unwrap();
        let (waiting, frame_pending) = mpsc::sync_channel(1);
        let (resume, resume_stream) = mpsc::sync_channel(1);
        let isolate = desktop::command(desktop::DISPLAY_LAYOUT, 0, 0, 1);
        let restore = desktop::command(desktop::DISPLAY_LAYOUT, 0, 0, 0);
        let motion = |x| desktop::command(desktop::MOVE, x, 100, 0);
        let host = thread::spawn(move || -> Result<()> {
            let (socket, _) = listener.accept()?;
            prepare_socket(&socket)?;
            let mut stream = StreamOwned::new(ServerConnection::new(config)?, socket);
            let mut hello = [0; MAGIC.len() + TOKEN_LEN];
            stream.read_exact(&mut hello)?;
            assert_eq!(&hello[..MAGIC.len()], MAGIC);
            stream.write_all(&[2])?;
            let receive = |stream: &mut StreamOwned<ServerConnection, TcpStream>| {
                let input = read_packet(stream, MAX_INPUT)?;
                assert!(matches!(transfer::receive(stream, true)?, Received::NoFile));
                Ok::<_, anyhow::Error>(input)
            };
            let reply = |stream: &mut StreamOwned<ServerConnection, TcpStream>, jpeg: &[u8]| {
                write_packet(stream, jpeg)?;
                transfer::send(stream, None)
            };
            let mut frame = frame(FrameDetail::Standard)?;
            let mut both = Vec::new();
            encode_frame(&frame, &mut both, FrameDetail::Detailed, false)?;
            receive(&mut stream)?;
            reply(&mut stream, &both)?;
            receive(&mut stream)?;
            waiting.send(())?;
            resume_stream.recv_timeout(TIMEOUT)?;
            reply(&mut stream, &[])?;
            let input = receive(&mut stream)?;
            let release = desktop::command(desktop::RELEASE, 0, 0, 0);
            assert_eq!(input, [release, isolate, motion(9_999)].concat());
            frame.displays.truncate(1);
            frame.layout.isolated = true;
            let mut single = Vec::new();
            encode_frame(&frame, &mut single, FrameDetail::Detailed, false)?;
            reply(&mut stream, &single)?;
            loop {
                let input = receive(&mut stream)?;
                if input == [release, restore].concat() {
                    break;
                }
                assert!(input.is_empty());
                reply(&mut stream, &[])?;
            }
            reply(&mut stream, &both)?;
            Ok(())
        });
        let viewer = spawn(move |worker| {
            connect_viewer(
                worker,
                Endpoint::Direct(address),
                pin,
                ViewerAuth::Invitation([0; TOKEN_LEN]),
            )
        });
        assert!(matches!(next(&viewer), Event::Active(true)));
        frame_pending.recv_timeout(TIMEOUT).unwrap();
        let wait_for_displays = |number| {
            let deadline = Instant::now() + TIMEOUT;
            loop {
                if viewer.frame.lock().unwrap().as_ref().is_some_and(|frame| {
                    frame.displays.len() == number && frame.layout.isolated == (number == 1)
                }) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "expected {number} active displays"
                );
                thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for_displays(2);
        viewer.release_input();
        assert!(viewer.queue_input([isolate]));
        assert!(viewer.queue_input((0..10_000).map(motion)));
        resume.send(()).unwrap();
        wait_for_displays(1);
        viewer.release_input();
        assert!(viewer.queue_input([restore]));
        wait_for_displays(2);
        host.join().unwrap().unwrap();
    }

    #[test]
    fn detailed_stream_sends_idle_marker_only_to_updated_viewers() {
        for detail in [FrameDetail::Standard, FrameDetail::Detailed] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let address = listener.local_addr().unwrap();
            let host = spawn(move |worker| {
                let (mut stream, _) = listener.accept()?;
                prepare_socket(&stream)?;
                share_frames(worker, &mut stream, &mut |requested| {
                    assert_eq!(requested, detail);
                    frame(requested)
                })
            });
            let mut viewer = TcpStream::connect(address).unwrap();
            prepare_socket(&viewer).unwrap();
            let mut approval = [0];
            viewer.read_exact(&mut approval).unwrap();
            assert_eq!(approval, [2]);

            let first_input = if detail == FrameDetail::Detailed {
                &DETAIL_REQUEST[..]
            } else {
                &[]
            };
            let mut receive = |input| {
                write_packet(&mut viewer, input).unwrap();
                transfer::send(&mut viewer, None).unwrap();
                let jpeg = read_packet(&mut viewer, MAX_FRAME).unwrap();
                assert!(matches!(
                    transfer::receive(&mut viewer, true).unwrap(),
                    Received::NoFile
                ));
                jpeg
            };
            let first = receive(first_input);
            assert_eq!(jpeg_displays(&first, 32, 16).0.len(), 2);
            let second = receive(&[]);
            if detail == FrameDetail::Detailed {
                assert!(second.is_empty());
            } else {
                assert_eq!(second, first);
            }
            drop(host);
        }
    }

    #[test]
    fn clipboard_capability_keeps_the_frame_a_valid_jpeg() {
        let frame = frame(FrameDetail::Standard).unwrap();
        let mut jpeg = Vec::new();
        encode_frame(&frame, &mut jpeg, FrameDetail::Standard, true).unwrap();
        let (displays, _, clipboard) = jpeg_displays(&jpeg, 32, 16);
        assert!(clipboard);
        assert_eq!(displays, frame.displays);
        assert_eq!(
            image::load_from_memory(&jpeg)
                .unwrap()
                .into_rgb8()
                .dimensions(),
            (32, 16)
        );
        encode_frame(&frame, &mut jpeg, FrameDetail::Standard, false).unwrap();
        assert!(!jpeg_displays(&jpeg, 32, 16).2);
    }

    #[test]
    fn password_host_rejects_wrong_credentials_and_accepts_a_reconnect() {
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        let password = "test-only password #3";
        let access = HostAccess::new((Ipv4Addr::LOCALHOST, 0).into(), password, None).unwrap();
        let host = spawn(move |worker| serve_password_host(worker, access, frame));
        let Event::PasswordReady {
            address, identity, ..
        } = next(&host)
        else {
            panic!("password listener did not start");
        };
        let login = |supplied: &str, host_identity: &str| Login {
            address: ComputerAddress::Direct(address),
            identity: host_identity.to_owned(),
            password: Zeroizing::new(supplied.to_owned()),
            remember: true,
        };
        let wrong_identity = join_with_password(login(password, &URL_SAFE_NO_PAD.encode([0; 44])));
        assert!(matches!(next(&wrong_identity), Event::Finished(_)));
        let wrong_password = join_with_password(login("different passphrase", &identity));
        assert!(
            matches!(next(&wrong_password), Event::Finished(message) if message.contains("rejected"))
        );
        for _ in 0..2 {
            let viewer = join_with_password(login(password, &identity));
            assert!(matches!(next(&host), Event::Active(true)));
            assert!(matches!(next(&viewer), Event::Active(true)));
            drop(viewer);
            assert!(matches!(
                next(&host),
                Event::PasswordReady { address: ready_address, identity: ready_identity, .. }
                    if ready_address == address && ready_identity == identity
            ));
        }
    }

    #[test]
    fn unattended_device_id_reconnects_without_an_inbound_listener() {
        let directory = tempfile::tempdir().unwrap();
        let key = secure_transport::generate_key().unwrap();
        let (_, pin) = server_config_with_key(&key).unwrap();
        std::fs::write(directory.path().join("directory-key.pk8"), key).unwrap();
        let relay = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = relay.local_addr().unwrap().to_string();
        let path = directory.path().to_owned();
        // The test exercises a finite sequence of paired and directory connections.
        thread::spawn(move || {
            crate::relay_server::serve_directory(relay, Some(16), &path).unwrap()
        });
        let connect = || DirectoryServer {
            address: address.clone(),
            pin: pin.clone(),
        };
        let mut access =
            HostAccess::new((Ipv4Addr::LOCALHOST, 0).into(), "desk123!", None).unwrap();
        access.relay_owner = Some(Zeroizing::new([7; relay::ROUTE_LEN]));
        let directory_server = connect();
        let host = spawn(move |worker| {
            serve_device_relay(
                worker,
                RelayHost::password_only(access)?,
                directory_server,
                frame,
            )
        });
        let Event::PasswordReady {
            device_id: Some(id),
            ..
        } = next(&host)
        else {
            panic!("missing unattended device ID")
        };
        let endpoint = ComputerAddress::Relay(id);
        for password in ["wrong123!", "desk123!", "desk123!"] {
            let directory_server = connect();
            let viewer = spawn(move |worker| {
                password_viewer(
                    worker,
                    Login {
                        address: endpoint,
                        identity: String::new(),
                        password: Zeroizing::new(password.to_owned()),
                        remember: false,
                    },
                    || Ok(directory_server),
                )
            });
            if password == "wrong123!" {
                assert!(
                    matches!(next(&viewer), Event::Finished(message) if message.contains("rejected"))
                );
            } else {
                let mut event = next(&viewer);
                if matches!(event, Event::CredentialWarning) {
                    event = next(&viewer);
                }
                assert!(matches!(event, Event::Active(true)));
                assert!(matches!(next(&host), Event::Active(true)));
                let deadline = Instant::now() + TIMEOUT;
                while viewer.frame.lock().unwrap().is_none() {
                    assert!(Instant::now() < deadline, "missing relayed screen frame");
                    thread::sleep(Duration::from_millis(15));
                }
            }
            drop(viewer);
            assert!(
                matches!(next(&host), Event::PasswordReady { device_id: Some(current), .. } if current == id)
            );
        }
        assert!(
            std::fs::read_to_string(directory.path().join("devices.txt"))
                .unwrap()
                .starts_with(&id.to_string())
        );
        let _ = Login::forget(endpoint);
    }

    #[test]
    fn device_id_requests_need_explicit_approval_when_password_access_is_off() {
        let directory = tempfile::tempdir().unwrap();
        let key = secure_transport::generate_key().unwrap();
        let (_, pin) = server_config_with_key(&key).unwrap();
        std::fs::write(directory.path().join("directory-key.pk8"), key).unwrap();
        let relay = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = relay.local_addr().unwrap().to_string();
        let path = directory.path().to_owned();
        thread::spawn(move || {
            crate::relay_server::serve_directory(relay, Some(16), &path).unwrap()
        });
        let directory_server = || DirectoryServer {
            address: address.clone(),
            pin: pin.clone(),
        };
        let address = (Ipv4Addr::LOCALHOST, 0).into();
        let mut access = HostAccess::new(address, "fixture42!", None).unwrap();
        access.relay_owner = Some(Zeroizing::new([12; relay::ROUTE_LEN]));
        let mut configuration = RelayHost::password_only(access).unwrap();
        configuration.approve_requests = true;
        let key = configuration.identity.key.clone();
        let owner = configuration.identity.owner.clone();
        let server = directory_server();
        let host = spawn(move |worker| serve_device_relay(worker, configuration, server, frame));
        let Event::PasswordReady {
            device_id: Some(id),
            ..
        } = next(&host)
        else {
            panic!("missing device ID");
        };
        let server = directory_server();
        let viewer = spawn(move |worker| approval_viewer(worker, id, "", server));
        let Event::Incoming(None, decision) = next(&host) else {
            panic!("an explicit request must prompt even when the host has a password");
        };
        decision.send(Decision::Decline).unwrap();
        assert!(matches!(next(&viewer), Event::Finished(message) if message.contains("declined")));
        drop(viewer);
        drop(host);

        let server = directory_server();
        let host = spawn(move |worker| {
            let approval_only = RelayHost {
                address,
                identity: RelayIdentity { key, owner },
                password: None,
                approve_requests: true,
            };
            serve_device_relay(worker, approval_only, server, frame)
        });
        assert!(
            matches!(next(&host), Event::PasswordReady { device_id: Some(current), .. } if current == id)
        );
        let server = directory_server();
        let viewer = spawn(move |worker| {
            password_viewer(
                worker,
                Login {
                    address: ComputerAddress::Relay(id),
                    identity: String::new(),
                    password: Zeroizing::new("fixture42!".into()),
                    remember: false,
                },
                || Ok(server),
            )
        });
        assert!(
            matches!(next(&viewer), Event::Finished(message) if message.contains("Password access is off"))
        );
        assert!(
            matches!(next(&host), Event::PasswordReady { device_id: Some(current), .. } if current == id)
        );
        drop(viewer);

        let server = directory_server();
        let viewer = spawn(move |worker| approval_viewer(worker, id, "", server));
        let Event::Incoming(None, decision) = next(&host) else {
            panic!("missing approval prompt on the password-disabled host");
        };
        assert!(viewer
            .events
            .recv_timeout(Duration::from_millis(150))
            .is_err());
        assert!(viewer.frame.lock().unwrap().is_none());
        decision.send(Decision::Control).unwrap();
        assert!(matches!(next(&viewer), Event::Active(true)));
        assert!(matches!(next(&host), Event::Active(true)));
    }

    #[test]
    fn invitation_uses_public_address_and_port_without_binding_to_them() {
        let endpoint = "203.0.113.10:49443".parse().unwrap();
        let session = spawn(move |worker| {
            host(
                worker,
                (Ipv4Addr::LOCALHOST, 0).into(),
                Some(endpoint),
                frame,
            )
        });
        let Event::Ready { invitation, .. } = next(&session) else {
            panic!("missing invitation");
        };
        assert_eq!(
            parse_invite(&invitation).unwrap().0,
            Endpoint::Direct(endpoint)
        );
    }

    #[test]
    fn outbound_relay_shares_only_after_approval() {
        let relay = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = relay.local_addr().unwrap();
        let server = thread::spawn(move || crate::relay_server::serve(relay, Some(2)).unwrap());
        let captures = Arc::new(AtomicUsize::new(0));
        let counter = captures.clone();
        let host = spawn(move |worker| {
            relay_host(
                worker,
                format!("localhost:{}", address.port()),
                Some((Ipv4Addr::LOCALHOST, 0).into()),
                move |detail| {
                    assert_eq!(detail, FrameDetail::Detailed);
                    counter.fetch_add(1, Relaxed);
                    frame(detail)
                },
            )
        });
        let Event::Ready {
            invitation,
            mode: InvitationMode::Standard,
        } = next(&host)
        else {
            panic!("relay registration failed");
        };
        assert!(invitation.starts_with("nearby2."));
        let viewer = join(invitation);
        let Event::Incoming(None, approval) = next(&host) else {
            panic!("relayed approval request did not arrive");
        };
        assert_eq!(captures.load(Relaxed), 0);
        assert!(viewer.frame.lock().unwrap().is_none());
        approval.send(Decision::Control).unwrap();
        assert!(matches!(next(&host), Event::Active(true)));
        assert!(matches!(next(&viewer), Event::Active(true)));
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(image) = viewer.frame.lock().unwrap().take() {
                assert_eq!(image.pixels.dimensions(), (32, 16));
                assert_eq!(
                    image.displays,
                    frame(FrameDetail::Detailed).unwrap().displays
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no frame delivered through the relay"
            );
            thread::sleep(Duration::from_millis(15));
        }
        drop(host);
        assert!(matches!(next(&viewer), Event::Finished(_)));
        server.join().unwrap();
    }

    #[test]
    fn unavailable_relay_falls_back_to_a_working_local_invitation() {
        let relay = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let endpoint = relay.local_addr().unwrap().to_string();
        let server = thread::spawn(move || {
            let (mut socket, _) = relay.accept().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut header = [0; 5 + relay::ROUTE_LEN];
            socket.read_exact(&mut header).unwrap();
            // The TCP connection works, but the relay cannot register the invitation.
        });
        let host = spawn(move |worker| {
            relay_host(
                worker,
                endpoint,
                Some((Ipv4Addr::LOCALHOST, 0).into()),
                frame,
            )
        });
        let Event::Ready {
            invitation,
            mode: InvitationMode::LanFallback,
        } = next(&host)
        else {
            panic!("missing local fallback invitation");
        };
        assert!(matches!(
            parse_invite(&invitation).unwrap().0,
            Endpoint::Direct(_)
        ));
        let viewer = join(invitation);
        let Event::Incoming(Some(_), approval) = next(&host) else {
            panic!("missing local approval request");
        };
        approval.send(Decision::Control).unwrap();
        assert!(matches!(next(&host), Event::Active(true)));
        assert!(matches!(next(&viewer), Event::Active(true)));
        server.join().unwrap();
    }

    #[test]
    fn approving_full_control_starts_screen_sharing() {
        let captures = Arc::new(AtomicUsize::new(0));
        let counter = captures.clone();
        let (host, invitation) = start(move |detail| {
            counter.fetch_add(1, Relaxed);
            frame(detail)
        });
        let viewer = join(invitation);
        let Event::Incoming(_, approval) = next(&host) else {
            panic!("missing request")
        };
        thread::sleep(Duration::from_millis(300));
        assert_eq!(captures.load(Relaxed), 0);
        assert!(viewer.frame.lock().unwrap().is_none());
        approval.send(Decision::Control).unwrap();
        assert!(matches!(next(&host), Event::Active(true)));
        assert!(matches!(next(&viewer), Event::Active(true)));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(frame) = viewer.frame.lock().unwrap().take() {
                assert_eq!(frame.pixels.dimensions(), (32, 16));
                assert!(frame.pixels.get_pixel(0, 0)[2] > 170);
                break;
            }
            assert!(Instant::now() < deadline, "no decoded screen");
            thread::sleep(Duration::from_millis(15));
        }
        drop(host);
        assert!(matches!(next(&viewer), Event::Finished(_)));
    }

    #[test]
    fn invalid_pin_and_declined_request_do_not_share() {
        let (host, invitation) = start(|_| panic!("screen capture without consent"));
        let (Endpoint::Direct(address), _, secret) = parse_invite(&invitation).unwrap() else {
            panic!("expected a direct invitation");
        };
        let wrong_pin = format!(
            "nearby1.{address}.{}.{}",
            URL_SAFE_NO_PAD.encode([0; 44]),
            URL_SAFE_NO_PAD.encode(secret)
        );
        let rejected = join(wrong_pin);
        assert!(matches!(next(&rejected), Event::Finished(_)));
        let viewer = join(invitation);
        let Event::Incoming(_, approval) = next(&host) else {
            panic!("missing request")
        };
        approval.send(Decision::Decline).unwrap();
        assert!(matches!(next(&viewer), Event::Finished(_)));
        assert!(matches!(next(&host), Event::Finished(_)));
        assert!(viewer.frame.lock().unwrap().is_none());
    }

    #[test]
    fn both_participants_can_send_a_file_after_approval() {
        let (host, invitation) = start(frame);
        let viewer = join(invitation);
        let Event::Incoming(_, approval) = next(&host) else {
            panic!("missing request");
        };
        approval.send(Decision::Control).unwrap();
        assert!(matches!(next(&host), Event::Active(true)));
        assert!(matches!(next(&viewer), Event::Active(true)));
        for (from, to, name, content) in [
            (&host, &viewer, "notes.txt", b"host notes".as_slice()),
            (&viewer, &host, "steps.txt", b"helper steps".as_slice()),
        ] {
            assert!(from
                .send_file
                .send(Attachment {
                    name: name.into(),
                    content: content.to_vec(),
                })
                .is_ok());
            assert!(matches!(next(from), Event::TransferStatus(_)));
            let received = to
                .received_file
                .lock()
                .unwrap()
                .take()
                .expect("received file");
            assert_eq!(received.name, name);
            assert_eq!(received.content, content);
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires an interactive Windows desktop"]
    fn captures_windows_displays() {
        use windows_sys::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        // SAFETY: Passing a predefined DPI-awareness context changes only this test process.
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let standard = desktop::capture(FrameDetail::Standard).unwrap();
        let frame = desktop::capture(FrameDetail::Detailed).unwrap();
        assert_eq!(frame.displays.len(), standard.displays.len());
        assert!(frame.pixels.width() >= standard.pixels.width());
        assert!(frame.pixels.height() >= standard.pixels.height());
        println!(
            "Captured {} Windows displays at {:?}",
            frame.displays.len(),
            frame.pixels.dimensions()
        );
        if frame.displays.len() > 1 {
            for display in frame.displays {
                DisplayLayout::validate(display, frame.pixels.width(), frame.pixels.height())
                    .unwrap();
            }
        }
        let frame = frame.pixels;
        assert!(frame.width() > 0 && frame.height() > 0);
        assert!(frame.as_raw().iter().any(|value| *value > 0));
    }
}
