use std::{
    cell::Cell,
    io,
    mem::size_of,
    ptr::null_mut,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use eframe::egui::{self, ViewportCommand};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT,
        WPARAM,
    },
    System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
    UI::{Shell::*, WindowsAndMessaging::*},
};

const CALLBACK: u32 = WM_APP + 1;
const REVEAL: u32 = WM_APP + 2;
const ACTIVATE: u32 = WM_APP + 3;
const OPEN: usize = 1;
const QUIT: usize = 2;
const CLASS: &[u16] = &wide::<24>("NearbySupportTrayWindow");
const INSTANCE_NAME: &str = "Local\\NearbySupport.Desktop";
const INSTANCE_MUTEX: &[u16] = &wide::<{ INSTANCE_NAME.len() + 1 }>(INSTANCE_NAME);

#[repr(align(4))]
struct IconResource<const N: usize>([u8; N]);

const ICON_LEN: usize = include_bytes!("../assets/tray-icon.png").len();
static TRAY_ICON: IconResource<ICON_LEN> = IconResource(*include_bytes!("../assets/tray-icon.png"));

pub struct Instance(HANDLE);

impl Instance {
    pub fn acquire() -> io::Result<Option<Self>> {
        // SAFETY: The name is a static, NUL-terminated UTF-16 buffer. Windows owns
        // the object and returns a handle that this guard closes.
        let (handle, error) = unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, INSTANCE_MUTEX.as_ptr());
            (handle, GetLastError())
        };
        if handle.is_null() {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let instance = Self(handle);
        if error != ERROR_ALREADY_EXISTS {
            return Ok(Some(instance));
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            // SAFETY: The class name is static and there are no message pointers.
            // A window disappearing between lookup and post makes the call fail.
            let posted = unsafe {
                let window = FindWindowW(CLASS.as_ptr(), std::ptr::null());
                if window.is_null() {
                    false
                } else {
                    let mut process = 0;
                    GetWindowThreadProcessId(window, &mut process);
                    if process != 0 {
                        AllowSetForegroundWindow(process);
                    }
                    PostMessageW(window, ACTIVATE, 0, 0) != 0
                }
            };
            if posted {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(50));
        }
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Could not find the existing Nearby Support window.",
        ))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: This guard owns one live mutex handle from CreateMutexW.
        unsafe { CloseHandle(self.0) };
    }
}

pub struct Tray {
    window: HWND,
    state: Box<State>,
    notification_window: Arc<Mutex<isize>>,
}

struct State {
    main: HWND,
    context: egui::Context,
    quit: Cell<bool>,
    taskbar_created: u32,
    icon: HICON,
}

impl Tray {
    pub fn new(creation: &eframe::CreationContext<'_>) -> Option<Self> {
        let RawWindowHandle::Win32(handle) = creation.window_handle().ok()?.as_raw() else {
            return None;
        };
        // The eframe window and tray message window are owned by the same UI thread.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let mut class: WNDCLASSW = std::mem::zeroed();
            class.lpfnWndProc = Some(window_proc);
            class.hInstance = instance;
            class.lpszClassName = CLASS.as_ptr();
            if RegisterClassW(&class) == 0 {
                return None;
            }
            let mut state = Box::new(State {
                main: handle.hwnd.get() as HWND,
                context: creation.egui_ctx.clone(),
                quit: Cell::new(false),
                taskbar_created: RegisterWindowMessageW(wide::<15>("TaskbarCreated").as_ptr()),
                icon: null_mut(),
            });
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS.as_ptr(),
                CLASS.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                std::ptr::null(),
            );
            if window.is_null() {
                UnregisterClassW(CLASS.as_ptr(), instance);
                return None;
            }
            state.icon = create_tray_icon();
            SetWindowLongPtrW(window, GWLP_USERDATA, (&mut *state as *mut State) as isize);
            add_icon(window, state.icon);
            Some(Self {
                window,
                state,
                notification_window: Arc::new(Mutex::new(window as isize)),
            })
        }
    }

    pub fn hide(&self, context: &egui::Context) -> bool {
        // SAFETY: The tray owns the notification window and icon on this UI thread.
        unsafe {
            // Refresh the icon before hiding so an unavailable tray never strands the window.
            let icon = icon_data(self.window, self.state.icon);
            if Shell_NotifyIconW(NIM_MODIFY, &icon) == 0 && !add_icon(self.window, self.state.icon)
            {
                return false;
            }
        }
        context.send_viewport_cmd(ViewportCommand::Visible(false));
        true
    }

    pub fn request_notification(&self) -> impl Fn() + Send + 'static {
        let window = self.notification_window.clone();
        move || {
            let hwnd = window.lock().unwrap();
            if *hwnd != 0 {
                unsafe { PostMessageW(*hwnd as HWND, REVEAL, 0, 0) };
            }
        }
    }

    pub fn quitting(&self) -> bool {
        self.state.quit.get()
    }
}

