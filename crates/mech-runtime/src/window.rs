//! The host window. Its event loop has the process's first thread, which some systems demand.

use crate::hle::osk;
use crate::keys::Key;
use crate::{aim, awake, exit_process, icon, input, stop};
use std::sync::OnceLock;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::{CursorGrabMode, Fullscreen, Icon, Window, WindowId};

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
    focused: bool,
    /// The pointer is held in the window and hidden, and moving the mouse turns.
    held: bool,
    /// The player wants the pointer back in spite of a mission.
    free: bool,
    wheel: f64,
}
impl App {
    /// Takes the pointer in missions and gives it back everywhere else.
    fn hold(&mut self) {
        let Some(w) = &self.window else { return };
        let want = self.focused && !self.free && aim::mouse() > 0 && input::MISSION.load(Relaxed) && !input::covered();
        if want == self.held {
            return;
        }
        if want {
            // Not every system can hold it in its place, and some only within the window.
            let held =
                w.set_cursor_grab(CursorGrabMode::Locked).or_else(|_| w.set_cursor_grab(CursorGrabMode::Confined));
            if let Err(e) = held {
                crate::once!("the mouse cannot be held in the window: {e}");
            }
        } else {
            let _ = w.set_cursor_grab(CursorGrabMode::None);
            aim::forget();
        }
        w.set_cursor_visible(!want);
        self.held = want;
    }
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
            WindowEvent::Focused(on) => {
                self.focused = on;
                self.free = false;
                if !on {
                    input::let_go();
                }
                self.hold();
            }
            WindowEvent::MouseInput { state, button, .. } if aim::mouse() > 0 => {
                let down = state == ElementState::Pressed;
                // The click that takes the pointer back is not a shot.
                if down && self.free {
                    self.free = false;
                } else {
                    input::key(Key::Mouse(button), down);
                }
            }
            WindowEvent::MouseWheel { delta, .. } if aim::mouse() > 0 => {
                self.wheel += match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64,
                    MouseScrollDelta::PixelDelta(p) => p.y / 40.0,
                };
                while self.wheel.abs() >= 1.0 {
                    input::wheel(self.wheel > 0.0);
                    self.wheel -= self.wheel.signum();
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return };
                let down = event.state == ElementState::Pressed;
                if code == KeyCode::F10 {
                    if down && !event.repeat {
                        crate::fps::cycle();
                    }
                } else if code == KeyCode::F8 {
                    if down && !event.repeat {
                        self.free = self.held;
                        self.hold();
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
                    #[cfg(not(windows))]
                    if event.text.as_ref().is_some_and(|t| crate::keys::wrote(code, t)) {
                        crate::icons::renamed();
                    }
                    input::key(Key::Board(code), down);
                }
            }
            _ => {}
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta: (x, y) } = event
            && self.held
        {
            aim::moved([x, y]);
        }
    }

    /// Missions begin and end without an event here.
    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        self.hold();
        events.set_control_flow(ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(100)));
    }
}

/// Never returns: closing the window ends the program.
pub fn run(title: String) -> ! {
    let events = EventLoop::new().unwrap_or_else(|e| stop(&format!("no window system: {e}")));
    let mut app = App { title, window: None, focused: false, held: false, free: false, wheel: 0.0 };
    if let Err(e) = events.run_app(&mut app) {
        stop(&format!("the window: {e}"));
    }
    exit_process(0)
}
