//! `sys_io`: controllers, keyboard, mouse.

use super::Library;
use super::sysutil::error;
use crate::{mem, rumble};
use std::sync::Mutex;

/// Buttons as in `CellPadData`: the select group in the high byte, the action group in the low one.
#[derive(Clone, Copy)]
pub struct Pad {
    pub buttons: u16,
    /// Right x, right y, left x, left y; 128 is the middle.
    pub sticks: [u8; 4],
}
pub static PAD: Mutex<Pad> = Mutex::new(Pad { buttons: 0, sticks: [128; 4] });
static PRESSURE: Mutex<bool> = Mutex::new(false);
const NO_DEVICE: u32 = 0x8012_1107;

pub const LIBRARY: Library = &[
    ("cellPadInit", |_| 0),
    ("cellPadEnd", |_| 0),
    ("cellPadClearBuf", |_| 0),
    ("cellPadSetPortSetting", |c| {
        *PRESSURE.lock().unwrap() = c.arg(1) & 2 != 0;
        0
    }),
    ("cellPadSetActDirect", |c| {
        if c.arg(0) != 0 {
            return error(NO_DEVICE);
        }
        let m = mem::bytes(c.arg(1), 2);
        rumble::set([m[0], m[1]]);
        0
    }),
    ("cellPadGetInfo2", |c| {
        // Lists of seven ports: status, setting, capability, type. One controller, on the first port.
        let i = c.arg(0);
        mem::bytes(i, 124).fill(0);
        mem::w32(i, 7);
        mem::w32(i + 4, 1);
        mem::w32(i + 12, 1); // connected
        mem::w32(i + 40, *PRESSURE.lock().unwrap() as u32 * 2);
        mem::w32(i + 68, 0x1f); // standard buttons, pressure, tilt, high-precision sticks, rumble
        0
    }),
    ("cellPadGetData", |c| {
        let d = c.arg(1);
        if c.arg(0) != 0 {
            mem::w32(d, 0);
            return error(NO_DEVICE);
        }
        let p = crate::input::seen();
        let pressure = *PRESSURE.lock().unwrap();
        let length = if pressure { 20 } else { 8 };
        mem::bytes(d, 132).fill(0);
        mem::w32(d, length);
        let put = |n: u32, v: u16| mem::w16(d + 4 + n * 2, v);
        put(1, 0x70 | length as u16 / 2);
        put(2, p.buttons >> 8);
        put(3, p.buttons & 0xff);
        for (n, s) in p.sticks.iter().enumerate() {
            put(4 + n as u32, *s as u16);
        }
        if pressure {
            // Right, left, up, down, triangle, circle, cross, square, L1, R1, L2, R2 as bits of `buttons`.
            const ORDER: [u16; 12] = [13, 15, 12, 14, 4, 5, 6, 7, 2, 3, 0, 1];
            for (n, bit) in ORDER.iter().enumerate() {
                put(8 + n as u32, if p.buttons >> bit & 1 != 0 { 255 } else { 0 });
            }
        }
        0
    }),
    ("cellKbInit", |_| 0),
    ("cellKbEnd", |_| 0),
    ("cellKbClearBuf", |_| 0),
    ("cellKbSetCodeType", |_| 0),
    ("cellKbSetReadMode", |_| 0),
    ("cellKbGetInfo", |c| {
        mem::bytes(c.arg(0), 12 + 127).fill(0);
        mem::w32(c.arg(0), 127);
        0
    }),
    ("cellKbRead", |_| error(NO_DEVICE)),
    ("cellMouseInit", |_| 0),
    ("cellMouseEnd", |_| 0),
    ("cellMouseClearBuf", |_| 0),
    ("cellMouseGetInfo", |c| {
        mem::bytes(c.arg(0), 12 + 127 * 5).fill(0);
        mem::w32(c.arg(0), 127);
        0
    }),
    ("cellMouseGetDataList", |c| {
        mem::w32(c.arg(1), 0);
        error(NO_DEVICE)
    }),
];
