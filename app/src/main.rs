#![cfg_attr(windows, windows_subsystem = "windows")]

mod clipboard;
mod desktop;
#[cfg(any(windows, target_os = "linux"))]
mod lan_discovery;
#[cfg(target_os = "linux")]
mod linux_instance;
mod password_access;
use nearby_support::relay_protocol;
#[cfg(test)]
#[allow(dead_code)]
#[path = "bin/nearby-relay.rs"]
mod relay_server;
mod session;
mod settings;
mod transfer;
#[cfg(windows)]
mod tray;
#[cfg(target_os = "linux")]
#[path = "linux_tray.rs"]
mod tray;
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod updates;

use eframe::egui::{
    self, Align, Color32, FontId, Frame, Key, Layout, Margin, RichText, Stroke, Vec2,
};
use password_access::{ComputerAddress, HostAccess, Login, SavedComputer};
use session::{Decision, Event, InvitationMode, Session};
use std::{
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{self, Receiver, SyncSender},
    time::Duration,
};
use zeroize::Zeroizing;

const DEFAULT_RELAY_ADDRESS: &str = match option_env!("NEARBY_DEFAULT_RELAY") {
    Some(address) => address,
    None => "",
};
const DIRECT_CONNECTION_SETTING: &str = "direct";
const BACKGROUND: Color32 = Color32::from_rgb(246, 248, 249);
const INK: Color32 = Color32::from_rgb(24, 38, 51);
const MUTED: Color32 = Color32::from_rgb(75, 93, 109);
const LINE: Color32 = Color32::from_rgb(218, 227, 232);
const TEAL: Color32 = Color32::from_rgb(0, 105, 99);
const WHITE: Color32 = Color32::WHITE;
const SUPPORT_TITLE: &str = "Nearby Support";
const DEVICE_ID_FONT: &str = "Liberation Sans Bold";
const UPDATE_TITLE: &str = "Nearby Support Installer";

fn main() -> eframe::Result {
    let mut arguments = std::env::args_os().skip(1);
    let mode = arguments.next();
    #[cfg(target_os = "linux")]
    {
        let command = match mode.as_deref().and_then(std::ffi::OsStr::to_str) {
            Some("--headless") => Some(run_headless()),
            Some("--configure-headless") => {
                let address = arguments.next();
                Some(configure_headless(
                    address.as_deref(),
                    arguments.next().as_deref(),
                ))
            }
            _ => None,
        };
        if let Some(result) = command {
            if let Err(error) = result {
                eprintln!("Nearby Support: {error:#}");
                std::process::exit(1);
            }
            return Ok(());
        }
    }
    let screenshot = (mode.as_deref() == Some(std::ffi::OsStr::new("--screenshot")))
        .then(|| arguments.next().map(PathBuf::from))
        .flatten();
    let show_update = screenshot.is_some()
        && arguments.next().as_deref() != Some(std::ffi::OsStr::new("--support"));
    let installed = mode.as_deref() == Some(std::ffi::OsStr::new("--installed"))
        || std::env::current_exe().is_ok_and(|exe| exe.with_file_name("installed.txt").is_file());
    let background_start = mode.as_deref() == Some(std::ffi::OsStr::new("--startup"));
    #[cfg(target_os = "linux")]
    let instance = if screenshot.is_none() {
        let guard = linux_instance::Instance::acquire()
            .map_err(|error| eframe::Error::AppCreation(error.into_boxed_dyn_error()))?;
        let Some(guard) = guard else {
            return Ok(());
        };
        Some(guard)
    } else {
        None
    };
    #[cfg(windows)]
    let _instance = if screenshot.is_none() {
        let guard = tray::Instance::acquire()
            .map_err(|error| eframe::Error::AppCreation(Box::new(error)))?;
        let Some(guard) = guard else {
            return Ok(());
        };
        Some(guard)
    } else {
        None
    };
    // The PNG covers the client area. The normal Windows capture includes the title bar.
    let height = if cfg!(windows) && screenshot.is_none() {
        575.0
    } else {
        600.0
    };
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(if show_update {
            UPDATE_TITLE
        } else {
            SUPPORT_TITLE
        })
        .with_inner_size([800.0, height])
        .with_min_inner_size([550.0, 520.0]);
    if screenshot.is_some() {
        viewport = viewport.with_active(false);
        #[cfg(windows)]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }
    if let Some(icon) = application_icon() {
        viewport = viewport.with_icon(icon);
    }
    let mut options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    if screenshot.is_some() {
        options.vsync = false;
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            options.event_loop_builder = Some(Box::new(|builder| {
                builder.with_activate_ignoring_other_apps(false);
            }));
        }
    }
    eframe::run_native(
        SUPPORT_TITLE,
        options,
        Box::new(move |creation| {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                DEVICE_ID_FONT.into(),
                egui::FontData::from_static(include_bytes!("../assets/LiberationSans-Bold.ttf"))
                    .into(),
            );
            fonts.families.insert(
                egui::FontFamily::Name(DEVICE_ID_FONT.into()),
                vec![DEVICE_ID_FONT.into()],
            );
            creation.egui_ctx.set_fonts(fonts);
            let mut visuals = egui::Visuals::light();
            visuals.override_text_color = Some(INK);
            visuals.selection.bg_fill = Color32::from_rgb(187, 235, 223);
            creation.egui_ctx.set_visuals(visuals);
            let mut style = (*creation.egui_ctx.style()).clone();
            style.spacing.item_spacing = Vec2::new(9.0, 8.0);
            style.spacing.button_padding = Vec2::new(14.0, 8.0);
            style
                .text_styles
                .insert(egui::TextStyle::Body, FontId::proportional(15.0));
            creation.egui_ctx.set_style(style);
            let app = App::new(
                screenshot,
                show_update,
                installed,
                background_start,
                creation,
            );
            #[cfg(target_os = "linux")]
            let app = app.with_instance(instance, &creation.egui_ctx)?;
            Ok(Box::new(app))
        }),
    )
}

