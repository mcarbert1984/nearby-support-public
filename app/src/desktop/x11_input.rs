use std::collections::BTreeSet;

use anyhow::{ensure, Context, Result};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            ConnectionExt as _, Window, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, KEY_PRESS_EVENT,
            KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};
use xkeysym::key;

use super::{BUTTON, COMMAND_SIZE, KEY, MOVE, RELEASE, WHEEL};

#[derive(Default)]
pub struct InputState(Option<Controller>);

impl InputState {
    pub fn apply(&mut self, input: &[u8]) -> Result<()> {
        let (commands, remainder) = input.as_chunks::<COMMAND_SIZE>();
        ensure!(remainder.is_empty(), "Invalid input message.");
        if commands.is_empty() {
            return Ok(());
        }
        let controller = match &mut self.0 {
            Some(controller) => controller,
            slot @ None => slot.insert(Controller::connect()?),
        };
        let geometry = controller
            .connection
            .get_geometry(controller.root)?
            .reply()?;
        for command in commands {
            let x = u16::from_le_bytes([command[1], command[2]]);
            let y = u16::from_le_bytes([command[3], command[4]]);
            let detail = command[5];
            match command[0] {
                MOVE => controller.move_pointer(x, y, geometry.width, geometry.height)?,
                BUTTON if detail < 6 => {
                    controller.move_pointer(x, y, geometry.width, geometry.height)?;
                    let button = [1, 3, 2][usize::from(detail / 2)];
                    let down = detail & 1 == 0;
                    if down {
                        controller.buttons.insert(button);
                    } else {
                        controller.buttons.remove(&button);
                    }
                    controller.button(button, down)?;
                }
                WHEEL if detail < 2 => controller.scroll(usize::from(detail), x as i16)?,
                KEY if detail < 2 => controller.key(x, detail == 0)?,
                RELEASE => controller.release()?,
                _ => {}
            }
        }
        controller.connection.flush()?;
        Ok(())
    }
}

struct Controller {
    connection: RustConnection,
    root: Window,
    first_keycode: u8,
    keysyms_per_keycode: usize,
    keysyms: Vec<u32>,
    keys: BTreeSet<u8>,
    buttons: BTreeSet<u8>,
    scroll_remainder: [i32; 2],
}

impl Controller {
    fn connect() -> Result<Self> {
        let (connection, screen) =
            x11rb::connect(None).context("Could not connect to the local X11 desktop.")?;
        connection
            .xtest_get_version(2, 2)?
            .reply()
            .context("The desktop does not support X11 remote input.")?;
        let setup = connection.setup();
        let root = setup.roots[screen].root;
        let first_keycode = setup.min_keycode;
        let mapping = connection
            .get_keyboard_mapping(first_keycode, setup.max_keycode - first_keycode + 1)?
            .reply()?;
        ensure!(mapping.keysyms_per_keycode > 0, "The X11 key map is empty.");
        Ok(Self {
            connection,
            root,
            first_keycode,
            keysyms_per_keycode: usize::from(mapping.keysyms_per_keycode),
            keysyms: mapping.keysyms,
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            scroll_remainder: [0; 2],
        })
    }

    fn send(&self, event: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        self.connection
            .xtest_fake_input(event, detail, 0, self.root, x, y, 0)?
            .check()?;
        Ok(())
    }

    fn move_pointer(&self, x: u16, y: u16, width: u16, height: u16) -> Result<()> {
        let scale = |position: u16, extent: u16| {
            let last = extent.saturating_sub(1).min(i16::MAX as u16);
            (u32::from(position) * u32::from(last) / u32::from(u16::MAX)) as i16
        };
        self.send(MOTION_NOTIFY_EVENT, 0, scale(x, width), scale(y, height))
    }

    fn button(&self, button: u8, down: bool) -> Result<()> {
        let event = if down {
            BUTTON_PRESS_EVENT
        } else {
            BUTTON_RELEASE_EVENT
        };
        self.send(event, button, 0, 0)
    }

    fn scroll(&mut self, axis: usize, delta: i16) -> Result<()> {
        let accumulated = self.scroll_remainder[axis] + i32::from(delta).clamp(-1200, 1200);
        let clicks = accumulated / 120;
        self.scroll_remainder[axis] = accumulated % 120;
        let button = [[5, 4], [6, 7]][axis][usize::from(clicks > 0)];
        for _ in 0..clicks.unsigned_abs() {
            self.button(button, true)?;
            self.button(button, false)?;
        }
        Ok(())
    }

    fn key(&mut self, virtual_key: u16, down: bool) -> Result<()> {
        let Some(keysym) = x11_keysym(virtual_key) else {
            return Ok(());
        };
        let rows = self.keysyms.chunks_exact(self.keysyms_per_keycode);
        let Some(index) = rows
            .clone()
            .position(|row| row[0] == keysym)
            .or_else(|| rows.clone().position(|row| row.contains(&keysym)))
        else {
            return Ok(());
        };
        let keycode = self.first_keycode + index as u8;
        if down {
            self.keys.insert(keycode);
        } else {
            self.keys.remove(&keycode);
        }
        let event = if down {
            KEY_PRESS_EVENT
        } else {
            KEY_RELEASE_EVENT
        };
        self.send(event, keycode, 0, 0)
    }

    fn release(&mut self) -> Result<()> {
        for keycode in std::mem::take(&mut self.keys) {
            self.send(KEY_RELEASE_EVENT, keycode, 0, 0)?;
        }
        for button in std::mem::take(&mut self.buttons) {
            self.button(button, false)?;
        }
        self.scroll_remainder = [0; 2];
        Ok(())
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        let _ = self.release();
        let _ = self.connection.flush();
    }
}

fn x11_keysym(virtual_key: u16) -> Option<u32> {
    Some(match virtual_key {
        0x30..=0x39 => u32::from(virtual_key),
        0x41..=0x5a => u32::from(virtual_key) + u32::from(b'a' - b'A'),
        0x70..=0x83 => key::F1 + u32::from(virtual_key - 0x70),
        0x08 => key::BackSpace,
        0x09 => key::Tab,
        0x0d => key::Return,
        0x10 => key::Shift_L,
        0x11 => key::Control_L,
        0x12 => key::Alt_L,
        0x1b => key::Escape,
        0x20 => u32::from(b' '),
        0x21 => key::Page_Up,
        0x22 => key::Page_Down,
        0x23 => key::End,
        0x24 => key::Home,
        0x25 => key::Left,
        0x26 => key::Up,
        0x27 => key::Right,
        0x28 => key::Down,
        0x2d => key::Insert,
        0x2e => key::Delete,
        0xba => u32::from(b';'),
        0xbb => u32::from(b'='),
        0xbc => u32::from(b','),
        0xbd => u32::from(b'-'),
        0xbe => u32::from(b'.'),
        0xbf => u32::from(b'/'),
        0xc0 => u32::from(b'`'),
        0xdb => u32::from(b'['),
        0xdc => u32::from(b'\\'),
        0xdd => u32::from(b']'),
        0xde => u32::from(b'\''),
        _ => return None,
    })
}
