//! The host window. Its event loop has the process's first thread, which some systems demand.

use crate::hle::osk;
use crate::{exit_process, input, stop};
use std::sync::OnceLock;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::{Fullscreen, Window, WindowId};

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

static TITLE: OnceLock<EventLoopProxy<Option<String>>> = OnceLock::new();
/// Shows a text in the title bar, or the usual title again.
pub fn set_title(text: Option<String>) {
    if let Some(p) = TITLE.get() {
        let _ = p.send_event(text);
    }
}

struct App {
    title: String,
    window: Option<Window>,
}

impl ApplicationHandler<Option<String>> for App {
    fn user_event(&mut self, _: &ActiveEventLoop, text: Option<String>) {
        if let Some(w) = &self.window {
            w.set_title(text.as_ref().unwrap_or(&self.title));
        }
    }

    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title(&self.title)
            .with_inner_size(winit::dpi::LogicalSize::new(1280, 720))
            .with_fullscreen(std::env::var_os("MECH_FULLSCREEN").map(|_| Fullscreen::Borderless(None)));
        let w = events.create_window(attributes).unwrap_or_else(|e| stop(&format!("no window: {e}")));
        let (Ok(display), Ok(window)) = (w.display_handle(), w.window_handle()) else {
            stop("a window without handles")
        };
        let _ = HANDLES.set(Handles(mech_video::Window { display: display.as_raw(), window: window.as_raw() }));
        self.window = Some(w);
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => exit_process(0),
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return };
                let down = event.state == ElementState::Pressed;
                if code == KeyCode::F11 {
                    if down && let Some(w) = &self.window {
                        w.set_fullscreen(w.fullscreen().is_none().then_some(Fullscreen::Borderless(None)));
                    }
                } else if osk::open() {
                    match code {
                        _ if !down => {}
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
    let events = EventLoop::with_user_event().build().unwrap_or_else(|e| stop(&format!("no window system: {e}")));
    let _ = TITLE.set(events.create_proxy());
    events.set_control_flow(ControlFlow::Wait);
    let mut app = App { title, window: None };
    if let Err(e) = events.run_app(&mut app) {
        stop(&format!("the window: {e}"));
    }
    exit_process(0)
}