#[cfg(target_os = "linux")]
fn configure_headless(
    address: Option<&std::ffi::OsStr>,
    mode: Option<&std::ffi::OsStr>,
) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    use std::io::{BufRead, IsTerminal, Read};

    let address = address
        .and_then(std::ffi::OsStr::to_str)
        .context("Specify a listen IP address or IP:port after --configure-headless.")?;
    let address = password_access::socket_address(address)?;
    ensure!(
        mode.is_none() || mode == Some(std::ffi::OsStr::new("--relay")),
        "Use --relay after the listen address to enable relay password access."
    );
    let use_relay = mode.is_some();
    let input = std::io::stdin();
    ensure!(
        !input.is_terminal(),
        "Pipe the password to --configure-headless from a hidden prompt."
    );
    let mut password = Zeroizing::new(String::new());
    input
        .lock()
        .take((password_access::MAX_PASSWORD + 2) as u64)
        .read_line(&mut password)?;
    let password = password.trim_end_matches(['\r', '\n']);
    HostAccess::save(address, password, use_relay)?;
    if use_relay {
        println!("Saved password access through the relay.");
    } else {
        println!("Saved password access for {address}.");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn run_headless() -> anyhow::Result<()> {
    use anyhow::{ensure, Context};

    ensure!(
        desktop::can_share_screen(),
        "Headless sharing needs an X11 display. Start Nearby Support with xvfb-run or set DISPLAY to an existing X11 desktop."
    );
    let access = HostAccess::load()?
        .context("Set up password access in Nearby Support before starting headless sharing.")?;
    desktop::screen_capture()(desktop::FrameDetail::Standard)
        .context("Could not capture the headless X11 display.")?;
    let host = session::password_host(access);
    for event in &host.events {
        match event {
            Event::PasswordReady {
                address,
                identity,
                device_id,
            } => {
                if let Some(id) = device_id {
                    eprintln!("Ready through the relay. Device ID {id}");
                } else {
                    eprintln!("Listening on {address}\nHost identity {identity}");
                }
            }
            Event::PasswordRelayOffline => eprintln!("Reconnecting to the password relay."),

            Event::Finished(message) => anyhow::bail!("{message}"),
            _ => {}
        }
    }
    Ok(())
}

fn application_icon() -> Option<egui::IconData> {
    let image = image::load_from_memory(include_bytes!("../assets/tray-icon.png"))
        .ok()?
        .into_rgba8();
    Some(egui::IconData {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Host,
    Helper,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    NewSession,
    Settings,
    Update,
}

enum Listener {
    Approval,
    Password,
}

struct App {
    screenshot: Option<PathBuf>,
    frames: u32,
    page: Page,
    program_folder: Option<PathBuf>,
    anydesk_folder: Option<PathBuf>,
    confirm_update: bool,
    update_status: Option<&'static str>,
    #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
    updates: updates::Updates,
    address: String,
    public_address: String,
    relay_address: String,
    #[cfg(any(windows, target_os = "linux"))]
    start_in_tray: bool,
    #[cfg(any(windows, target_os = "linux"))]
    startup_settings_error: bool,
    invitation: String,
    password_login: Option<Login>,
    password_login_loading: Option<Receiver<(Login, Option<String>)>>,
    password_login_name: String,
    password_quick_connect: bool,
    saved_computers: Vec<SavedComputer>,
    #[cfg(any(windows, target_os = "linux"))]
    nearby_computers: Vec<ComputerAddress>,
    #[cfg(any(windows, target_os = "linux"))]
    discovery_pending: Option<Receiver<Vec<ComputerAddress>>>,
    #[cfg(any(windows, target_os = "linux"))]
    next_discovery: Option<std::time::Instant>,
    pending_computer: Option<SavedComputer>,
    default_listen_address: SocketAddr,
    password_bind: String,
    password_relay: bool,
    password_device_id: Option<relay_protocol::DeviceId>,
    password_text: Zeroizing<String>,
    password_confirmation: Zeroizing<String>,
    password_saved: bool,
    password_setup_required: bool,
    password_mode: bool,
    approval_only: bool,
    paused_listener: Option<Listener>,
    connection_feedback: Option<String>,
    password_identity: String,
    password_message: String,
    shared_invitation: String,
    role: Option<Role>,
    session: Option<Session>,
    pending: Option<(Option<SocketAddr>, SyncSender<Decision>)>,
    active: Option<bool>,
    message: String,
    texture: Option<egui::TextureHandle>,
    remote_displays: Vec<desktop::Display>,
    remote_display: Option<usize>,
    remote_layout: desktop::LayoutStatus,
    fullscreen_hint_until: Option<f64>,
    viewer_fullscreen: bool,
    suppress_escape_release: bool,
    input_enabled: bool,
    viewer_focused: bool,
    modifiers: [bool; 3],
    last_pointer: Option<(u16, u16)>,
    received_file: Option<transfer::Attachment>,
    file_status: String,
    #[cfg(any(windows, target_os = "linux"))]
    tray: Option<tray::Tray>,
    #[cfg(target_os = "linux")]
    _instance: Option<linux_instance::Instance>,
}

impl App {
    fn new(
        screenshot: Option<PathBuf>,
        show_update: bool,
        installed: bool,
        _background_start: bool,
        _creation: &eframe::CreationContext<'_>,
    ) -> Self {
        let local_ip = std::env::var("NEARBY_LISTEN_ADDRESS")
            .ok()
            .and_then(|address| address.parse::<IpAddr>().ok())
            .unwrap_or_else(session::suggested_address);
        let address = local_ip.to_string();
        let mut app = Self {
            #[cfg(target_os = "linux")]
            _instance: None,
            #[cfg(any(windows, target_os = "linux"))]
            tray: if screenshot.is_none() {
                tray::Tray::new(_creation)
            } else {
                None
            },
            #[cfg(any(windows, target_os = "linux"))]
            start_in_tray: settings::start_in_tray(),
            #[cfg(any(windows, target_os = "linux"))]
            startup_settings_error: false,
            screenshot,
            frames: 0,
            page: if show_update {
                Page::Update
            } else {
                Page::NewSession
            },
            program_folder: std::env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf)),
            anydesk_folder: existing_anydesk_folder(),
            confirm_update: false,
            update_status: None,
            #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
            updates: updates::Updates::default(),
            default_listen_address: SocketAddr::new(local_ip, session::PORT),
            password_bind: address.clone(),
            password_relay: session::directory_available(),
            password_device_id: None,
            address,
            public_address: String::new(),
            relay_address: initial_relay_address(
                std::env::var("NEARBY_RELAY").ok().as_deref(),
                settings::read_file("relay-address.txt").as_deref(),
                Some(DEFAULT_RELAY_ADDRESS),
            )
            .to_owned(),
            invitation: String::new(),
            password_login: None,
            password_login_loading: None,
            password_login_name: String::new(),
            password_quick_connect: false,
            saved_computers: Vec::new(),
            #[cfg(any(windows, target_os = "linux"))]
            nearby_computers: Vec::new(),
            #[cfg(any(windows, target_os = "linux"))]
            discovery_pending: None,
            #[cfg(any(windows, target_os = "linux"))]
            next_discovery: None,
            pending_computer: None,
            password_text: Zeroizing::new(String::new()),
            password_confirmation: Zeroizing::new(String::new()),
            password_saved: false,
            password_setup_required: false,
            password_mode: false,
            approval_only: false,
            paused_listener: None,
            connection_feedback: None,
            password_identity: String::new(),
            password_message: String::new(),
            shared_invitation: String::new(),
            role: None,
            session: None,
            pending: None,
            active: None,
            message: String::new(),
            texture: None,
            remote_displays: Vec::new(),
            remote_display: None,
            remote_layout: desktop::LayoutStatus::default(),
            fullscreen_hint_until: None,
            viewer_fullscreen: false,
            suppress_escape_release: false,
            input_enabled: false,
            viewer_focused: false,
            modifiers: [false; 3],
            last_pointer: None,
            received_file: None,
            file_status: String::new(),
        };
        if app.screenshot.is_none() {
            match SavedComputer::load_all() {
                Ok(computers) => app.saved_computers = computers,
                Err(error) => app.message = error.to_string(),
            }
            app.load_password_access(&_creation.egui_ctx);
            app.password_setup_required = installed
                && session::directory_available()
                && !app.password_saved
                && app.password_message.is_empty()
                && settings::read_file("password-setup-completed.txt").is_none();
            if !app.password_setup_required && app.session.is_none() && !app.password_saved {
                app.start_approval_listener(&_creation.egui_ctx);
            }
        }
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(tray) = app
            .tray
            .as_ref()
            .filter(|_| _background_start && app.start_in_tray && !app.password_setup_required)
        {
            // The viewport applies this after eframe's first paint.
            tray.hide(&_creation.egui_ctx);
        }
        app
    }

    #[cfg(target_os = "linux")]
    fn with_instance(
        mut self,
        mut instance: Option<linux_instance::Instance>,
        context: &egui::Context,
    ) -> std::io::Result<Self> {
        if let Some(instance) = &mut instance {
            instance.listen(tray::Tray::opener(self.tray.as_ref(), context))?;
        }
        self._instance = instance;
        Ok(self)
    }

    fn clear(&mut self, ctx: &egui::Context, message: impl Into<String>) {
        if self.active.is_some() && self.role == Some(Role::Host) {
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::Normal,
            ));
        }
        if self.role == Some(Role::Helper)
            && ctx.input(|input| input.viewport().fullscreen == Some(true))
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        self.session = None;
        self.password_mode = false;
        self.approval_only = false;
        self.password_identity.clear();
        self.password_device_id = None;
        self.pending_computer = None;
        self.role = None;
        self.pending = None;
        self.active = None;
        self.shared_invitation.clear();
        self.texture = None;
        self.input_enabled = false;
        self.viewer_focused = false;
        self.modifiers = [false; 3];
        self.last_pointer = None;
        self.remote_displays.clear();
        self.remote_display = None;
        self.remote_layout = desktop::LayoutStatus::default();
        self.fullscreen_hint_until = None;
        self.viewer_fullscreen = false;
        self.suppress_escape_release = false;
        self.file_status.clear();
        self.message = message.into();
        if self.paused_listener.is_some() {
            self.connection_feedback = Some(self.message.clone());
        }
        match self.paused_listener.take() {
            Some(Listener::Password) => {
                self.load_password_access(ctx);
                if self.session.is_none() {
                    self.start_approval_listener(ctx);
                }
            }
            Some(Listener::Approval) => self.start_approval_listener(ctx),
            None => {}
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(session) = &self.session else {
            return;
        };
        if self.role == Some(Role::Host) && self.active.is_some() && desktop::emergency_stop() {
            self.clear(ctx, "You stopped sharing.");
            return;
        }
        let events: Vec<_> = session.events.try_iter().collect();
        let latest = session.frame.lock().unwrap().take();
        if self.received_file.is_none() {
            self.received_file = session.received_file.lock().unwrap().take();
        }
        for event in events {
            match event {
                Event::Ready { invitation, mode } => {
                    self.shared_invitation = invitation;
                    self.message = match mode {
                        InvitationMode::Standard => "Waiting for a helper to request access.",
                        InvitationMode::LanFallback => {
                            "The relay is unavailable. This invitation works on your local network."
                        }
                    }
                    .into();
                }
                Event::PasswordReady {
                    address,
                    identity,
                    device_id,
                } => {
                    if self.active.is_some() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                            egui::WindowLevel::Normal,
                        ));
                    }
                    self.active = None;
                    self.pending = None;
                    self.password_bind = address.to_string();
                    self.password_identity = identity;
                    self.password_device_id = device_id;
                    self.received_file = None;
                    self.file_status.clear();
                    self.message = match device_id {
                        Some(_) if self.approval_only => "Ready for device ID requests.".into(),
                        Some(id) => format!("Ready for unattended access. Device ID {id}."),
                        None => "Waiting for a password connection.".into(),
                    };
                }
                Event::PasswordRelayOffline => {
                    self.pending = None;
                    if self.active.take().is_some() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                            egui::WindowLevel::Normal,
                        ));
                    }
                    self.received_file = None;
                    self.file_status.clear();
                    self.message = "Reconnecting to the password relay…".into();
                }
                Event::Incoming(peer, send) => {
                    self.pending = Some((peer, send));
                    self.password_login = None;
                    self.password_login_loading = None;
                    self.shared_invitation.clear();
                    self.message.clear();
                }
                Event::Active(control) => {
                    if let Some(computer) = self.pending_computer.take() {
                        self.remember_computer(computer);
                    }
                    self.pending = None;
                    self.shared_invitation.clear();
                    self.active = Some(control);
                    self.input_enabled = control && self.role == Some(Role::Helper);
                    self.message.clear();
                    if self.role == Some(Role::Host) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                            egui::WindowLevel::AlwaysOnTop,
                        ));
                    }
                }
                Event::TransferStatus(message) => self.file_status = message.into(),
                Event::CredentialWarning => {
                    self.password_message =
                        "Could not save the sign-in in the system credential store.".into();
                }
                Event::Finished(message) => {
                    if self.password_mode {
                        self.password_message = message.clone();
                    }
                    self.clear(ctx, message);
                    return;
                }
            }
        }
        if let Some(latest) = latest {
            if self.remote_displays != latest.displays
                || self.remote_layout.isolated != latest.layout.isolated
            {
                if self.remote_display.take().is_some() {
                    self.release_input();
                }
                self.remote_displays = latest.displays;
            }
            self.remote_layout = latest.layout;
            let size = [
                latest.pixels.width() as usize,
                latest.pixels.height() as usize,
            ];
            let image = egui::ColorImage::from_rgb(size, latest.pixels.as_raw());
            if let Some(texture) = &mut self.texture {
                texture.set(image, egui::TextureOptions::LINEAR);
            } else {
                self.texture =
                    Some(ctx.load_texture("shared-screen", image, egui::TextureOptions::LINEAR));
            }
        }
        let repaint_interval = if self.role == Some(Role::Helper) && self.active.is_some() {
            16
        } else {
            30
        };
        ctx.request_repaint_after(Duration::from_millis(repaint_interval));
    }

    fn screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = &self.screenshot else {
            return;
        };
        self.frames += 1;
        let shot = ctx.input(|input| {
            input.events.iter().find_map(|event| match event {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(shot) = shot {
            let bytes: Vec<u8> = shot
                .pixels
                .iter()
                .flat_map(|pixel| pixel.to_array())
                .collect();
            let result = (|| -> anyhow::Result<()> {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)?;
                }
                image::save_buffer_with_format(
                    path,
                    &bytes,
                    shot.width() as u32,
                    shot.height() as u32,
                    image::ColorType::Rgba8,
                    image::ImageFormat::Png,
                )?;
                Ok(())
            })();
            if let Err(error) = result {
                eprintln!("Could not save screenshot: {error:#}");
                std::process::exit(1);
            }
            self.screenshot = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            if self.frames >= 120 && (self.frames - 120) % 30 == 0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
            if self.frames >= 300 {
                eprintln!("Timed out waiting for a screenshot.");
                std::process::exit(1);
            }
            ctx.request_repaint_after(Duration::from_millis(8));
        }
    }

    fn request_notification(&self, ctx: &egui::Context) -> session::NotifyRequest {
        #[cfg(windows)]
        if let Some(tray) = &self.tray {
            return Some(Box::new(tray.request_notification()));
        }
        #[cfg(target_os = "linux")]
        {
            Some(Box::new(tray::Tray::opener(self.tray.as_ref(), ctx)))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let ctx = ctx.clone();
            Some(Box::new(move || {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }))
        }
    }

    fn idle_listener(&self) -> bool {
        self.password_mode && self.pending.is_none() && self.active.is_none()
    }

    fn can_start_session(&self) -> bool {
        self.session.is_none() || self.idle_listener()
    }

    fn pause_listener(&mut self) {
        self.connection_feedback = None;
        if self.idle_listener() {
            self.paused_listener = Some(if self.approval_only {
                Listener::Approval
            } else {
                Listener::Password
            });
            self.session = None;
            self.password_mode = false;
            self.approval_only = false;
            self.password_device_id = None;
        }
    }

    fn start_sharing(&mut self, ctx: &egui::Context) {
        let notify = self.request_notification(ctx);
        let relay_address = self.relay_address.trim();
        if !relay_address.is_empty() {
            if !session::valid_relay_endpoint(relay_address) {
                self.message =
                    "Enter the relay server name and port, such as relay.example.com:443.".into();
                return;
            }
            let relay_address = relay_address.to_owned();
            self.save_relay_address(&relay_address);
            self.pause_listener();
            self.role = Some(Role::Host);
            let local_address = self.address.trim().parse().ok();
            self.session = Some(session::share_via_relay(
                relay_address,
                local_address,
                notify,
            ));
            self.message = "Connecting to the relay server…".into();
            return;
        }
        let Ok(address) = self.address.trim().parse::<IpAddr>() else {
            self.message = "Enter the local network address of this PC.".into();
            return;
        };
        let public_address = self.public_address.trim();
        let invitation_address = if public_address.is_empty() {
            None
        } else {
            match public_address.parse::<SocketAddr>() {
                Ok(endpoint)
                    if endpoint.port() != 0
                        && !endpoint.ip().is_unspecified()
                        && !endpoint.ip().is_multicast() =>
                {
                    Some(endpoint)
                }
                _ => {
                    self.message = "Enter a public IP address and port in Network settings, such as 203.0.113.10:47685.".into();
                    return;
                }
            }
        };
        self.save_relay_address("");
        self.pause_listener();
        self.role = Some(Role::Host);
        self.session = Some(session::share(address, invitation_address, notify));
        self.message = "Preparing a one-time invitation…".into();
    }

    fn save_relay_address(&mut self, address: &str) {
        let setting = if address.is_empty() {
            DIRECT_CONNECTION_SETTING
        } else if address == DEFAULT_RELAY_ADDRESS {
            ""
        } else {
            address
        };
        self.file_status = if settings::save_file("relay-address.txt", setting.as_bytes()).is_err()
        {
            "The relay setting could not be saved for the next launch.".into()
        } else {
            String::new()
        };
    }

    fn show_page(&mut self, ui: &egui::Ui, page: Page) {
        if self.page != page {
            self.page = page;
            self.confirm_update = false;
            self.update_status = None;
            let title = if page == Page::Update {
                UPDATE_TITLE
            } else {
                SUPPORT_TITLE
            };
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Title(title.into()));
        }
    }

    fn dashboard(&mut self, ui: &mut egui::Ui) {
        Frame::new()
            .fill(BACKGROUND)
            .stroke(Stroke::new(1.0_f32, LINE))
            .inner_margin(Margin::symmetric(14, 0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    let title_size = 16.0;
                    mark(ui);
                    ui.label(
                        RichText::new(SUPPORT_TITLE)
                            .color(INK)
                            .size(title_size)
                            .strong(),
                    );
                    if let Some(id) = self.password_device_id {
                        ui.label(
                            RichText::new(id.to_string())
                                .size(title_size)
                                .family(egui::FontFamily::Name(DEVICE_ID_FONT.into()))
                                .color(Color32::from_rgb(177, 28, 41)),
                        )
                        .on_hover_text("This computer's device ID");
                    }
                    ui.separator();
                    ui.visuals_mut().selection.bg_fill = Color32::from_rgb(210, 238, 232);
                    ui.visuals_mut().selection.stroke.color = TEAL;
                    let ctx = ui.ctx().clone();
                    let tabs = ui.make_persistent_id("dashboard tabs");
                    ctx.accesskit_node_builder(tabs, |node| {
                        node.set_role(egui::accesskit::Role::TabList);
                        node.set_label("Nearby Support views");
                    });
                    ctx.with_accessibility_parent(tabs, || {
                        if page_tab(ui, self.page == Page::NewSession, "New Session").clicked() {
                            self.show_page(ui, Page::NewSession);
                        }
                        if page_tab(ui, self.page == Page::Settings, "Settings").clicked() {
                            self.show_page(ui, Page::Settings);
                        }
                        let update = ui.add_enabled_ui(self.can_start_session(), |ui| {
                            page_tab(ui, self.page == Page::Update, "Update")
                        });
                        if update.inner.clicked() {
                            self.show_page(ui, Page::Update);
                        }
                    });
                });
            });
        if self.page == Page::Settings {
            self.settings_page(ui);
            return;
        }
        if self.page == Page::Update {
            if !self.confirm_update
                && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape))
            {
                self.show_page(ui, Page::NewSession);
            } else {
                let panel = ui.make_persistent_id("update panel");
                let ctx = ui.ctx().clone();
                ctx.accesskit_node_builder(panel, |node| {
                    node.set_role(egui::accesskit::Role::TabPanel);
                    node.set_label("Update");
                });
                let scroll = ctx.with_accessibility_parent(panel, || {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| self.update_details(ui))
                });
                ctx.accesskit_node_builder(panel, |node| {
                    node.set_bounds(egui::accesskit::Rect::new(
                        f64::from(scroll.inner_rect.min.x),
                        f64::from(scroll.inner_rect.min.y),
                        f64::from(scroll.inner_rect.max.x),
                        f64::from(scroll.inner_rect.max.y),
                    ));
                });
                if self.confirm_update {
                    self.update_confirmation(&ctx);
                }
                return;
            }
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let enabled = self.can_start_session()
                    && self.password_login.is_none()
                    && self.password_login_loading.is_none();
                self.join_bar(ui, enabled);
                if let Some(feedback) = &self.connection_feedback {
                    ui.label(feedback);
                }
                self.saved_computer_list(ui, enabled);
                #[cfg(any(windows, target_os = "linux"))]
                self.nearby_computer_list(ui, enabled);
                Frame::new()
                    .inner_margin(Margin::symmetric(32, 27))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            ui.heading(RichText::new("Remote support").size(38.0).strong());
                            ui.label(
                                RichText::new("Share a screen or help someone on another PC. No account needed.")
                                    .color(MUTED)
                                    .size(16.0),
                            );
                        });
                        ui.add_space(19.0);

                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width().min(440.0), 0.0),
                            Layout::top_down(Align::Min),
                            |ui| self.share_card(ui, enabled),
                        );

                ui.add_space(16.0);
                if self.session.is_none() {
                    let connection_hint = if self.relay_address.trim().is_empty() {
                        "Connect on the same Wi-Fi, or set a relay server in Network settings to share over the internet."
                    } else {
                        "Start sharing to create an invitation that works over the internet."
                    };
                    ui.label(RichText::new(connection_hint).color(MUTED));
                }
                if self.active.is_some() {
                            self.sharing_status(ui);
                        } else if self.session.is_some() || !self.message.is_empty() {
                    self.connection_status(ui);
                        }
                self.file_inbox(ui);
                    });
            });
    }

    fn update_details(&mut self, ui: &mut egui::Ui) {
        let content_width = (ui.available_width() - 48.0).min(600.0);
        ui.add_space(14.0);
        ui.vertical_centered(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(content_width, 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(content_width);
                    ui.horizontal(|ui| {
                        ui.heading(RichText::new("Update").size(32.0).strong());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(concat!(
                                    "Installed version ",
                                    env!("CARGO_PKG_VERSION")
                                ))
                                .size(13.0)
                                .color(MUTED),
                            );
                        });
                    });
                    ui.add_space(9.0);
                    #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
                    if self.screenshot.is_none() && session::directory_available() {
                        self.updates.controls(ui);
                        ui.add_space(9.0);
                    }
                    if let Some(folder) = self.program_folder.as_deref() {
                        if folder_path_row(ui, "Installation path", folder) {
                            self.update_status = Some("Nearby Support folder path copied.");
                        }
                    } else {
                        ui.label("The Nearby Support installation folder is unavailable.");
                    }
                    if let Some(folder) = self.anydesk_folder.as_deref() {
                        ui.add_space(1.0);
                        if folder_path_row(ui, "Existing AnyDesk", folder) {
                            self.update_status = Some("AnyDesk folder path copied.");
                        }
                    }
                    ui.add_space(14.0);
                    ui.label(
                        RichText::new("Replace Nearby Support with a copy you've downloaded.")
                            .strong(),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        let label = "Allow collection of usage data";
                        let mut collect_usage = false;
                        let privacy =
                            ui.add_enabled(false, egui::Checkbox::without_text(&mut collect_usage));
                        ui.label(label);
                        ui.ctx().accesskit_node_builder(privacy.id, |node| {
                            node.set_label(label);
                            node.set_description("Nearby Support keeps usage data collection off.");
                        });
                    });
                    ui.label(
                        RichText::new("Nearby Support keeps usage data collection off.")
                            .color(MUTED),
                    );
                    ui.add_space(19.0);
                    ui.label(RichText::new("Manual update").strong());
                    ui.add_space(3.0);
                    ui.label("1. Select Accept Update and open the installation folder.");
                    ui.label(if cfg!(windows) {
                        "2. Quit Nearby Support from the system tray."
                    } else {
                        "2. Quit Nearby Support."
                    });
                    ui.label(
                        "3. Replace the program in that folder with the new copy, then reopen it.",
                    );
                    ui.add_space(14.0);
                    ui.separator();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let cancel = ui.add(
                            egui::Button::new(RichText::new("Cancel").strong())
                                .min_size(Vec2::new(90.0, 29.0)),
                        );
                        ui.ctx().accesskit_node_builder(cancel.id, |node| {
                            node.set_description("Returns to New Session.");
                        });
                        if cancel.clicked() {
                            self.show_page(ui, Page::NewSession);
                        }
                        let accept = ui.add_enabled(
                            self.program_folder.is_some(),
                            primary("Accept Update").min_size(Vec2::new(156.0, 29.0)),
                        );
                        ui.ctx().accesskit_node_builder(accept.id, |node| {
                            node.set_description("Opens the confirmation for a manual update.");
                        });
                        if accept.clicked() {
                            self.update_status = None;
                            self.confirm_update = true;
                        }
                    });
                    if let Some(status) = self.update_status {
                        let response = ui.label(status);
                        ui.ctx().accesskit_node_builder(response.id, |node| {
                            node.set_live(egui::accesskit::Live::Polite);
                        });
                    }
                },
            );
        });
    }

    fn load_password_access(&mut self, ctx: &egui::Context) {
        match HostAccess::load() {
            Ok(Some(access)) => {
                self.password_saved = true;
                self.password_bind = access.address.to_string();
                self.password_relay = access.use_relay && session::directory_available();
                if access.use_relay && !self.password_relay {
                    self.password_message =
                        "This saved password uses a relay directory. Save a password in Settings to start direct access.".into();
                } else {
                    self.start_password_access(ctx, access);
                }
            }
            Ok(None) => {}
            Err(error) => self.password_message = error.to_string(),
        }
    }

    fn start_approval_listener(&mut self, ctx: &egui::Context) {
        if !desktop::can_share_screen() || !session::directory_available() {
            return;
        }
        match session::device_host(
            self.default_listen_address,
            None,
            self.request_notification(ctx),
        ) {
            Ok(listener) => {
                self.role = Some(Role::Host);
                self.password_mode = true;
                self.approval_only = true;
                self.session = Some(listener);
                self.message = "Connecting to the device directory…".into();
            }
            Err(error) => self.message = error.to_string(),
        }
    }

    fn start_password_access(&mut self, ctx: &egui::Context, access: HostAccess) {
        if !desktop::can_share_screen() {
            return;
        }
        self.session = None;
        let listener = if access.use_relay {
            session::device_host(access.address, Some(access), self.request_notification(ctx))
        } else {
            Ok(session::password_host(access))
        };
        let listener = match listener {
            Ok(listener) => listener,
            Err(error) => {
                self.password_message = error.to_string();
                self.start_approval_listener(ctx);
                return;
            }
        };
        self.role = Some(Role::Host);
        self.password_mode = true;
        self.approval_only = false;
        self.session = Some(listener);
        self.message = "Starting password access…".into();
    }

    fn password_fields(&mut self, ui: &mut egui::Ui, save_label: &str) -> bool {
        let password = ui.label("Connection password");
        ui.add(
            egui::TextEdit::singleline(&mut *self.password_text)
                .password(true)
                .desired_width(300.0),
        )
        .labelled_by(password.id);
        let confirmation = ui.label("Confirm password");
        ui.add(
            egui::TextEdit::singleline(&mut *self.password_confirmation)
                .password(true)
                .desired_width(300.0),
        )
        .labelled_by(confirmation.id);
        ui.add_enabled(
            !self.password_text.is_empty() && !self.password_confirmation.is_empty(),
            primary(save_label),
        )
        .clicked()
    }

    fn complete_password_form(&mut self, ctx: &egui::Context) {
        if let Err(error) = self.save_password_access(ctx) {
            self.password_message = error.to_string();
        }
    }

    fn save_password_access(&mut self, ctx: &egui::Context) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.password_text.as_str() == self.password_confirmation.as_str(),
            "The passwords do not match."
        );
        let address = password_access::socket_address(&self.password_bind)?;
        let access = HostAccess::save(address, &self.password_text, self.password_relay)?;
        self.password_saved = true;
        self.password_setup_required = false;
        self.password_text = Zeroizing::new(String::new());
        self.password_confirmation = Zeroizing::new(String::new());
        self.password_message.clear();
        self.start_password_access(ctx, access);
        Ok(())
    }

    fn password_setup(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(24.0);
            card(ui, |ui| {
                ui.heading("Set your relay password");
                ui.label("Choose the password people will use with this computer’s device ID.");
                if !self.password_relay {
                    ui.label("This build has no trusted relay directory.");
                    return;
                }
                if !desktop::can_share_screen() {
                    ui.label("Sign in to a Linux X11 desktop to start sharing after setup.");
                }
                ui.label(password_access::PASSWORD_RULE);
                ui.add_space(8.0);
                if self.password_fields(ui, "Save password") {
                    self.complete_password_form(ui.ctx());
                }
                if !self.password_message.is_empty() {
                    ui.label(&self.password_message);
                }
            });
        });
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(20.0);
            #[cfg(any(windows, target_os = "linux"))]
            {
                card(ui, |ui| {
                    ui.heading("Startup");
                    let mut start_in_tray = self.start_in_tray;
                    if ui
                        .checkbox(&mut start_in_tray, "Open in the system tray at sign-in")
                        .changed()
                    {
                        self.startup_settings_error =
                            settings::save_start_in_tray(start_in_tray).is_err();
                        if !self.startup_settings_error {
                            self.start_in_tray = start_in_tray;
                        }
                    }
                    if self.startup_settings_error {
                        ui.label("Could not save the startup setting.");
                    }
                });
                ui.add_space(12.0);
            }
            card(ui, |ui| {
                ui.heading("Password access");
                ui.label("Allow unattended connections to this computer using a password.");
                if !desktop::can_share_screen() {
                    ui.label("Hosting requires Windows or a Linux X11 desktop.");
                    return;
                }
                let editable = (self.session.is_none() || self.approval_only && self.idle_listener())
                    && self.password_login.is_none()
                    && self.password_login_loading.is_none();
                ui.add_enabled_ui(editable, |ui| {
                    ui.label(password_access::PASSWORD_RULE);
                    ui.add_enabled(
                        session::directory_available(),
                        egui::Checkbox::new(&mut self.password_relay, "Use relay for unattended access"),
                    ).on_disabled_hover_text("This build has no trusted relay directory.");
                    if self.password_relay {
                        ui.small("Connect from another network using this computer’s device ID and password.");
                    } else {
                        let address = ui
                            .horizontal_wrapped(|ui| {
                                let label = ui.label("Listen address");
                                ui.small(format!("Default for this PC: {}", self.default_listen_address));
                                label
                            })
                            .inner;
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.password_bind)
                                    .desired_width(300.0),
                            )
                            .labelled_by(address.id);
                            if ui.button("Use default").clicked() {
                                self.password_bind = self.default_listen_address.to_string();
                            }
                        });
                        ui.small("Use this computer’s local IP. For internet sharing through the relay, send a one-time invitation.");
                    }
                    if self.password_fields(ui, "Save and start listening") {
                        self.complete_password_form(ui.ctx());
                    }
                });
                if self.password_saved {
                    ui.horizontal_wrapped(|ui| {
                        if self.password_mode && !self.approval_only && ui.button("Stop listening").clicked() {
                            self.clear(ui.ctx(), "Password access stopped.");
                            self.start_approval_listener(ui.ctx());
                        } else if editable && ui.button("Start listening").clicked() {
                            self.load_password_access(ui.ctx());
                        }
                        if ui.button("Disable password access").clicked() {
                            match settings::save_file("password-setup-completed.txt", b"yes")
                                .and_then(|()| HostAccess::disable())
                            {
                                Ok(()) => {
                                    self.password_saved = false;
                                    if self.password_mode && !self.approval_only {
                                        self.clear(ui.ctx(), "Password access disabled.");
                                        self.start_approval_listener(ui.ctx());
                                    }
                                    self.password_message = "Password access disabled.".into();
                                }
                                Err(error) => self.password_message = error.to_string(),
                            }
                        }
                    });
                }
                if let Some(id) = self.password_device_id {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Device ID");
                        ui.monospace(id.to_string());
                        if ui.button("Copy device ID").clicked() {
                            ui.ctx().copy_text(id.to_string());
                        }
                    });
                } else if !self.password_relay && !self.password_identity.is_empty() {
                    ui.label(format!("Connect to {}", self.password_bind));
                    ui.label("Use this host identity when connecting from a new computer.");
                    if ui.button("Copy host identity").clicked() {
                        ui.ctx().copy_text(self.password_identity.clone());
                    }
                    ui.monospace(&self.password_identity);
                }
                if !self.password_message.is_empty() {
                    ui.label(&self.password_message);
                }
            });
        });
    }

    fn connect_from_address(&mut self, ctx: &egui::Context) {
        if let Ok(address) = ComputerAddress::parse(&self.invitation) {
            self.load_password_login(ctx, address, false);
        } else {
            self.pause_listener();
            self.role = Some(Role::Helper);
            self.session = Some(session::join(self.invitation.clone()));
            self.message = "Connecting. Ask the person sharing to approve your request.".into();
        }
    }

    fn load_password_login(&mut self, ctx: &egui::Context, address: ComputerAddress, quick: bool) {
        self.connection_feedback = None;
        if matches!(address, ComputerAddress::Relay(_)) && !session::directory_available() {
            self.connection_feedback =
                Some("Device ID access requires a configured relay directory.".into());
            return;
        }
        let (send, receive) = mpsc::channel();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(Login::load(address));
            context.request_repaint();
        });
        self.password_login_loading = Some(receive);
        self.password_login_name = self
            .saved_computers
            .iter()
            .find(|computer| computer.address == address)
            .map_or_else(String::new, |computer| computer.name.clone());
        self.password_quick_connect = quick;
        self.message = "Loading saved sign-in…".into();
    }

    fn start_connection(&mut self, login: Login, request_approval: bool) {
        self.pause_listener();
        let name = self.password_login_name.trim();
        self.pending_computer = Some(SavedComputer {
            address: login.address,
            name: if name.is_empty() {
                login.address.to_string()
            } else {
                name.to_owned()
            },
        });
        self.role = Some(Role::Helper);
        self.password_message.clear();
        if let (true, ComputerAddress::Relay(id)) = (request_approval, login.address) {
            self.session = Some(session::join_with_approval(id, login.identity));
            self.message = "Waiting for the sharing computer to approve…".into();
        } else {
            self.session = Some(session::join_with_password(login));
            self.message = "Connecting with a password…".into();
        }
    }

    fn saved_computer_list(&mut self, ui: &mut egui::Ui, enabled: bool) {
        if self.saved_computers.is_empty() {
            return;
        }
        let mut requested = None;
        ui.add_space(10.0);
        card(ui, |ui| {
            ui.heading("Saved computers");
            for computer in &self.saved_computers {
                ui.push_id(computer.address, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(enabled, primary(&computer.name)).clicked() {
                            requested = Some((computer.address, true));
                        }
                        ui.label(RichText::new(computer.address.to_string()).color(MUTED));
                        if ui
                            .add_enabled(enabled, egui::Button::new("Sign-in details"))
                            .clicked()
                        {
                            requested = Some((computer.address, false));
                        }
                    });
                });
            }
        });
        if let Some((address, auto_connect)) = requested {
            self.load_password_login(ui.ctx(), address, auto_connect);
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn nearby_computer_list(&mut self, ui: &mut egui::Ui, enabled: bool) {
        if let Some(receiver) = &self.discovery_pending {
            match receiver.try_recv() {
                Ok(computers) => {
                    self.nearby_computers = computers;
                    self.discovery_pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.discovery_pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let now = std::time::Instant::now();
        if enabled
            && self.discovery_pending.is_none()
            && self.next_discovery.is_none_or(|next| now >= next)
        {
            let (send, receive) = mpsc::channel();
            let context = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = send.send(lan_discovery::find().unwrap_or_default());
                context.request_repaint();
            });
            self.discovery_pending = Some(receive);
            self.next_discovery = Some(now + Duration::from_secs(8));
        }
        if let Some(next) = self.next_discovery.filter(|next| enabled && *next > now) {
            ui.ctx().request_repaint_after(next - now);
        }
        let mut nearby = self
            .nearby_computers
            .iter()
            .copied()
            .filter(|address| {
                !self
                    .saved_computers
                    .iter()
                    .any(|saved| saved.address == *address)
            })
            .peekable();
        if nearby.peek().is_none() {
            return;
        }
        let mut connect = None;
        ui.add_space(10.0);
        card(ui, |ui| {
            ui.heading("Nearby computers");
            ui.small("For a new device, check the address or device ID on the computer you want to connect to.");
            for address in nearby {
                ui.push_id(address, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(address.to_string());
                        if ui
                            .add_enabled(enabled, egui::Button::new("Connect"))
                            .clicked()
                        {
                            connect = Some(address);
                        }
                    });
                });
            }
        });
        if let Some(address) = connect {
            self.load_password_login(ui.ctx(), address, true);
        }
    }

    fn remember_computer(&mut self, computer: SavedComputer) {
        if let Err(error) = computer.save() {
            self.password_message = error.to_string();
            return;
        }
        self.saved_computers
            .retain(|saved| saved.address != computer.address);
        self.saved_computers.insert(0, computer);
    }

    fn password_connection_dialog(&mut self, ctx: &egui::Context) {
        if let Some(receive) = &self.password_login_loading {
            match receive.try_recv() {
                Ok((login, warning)) => {
                    self.password_login_loading = None;
                    self.message.clear();
                    self.password_message = warning.unwrap_or_default();
                    if self.password_quick_connect && login.remember && !login.identity.is_empty() {
                        self.start_connection(login, false);
                    } else {
                        self.password_login = Some(login);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.password_login_loading = None;
                    self.message = "Could not load the saved sign-in.".into();
                }
            }
        }
        let Some(mut login) = self.password_login.take() else {
            return;
        };
        let mut open = true;
        let mut connect = false;
        let mut request_approval = false;
        let via_relay = matches!(login.address, ComputerAddress::Relay(_));
        egui::Window::new(if via_relay {
            "Connect by device ID"
        } else {
            "Connect by IP"
        })
        .open(&mut open)
        .collapsible(false)
        .show(ctx, |ui| {
            ui.label(login.address.to_string());
            let label = ui.label("Computer name (optional)");
            ui.add(
                egui::TextEdit::singleline(&mut self.password_login_name)
                    .char_limit(48)
                    .hint_text("For example, Zorin"),
            )
            .labelled_by(label.id);
            if !via_relay {
                let identity = ui.label("Host identity from the sharing computer’s Settings");
                ui.add(
                    egui::TextEdit::singleline(&mut login.identity)
                        .char_limit(96)
                        .desired_width(380.0),
                )
                .labelled_by(identity.id);
            }
            let password = ui.label("Connection password");
            ui.add(
                egui::TextEdit::singleline(&mut *login.password)
                    .password(true)
                    .char_limit(password_access::MAX_PASSWORD)
                    .desired_width(380.0),
            )
            .labelled_by(password.id);
            ui.checkbox(&mut login.remember, "Remember password");
            if !self.password_message.is_empty() {
                ui.label(&self.password_message);
            }
            ui.horizontal(|ui| {
                connect = ui
                    .add_enabled(
                        (via_relay || !login.identity.trim().is_empty())
                            && !login.password.is_empty(),
                        primary("Connect"),
                    )
                    .clicked();
                if via_relay {
                    request_approval = ui
                        .button("Request access")
                        .on_hover_text(
                            "Ask someone at the sharing computer to allow the connection.",
                        )
                        .clicked();
                }
                if ui.button("Forget saved computer").clicked() {
                    match Login::forget(login.address)
                        .and_then(|()| SavedComputer::forget(login.address))
                    {
                        Ok(()) => {
                            login.identity.clear();
                            login.password = Zeroizing::new(String::new());
                            login.remember = false;
                            self.password_message.clear();
                            self.saved_computers
                                .retain(|saved| saved.address != login.address);
                        }
                        Err(error) => self.password_message = error.to_string(),
                    }
                }
            });
        });
        if connect || request_approval {
            self.start_connection(login, request_approval);
        } else if open {
            self.password_login = Some(login);
        }
    }

    fn update_confirmation(&mut self, ctx: &egui::Context) {
        let dialog = egui::Modal::new(egui::Id::new("accept update")).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 48.0).min(400.0));
            ui.heading("Accept Update");
            ui.label("Have the new copy of Nearby Support ready before continuing.");
            ui.add_space(6.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let open = ui
                    .add_enabled(
                        self.program_folder.is_some(),
                        primary("Open installation folder"),
                    )
                    .clicked();
                let cancel = ui.button("Back").clicked();
                (open, cancel)
            })
            .inner
        });
        let (open, cancel) = dialog.inner;
        if cancel || dialog.should_close() {
            self.confirm_update = false;
        } else if let Some(folder) = self.program_folder.as_deref().filter(|_| open) {
            self.update_status = Some(match open_folder(folder) {
                Ok(()) => "Opening the Nearby Support installation folder.",
                Err(_) => "Could not open the folder. Try copying the path.",
            });
            self.confirm_update = false;
        }
    }

    fn share_card(&mut self, ui: &mut egui::Ui, enabled: bool) {
        card(ui, |ui| {
            share_card_heading(ui);
            ui.label(
                RichText::new("Make a one-time invitation and send it to your helper.")
                    .color(MUTED),
            );
            ui.add_space(11.0);
            let can_share = desktop::can_share_screen();
            ui.horizontal(|ui| {
                let share = ui.add_enabled(enabled && can_share, primary("Start sharing"));
                if share.clicked() {
                    self.start_sharing(ui.ctx());
                }
                if enabled && can_share {
                    ui.menu_button("Network settings", |ui| {
                        ui.set_width(300.0);
                        let relay_label = ui.label("Relay server (optional)");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.relay_address)
                                .desired_width(280.0)
                                .hint_text("relay.example.com:443"),
                        )
                        .labelled_by(relay_label.id);
                        if !DEFAULT_RELAY_ADDRESS.is_empty() && ui.button("Use default relay").clicked() {
                            self.relay_address = DEFAULT_RELAY_ADDRESS.to_owned();
                        }
                        ui.label("If the relay is unavailable, Start sharing creates a local network invitation.");
                        ui.separator();
                        let local_label = ui.label("This PC’s network address");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.address)
                                .id_salt("network-address")
                                .desired_width(280.0),
                        )
                        .labelled_by(local_label.id);
                        ui.add_enabled_ui(self.relay_address.trim().is_empty(), |ui| {
                        let public_label = ui.label("Public address and port (optional)");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.public_address)
                                .id_salt("public-address")
                                .desired_width(280.0)
                                .hint_text("203.0.113.10:47685"),
                        )
                        .labelled_by(public_label.id);
                        ui.label(format!(
                            "For a helper outside your network, forward the public port on your router to TCP port {} on this PC. Leave the public address blank for local or private-network sharing.",
                            session::PORT
                        ));
                        });
                    });
                }
            });
            if !can_share {
                ui.label(
                    RichText::new("Sharing requires Windows or a Linux X11 desktop.").color(MUTED),
                );
            }
            ui.add_space(1.0);
        });
    }

    fn join_bar(&mut self, ui: &mut egui::Ui, enabled: bool) {
        Frame::new()
            .fill(WHITE)
            .stroke(Stroke::new(1.0_f32, LINE))
            .inner_margin(Margin::symmetric(14, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let connect_size = Vec2::new(87.0, 34.0);
                    let width = ui.available_width() - connect_size.x - ui.spacing().item_spacing.x;
                    let entry = ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.invitation)
                            .id_salt("invitation")
                            .desired_width(width - 18.0)
                            .min_size(Vec2::new(width, connect_size.y))
                            .margin(Margin::symmetric(9, 8))
                            .char_limit(session::INVITE_MAX)
                            .background_color(BACKGROUND)
                            .hint_text("Device ID, IP address or invitation"),
                    );
                    ui.ctx().accesskit_node_builder(entry.id, |node| {
                        node.set_label("Connect to another PC");
                    });
                    let connect = ui.add_enabled(
                        enabled && !self.invitation.trim().is_empty(),
                        primary("Connect").min_size(connect_size),
                    );
                    if enabled
                        && !self.invitation.trim().is_empty()
                        && (connect.clicked()
                            || entry.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                    {
                        self.connect_from_address(ui.ctx());
                    }
                });
            });
    }

    fn approval(&mut self, ui: &mut egui::Ui, peer: Option<SocketAddr>) {
        card(ui, |ui| {
            ui.label(
                RichText::new("Someone is requesting access")
                    .size(21.0)
                    .strong(),
            );
            if let Some(peer) = peer {
                ui.label(format!(
                    "Confirm with your helper that {} is their PC before accepting.",
                    peer.ip()
                ));
            } else {
                ui.label("Confirm with the helper you sent the invitation to before accepting.");
            }
            ui.label(
                "Full control lets your helper see your screen and use your mouse and keyboard.",
            );
            ui.horizontal_wrapped(|ui| {
                let decision = if ui.add(primary("Allow full control")).clicked() {
                    Some(Decision::Control)
                } else if ui.button("Decline").clicked() {
                    Some(Decision::Decline)
                } else {
                    None
                };
                if let Some((decision, (_, reply))) = decision
                    .and_then(|decision| self.pending.take().map(|pending| (decision, pending)))
                {
                    if reply.try_send(decision).is_err() {
                        self.message = "This request has expired.".into();
                    } else {
                        self.message = "Sending your response…".into();
                    }
                }
            });
        });
    }

    fn sharing_status(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.label(
                RichText::new(if cfg!(windows) {
                    "You are sharing your primary screen"
                } else {
                    "You are sharing your desktop"
                })
                .size(21.0)
                .strong(),
            );
            ui.label(if self.active == Some(true) {
                "Your helper can use the mouse and keyboard."
            } else {
                "Your helper can view your desktop."
            });
            ui.horizontal_wrapped(|ui| {
                if ui.add(primary("Stop sharing")).clicked() {
                    if let Some(session) = self.session.as_ref().filter(|_| self.password_mode) {
                        session.disconnect_peer();
                    } else {
                        self.clear(ui.ctx(), "You stopped sharing.");
                    }
                }
                if self.active.is_some() && cfg!(windows) && ui.button("Send a file").clicked() {
                    self.send_file();
                }
                if cfg!(windows) {
                    ui.label(
                        RichText::new("Stop from any window with Ctrl + Alt + Shift + F12.")
                            .color(MUTED),
                    );
                }
            });
        });
    }

    fn connection_status(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            if !self.shared_invitation.is_empty() {
                ui.label(
                    RichText::new("Your invitation is ready")
                        .size(21.0)
                        .strong(),
                );
                ui.label("Send it privately to your helper. It expires after 10 minutes or after their request.");
                if session::auto_approval_enabled() {
                    ui.label(
                        "Local connections with this invitation automatically get full control.",
                    );
                }
                ui.add_space(5.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.add(primary("Copy invitation")).clicked() {
                        ui.ctx().copy_text(self.shared_invitation.clone());
                        self.message = "Invitation copied. Send it to your helper.".into();
                    }
                    ui.label(RichText::new(&self.message).color(MUTED));
                });
            } else {
                ui.label(&self.message);
            }
            if self.session.is_some() && !self.approval_only {
                let (label, message) = if self.password_mode {
                    ("Stop listening", "Listening stopped.")
                } else {
                    ("Cancel", "Cancelled.")
                };
                if ui.button(label).clicked() {
                    self.clear(ui.ctx(), message);
                    if self.session.is_none() && label == "Stop listening" {
                        self.start_approval_listener(ui.ctx());
                    }
                }
            }
        });
    }

    fn remote(&mut self, ui: &mut egui::Ui, control: bool) {
        let fullscreen = ui.input(|input| input.viewport().fullscreen == Some(true));
        if fullscreen != self.viewer_fullscreen {
            self.viewer_fullscreen = fullscreen;
            self.fullscreen_hint_until = fullscreen.then(|| ui.input(|input| input.time) + 3.0);
        }
        if !control || !self.input_enabled {
            self.suppress_escape_release = false;
        }
        if fullscreen && ui.input(|input| input.key_pressed(Key::Escape)) {
            self.release_input();
            self.suppress_escape_release = true;
            self.fullscreen_hint_until = None;
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            return;
        }
        if fullscreen {
            self.fullscreen_hint(ui.ctx());
        }
        let previous_display = self.remote_display;
        let mut layout_request = None;
        if !fullscreen {
            Frame::new()
                .fill(INK)
                .inner_margin(Margin::symmetric(16, 9))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Remote screen")
                                .color(WHITE)
                                .size(18.0)
                                .strong(),
                        );
                        if !control {
                            ui.label(
                                RichText::new("View only").color(Color32::from_rgb(196, 218, 224)),
                            );
                        }
                        if control
                            && ui
                                .add(primary(if self.input_enabled {
                                    "Pause control"
                                } else {
                                    "Use keyboard and mouse"
                                }))
                                .clicked()
                        {
                            self.input_enabled = !self.input_enabled;
                            if !self.input_enabled {
                                self.release_input();
                            }
                        }
                        if ui.button("Full screen").clicked() {
                            self.release_input();
                            ui.ctx()
                                .send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                        }
                        if ui.button("Disconnect").clicked() {
                            self.clear(ui.ctx(), "Disconnected.");
                        }
                        if self.active.is_some()
                            && cfg!(windows)
                            && ui.button("Send a file").clicked()
                        {
                            self.release_input();
                            self.send_file();
                        }
                        if self.remote_layout.isolated {
                            if control && DisplayButton::Restore.show(ui, false).clicked() {
                                layout_request = Some((0, 0));
                            }
                        } else if self.remote_displays.len() > 1 {
                            if DisplayButton::All
                                .show(ui, self.remote_display.is_none())
                                .clicked()
                            {
                                self.remote_display = None;
                            }
                            for index in 0..self.remote_displays.len() {
                                if DisplayButton::Monitor(index + 1)
                                    .show(ui, self.remote_display == Some(index))
                                    .clicked()
                                {
                                    self.remote_display = Some(index);
                                }
                            }
                            if control && DisplayButton::Isolate.show(ui, false).clicked() {
                                layout_request = Some((0, 1));
                            }
                        }
                    });
                });
            self.file_inbox(ui);
            if self.remote_layout.failed {
                ui.label("The sharing computer could not change its display layout.");
            }
            if !self.password_message.is_empty() {
                ui.label(&self.password_message);
            }
        }
        if self.active.is_none() {
            return;
        }
        if self.texture.is_none() {
            ui.centered_and_justified(|ui| {
                ui.label("Waiting for the first screen image…");
            });
            return;
        }
        let changed_display = previous_display != self.remote_display;
        if changed_display || layout_request.is_some() {
            self.release_input();
        }
        if let Some((index, action)) = layout_request {
            if let Some(session) = &self.session {
                if !session.queue_input([desktop::command(
                    desktop::DISPLAY_LAYOUT,
                    index,
                    0,
                    action,
                )]) {
                    self.file_status = "Could not send the display change. Try again.".into();
                }
            }
        }
        let Some(texture) = &self.texture else {
            return;
        };
        let full_size = texture.size_vec2();
        let full = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        let selected = if self.remote_layout.isolated && self.remote_displays.len() == 1 {
            Some(0)
        } else {
            self.remote_display
        };
        let (uv, input_region) = selected
            .and_then(|index| self.remote_displays.get(index))
            .map_or((full, full), |display| {
                let left = f32::from(display.left);
                let top = f32::from(display.top);
                let right = f32::from(display.right);
                let bottom = f32::from(display.bottom);
                let uv = egui::Rect::from_min_max(
                    egui::pos2(left / full_size.x, top / full_size.y),
                    egui::pos2(right / full_size.x, bottom / full_size.y),
                );
                let x = (full_size.x - 1.0).max(1.0);
                let y = (full_size.y - 1.0).max(1.0);
                let input_region = egui::Rect::from_min_max(
                    egui::pos2(left / x, top / y),
                    egui::pos2((right - 1.0) / x, (bottom - 1.0) / y),
                );
                (uv, input_region)
            });
        let size = full_size * uv.size();
        let space = ui.available_size();
        let scale = (space.x / size.x).min(space.y / size.y).max(0.01);
        let shown = size * scale;
        let rect = egui::Rect::from_center_size(ui.available_rect_before_wrap().center(), shown);
        ui.put(
            rect,
            egui::Image::new((texture.id(), shown))
                .uv(uv)
                .sense(egui::Sense::hover()),
        );
        if control && self.input_enabled && !changed_display && layout_request.is_none() {
            self.forward_input(ui.ctx(), rect, input_region);
        }
    }

    fn fullscreen_hint(&mut self, ctx: &egui::Context) {
        let Some(until) = self.fullscreen_hint_until else {
            return;
        };
        let remaining = until - ctx.input(|input| input.time);
        if remaining <= 0.0 {
            self.fullscreen_hint_until = None;
            return;
        }
        egui::Area::new(egui::Id::new("full screen exit hint"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_TOP, Vec2::new(0.0, 24.0))
            .interactable(false)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(Color32::from_black_alpha(220))
                    .corner_radius(6)
                    .inner_margin(Margin::symmetric(18, 10))
                    .show(ui, |ui| {
                        ui.label(RichText::new("Press Esc to exit full screen").color(WHITE));
                    });
            });
        ctx.request_repaint_after(Duration::from_secs_f64(remaining));
    }

    fn send_file(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        match transfer::choose(None).and_then(|selected| {
            selected
                .as_deref()
                .map(transfer::Attachment::load)
                .transpose()
        }) {
            Ok(Some(file)) => {
                self.file_status = if session.send_file.try_send(file).is_ok() {
                    "Sending file…".into()
                } else {
                    "Please wait for the previous transfer to finish.".into()
                };
            }
            Ok(None) => {}
            Err(error) => self.file_status = error.to_string(),
        }
    }

    fn file_inbox(&mut self, ui: &mut egui::Ui) {
        if self.received_file.is_none() && self.file_status.is_empty() {
            return;
        }
        card(ui, |ui| {
            if !self.file_status.is_empty() {
                ui.label(RichText::new(&self.file_status).color(MUTED));
            }
            if let Some(file) = &self.received_file {
                ui.label(format!(
                    "Received {} ({} KB)",
                    file.name,
                    file.content.len().div_ceil(1024)
                ));
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(cfg!(windows), primary("Save file"))
                        .clicked()
                    {
                        self.release_input();
                        if let Some(file) = &self.received_file {
                            match transfer::choose(Some(&file.name))
                                .and_then(|path| path.map(|path| file.save_to(&path)).transpose())
                            {
                                Ok(Some(())) => {
                                    self.received_file = None;
                                    self.file_status = "File saved.".into();
                                }
                                Ok(None) => {}
                                Err(error) => self.file_status = error.to_string(),
                            }
                        }
                    }
                    if ui.button("Discard").clicked() {
                        self.received_file = None;
                        self.file_status.clear();
                    }
                });
            }
        });
    }

    fn release_input(&mut self) {
        if let Some(session) = &self.session {
            session.release_input();
        }
        self.modifiers = [false; 3];
        self.last_pointer = None;
    }

    fn forward_input(&mut self, ctx: &egui::Context, rect: egui::Rect, input_region: egui::Rect) {
        let (focused, events, pointer, modifiers) = ctx.input(|input| {
            (
                input.focused,
                input.events.clone(),
                input.pointer.hover_pos(),
                input.modifiers,
            )
        });
        if !focused {
            if self.viewer_focused {
                self.release_input();
            }
            self.viewer_focused = false;
            return;
        }
        self.viewer_focused = true;
        let pointer_inside = pointer.is_some_and(|pointer| rect.contains(pointer));
        let normalize = |position: egui::Pos2| {
            let x = ((position.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            let y = ((position.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
            let x = egui::lerp(input_region.x_range(), x);
            let y = egui::lerp(input_region.y_range(), y);
            ((x * 65535.0).round() as u16, (y * 65535.0).round() as u16)
        };
        let mut output = Vec::new();
        let mut append = |kind, x, y, detail| output.push(desktop::command(kind, x, y, detail));
        let current = [modifiers.shift, modifiers.ctrl, modifiers.alt];
        for (index, vk) in [0x10, 0x11, 0x12].into_iter().enumerate() {
            if current[index] != self.modifiers[index] {
                append(desktop::KEY, vk, 0, u8::from(!current[index]));
            }
        }
        self.modifiers = current;
        if let Some(position) = pointer.filter(|p| rect.contains(*p)) {
            let point = normalize(position);
            if self.last_pointer != Some(point) {
                append(desktop::MOVE, point.0, point.1, 0);
                self.last_pointer = Some(point);
            }
        }
        let shortcut = |append: &mut dyn FnMut(u8, u16, u16, u8), key| {
            // egui consumes the key press for clipboard shortcuts. Send the
            // native chord explicitly, retaining Ctrl+Shift for terminal apps.
            if !current[1] {
                if current[0] {
                    append(desktop::KEY, 0x10, 0, 1);
                }
                append(desktop::KEY, 0x11, 0, 0);
            }
            append(desktop::KEY, key, 0, 0);
            append(desktop::KEY, key, 0, 1);
            if !current[1] {
                append(desktop::KEY, 0x11, 0, 1);
                if current[0] {
                    append(desktop::KEY, 0x10, 0, 0);
                }
            }
        };
        for event in events {
            match event {
                egui::Event::Copy => shortcut(&mut append, 0x43),
                egui::Event::Cut => shortcut(&mut append, 0x58),
                egui::Event::Paste(text) => {
                    if clipboard::valid_text(&text) {
                        if let Some(session) = &self.session {
                            session.offer_paste_text(text);
                        }
                        shortcut(&mut append, 0x56);
                    } else {
                        self.file_status = "Clipboard text exceeds the sharing limit.".into();
                    }
                }
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    ..
                } if !pressed || rect.contains(pos) => {
                    let button = match button {
                        egui::PointerButton::Primary => 0,
                        egui::PointerButton::Secondary => 1,
                        egui::PointerButton::Middle => 2,
                        _ => continue,
                    };
                    if !rect.contains(pos) && self.last_pointer.is_none() {
                        continue;
                    }
                    let (x, y) = normalize(pos);
                    append(desktop::BUTTON, x, y, button * 2 + u8::from(!pressed));
                }
                egui::Event::MouseWheel { delta, unit, .. } if pointer_inside => {
                    let factor = match unit {
                        egui::MouseWheelUnit::Point => 2.0,
                        _ => 120.0,
                    };
                    for (axis, delta) in [delta.y, delta.x].into_iter().enumerate() {
                        if delta != 0.0 {
                            append(
                                desktop::WHEEL,
                                (delta * factor).clamp(-1200.0, 1200.0) as i16 as u16,
                                0,
                                axis as u8,
                            );
                        }
                    }
                }
                egui::Event::Key {
                    key,
                    pressed,
                    physical_key,
                    ..
                } => {
                    if key == Key::Escape && self.suppress_escape_release {
                        if !pressed {
                            self.suppress_escape_release = false;
                        }
                        continue;
                    }
                    if let Some(vk) = virtual_key(physical_key.unwrap_or(key)) {
                        append(desktop::KEY, vk, 0, u8::from(!pressed));
                    }
                }
                _ => {}
            }
        }
        if !output.is_empty() {
            if let Some(session) = &self.session {
                if !session.queue_input(output) {
                    self.release_input();
                    self.file_status =
                        "Some input was skipped while the connection was busy.".into();
                }
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
        if self.updates.closing {
            return;
        }
        self.poll(ctx);
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(tray) = &self.tray {
            if tray.quitting() {
                self.session = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
        }
        if ctx.input(|input| input.viewport().close_requested()) {
            #[cfg(any(windows, target_os = "linux"))]
            let hidden_to_tray = !self.password_setup_required
                && self.tray.as_ref().is_some_and(|tray| tray.hide(ctx));
            #[cfg(not(any(windows, target_os = "linux")))]
            let hidden_to_tray = false;

            if hidden_to_tray || self.session.is_some() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if !hidden_to_tray {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
                if self.role == Some(Role::Helper) && self.active == Some(true) {
                    self.release_input();
                    self.viewer_focused = false;
                }
                return;
            }
        }
        #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
        if self.screenshot.is_none() && session::directory_available() {
            self.updates.poll(ctx);
            if self.can_start_session() && self.updates.launch_if_ready() {
                self.session = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(if self.page == Page::Update {
                WHITE
            } else {
                BACKGROUND
            }))
            .show(ctx, |ui| {
                if self.password_setup_required {
                    self.password_setup(ui);
                } else if let (Some(Role::Helper), Some(control)) = (self.role, self.active) {
                    // Keep screen-viewer widget IDs separate from the dashboard's
                    // so accessibility updates can remove and insert whole subtrees.
                    ui.push_id("remote session", |ui| self.remote(ui, control));
                } else {
                    self.dashboard(ui);
                }
            });
        self.password_connection_dialog(ctx);
        if let Some((peer, _)) = self.pending {
            egui::Modal::new(egui::Id::new("remote access request"))
                .show(ctx, |ui| self.approval(ui, peer));
        }
        #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
        if self.screenshot.is_none()
            && self.can_start_session()
            && !self.confirm_update
            && !self.password_setup_required
            && self.password_login.is_none()
            && self.password_login_loading.is_none()
        {
            self.updates.show_prompt(ctx);
        }
        self.screenshot(ctx);
    }
}

fn initial_relay_address<'a>(
    environment: Option<&'a str>,
    saved: Option<&'a str>,
    default: Option<&'a str>,
) -> &'a str {
    // Older versions saved a blank file even when users never edited Network settings.
    match environment
        .or_else(|| saved.map(str::trim).filter(|setting| !setting.is_empty()))
        .or(default)
    {
        None | Some(DIRECT_CONNECTION_SETTING) => "",
        Some(address) => address,
    }
}

fn open_folder(folder: &Path) -> std::io::Result<()> {
    let file_manager = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(file_manager).arg(folder).spawn().map(|_| ())
}

fn existing_anydesk_folder() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }

    ["ProgramFiles(x86)", "ProgramFiles"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|root| PathBuf::from(root).join("AnyDesk"))
        .find(|folder| folder.join("AnyDesk.exe").is_file())
}

fn folder_path_row(ui: &mut egui::Ui, name: &str, folder: &Path) -> bool {
    let display_path = folder.to_string_lossy();
    let mut read_only_path = display_path.as_ref();
    let copied = Frame::new()
        .fill(BACKGROUND)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(5)
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add_sized([100.0, 22.0], egui::Label::new(name).halign(Align::Min));
                let copy_width = 64.0;
                let path_margin = Margin::symmetric(2, 3);
                let path_width = ui.available_width()
                    - copy_width
                    - ui.spacing().item_spacing.x
                    - path_margin.sum().x;
                let path = ui
                    .add(
                        egui::TextEdit::singleline(&mut read_only_path)
                            .font(FontId::proportional(13.0))
                            .frame(false)
                            .margin(path_margin)
                            .desired_width(path_width),
                    )
                    .on_hover_text(display_path.as_ref());
                ui.ctx().accesskit_node_builder(path.id, |node| {
                    node.set_label(display_path.as_ref());
                    node.set_description(name);
                    node.set_read_only();
                });
                let copy = ui
                    .add_sized([copy_width, 22.0], egui::Button::new("Copy"))
                    .on_hover_text("Copy path");
                ui.ctx().accesskit_node_builder(copy.id, |node| {
                    node.set_label("Copy path");
                    node.set_description(name);
                });
                copy.clicked()
            })
            .inner
        })
        .inner;
    if copied {
        ui.ctx().copy_text(display_path.into_owned());
    }
    copied
}