impl State {
    fn show(&self) {
        // A hidden Windows window may not repaint until it is shown natively.
        // SAFETY: The eframe window is still alive on this tray's UI thread.
        unsafe {
            if IsIconic(self.main) != 0 {
                ShowWindow(self.main, SW_RESTORE);
            } else {
                ShowWindow(self.main, SW_SHOW);
            }
            SetForegroundWindow(self.main);
        }
        // Keep the viewport's visibility in sync for later fullscreen changes.
        self.context
            .send_viewport_cmd(ViewportCommand::Visible(true));
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        *self.notification_window.lock().unwrap() = 0;
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &icon_data(self.window, self.state.icon));
            DestroyWindow(self.window);
            if !self.state.icon.is_null() {
                DestroyIcon(self.state.icon);
            }
            UnregisterClassW(CLASS.as_ptr(), GetModuleHandleW(std::ptr::null()));
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state = GetWindowLongPtrW(window, GWLP_USERDATA) as *const State;
    if let Some(state) = state.as_ref() {
        if message == ACTIVATE {
            state.show();
            return 0;
        }
        if message == REVEAL {
            if IsWindowVisible(state.main) == 0 || IsIconic(state.main) != 0 {
                state.show();
            }
            return 0;
        }
        if message == CALLBACK {
            let event = (lparam as u32) & 0xffff;
            let action = match event {
                NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONDBLCLK => OPEN,
                WM_CONTEXTMENU => menu(window, wparam),
                _ => 0,
            };
            match action {
                OPEN => state.show(),
                QUIT => {
                    state.quit.set(true);
                    state.show();
                }
                _ => {}
            }
            return 0;
        }
        if message == state.taskbar_created && message != 0 {
            if !add_icon(window, state.icon) {
                state.show();
            }
            return 0;
        }
    }
    DefWindowProcW(window, message, wparam, lparam)
}

const NIN_KEYSELECT: u32 = NIN_SELECT + 1;

unsafe fn menu(window: HWND, coordinates: WPARAM) -> usize {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return 0;
    }
    AppendMenuW(
        menu,
        MF_STRING,
        OPEN,
        wide::<20>("Open Nearby Support").as_ptr(),
    );
    AppendMenuW(menu, MF_STRING, QUIT, wide::<5>("Quit").as_ptr());
    let mut point = POINT {
        x: coordinates as i16 as i32,
        y: (coordinates >> 16) as i16 as i32,
    };
    if point.x == -1 && point.y == -1 {
        GetCursorPos(&mut point);
    }
    SetForegroundWindow(window);
    let selection = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY,
        point.x,
        point.y,
        0,
        window,
        std::ptr::null(),
    ) as usize;
    PostMessageW(window, WM_NULL, 0, 0);
    DestroyMenu(menu);
    selection
}

unsafe fn add_icon(window: HWND, handle: HICON) -> bool {
    let mut icon = icon_data(window, handle);
    if Shell_NotifyIconW(NIM_ADD, &icon) == 0 {
        return false;
    }
    icon.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    if Shell_NotifyIconW(NIM_SETVERSION, &icon) == 0 {
        Shell_NotifyIconW(NIM_DELETE, &icon);
        return false;
    }
    true
}

unsafe fn icon_data(window: HWND, handle: HICON) -> NOTIFYICONDATAW {
    let mut icon: NOTIFYICONDATAW = std::mem::zeroed();
    icon.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    icon.hWnd = window;
    icon.uID = 1;
    icon.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    icon.uCallbackMessage = CALLBACK;
    icon.hIcon = if handle.is_null() {
        LoadIconW(null_mut(), IDI_APPLICATION)
    } else {
        handle
    };
    icon.szTip[..15].copy_from_slice(&wide::<15>("Nearby Support"));
    icon
}

fn create_tray_icon() -> HICON {
    // SAFETY: The embedded PNG is a DWORD-aligned, immutable RT_ICON payload.
    // The caller owns the returned icon handle on success.
    unsafe {
        CreateIconFromResourceEx(
            TRAY_ICON.0.as_ptr(),
            ICON_LEN as u32,
            1,
            0x0003_0000,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            0,
        )
    }
}

const fn wide<const N: usize>(text: &str) -> [u16; N] {
    let mut buffer = [0; N];
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        buffer[index] = bytes[index] as u16;
        index += 1;
    }
    buffer
}
