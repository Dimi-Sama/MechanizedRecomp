//! Motion sensors of controllers on a desktop. Each controller that has some is read by a thread of its own.
//!
//! All of them say it the same way: X goes to the right, Y up and Z to the player, and turning is counted against the
//! clock as seen from the end of an axis. So tilting to the left and tilting the front up are positive.

use crate::aim::{self, Rest};
use std::time::{Duration, Instant};

/// Looks for controllers for as long as the program runs.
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
struct Turning {
    rest: Rest,
    last: Instant,
}
impl Turning {
    fn new() -> Turning {
        Turning { rest: Rest::NEW, last: Instant::now() }
    }
    fn says(&mut self, [x, y]: [f32; 2]) {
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

/// Windows has no sensors for controllers, so those of Sony are asked themselves. Others need Steam, which can turn
/// their sensors into a mouse.
#[cfg(windows)]
mod system {
    use super::Turning;
    use std::collections::BTreeSet;
    use std::fs::File;
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::sync::{Arc, Mutex};
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation as setup;
    use windows_sys::Win32::Devices::HumanInterfaceDevice as hid;

    pub type Open = Vec<(String, Arc<()>)>;
    const SONY: u16 = 0x054c;
    /// Two kinds of DualShock 4 and its receiver, DualSense and DualSense Edge, and the report that makes them tell all of it
    /// when they are not on a cable.
    const KNOWN: [(u16, u8, usize); 5] =
        [(0x05c4, 2, 37), (0x09cc, 2, 37), (0x0ba0, 2, 37), (0x0ce6, 5, 41), (0x0df2, 5, 41)];

    pub fn look(open: &mut Open) {
        static STRANGE: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
        open.retain(|o| Arc::strong_count(&o.1) > 1);
        for path in devices() {
            // The number of the maker is part of the name, so that nothing else is opened.
            if !path.to_ascii_lowercase().contains("054c")
                || open.iter().any(|o| o.0 == path)
                || STRANGE.lock().unwrap().contains(&path)
            {
                continue;
            }
            // Others read it too: 1 and 2 let them read and write.
            let file = File::options().read(true).write(true).share_mode(3).open(&path);
            let Some(((length, sense), file)) = file.ok().and_then(|f| Some((prepare(&f)?, f))) else {
                STRANGE.lock().unwrap().insert(path);
                continue;
            };
            let alive = Arc::new(());
            open.push((path, alive.clone()));
            let read = move || {
                let _ = read(file, length, sense);
                drop(alive);
            };
            if std::thread::Builder::new().name("gyro".into()).spawn(read).is_ok() {
                eprintln!("motion sensors: a controller of Sony, {length} bytes at a time");
            }
        }
    }

    /// The names of all devices for people's hands.
    fn devices() -> Vec<String> {
        let mut names = Vec::new();
        // SAFETY: a set of devices is made and freed here, and each call gets structures of the size that they say.
        unsafe {
            let mut kind = std::mem::zeroed();
            hid::HidD_GetHidGuid(&mut kind);
            let flags = setup::DIGCF_PRESENT | setup::DIGCF_DEVICEINTERFACE;
            let set = setup::SetupDiGetClassDevsW(&kind, std::ptr::null(), std::ptr::null_mut(), flags);
            if set == -1 {
                return names;
            }
            for n in 0.. {
                let mut one: setup::SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
                one.cbSize = size_of_val(&one) as u32;
                if setup::SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &kind, n, &mut one) == 0 {
                    break;
                }
                // The structure has its size, 8 with one letter, and then the name. Names have less than 1000 letters.
                let mut detail = [0u32; 512];
                detail[0] = size_of::<setup::SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                let to = detail.as_mut_ptr().cast();
                let bytes = size_of_val(&detail) as u32;
                let null = std::ptr::null_mut();
                if setup::SetupDiGetDeviceInterfaceDetailW(set, &one, to, bytes, null, std::ptr::null_mut()) != 0 {
                    let letters = detail[1..].iter().flat_map(|w| [*w as u16, (*w >> 16) as u16]);
                    let name: Vec<u16> = letters.take_while(|c| *c != 0).collect();
                    names.push(String::from_utf16_lossy(&name));
                }
            }
            setup::SetupDiDestroyDeviceInfoList(set);
        }
        names
    }

    /// How long its reports are, and whether it is a DualSense, if it is a controller that is known.
    fn prepare(file: &File) -> Option<(usize, bool)> {
        let handle = file.as_raw_handle();
        // SAFETY: the handle is open, and every structure and buffer lives through the calls and is as long as they are told.
        unsafe {
            let mut who: hid::HIDD_ATTRIBUTES = std::mem::zeroed();
            who.Size = size_of_val(&who) as u32;
            if !hid::HidD_GetAttributes(handle, &mut who) || who.VendorID != SONY {
                return None;
            }
            let (_, report, length) = *KNOWN.iter().find(|k| k.0 == who.ProductID)?;
            let mut about = 0;
            if !hid::HidD_GetPreparsedData(handle, &mut about) {
                return None;
            }
            let mut caps: hid::HIDP_CAPS = std::mem::zeroed();
            let good = hid::HidP_GetCaps(about, &mut caps) == hid::HIDP_STATUS_SUCCESS;
            hid::HidD_FreePreparsedData(about);
            // A gamepad, and not the touch pad or the sound of the same device.
            if !good || (caps.UsagePage, caps.Usage) != (1, 5) {
                return None;
            }
            let mut answer = [0u8; 64];
            answer[0] = report;
            hid::HidD_GetFeature(handle, answer.as_mut_ptr().cast(), length as u32);
            Some((caps.InputReportByteLength as usize, report == 5))
        }
    }

    fn read(mut file: File, length: usize, sense: bool) -> std::io::Result<()> {
        let mut t = Turning::new();
        let mut report = vec![0; length];
        loop {
            let n = file.read(&mut report)?;
            if n == 0 {
                return Ok(());
            }
            if let Some(now) = turning(&report[..n], sense) {
                t.says(now);
            }
        }
    }

    /// Degrees per second about X and Y, from a report on a cable or without one.
    fn turning(report: &[u8], sense: bool) -> Option<[f32; 2]> {
        let at = match (report.first()?, report.len()) {
            (0x01, 64) if sense => 16,
            (0x01, 64) => 13,
            (0x31, 78..) if sense => 17,
            (0x11, 78..) if !sense => 15,
            // Without a cable they begin with a short report that has no sensors.
            _ => return None,
        };
        let raw = |n: usize| i16::from_le_bytes([report[at + n], report[at + n + 1]]) as f32;
        // The whole range is 2000 degrees per second to either side.
        Some([raw(0), raw(2)].map(|n| n * 2000.0 / 32768.0))
    }

    #[test]
    fn finds_the_sensors_in_reports() {
        for (kind, length, sense, at) in
            [(1, 64, true, 16), (1, 64, false, 13), (0x31, 78, true, 17), (0x11, 547, false, 15)]
        {
            let mut r = vec![0x55; length];
            r[0] = kind;
            r[at..at + 4].copy_from_slice(&[0, 0x40, 0, 0xe0]);
            assert_eq!(turning(&r, sense), Some([1000.0, -500.0]));
        }
        assert_eq!(turning(&[1; 10], true), None);
        assert_eq!(turning(&[], false), None);
    }
}
