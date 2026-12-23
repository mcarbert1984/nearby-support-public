use std::sync::{Arc, Mutex};

use eframe::egui::{self, ViewportCommand};
use ksni::{blocking::TrayMethods, menu::StandardItem};

pub struct Tray {
    handle: ksni::blocking::Handle<StatusItem>,
    state: Arc<Mutex<Visibility>>,
}

struct Visibility {
    available: bool,
    hidden: bool,
    quitting: bool,
}

impl Tray {
    pub fn new(creation: &eframe::CreationContext<'_>) -> Option<Self> {
        let icon = super::application_icon()?;
        let data = icon
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[red, green, blue, alpha]| [alpha, red, green, blue])
            .collect();
        let state = Arc::new(Mutex::new(Visibility {
            available: true,
            hidden: false,
            quitting: false,
        }));
        let item = StatusItem {
            context: creation.egui_ctx.clone(),
            state: state.clone(),
            icon: ksni::Icon {
                width: icon.width as i32,
                height: icon.height as i32,
                data,
            },
        };
        let handle = item.spawn().ok()?;
        Some(Self { handle, state })
    }

    pub fn hide(&self, context: &egui::Context) -> bool {
        let mut state = self.state.lock().expect("tray state poisoned");
        if !state.available || self.handle.is_closed() {
            return false;
        }
        state.hidden = true;
        context.send_viewport_cmd(ViewportCommand::Visible(false));
        true
    }

    pub fn quitting(&self) -> bool {
        self.state.lock().expect("tray state poisoned").quitting
    }

    pub fn opener(tray: Option<&Self>, context: &egui::Context) -> impl Fn() + Send + 'static {
        let state = tray.map(|tray| tray.state.clone());
        let context = context.clone();
        move || {
            let mut state = state
                .as_ref()
                .map(|state| state.lock().expect("tray state poisoned"));
            if let Some(state) = &mut state {
                state.hidden = false;
            }
            show_window(&context);
        }
    }
}

fn show_window(context: &egui::Context) {
    context.send_viewport_cmd(ViewportCommand::Visible(true));
    context.send_viewport_cmd(ViewportCommand::Minimized(false));
    context.send_viewport_cmd(ViewportCommand::Focus);
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.handle.shutdown();
    }
}

struct StatusItem {
    context: egui::Context,
    state: Arc<Mutex<Visibility>>,
    icon: ksni::Icon,
}

impl StatusItem {
    fn show(&self) {
        let mut state = self.state.lock().expect("tray state poisoned");
        self.restore(&mut state);
    }

    fn restore(&self, state: &mut Visibility) {
        state.hidden = false;
        show_window(&self.context);
    }
}

impl ksni::Tray for StatusItem {
    fn id(&self) -> String {
        "nearby-support".into()
    }

    fn title(&self) -> String {
        "Nearby Support".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![self.icon.clone()]
    }

    fn activate(&mut self, _: i32, _: i32) {
        self.show();
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Open Nearby Support".into(),
                activate: Box::new(|item: &mut Self| item.show()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|item: &mut Self| {
                    item.state.lock().expect("tray state poisoned").quitting = true;
                    item.context.request_repaint();
                }),
                ..Default::default()
            }
            .into(),
        ]
    }

    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        let mut state = self.state.lock().expect("tray state poisoned");
        state.available = false;
        if state.hidden {
            self.restore(&mut state);
        }
        true
    }

    fn watcher_online(&self) {
        self.state.lock().expect("tray state poisoned").available = true;
    }
}