fn page_tab(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let response = ui.selectable_label(selected, label);
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::Tab);
        node.set_selected(selected);
    });
    response
}

fn card(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    Frame::new()
        .fill(WHITE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(12)
        .inner_margin(Margin::same(17))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        });
}

enum DisplayButton {
    All,
    Monitor(usize),
    Isolate,
    Restore,
}

impl DisplayButton {
    fn show(self, ui: &mut egui::Ui, selected: bool) -> egui::Response {
        let label = match self {
            Self::All => "All monitors".into(),
            Self::Monitor(number) => format!("Monitor {number}"),
            Self::Isolate => "Keep only Monitor 1 active".into(),
            Self::Restore => "Restore displays".into(),
        };
        let response = ui.add(
            egui::Button::new("")
                .min_size(Vec2::new(29.0, ui.spacing().interact_size.y))
                .selected(selected),
        );
        ui.ctx()
            .accesskit_node_builder(response.id, |node| node.set_label(label.as_str()));
        let painter = ui.painter();
        let center = response.rect.center();
        let foreground = ui
            .style()
            .interact_selectable(&response, selected)
            .fg_stroke;
        let screen =
            egui::Rect::from_center_size(center - Vec2::new(0.0, 1.0), Vec2::new(17.0, 12.0));
        if matches!(self, Self::All | Self::Restore) {
            let back = screen.translate(Vec2::new(4.0, -3.0));
            painter.line(
                vec![
                    egui::pos2(back.left(), back.top()),
                    back.right_top(),
                    back.right_bottom(),
                ],
                foreground,
            );
        }
        painter.rect_stroke(screen, 1.0, foreground, egui::StrokeKind::Inside);
        painter.line_segment(
            [center + Vec2::new(-4.0, 7.0), center + Vec2::new(4.0, 7.0)],
            foreground,
        );
        let number = match self {
            Self::Monitor(number) => Some(number),
            Self::Isolate => Some(1),
            Self::All | Self::Restore => None,
        };
        if let Some(number) = number {
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                number.to_string(),
                FontId::proportional(9.0),
                foreground.color,
            );
        }
        if matches!(self, Self::Isolate | Self::Restore) {
            let badge = center + Vec2::new(11.0, -6.0);
            painter.line_segment(
                [badge - Vec2::new(2.0, 0.0), badge + Vec2::new(2.0, 0.0)],
                foreground,
            );
            if matches!(self, Self::Restore) {
                painter.line_segment(
                    [badge - Vec2::new(0.0, 2.0), badge + Vec2::new(0.0, 2.0)],
                    foreground,
                );
            }
        }
        response.on_hover_text(label)
    }
}

