//! `cellRtc`: calendar dates. A tick is a microsecond since the start of year 1. The console's clock is set to UTC,
//! as `cellSysutil` tells the program.

use super::{Call, Library, sysutil::error};
use crate::mem;

const DAY: u64 = 86_400_000_000;
const UNIX_DAYS: i64 = 719_162;
const BAD_DATE: u32 = 0x8001_0604;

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
fn same(c: &mut Call) -> u64 {
    mem::w64(c.arg(1), mem::r64(c.arg(0)));
    0
}

pub const LIBRARY: Library = &[
    ("cellRtcGetCurrentClockLocalTime", |c| {
        put(c.arg(0), now());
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
    ("cellRtcConvertLocalTimeToUtc", same),
    ("cellRtcConvertUtcToLocalTime", same),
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
        // A Thursday.
        assert_eq!((days(1970, 1, 1) + 1) % 7, 4);
    }
}
