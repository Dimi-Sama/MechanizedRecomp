//! `cellRtc`: calendar dates. A tick is a microsecond since the start of year 1. The console is in
//! the time zone of the host. Its setting for summer time stays off, and the hour is part of the zone instead.

use super::{Library, sysutil::error};
use crate::mem;
use std::sync::LazyLock;

const DAY: u64 = 86_400_000_000;
const UNIX_DAYS: i64 = 719_162;
const BAD_DATE: u32 = 0x8001_0604;

/// Minutes that the host's clock on the wall is ahead of UTC, as they were at the start.
pub static ZONE: LazyLock<i32> = LazyLock::new(zone);
#[cfg(windows)]
fn zone() -> i32 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut t = TIME_ZONE_INFORMATION::default();
    // SAFETY: the call only writes to `t`.
    let season = unsafe { GetTimeZoneInformation(&mut t) };
    match season {
        1 => -t.Bias - t.StandardBias,
        2 => -t.Bias - t.DaylightBias,
        // The zone has no summer time (0), or nobody knows it.
        0 => -t.Bias,
        _ => 0,
    }
}
#[cfg(unix)]
fn zone() -> i32 {
    // SAFETY: both calls only read and write the variables given here; all zeros is a valid `tm`.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut t: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut t).is_null() { 0 } else { (t.tm_gmtoff / 60) as i32 }
    }
}
/// The same moment in local time, from UTC. The other way with the negative number of minutes.
fn shift(tick: u64, minutes: i32) -> u64 {
    tick.saturating_add_signed(minutes as i64 * 60_000_000)
}

/// Days since 0001-01-01.
fn days(y: i64, m: i64, d: i64) -> i64 {
    let before = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334][(m - 1) as usize];
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let p = y - 1;
    p * 365 + p / 4 - p / 100 + p / 400 + before + (leap && m > 2) as i64 + d - 1
}
fn date(day: i64) -> (i64, i64, i64) {
    let mut y = day * 400 / 146_097 + 1;
    while days(y, 1, 1) > day {
        y -= 1;
    }
    while days(y + 1, 1, 1) <= day {
        y += 1;
    }
    let m = (1..=12).rev().find(|m| days(y, *m, 1) <= day).unwrap();
    (y, m, day - days(y, m, 1) + 1)
}

/// The time here, like `2026-12-27 18:05`.
pub fn now_text() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    text(t.map_or(0, |t| t.as_secs()))
}

/// A time of the host's file system, in seconds since 1970, for people to read.
pub fn text(unix: u64) -> String {
    let unix = unix.saturating_add_signed(*ZONE as i64 * 60);
    let (y, m, d) = date((unix / 86_400) as i64 + UNIX_DAYS);
    format!("{y}-{m:02}-{d:02} {:02}:{:02}", unix / 3600 % 24, unix / 60 % 60)
}

fn put(at: u32, tick: u64) {
    let (y, m, d) = date((tick / DAY) as i64);
    let s = tick % DAY / 1_000_000;
    for (n, v) in [y as u64, m as u64, d as u64, s / 3600, s / 60 % 60, s % 60].into_iter().enumerate() {
        mem::w16(at + n as u32 * 2, v as u16);
    }
    mem::w32(at + 12, (tick % 1_000_000) as u32);
}
fn get(at: u32) -> Option<u64> {
    let [y, m, d, h, min, s] = std::array::from_fn(|n| mem::r16(at + n as u32 * 2) as i64);
    if !(1..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || min > 59 || s > 59 {
        return None;
    }
    let seconds = (h * 3600 + min * 60 + s) as u64;
    Some(days(y, m, d) as u64 * DAY + seconds * 1_000_000 + mem::r32(at + 12) as u64)
}
fn now() -> u64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    UNIX_DAYS as u64 * DAY + t.as_micros() as u64
}

pub const LIBRARY: Library = &[
    ("cellRtcGetCurrentClockLocalTime", |c| {
        put(c.arg(0), shift(now(), *ZONE));
        0
    }),
    ("cellRtcGetTick", |c| match get(c.arg(0)) {
        Some(t) => {
            mem::w64(c.arg(1), t);
            0
        }
        None => error(BAD_DATE),
    }),
    ("cellRtcSetTick", |c| {
        put(c.arg(0), mem::r64(c.arg(1)));
        0
    }),
    ("cellRtcConvertLocalTimeToUtc", |c| {
        mem::w64(c.arg(1), shift(mem::r64(c.arg(0)), -*ZONE));
        0
    }),
    ("cellRtcConvertUtcToLocalTime", |c| {
        mem::w64(c.arg(1), shift(mem::r64(c.arg(0)), *ZONE));
        0
    }),
    ("cellRtcGetDayOfWeek", |c| match c.int(1) {
        // 0001-01-01 was a Monday; Sunday is 0.
        1..=12 => (days(c.int(0) as i64, c.int(1) as i64, c.int(2) as i64) + 1).rem_euclid(7) as u64,
        _ => error(BAD_DATE),
    }),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_days_agree() {
        assert_eq!(days(1970, 1, 1), UNIX_DAYS);
        for d in (0..3_000_000).step_by(17) {
            let (y, m, dd) = date(d);
            assert_eq!(days(y, m, dd), d);
        }
        assert_eq!(date(days(2024, 2, 29) + 1), (2024, 3, 1));
        assert_eq!(date(days(2000, 12, 31)), (2000, 12, 31));
        assert_eq!(shift(shift(DAY, -210), 210), DAY);
        assert_eq!(shift(DAY, 60), DAY + 3_600_000_000);
        assert!((-12 * 60..=14 * 60).contains(&*ZONE));
        // A Thursday.
        assert_eq!((days(1970, 1, 1) + 1) % 7, 4);
    }
}
