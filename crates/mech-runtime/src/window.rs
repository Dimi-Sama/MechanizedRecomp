//! The host window. Its event loop has the process's first thread, which some systems demand.

use crate::hle::osk;
use crate::{awake, exit_process, icon, input, stop};
use std::sync::OnceLock;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::{Fullscreen, Icon, Window, WindowId};

struct Handles(mech_video::Window);
// SAFETY: the window lives until the process ends, and Vulkan may use its handles on any thread.
unsafe impl Send for Handles {}
// SAFETY: as above; the handles are plain values.
unsafe impl Sync for Handles {}

static HANDLES: OnceLock<Handles> = OnceLock::new();

/// Waits for the window. `None` in runs without one.
pub fn handles() -> Option<mech_video::Window> {
    if headless() {
        return None;
    }
    let h = &HANDLES.wait().0;
    Some(mech_video::Window { display: h.display, window: h.window })
}

/// `MECH_HEADLESS` runs without a window.
pub fn headless() -> bool {
    std::env::var_os("MECH_HEADLESS").is_some()
}

struct App {
    title: String,
    window: Option<Window>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let full = crate::options().fullscreen || std::env::var_os("MECH_FULLSCREEN").is_some();
        // As high as the console's picture, but not wider than most screens.
        let [w, h] = mech_video::quality().picture.map(f64::from);
        let high = f64::min(720.0, 1800.0 * h / w);
        let attributes = Window::default_attributes()
            .with_title(&self.title)
            .with_window_icon(Icon::from_rgba(icon::picture(64), 64, 64).ok())
            .with_inner_size(winit::dpi::LogicalSize::new(high * w / h, high))
            .with_fullscreen(full.then_some(Fullscreen::Borderless(None)));
        let w = events.create_window(attributes).unwrap_or_else(|e| stop(&format!("no window: {e}")));
        let (Ok(display), Ok(window)) = (w.display_handle(), w.window_handle()) else {
            stop("a window without handles")
        };
        mech_video::window_size(w.inner_size().into());
        let _ = HANDLES.set(Handles(mech_video::Window { display: display.as_raw(), window: window.as_raw() }));
        self.window = Some(w);
        awake::stay();
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => exit_process(0),
            WindowEvent::Resized(size) => mech_video::window_size(size.into()),
            // Keys that are let go in another window are never heard of here.
            WindowEvent::Focused(false) => input::let_go(),
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return };
                let down = event.state == ElementState::Pressed;
                if code == KeyCode::F10 {
                    if down && !event.repeat {
                        crate::fps::cycle();
                    }
                } else if code == KeyCode::F9 {
                    if down && !event.repeat {
                        crate::menu::toggle();
                    }
                } else if code == KeyCode::F11 {
                    if down && let Some(w) = &self.window {
                        w.set_fullscreen(w.fullscreen().is_none().then_some(Fullscreen::Borderless(None)));
                    }
                } else if down && osk::open() {
                    match code {
                        KeyCode::ArrowUp => osk::pressed(1 << 12),
                        KeyCode::ArrowRight => osk::pressed(1 << 13),
                        KeyCode::ArrowDown => osk::pressed(1 << 14),
                        KeyCode::ArrowLeft => osk::pressed(1 << 15),
                        KeyCode::Enter | KeyCode::NumpadEnter => osk::finish(0),
                        KeyCode::Escape => osk::finish(1),
                        KeyCode::Backspace => osk::delete(),
                        _ => osk::typed(event.text.as_deref().unwrap_or_default()),
                    }
                } else if !event.repeat {
                    input::key(code, down);
                }
            }
            _ => {}
        }
    }
}

/// Never returns: closing the window ends the program.
pub fn run(title: String) -> ! {
    let events = EventLoop::new().unwrap_or_else(|e| stop(&format!("no window system: {e}")));
    events.set_control_flow(ControlFlow::Wait);
    let mut app = App { title, window: None };
    if let Err(e) = events.run_app(&mut app) {
        stop(&format!("the window: {e}"));
    }
    exit_process(0)
}
