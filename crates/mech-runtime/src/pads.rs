//! Controllers on Windows, through SDL. `gilrs`, which serves the other systems, asks Windows in a way that says nothing at
//! all to some players.

use sdl3_sys::everything as sdl;
use std::time::Duration;

pub type Id = u32;

/// Buttons as the program knows them: L2, R2, L1, R1, triangle, circle, cross, square, select, L3, R3, start, up, right,
/// down, left from the lowest bit on. Sticks from 0 to 255: right X and Y, left X and Y, where Y goes down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub buttons: u16,
    pub sticks: [u8; 4],
    /// The number of its maker in USB.
    pub maker: Option<u16>,
}

pub enum Event {
    Is(State),
    /// Degrees per second about X and Y.
    Turns([f32; 2]),
    Gone,
}

struct Open {
    id: Id,
    pad: *mut sdl::SDL_Gamepad,
    maker: Option<u16>,
    before: Option<State>,
    /// Whether the sensors run.
    senses: bool,
}

/// Tells of every change for as long as `tell` returns true. `turns`: whether anybody wants to know how they turn.
/// All of SDL is used from this thread, but for the motors.
pub fn watch(turns: impl Fn() -> bool, mut tell: impl FnMut(Id, Event) -> bool) {
    // SAFETY: the texts end with a zero, and SDL copies them.
    let ready = unsafe {
        // There is no window of SDL that could have the keyboard.
        sdl::SDL_SetHint(sdl::SDL_HINT_JOYSTICK_ALLOW_BACKGROUND_EVENTS, c"1".as_ptr());
        // Its own thread hears of new controllers.
        sdl::SDL_SetHint(sdl::SDL_HINT_JOYSTICK_THREAD, c"1".as_ptr());
        // The way that needs a window in front, and that `gilrs` takes.
        sdl::SDL_SetHint(sdl::SDL_HINT_JOYSTICK_WGI, c"0".as_ptr());
        sdl::SDL_SetHint(sdl::SDL_HINT_NO_SIGNAL_HANDLERS, c"1".as_ptr());
        sdl::SDL_InitSubSystem(sdl::SDL_INIT_GAMEPAD)
    };
    if !ready {
        // SAFETY: the text is one of SDL's, ends with a zero, and is copied at once.
        let why = unsafe { std::ffi::CStr::from_ptr(sdl::SDL_GetError()) }.to_string_lossy().into_owned();
        return eprintln!("note: no gamepads: {why}");
    }
    let mut open: Vec<Open> = Vec::new();
    loop {
        // SAFETY: SDL runs. Events are not wanted, only what the controllers are like now.
        unsafe {
            sdl::SDL_UpdateGamepads();
            sdl::SDL_FlushEvents(sdl::SDL_EVENT_FIRST.0, sdl::SDL_EVENT_LAST.0);
        }
        for id in found() {
            if !open.iter().any(|o| o.id == id)
                && let Some(o) = Open::new(id)
            {
                open.push(o);
            }
        }
        let wanted = turns();
        let mut listened = true;
        open.retain_mut(|o| {
            let id = o.id;
            let event = |e| listened &= tell(id, e);
            o.look(wanted, event)
        });
        if !listened {
            // The controllers stay open: another part of the program may use them.
            return;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

fn found() -> Vec<Id> {
    let mut count = 0;
    // SAFETY: SDL gives a list of `count` numbers, which is copied and given back.
    unsafe {
        let list = sdl::SDL_GetGamepads(&mut count);
        if list.is_null() {
            return Vec::new();
        }
        let all = std::slice::from_raw_parts(list, count.max(0) as usize).iter().map(|id| id.0).collect();
        sdl::SDL_free(list.cast());
        all
    }
}

impl Open {
    fn new(id: Id) -> Option<Open> {
        // SAFETY: SDL checks the number, and what it opens stays until it is closed.
        let (pad, maker, name) = unsafe {
            let pad = sdl::SDL_OpenGamepad(sdl::SDL_JoystickID(id));
            if pad.is_null() {
                return None;
            }
            let name = sdl::SDL_GetGamepadName(pad);
            let name = (!name.is_null()).then(|| std::ffi::CStr::from_ptr(name).to_string_lossy().into_owned());
            (pad, Some(sdl::SDL_GetGamepadVendor(pad)).filter(|v| *v != 0), name)
        };
        eprintln!("controller {id}: {}", name.unwrap_or_default());
        Some(Open { id, pad, maker, before: None, senses: false })
    }

    /// False once it is gone.
    fn look(&mut self, turns: bool, mut event: impl FnMut(Event)) -> bool {
        // SAFETY: the controller is open until it is closed here.
        if !unsafe { sdl::SDL_GamepadConnected(self.pad) } {
            event(Event::Gone);
            // SAFETY: nothing uses it after this; the motors look for it by its number.
            unsafe { sdl::SDL_CloseGamepad(self.pad) };
            return false;
        }
        let now = self.state();
        if self.before.replace(now) != Some(now) {
            event(Event::Is(now));
        }
        let kind = sdl::SDL_SENSOR_GYRO;
        // SAFETY: the controller is open, and the buffer has the three numbers that are asked for.
        unsafe {
            if self.senses != turns && sdl::SDL_GamepadHasSensor(self.pad, kind) {
                self.senses = turns;
                sdl::SDL_SetGamepadSensorEnabled(self.pad, kind, turns);
            }
            let mut speed = [0f32; 3];
            if self.senses && sdl::SDL_GetGamepadSensorData(self.pad, kind, speed.as_mut_ptr(), 3) {
                event(Event::Turns([speed[0].to_degrees(), speed[1].to_degrees()]));
            }
        }
        true
    }

    fn state(&self) -> State {
        // SAFETY: the controller is open.
        let axis = |a| unsafe { sdl::SDL_GetGamepadAxis(self.pad, a) };
        let is_down = |b| unsafe { sdl::SDL_GetGamepadButton(self.pad, b) };
        let mut buttons = BUTTONS.iter().fold(0, |all, (b, bit)| all | (is_down(*b) as u16) << bit);
        buttons |= deep(axis(sdl::SDL_GAMEPAD_AXIS_LEFT_TRIGGER));
        buttons |= deep(axis(sdl::SDL_GAMEPAD_AXIS_RIGHT_TRIGGER)) << 1;
        let [rx, ry] = stick(axis(sdl::SDL_GAMEPAD_AXIS_RIGHTX), axis(sdl::SDL_GAMEPAD_AXIS_RIGHTY));
        let [lx, ly] = stick(axis(sdl::SDL_GAMEPAD_AXIS_LEFTX), axis(sdl::SDL_GAMEPAD_AXIS_LEFTY));
        State { buttons, sticks: [rx, ry, lx, ly], maker: self.maker }
    }
}

/// By where they are and not by their letters, which Nintendo has the other way round.
const BUTTONS: [(sdl::SDL_GamepadButton, u8); 14] = [
    (sdl::SDL_GAMEPAD_BUTTON_LEFT_SHOULDER, 2),
    (sdl::SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER, 3),
    (sdl::SDL_GAMEPAD_BUTTON_NORTH, 4),
    (sdl::SDL_GAMEPAD_BUTTON_EAST, 5),
    (sdl::SDL_GAMEPAD_BUTTON_SOUTH, 6),
    (sdl::SDL_GAMEPAD_BUTTON_WEST, 7),
    (sdl::SDL_GAMEPAD_BUTTON_BACK, 8),
    (sdl::SDL_GAMEPAD_BUTTON_LEFT_STICK, 9),
    (sdl::SDL_GAMEPAD_BUTTON_RIGHT_STICK, 10),
    (sdl::SDL_GAMEPAD_BUTTON_START, 11),
    (sdl::SDL_GAMEPAD_BUTTON_DPAD_UP, 12),
    (sdl::SDL_GAMEPAD_BUTTON_DPAD_RIGHT, 13),
    (sdl::SDL_GAMEPAD_BUTTON_DPAD_DOWN, 14),
    (sdl::SDL_GAMEPAD_BUTTON_DPAD_LEFT, 15),
];
/// Triggers count from a third of their way.
fn deep(v: i16) -> u16 {
    (v > i16::MAX / 3) as u16
}
/// Sticks do not rest exactly in the middle.
fn stick(x: i16, y: i16) -> [u8; 2] {
    let [x, y] = [x, y].map(|v| v as f32 / 32767.0);
    if x.hypot(y) < 0.1 { [128; 2] } else { [x, y].map(|v| (128.0 + v * 127.5).clamp(0.0, 255.0) as u8) }
}

/// How strongly the light and the heavy motor run, for so many milliseconds.
pub(crate) fn shake(id: Id, [light, heavy]: [u16; 2], time: u32) {
    // SAFETY: SDL looks the number up and checks what it finds; both calls may come from any thread.
    unsafe {
        let pad = sdl::SDL_GetGamepadFromID(sdl::SDL_JoystickID(id));
        if !pad.is_null() {
            sdl::SDL_RumbleGamepad(pad, heavy, light, time);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_controller_that_sdl_makes_up_is_heard() {
        // SAFETY: the description lives through the call, and SDL checks the numbers.
        let made = unsafe {
            assert!(sdl::SDL_InitSubSystem(sdl::SDL_INIT_GAMEPAD));
            let mut d: sdl::SDL_VirtualJoystickDesc = std::mem::zeroed();
            d.version = size_of_val(&d) as u32;
            d.r#type = sdl::SDL_JOYSTICK_TYPE_GAMEPAD.0 as u16;
            d.vendor_id = 0x054c;
            (d.naxes, d.nbuttons) = (6, 15);
            sdl::SDL_AttachVirtualJoystick(&d)
        };
        assert_ne!(made.0, 0);
        // SAFETY: the number is that of the one above, and SDL locks what several threads use.
        let stick = unsafe { sdl::SDL_OpenJoystick(made) };
        assert!(!stick.is_null());
        let mut step = 0;
        let mut heard = Vec::new();
        let mut looks = 0;
        let looked = std::cell::Cell::new(0);
        watch(
            || {
                looked.set(looked.get() + 1);
                // Long enough for any computer; the test then fails below.
                assert!(looked.get() < 2000);
                false
            },
            |id, e| {
                if id != made.0 {
                    return true;
                }
                looks += 1;
                // SAFETY: as above.
                unsafe {
                    match e {
                        Event::Is(s) => heard.push(s),
                        Event::Turns(_) => panic!("nobody asked for this"),
                        Event::Gone => return false,
                    }
                    step += 1;
                    match step {
                        1 => {
                            sdl::SDL_SetJoystickVirtualButton(stick, sdl::SDL_GAMEPAD_BUTTON_SOUTH.0, true);
                            sdl::SDL_SetJoystickVirtualAxis(stick, sdl::SDL_GAMEPAD_AXIS_LEFTY.0, i16::MIN);
                            sdl::SDL_SetJoystickVirtualAxis(stick, sdl::SDL_GAMEPAD_AXIS_RIGHT_TRIGGER.0, i16::MAX);
                        }
                        _ => drop(sdl::SDL_DetachVirtualJoystick(made)),
                    }
                }
                true
            },
        );
        assert!(looks >= 2);
        let last = heard.last().unwrap();
        assert_eq!((last.buttons, last.sticks, last.maker), (1 << 6 | 1 << 1, [128, 128, 128, 0], Some(0x054c)));
    }

    #[test]
    fn a_stick_at_rest_is_in_the_middle() {
        assert_eq!(stick(2000, -2000), [128; 2]);
        assert_eq!(stick(i16::MAX, i16::MIN), [255, 0]);
        assert_eq!((deep(9000), deep(12000)), (0, 1));
    }
}
