use std::{io, ptr::null_mut};

use anyhow::{ensure, Context, Result};
use windows_sys::Win32::{
    Devices::Display::{
        GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig, DISPLAYCONFIG_MODE_INFO,
        DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, QDC_ONLY_ACTIVE_PATHS,
        SDC_ALLOW_CHANGES, SDC_APPLY, SDC_USE_SUPPLIED_DISPLAY_CONFIG, SDC_VALIDATE,
    },
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS},
    UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    },
};

use super::{Display, ScreenRect};

struct Configuration {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

impl Configuration {
    fn active() -> Result<Self> {
        for _ in 0..3 {
            let (mut path_count, mut mode_count) = (0, 0);
            // SAFETY: The count pointers are valid writable u32 values.
            let result = unsafe {
                GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
            };
            check(result).context("Could not size the Windows display configuration.")?;
            // SAFETY: These C records contain only scalar fields and unions of scalar records.
            // QueryDisplayConfig initializes the records it includes in the resulting counts.
            let (mut paths, mut modes) = unsafe {
                (
                    vec![std::mem::zeroed::<DISPLAYCONFIG_PATH_INFO>(); path_count as usize],
                    vec![std::mem::zeroed::<DISPLAYCONFIG_MODE_INFO>(); mode_count as usize],
                )
            };
            // SAFETY: Both arrays have the requested lengths. The optional topology output
            // is null as required for QDC_ONLY_ACTIVE_PATHS.
            let result = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &mut path_count,
                    paths.as_mut_ptr(),
                    &mut mode_count,
                    modes.as_mut_ptr(),
                    null_mut(),
                )
            };
            if result == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            check(result).context("Could not read the Windows display configuration.")?;
            paths.truncate(path_count as usize);
            modes.truncate(mode_count as usize);
            return Ok(Self { paths, modes });
        }
        anyhow::bail!("The Windows display configuration changed during capture.")
    }

    fn configure(&self, action: u32) -> Result<()> {
        // SAFETY: The arrays remain valid for this synchronous call and their lengths
        // originate from QueryDisplayConfig. There is no save-to-database flag.
        let result = unsafe {
            SetDisplayConfig(
                self.paths.len() as u32,
                self.paths.as_ptr(),
                self.modes.len() as u32,
                self.modes.as_ptr(),
                action | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
            )
        };
        check(result as u32).context("Windows could not change the display configuration.")
    }

    fn single(&self, display: Display, width: u32, height: u32) -> Result<Self> {
        // SAFETY: These indices select scalar bounds for the virtual desktop.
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
            "The Windows desktop is unavailable."
        );
        let matches = self.paths.iter().copied().filter_map(|path| {
            // SAFETY: This configuration was queried without the virtual-mode-aware flag,
            // so the path stores a plain mode array index in this union.
            let index = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
            let mode = self.modes.get(index)?;
            if mode.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                return None;
            }
            // SAFETY: The mode discriminator above identifies the sourceMode union field.
            let source = unsafe { mode.Anonymous.sourceMode };
            let candidate = ScreenRect {
                x: source.position.x,
                y: source.position.y,
                width: i32::try_from(source.width).ok()?,
                height: i32::try_from(source.height).ok()?,
            };
            (candidate.in_frame(desktop, width, height) == Some(display))
                .then_some((path, index, source))
        });
        let mut matches = matches;
        let (path, index, mut source) = matches
            .next()
            .context("The selected Windows display is no longer available.")?;
        ensure!(
            matches.next().is_none(),
            "Mirrored Windows displays cannot be isolated individually."
        );
        // The remaining source becomes the primary display and must start at the origin.
        source.position.x = 0;
        source.position.y = 0;
        let mut modes = self.modes.clone();
        modes[index].Anonymous.sourceMode = source;
        Ok(Self {
            paths: vec![path],
            modes,
        })
    }
}

fn check(result: u32) -> Result<()> {
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32).into())
    }
}

pub struct DisplayLayout(Option<Configuration>);

impl DisplayLayout {
    #[cfg(test)]
    pub fn validate(display: Display, width: u32, height: u32) -> Result<()> {
        Configuration::active()?
            .single(display, width, height)?
            .configure(SDC_VALIDATE)
    }

    pub fn isolate(display: Display, width: u32, height: u32) -> Result<Self> {
        let original = Configuration::active()?;
        ensure!(
            original.paths.len() > 1,
            "Only one Windows display is active."
        );
        let single = original.single(display, width, height)?;
        single.configure(SDC_VALIDATE)?;
        let undo = Self(Some(original));
        single.configure(SDC_APPLY)?;
        Ok(undo)
    }

    pub fn restore(&mut self) -> Result<()> {
        if let Some(original) = &self.0 {
            original.configure(SDC_APPLY)?;
            self.0 = None;
        }
        Ok(())
    }
}

impl Drop for DisplayLayout {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            eprintln!("Could not restore the Windows display layout: {error:#}");
        }
    }
}
