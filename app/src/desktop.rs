#[cfg(not(target_os = "linux"))]
use anyhow::Result;

pub const MOVE: u8 = 1;
pub const BUTTON: u8 = 2;
pub const WHEEL: u8 = 3;
pub const KEY: u8 = 4;
pub const RELEASE: u8 = 5;
pub const DISPLAY_LAYOUT: u8 = 6;
pub const VIDEO_DETAIL: u8 = 7;
pub const CLIPBOARD_SYNC: u8 = 8;
pub const COMMAND_SIZE: usize = 6;

pub const MAX_DISPLAYS: usize = 32;
pub const DETAILED_FRAME_EDGE: u32 = 3840;
const STANDARD_FRAME_EDGE: u32 = 1920;
pub const DETAILED_FRAME_PIXELS: u32 = 3840 * 2160;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameDetail {
    #[default]
    Standard,
    Detailed,
}

#[cfg(any(windows, target_os = "linux"))]
impl FrameDetail {
    fn dimensions(self, width: u32, height: u32, displays: usize) -> (u32, u32) {
        let edge = if self == Self::Detailed && displays > 1 {
            DETAILED_FRAME_EDGE
        } else {
            STANDARD_FRAME_EDGE
        };
        let area = f64::from(width) * f64::from(height);
        let scale = (f64::from(edge) / f64::from(width.max(height)))
            .min((f64::from(DETAILED_FRAME_PIXELS) / area).sqrt())
            .min(1.0);
        (
            (f64::from(width) * scale).floor().max(1.0) as u32,
            (f64::from(height) * scale).floor().max(1.0) as u32,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    pub left: u16,
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
}

impl Display {
    pub fn fits(self, width: u32, height: u32) -> bool {
        self.left < self.right
            && self.top < self.bottom
            && u32::from(self.right) <= width
            && u32::from(self.bottom) <= height
    }
}

#[derive(PartialEq, Eq)]
pub struct ScreenFrame {
    pub pixels: image::RgbImage,
    pub displays: Vec<Display>,
    pub layout: LayoutStatus,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LayoutStatus {
    pub isolated: bool,
    pub failed: bool,
}

#[cfg(windows)]
#[path = "desktop/windows_layout.rs"]
mod display_layout;
#[cfg(target_os = "linux")]
#[path = "desktop/x11_layout.rs"]
mod display_layout;
#[cfg(any(windows, target_os = "linux"))]
pub use display_layout::DisplayLayout;

#[cfg(not(any(windows, target_os = "linux")))]
pub struct DisplayLayout;

#[cfg(not(any(windows, target_os = "linux")))]
impl DisplayLayout {
    pub fn isolate(_: Display, _: u32, _: u32) -> Result<Self> {
        anyhow::bail!("Display switching is unavailable on this platform.")
    }

    pub fn restore(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(any(windows, target_os = "linux"))]
#[derive(Clone, Copy)]
struct ScreenRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[cfg(any(windows, target_os = "linux"))]
impl ScreenRect {
    // Monitor rectangles are clipped to the capture area before scaling to the JPEG.
    fn in_frame(self, desktop: Self, width: u32, height: u32) -> Option<Display> {
        let scale = |position: i64, origin: i32, extent: i32, pixels: u32| {
            let relative = (position - i64::from(origin)).clamp(0, i64::from(extent));
            (relative * i64::from(pixels) / i64::from(extent)) as u16
        };
        let display = Display {
            left: scale(i64::from(self.x), desktop.x, desktop.width, width),
            top: scale(i64::from(self.y), desktop.y, desktop.height, height),
            right: scale(
                i64::from(self.x) + i64::from(self.width),
                desktop.x,
                desktop.width,
                width,
            ),
            bottom: scale(
                i64::from(self.y) + i64::from(self.height),
                desktop.y,
                desktop.height,
                height,
            ),
        };
        display.fits(width, height).then_some(display)
    }
}

pub const fn command(kind: u8, x: u16, y: u16, detail: u8) -> [u8; COMMAND_SIZE] {
    let [x0, x1] = x.to_le_bytes();
    let [y0, y1] = y.to_le_bytes();
    [kind, x0, x1, y0, y1, detail]
}

#[cfg(windows)]
mod windows {
    use super::*;
    use anyhow::{anyhow, ensure};
    use std::{
        collections::BTreeSet,
        mem::{size_of, zeroed},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::{BOOL, LPARAM, RECT},
        Graphics::Gdi::*,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    };

    struct Capture {
        desktop: HDC,
        memory: HDC,
        bitmap: HBITMAP,
        previous: HGDIOBJ,
    }

    impl Drop for Capture {
        fn drop(&mut self) {
            unsafe {
                if !self.previous.is_null() {
                    SelectObject(self.memory, self.previous);
                }
                if !self.bitmap.is_null() {
                    DeleteObject(self.bitmap);
                }
                if !self.memory.is_null() {
                    DeleteDC(self.memory);
                }
                if !self.desktop.is_null() {
                    ReleaseDC(null_mut(), self.desktop);
                }
            }
        }
    }

    pub fn capture(detail: FrameDetail) -> Result<ScreenFrame> {
        // SAFETY: GetSystemMetrics takes scalar indices and returns the desktop bounds.
        let desktop = unsafe {
            ScreenRect {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        };
        ensure!(
            desktop.width > 0 && desktop.height > 0,
            "No Windows display is available. Connect a monitor or enable a virtual display."
        );
        let mut screens = Vec::<ScreenRect>::with_capacity(MAX_DISPLAYS);
        // SAFETY: The callback runs synchronously with a valid vector pointer. Windows
        // supplies a RECT for each callback, and neither pointer is retained.
        unsafe {
            EnumDisplayMonitors(
                null_mut(),
                std::ptr::null(),
                Some(collect_monitor),
                (&mut screens as *mut Vec<ScreenRect>) as LPARAM,
            );
        }
        let native = (desktop.width as u32, desktop.height as u32);
        let (width, height) = detail.dimensions(native.0, native.1, screens.len());
        let pixels = match copy_screen(desktop, width as i32, height as i32) {
            Ok(image) => image,
            Err(error) if (width, height) == native => return Err(error),
            Err(_) => {
                let image = copy_screen(desktop, desktop.width, desktop.height)?;
                image::imageops::resize(
                    &image,
                    width,
                    height,
                    image::imageops::FilterType::Triangle,
                )
            }
        };
        let mut displays: Vec<_> = screens
            .into_iter()
            .filter_map(|screen| screen.in_frame(desktop, width, height))
            .collect();
        displays.sort_unstable_by_key(|display| {
            (display.left, display.top, display.right, display.bottom)
        });
        displays.dedup();
        Ok(ScreenFrame {
            pixels,
            displays,
            layout: LayoutStatus::default(),
        })
    }

    unsafe extern "system" fn collect_monitor(
        _: HMONITOR,
        _: HDC,
        bounds: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: EnumDisplayMonitors supplies the RECT and the caller owns the
        // exclusive vector for the whole synchronous enumeration.
        let (bounds, screens) = unsafe { (&*bounds, &mut *(data as *mut Vec<ScreenRect>)) };
        screens.push(ScreenRect {
            x: bounds.left,
            y: bounds.top,
            width: bounds.right.saturating_sub(bounds.left),
            height: bounds.bottom.saturating_sub(bounds.top),
        });
        i32::from(screens.len() < MAX_DISPLAYS)
    }

    fn copy_screen(screen: ScreenRect, w: i32, h: i32) -> Result<image::RgbImage> {
        // SAFETY: The owned GDI objects and bitmap backing store remain live until
        // after the pixel copy. The bitmap is deselected by Capture before deletion.
        unsafe {
            let ScreenRect {
                x: left,
                y: top,
                width,
                height,
            } = screen;
            let mut capture = Capture {
                desktop: GetDC(null_mut()),
                memory: null_mut(),
                bitmap: null_mut(),
                previous: null_mut(),
            };
            ensure!(!capture.desktop.is_null(), "Could not read the screen.");
            capture.memory = CreateCompatibleDC(capture.desktop);
            ensure!(
                !capture.memory.is_null(),
                "Could not create a capture surface."
            );

            let mut info: BITMAPINFO = zeroed();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB;
            let mut pixels = null_mut();
            capture.bitmap = CreateDIBSection(
                capture.desktop,
                &info,
                DIB_RGB_COLORS,
                &mut pixels,
                null_mut(),
                0,
            );
            ensure!(
                !capture.bitmap.is_null() && !pixels.is_null(),
                "Could not allocate a screen image."
            );
            capture.previous = SelectObject(capture.memory, capture.bitmap);
            ensure!(
                !capture.previous.is_null(),
                "Could not select the capture surface."
            );
            SetStretchBltMode(capture.memory, HALFTONE);
            SetBrushOrgEx(capture.memory, 0, 0, null_mut());
            let copy = |flags| {
                if w == width && h == height {
                    BitBlt(
                        capture.memory,
                        0,
                        0,
                        w,
                        h,
                        capture.desktop,
                        left,
                        top,
                        flags,
                    )
                } else {
                    StretchBlt(
                        capture.memory,
                        0,
                        0,
                        w,
                        h,
                        capture.desktop,
                        left,
                        top,
                        width,
                        height,
                        flags,
                    )
                }
            };
            if copy(SRCCOPY | CAPTUREBLT) == 0 && copy(SRCCOPY) == 0 {
                anyhow::bail!(
                    "Screen capture is unavailable ({})",
                    std::io::Error::last_os_error()
                );
            }
            let mut cursor: CURSORINFO = zeroed();
            cursor.cbSize = size_of::<CURSORINFO>() as u32;
            if GetCursorInfo(&mut cursor) != 0 && cursor.flags == CURSOR_SHOWING {
                let mut hotspot: ICONINFO = zeroed();
                if GetIconInfo(cursor.hCursor, &mut hotspot) != 0 {
                    let x = ((f64::from(cursor.ptScreenPos.x)
                        - f64::from(left)
                        - f64::from(hotspot.xHotspot))
                        * f64::from(w)
                        / f64::from(width)) as i32;
                    let y = ((f64::from(cursor.ptScreenPos.y)
                        - f64::from(top)
                        - f64::from(hotspot.yHotspot))
                        * f64::from(h)
                        / f64::from(height)) as i32;
                    DrawIconEx(
                        capture.memory,
                        x,
                        y,
                        cursor.hCursor,
                        0,
                        0,
                        0,
                        null_mut(),
                        DI_NORMAL,
                    );
                    if !hotspot.hbmMask.is_null() {
                        DeleteObject(hotspot.hbmMask);
                    }
                    if !hotspot.hbmColor.is_null() {
                        DeleteObject(hotspot.hbmColor);
                    }
                }
            }
            GdiFlush();
            let bytes =
                std::slice::from_raw_parts(pixels.cast::<u8>(), w as usize * h as usize * 4);
            let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
            for pixel in bytes.chunks_exact(4) {
                rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
            }
            image::RgbImage::from_raw(w as u32, h as u32, rgb)
                .ok_or_else(|| anyhow!("Could not create a screen image."))
        }
    }

    #[derive(Default)]
    pub struct InputState {
        keys: BTreeSet<u16>,
        buttons: BTreeSet<u8>,
    }

    impl InputState {
        pub fn apply(&mut self, input: &[u8]) -> Result<()> {
            ensure!(input.len() % COMMAND_SIZE == 0, "Invalid input message.");
            for command in input.chunks_exact(COMMAND_SIZE) {
                let x = u16::from_le_bytes([command[1], command[2]]);
                let y = u16::from_le_bytes([command[3], command[4]]);
                let detail = command[5];
                match command[0] {
                    MOVE => mouse(
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        x.into(),
                        y.into(),
                        0,
                    ),
                    BUTTON if detail < 6 => {
                        let button = detail / 2;
                        let down = detail % 2 == 0;
                        mouse(
                            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                            x.into(),
                            y.into(),
                            0,
                        );
                        if down {
                            self.buttons.insert(button);
                        } else {
                            self.buttons.remove(&button);
                        }
                        click(button, down);
                    }
                    WHEEL => mouse(
                        if detail == 0 {
                            MOUSEEVENTF_WHEEL
                        } else {
                            MOUSEEVENTF_HWHEEL
                        },
                        0,
                        0,
                        i32::from(x as i16) as u32,
                    ),
                    KEY if (8..=254).contains(&x) && detail < 2 => {
                        let down = detail == 0;
                        if down {
                            self.keys.insert(x);
                        } else {
                            self.keys.remove(&x);
                        }
                        keyboard(x, down);
                    }
                    RELEASE => self.release(),
                    _ => {}
                }
            }
            Ok(())
        }

        fn release(&mut self) {
            for key in std::mem::take(&mut self.keys) {
                keyboard(key, false);
            }
            for button in std::mem::take(&mut self.buttons) {
                click(button, false);
            }
        }
    }

    impl Drop for InputState {
        fn drop(&mut self) {
            self.release();
        }
    }

    fn click(button: u8, down: bool) {
        let flags = match (button, down) {
            (0, true) => MOUSEEVENTF_LEFTDOWN,
            (0, false) => MOUSEEVENTF_LEFTUP,
            (1, true) => MOUSEEVENTF_RIGHTDOWN,
            (1, false) => MOUSEEVENTF_RIGHTUP,
            (2, true) => MOUSEEVENTF_MIDDLEDOWN,
            _ => MOUSEEVENTF_MIDDLEUP,
        };
        mouse(flags, 0, 0, 0);
    }

    fn keyboard(key: u16, down: bool) {
        let extended = matches!(key, 0x21..=0x28 | 0x2d | 0x2e);
        let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        send(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: key,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }

    fn mouse(flags: u32, x: i32, y: i32, data: u32) {
        send(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: x,
                    dy: y,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }

    fn send(input: INPUT) {
        unsafe {
            SendInput(1, &input, size_of::<INPUT>() as i32);
        }
    }

    pub fn emergency_stop() -> bool {
        unsafe {
            [VK_CONTROL, VK_SHIFT, VK_MENU, VK_F12]
                .into_iter()
                .all(|key| GetAsyncKeyState(key.into()) < 0)
        }
    }
}

#[cfg(windows)]
pub use windows::{capture, emergency_stop, InputState};

#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
pub use x11::screen_capture;

#[cfg(not(target_os = "linux"))]
pub fn screen_capture() -> impl FnMut(FrameDetail) -> Result<ScreenFrame> {
    capture
}
#[cfg(target_os = "linux")]
mod x11_input;
#[cfg(target_os = "linux")]
pub use x11_input::InputState;

pub fn can_share_screen() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("DISPLAY").is_some_and(|display| !display.is_empty())
            && std::env::var_os("XDG_SESSION_TYPE").as_deref()
                != Some(std::ffi::OsStr::new("wayland"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        cfg!(windows)
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn capture(_: FrameDetail) -> Result<ScreenFrame> {
    anyhow::bail!("Screen sharing requires Windows or a Linux X11 desktop.")
}

#[cfg(not(windows))]
pub fn emergency_stop() -> bool {
    false
}

#[cfg(not(any(windows, target_os = "linux")))]
#[derive(Default)]
pub struct InputState;

#[cfg(not(any(windows, target_os = "linux")))]
impl InputState {
    pub fn apply(&mut self, _: &[u8]) -> Result<()> {
        Ok(())
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::FrameDetail;

    #[test]
    fn detailed_stream_preserves_both_full_hd_monitors() {
        assert_eq!(FrameDetail::Standard.dimensions(3840, 1080, 2), (1920, 540));
        assert_eq!(
            FrameDetail::Detailed.dimensions(3840, 1080, 2),
            (3840, 1080)
        );
        assert_eq!(
            FrameDetail::Detailed.dimensions(1080, 3840, 2),
            (1080, 3840)
        );
        assert_eq!(
            FrameDetail::Detailed.dimensions(3840, 2160, 1),
            (1920, 1080)
        );
    }
}