fn mark(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(27.0), egui::Sense::hover());
    let paint = ui.painter();
    paint.rect_stroke(
        egui::Rect::from_min_size(rect.min + Vec2::new(1.0, 3.0), Vec2::new(16.0, 13.0)),
        2,
        Stroke::new(1.8_f32, TEAL),
        egui::StrokeKind::Inside,
    );
    paint.rect_filled(
        egui::Rect::from_min_size(rect.min + Vec2::new(11.0, 10.0), Vec2::new(14.0, 12.0)),
        2,
        WHITE,
    );
    paint.rect_stroke(
        egui::Rect::from_min_size(rect.min + Vec2::new(11.0, 10.0), Vec2::new(14.0, 12.0)),
        2,
        Stroke::new(1.8_f32, TEAL),
        egui::StrokeKind::Inside,
    );
}

fn share_card_heading(ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(38.0), egui::Sense::hover());
        let paint = ui.painter();
        paint.rect_filled(rect, 9, Color32::from_rgb(219, 240, 234));
        let center = rect.center();
        let end = center + Vec2::new(7.0, -4.0);
        let stroke = Stroke::new(2.0_f32, TEAL);
        paint.line_segment([center - Vec2::new(7.0, -4.0), end], stroke);
        paint.line_segment([end - Vec2::new(5.0, 5.0), end], stroke);
        paint.line_segment([end - Vec2::new(5.0, -5.0), end], stroke);
        ui.label(RichText::new("Share this PC").size(22.0).strong());
    });
}

