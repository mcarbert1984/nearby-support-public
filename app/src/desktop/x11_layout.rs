use anyhow::{ensure, Context, Result};
use x11rb::{
    connection::Connection,
    protocol::{
        randr::{ConnectionExt as _, Crtc, GetCrtcInfoReply, Output, Rotation, SetConfig},
        xproto::{ConnectionExt as _, Window},
    },
    rust_connection::RustConnection,
    CURRENT_TIME, NONE,
};

use super::{Display, ScreenRect};

pub struct DisplayLayout {
    connection: RustConnection,
    root: Window,
    original_size: (u16, u16),
    original_mm: (u16, u16),
    changed_crtcs: Vec<(Crtc, GetCrtcInfoReply)>,
}

impl DisplayLayout {
    pub fn isolate(display: Display, width: u32, height: u32) -> Result<Self> {
        let (connection, index) = x11rb::connect(None)?;
        let screen = &connection.setup().roots[index];
        let root = screen.root;
        let original_mm = (screen.width_in_millimeters, screen.height_in_millimeters);
        let geometry = connection.get_geometry(root)?.reply()?;
        let desktop = ScreenRect {
            x: 0,
            y: 0,
            width: i32::from(geometry.width),
            height: i32::from(geometry.height),
        };
        let outputs = connection
            .randr_get_monitors(root, true)?
            .reply()?
            .monitors
            .into_iter()
            .find(|monitor| {
                ScreenRect {
                    x: i32::from(monitor.x),
                    y: i32::from(monitor.y),
                    width: i32::from(monitor.width),
                    height: i32::from(monitor.height),
                }
                .in_frame(desktop, width, height)
                    == Some(display)
            })
            .filter(|monitor| !monitor.outputs.is_empty())
            .context("The selected X11 monitor has no configurable output.")?
            .outputs;
        let resources = connection
            .randr_get_screen_resources_current(root)?
            .reply()?;
        let mut changes = Vec::new();
        let mut keep_active = false;
        for crtc in resources.crtcs {
            let saved = connection
                .randr_get_crtc_info(crtc, resources.config_timestamp)?
                .reply()?;
            if saved.mode == NONE {
                continue;
            }
            let keep: Vec<_> = saved
                .outputs
                .iter()
                .copied()
                .filter(|output| outputs.contains(output))
                .collect();
            keep_active |= !keep.is_empty();
            if keep.len() != saved.outputs.len() {
                changes.push((crtc, saved, keep));
            }
        }
        ensure!(
            keep_active && !changes.is_empty(),
            "There are no independent X11 displays to switch off."
        );
        let mut undo = Self {
            connection,
            root,
            original_size: (geometry.width, geometry.height),
            original_mm,
            changed_crtcs: Vec::with_capacity(changes.len()),
        };
        for (crtc, saved, keep) in changes {
            undo.changed_crtcs.push((crtc, saved.clone()));
            undo.apply(crtc, &saved, &keep)?;
        }
        Ok(undo)
    }

    fn apply(&self, crtc: Crtc, saved: &GetCrtcInfoReply, outputs: &[Output]) -> Result<()> {
        let resources = self
            .connection
            .randr_get_screen_resources_current(self.root)?
            .reply()?;
        let (x, y, mode, rotation) = if outputs.is_empty() {
            (0, 0, NONE, Rotation::ROTATE0)
        } else {
            (saved.x, saved.y, saved.mode, saved.rotation)
        };
        let reply = self
            .connection
            .randr_set_crtc_config(
                crtc,
                CURRENT_TIME,
                resources.config_timestamp,
                x,
                y,
                mode,
                rotation,
                outputs,
            )?
            .reply()?;
        ensure!(
            reply.status == SetConfig::SUCCESS,
            "X11 rejected the display change ({:?}).",
            reply.status
        );
        Ok(())
    }

    pub fn restore(&mut self) -> Result<()> {
        if self.changed_crtcs.is_empty() {
            return Ok(());
        }
        let geometry = self.connection.get_geometry(self.root)?.reply()?;
        if geometry.width < self.original_size.0 || geometry.height < self.original_size.1 {
            self.connection
                .randr_set_screen_size(
                    self.root,
                    geometry.width.max(self.original_size.0),
                    geometry.height.max(self.original_size.1),
                    u32::from(self.original_mm.0.max(1)),
                    u32::from(self.original_mm.1.max(1)),
                )?
                .check()?;
        }
        let mut failures = Vec::new();
        for (crtc, saved) in std::mem::take(&mut self.changed_crtcs).into_iter().rev() {
            if self.apply(crtc, &saved, &saved.outputs).is_err() {
                failures.push((crtc, saved));
            }
        }
        self.changed_crtcs = failures;
        ensure!(
            self.changed_crtcs.is_empty(),
            "Some X11 displays could not be restored."
        );
        Ok(())
    }
}

impl Drop for DisplayLayout {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            eprintln!("Could not restore the X11 display layout: {error:#}");
        }
    }
}
