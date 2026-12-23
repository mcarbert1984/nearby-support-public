use anyhow::{ensure, Context, Result};
use image::{Rgb, RgbImage};
use x11rb::{
    connection::Connection,
    image::{BitsPerPixel, Image, ImageOrder},
    protocol::{
        randr::ConnectionExt as _,
        xproto::{ConnectionExt, VisualClass, Window},
    },
    rust_connection::RustConnection,
};

use super::{FrameDetail, LayoutStatus, ScreenFrame, ScreenRect, MAX_DISPLAYS};

pub fn screen_capture() -> impl FnMut(FrameDetail) -> Result<ScreenFrame> {
    let mut capture = None;
    move |detail| {
        let screen = match &mut capture {
            Some(screen) => screen,
            slot @ None => slot.insert(ScreenCapture::connect()?),
        };
        let frame = screen.frame(detail);
        if frame.is_err() {
            // The X server can be restarted while the password listener remains alive.
            capture = None;
        }
        frame
    }
}

struct ScreenCapture {
    connection: RustConnection,
    root: Window,
    red: ColorChannel,
    green: ColorChannel,
    blue: ColorChannel,
}

impl ScreenCapture {
    fn connect() -> Result<Self> {
        let (connection, screen_index) =
            x11rb::connect(None).context("Could not connect to the local X11 desktop.")?;
        let screen = &connection.setup().roots[screen_index];
        let visual = screen
            .allowed_depths
            .iter()
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.visual_id == screen.root_visual)
            .context("Could not find the X11 desktop color format.")?;
        ensure!(
            visual.class == VisualClass::TRUE_COLOR,
            "The X11 desktop requires a TrueColor visual."
        );
        let root = screen.root;
        let red = ColorChannel::new(visual.red_mask)?;
        let green = ColorChannel::new(visual.green_mask)?;
        let blue = ColorChannel::new(visual.blue_mask)?;
        Ok(Self {
            connection,
            root,
            red,
            green,
            blue,
        })
    }

    fn frame(&self, detail: FrameDetail) -> Result<ScreenFrame> {
        let geometry = self
            .connection
            .get_geometry(self.root)?
            .reply()
            .context("Could not read the X11 desktop size.")?;
        let (width, height) = (geometry.width, geometry.height);
        ensure!(width > 0 && height > 0, "The X11 desktop has no screen.");
        let (image, _) = Image::get(&self.connection, self.root, 0, 0, width, height)
            .context("Could not capture the X11 desktop.")?;
        let (width, height) = (u32::from(width), u32::from(height));
        let desktop = ScreenRect {
            x: 0,
            y: 0,
            width: width as i32,
            height: height as i32,
        };
        let screens: Vec<_> = self
            .connection
            .randr_get_monitors(self.root, true)
            .ok()
            .and_then(|request| request.reply().ok())
            .into_iter()
            .flat_map(|reply| reply.monitors)
            .take(MAX_DISPLAYS)
            .map(|monitor| ScreenRect {
                x: i32::from(monitor.x),
                y: i32::from(monitor.y),
                width: i32::from(monitor.width),
                height: i32::from(monitor.height),
            })
            .collect();
        let (frame_width, frame_height) = detail.dimensions(width, height, screens.len());
        let mut displays: Vec<_> = screens
            .into_iter()
            .filter_map(|screen| screen.in_frame(desktop, frame_width, frame_height))
            .collect();
        displays.sort_unstable_by_key(|display| {
            (display.left, display.top, display.right, display.bottom)
        });
        displays.dedup();

        // Zorin's TrueColor display stores unscaled pixels as packed BGRX bytes.
        let pixels = if (width, height) == (frame_width, frame_height)
            && image.bits_per_pixel() == BitsPerPixel::B32
            && image.byte_order() == ImageOrder::LsbFirst
            && image.data().len() == width as usize * height as usize * 4
            && (self.red.mask, self.green.mask, self.blue.mask) == (0xFF0000, 0xFF00, 0xFF)
        {
            let (pixels, _) = image.data().as_chunks::<4>();
            let rgb = pixels
                .iter()
                .flat_map(|[blue, green, red, _]| [*red, *green, *blue])
                .collect();
            RgbImage::from_raw(width, height, rgb)
                .context("Could not create an X11 screen image.")?
        } else {
            RgbImage::from_fn(frame_width, frame_height, |x, y| {
                let source_x = (x * width / frame_width) as u16;
                let source_y = (y * height / frame_height) as u16;
                let pixel = image.get_pixel(source_x, source_y);
                Rgb([
                    self.red.read(pixel),
                    self.green.read(pixel),
                    self.blue.read(pixel),
                ])
            })
        };
        Ok(ScreenFrame {
            pixels,
            displays,
            layout: LayoutStatus::default(),
        })
    }
}

struct ColorChannel {
    mask: u32,
    shift: u32,
    maximum: u64,
}

impl ColorChannel {
    fn new(mask: u32) -> Result<Self> {
        ensure!(mask != 0, "The X11 desktop has an invalid color mask.");
        let shift = mask.trailing_zeros();
        Ok(Self {
            mask,
            shift,
            maximum: u64::from(mask >> shift),
        })
    }

    fn read(&self, pixel: u32) -> u8 {
        let value = u64::from((pixel & self.mask) >> self.shift);
        ((value * 255 + self.maximum / 2) / self.maximum) as u8
    }
}
