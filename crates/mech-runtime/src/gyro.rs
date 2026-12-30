//! Motion sensors of controllers on a desktop. On Linux each controller that has some is read by a thread of its own; on
//! Windows [`crate::pads`] hears them.
//!
//! All of them say it the same way: X goes to the right, Y up and Z to the player, and turning is counted against the
//! clock as seen from the end of an axis. So tilting to the left and tilting the front up are positive.

use crate::aim::{self, Rest};
#[cfg(unix)]
use std::time::Duration;
use std::time::Instant;

/// Looks for controllers for as long as the program runs.
#[cfg(unix)]
pub fn follow() {
    let mut open = Vec::new();
    loop {
        if aim::gyro() > 0 {
            system::look(&mut open);
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// What one controller says, in degrees per second about X and Y.
pub struct Turning {
    rest: Rest,
    last: Instant,
}
impl Turning {
    pub fn new() -> Turning {
        Turning { rest: Rest::NEW, last: Instant::now() }
    }
    pub fn says(&mut self, [x, y]: [f32; 2]) {
        let time = self.last.elapsed().as_secs_f32();
        self.last = Instant::now();
        // After a pause nobody knows how long it turned like this.
        if time < 0.05 {
            aim::tilted(self.rest.clean([-y, -x], time), time);
        }
    }
}

/// Linux shows the sensors as an input device of their own.
#[cfg(unix)]
mod system {
    use super::Turning;
    use std::fs::File;
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    const EV_SYN: u16 = 0;
    const EV_ABS: u16 = 3;
    const ABS_RX: u16 = 3;
    /// `EVIOCGABS(ABS_RX)`: what is known of an axis. The next ones follow it.
    const GET_AXIS: u32 = 0x8018_4543;
    /// `INPUT_PROP_ACCELEROMETER`
    const SENSOR: u32 = 6;

    /// Each device with something that lives as long as its thread.
    pub type Open = Vec<(PathBuf, Arc<()>)>;

    pub fn look(open: &mut Open) {
        open.retain(|o| Arc::strong_count(&o.1) > 1);
        for device in sensors(Path::new("/sys/class/input")) {
            if open.iter().any(|o| o.0 == device) {
                continue;
            }
            let file = match File::open(&device) {
                Ok(f) => f,
                Err(e) => {
                    crate::once!("the motion sensors of a controller cannot be read: {}: {e}", device.display());
                    continue;
                }
            };
            let Some(steps) = steps(&file) else { continue };
            let alive = Arc::new(());
            open.push((device.clone(), alive.clone()));
            let read = move || {
                // Ends when the controller is gone.
                let _ = read(file, steps);
                drop(alive);
            };
            if std::thread::Builder::new().name("gyro".into()).spawn(read).is_ok() {
                eprintln!("motion sensors: {}", device.display());
            }
        }
    }

    fn sensors(devices: &Path) -> Vec<PathBuf> {
        let all = std::fs::read_dir(devices).into_iter().flatten().flatten();
        let good = all.filter_map(|e| {
            let file = e.file_name();
            let known = std::fs::read_to_string(e.path().join("device/properties")).ok()?;
            let bits = u64::from_str_radix(known.split_whitespace().last()?, 16).ok()?;
            let sensor = file.to_str()?.starts_with("event") && bits >> SENSOR & 1 != 0;
            sensor.then(|| Path::new("/dev/input").join(file))
        });
        good.collect()
    }

    /// Steps for each degree per second, about X and Y. `None` for a device that only knows how it is pulled.
    fn steps(file: &File) -> Option<[f32; 2]> {
        let mut steps = [0.0; 2];
        for (n, s) in steps.iter_mut().enumerate() {
            // `struct input_absinfo`: value, least, most, noise, middle and resolution.
            let mut about = [0i32; 6];
            // SAFETY: the request writes 24 bytes, which `about` has.
            if unsafe { libc::ioctl(file.as_raw_fd(), (GET_AXIS + n as u32) as _, &mut about) } < 0 || about[5] <= 0 {
                return None;
            }
            *s = about[5] as f32;
        }
        Some(steps)
    }

    fn read(mut file: File, steps: [f32; 2]) -> std::io::Result<()> {
        let mut t = Turning::new();
        let mut now = [0.0; 2];
        // `struct input_event`: a time, kind, code and value. A read never ends within one.
        let mut events = [0; 24 * 32];
        loop {
            let n = file.read(&mut events)?;
            for e in events[..n].chunks_exact(24) {
                let half = |at: usize| u16::from_ne_bytes([e[at], e[at + 1]]);
                let value = i32::from_ne_bytes([e[20], e[21], e[22], e[23]]);
                match (half(16), half(18).wrapping_sub(ABS_RX) as usize) {
                    (EV_ABS, n @ 0..2) => now[n] = value as f32 / steps[n],
                    (EV_SYN, _) => t.says(now),
                    _ => {}
                }
            }
        }
    }
}