fn primary(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(WHITE).strong())
        .fill(TEAL)
        .stroke(Stroke::NONE)
        .corner_radius(6)
        .min_size(Vec2::new(87.0, 34.0))
}

fn virtual_key(key: Key) -> Option<u16> {
    use Key::*;
    const LETTERS: [Key; 26] = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    const DIGITS: [Key; 10] = [Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9];
    const FUNCTIONS: [Key; 12] = [F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12];
    if let Some(index) = LETTERS.iter().position(|item| *item == key) {
        return Some(0x41 + index as u16);
    }
    if let Some(index) = DIGITS.iter().position(|item| *item == key) {
        return Some(0x30 + index as u16);
    }
    if let Some(index) = FUNCTIONS.iter().position(|item| *item == key) {
        return Some(0x70 + index as u16);
    }
    Some(match key {
        Backspace => 0x08,
        Tab => 0x09,
        Enter => 0x0d,
        Escape => 0x1b,
        Space => 0x20,
        PageUp => 0x21,
        PageDown => 0x22,
        End => 0x23,
        Home => 0x24,
        ArrowLeft => 0x25,
        ArrowUp => 0x26,
        ArrowRight => 0x27,
        ArrowDown => 0x28,
        Insert => 0x2d,
        Delete => 0x2e,
        Semicolon => 0xba,
        Equals | Plus => 0xbb,
        Comma => 0xbc,
        Minus => 0xbd,
        Period => 0xbe,
        Slash | Questionmark => 0xbf,
        Backtick => 0xc0,
        OpenBracket => 0xdb,
        Backslash => 0xdc,
        CloseBracket => 0xdd,
        Quote => 0xde,
        _ => return None,
    })
}

#[cfg(test)]
mod relay_settings_tests {
    use super::{initial_relay_address, DIRECT_CONNECTION_SETTING};

    #[test]
    fn uses_the_packaged_relay_for_new_and_legacy_blank_settings() {
        let default = "relay.example.test:443";

        assert_eq!(initial_relay_address(None, None, Some(default)), default);
        assert_eq!(
            initial_relay_address(None, Some(""), Some(default)),
            default
        );
        assert_eq!(initial_relay_address(None, None, None), "");
    }

    #[test]
    fn preserves_custom_relays_and_explicit_direct_mode() {
        let default = Some("relay.example.test:443");
        let custom = "custom.example.test:1234";

        assert_eq!(initial_relay_address(None, Some(custom), default), custom);
        assert_eq!(
            initial_relay_address(None, Some(DIRECT_CONNECTION_SETTING), default),
            ""
        );
        assert_eq!(initial_relay_address(Some(""), Some(custom), default), "");
        assert_eq!(
            initial_relay_address(Some(custom), Some(DIRECT_CONNECTION_SETTING), default),
            custom
        );
    }
}
