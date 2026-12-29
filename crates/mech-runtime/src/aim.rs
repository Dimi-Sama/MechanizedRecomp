//! Turning by mouse or by tilting the controller, given to the program as its right stick.
//!
//! The program only knows a stick, which says how fast to turn. A mouse says how far. So what the hand moved is owed to
//! the program, as the time that a stick would have to be pushed all the way, and paid with the next pictures.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Instant;

#[cfg(feature = "desktop")]
/// Seconds of a full stick for one count of the mouse, at a sensitivity of 100.
const MOUSE: f32 = 0.0005;
/// Degrees per second that the game turns with a full stick, so that at 100 it turns as far as the controller. Measured in the
/// first mission: once around takes 5.4 seconds.
const GYRO: f32 = 67.0;
/// No more than this is owed, in seconds of a full stick: the program must not go on turning long after the hand stopped.
const MOST: f32 = 0.12;
/// What is owed is paid over about this time, because hands and pictures do not come at the same pace.
const SMOOTH: f32 = 0.025;
/// How far a stick is pushed before the program notices, as a part of its way. Measured: 175 of 255 does nothing yet, 185
/// does, and 170 to the side and down together do nothing either, so each way has its own.
const DEAD: f32 = 0.375;

/// In percent, 0 for off.
static MOUSE_SPEED: AtomicU32 = AtomicU32::new(0);
static GYRO_SPEED: AtomicU32 = AtomicU32::new(0);
pub fn mouse() -> u32 {
    MOUSE_SPEED.load(Relaxed)
}
pub fn gyro() -> u32 {
    GYRO_SPEED.load(Relaxed)
}
pub fn set(mouse: u32, gyro: u32) {
    MOUSE_SPEED.store(mouse, Relaxed);
    GYRO_SPEED.store(gyro, Relaxed);
}

struct Aim {
    /// To the right and down.
    owed: [f32; 2],
    asked: Option<Instant>,
    /// The last answer, for a program that asks more than once per picture.
    stick: [u8; 2],
}
static AIM: Mutex<Aim> = Mutex::new(Aim::NEW);

impl Aim {
    const NEW: Aim = Aim { owed: [0.0; 2], asked: None, stick: [128; 2] };

    fn add(&mut self, turn: [f32; 2]) {
        for (o, t) in self.owed.iter_mut().zip(turn) {
            *o = (*o + t).clamp(-MOST, MOST);
        }
    }
    /// The stick for the next `time` seconds.
    fn pay(&mut self, time: f32) -> [u8; 2] {
        let mut stick = [128; 2];
        for (o, s) in self.owed.iter_mut().zip(&mut stick) {
            let push = (*o / time.max(SMOOTH)).clamp(-1.0, 1.0);
            // Steps of a stick, of which 127 are all the way. Less than half of one is left for the next picture.
            if push.abs() * (1.0 - DEAD) < 0.5 / 127.0 {
                continue;
            }
            let steps = ((DEAD + push.abs() * (1.0 - DEAD)) * 127.0).round();
            *s = (128.0 + steps * push.signum()) as u8;
            // What this really amounts to is paid, not what was wanted, but nothing is turned back for a step too much.
            let paid = (steps / 127.0 - DEAD) / (1.0 - DEAD) * time;
            *o -= paid.clamp(0.0, o.abs()) * push.signum();
        }
        stick
    }
}

/// The mouse moved by so many counts, to the right and down.
#[cfg(feature = "desktop")]
pub fn moved(by: [f64; 2]) {
    let k = MOUSE * mouse() as f32 / 100.0;
    AIM.lock().unwrap().add(by.map(|n| n as f32 * k));
}
/// The controller turned for `time` seconds, by so many degrees per second to the right and down.
#[cfg(any(mech_ps5, feature = "desktop"))]
pub fn tilted(speed: [f32; 2], time: f32) {
    let k = time / GYRO * gyro() as f32 / 100.0;
    AIM.lock().unwrap().add(speed.map(|n| n * k));
}
/// Forgets what is owed, when the program is not to see it.
pub fn forget() {
    *AIM.lock().unwrap() = Aim::NEW;
}
/// Right x and right y for the program, which asks once per picture, or more often.
pub fn stick() -> [u8; 2] {
    let mut a = AIM.lock().unwrap();
    let time = a.asked.map_or(1.0, |t| t.elapsed().as_secs_f32());
    if time > 0.003 {
        a.asked = Some(Instant::now());
        a.stick = a.pay(time.min(0.05));
    }
    a.stick
}

/// Takes away what a resting sensor says, which is never quite nothing.
#[cfg(any(mech_ps5, feature = "desktop"))]
pub struct Rest {
    bias: [f32; 2],
    /// Since when it rests, in seconds, and what it said then on average.
    time: f32,
    mean: [f32; 2],
}
#[cfg(any(mech_ps5, feature = "desktop"))]
impl Rest {
    pub const NEW: Rest = Rest { bias: [0.0; 2], time: 0.0, mean: [0.0; 2] };

    pub fn clean(&mut self, speed: [f32; 2], time: f32) -> [f32; 2] {
        // A hand that holds still moves more than this, in degrees per second.
        const STILL: f32 = 0.6;
        const LONG: f32 = 1.0;
        /// No sensor is wrong by more.
        const WRONG: f32 = 5.0;
        let near = (0..2).all(|n| (speed[n] - self.mean[n]).abs() < STILL && speed[n].abs() < WRONG);
        if near {
            self.time += time;
            let k = (time / self.time.min(LONG)).clamp(0.0, 1.0);
            (0..2).for_each(|n| self.mean[n] += (speed[n] - self.mean[n]) * k);
            if self.time > LONG {
                self.bias = self.mean;
            }
        } else {
            (self.time, self.mean) = (0.0, speed);
        }
        [0, 1].map(|n| speed[n] - self.bias[n])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a program with this dead zone turns by, in seconds of a full stick.
    fn turned(stick: [u8; 2], time: f32) -> [f32; 2] {
        stick.map(|b| {
            let s = (b as f32 - 128.0) / 127.0;
            ((s.abs() - DEAD) / (1.0 - DEAD)).max(0.0) * s.signum() * time
        })
    }

    #[test]
    fn everything_owed_is_paid_and_no_more() {
        for time in [1.0 / 30.0, 1.0 / 60.0, 1.0 / 120.0] {
            for turn in [[0.05, 0.0], [-0.08, 0.02], [0.01, -0.1]] {
                let (mut a, mut sum) = (Aim::NEW, [0.0; 2]);
                a.add(turn);
                for _ in 0..200 {
                    let t = turned(a.pay(time), time);
                    (0..2).for_each(|n| sum[n] += t[n]);
                }
                for n in 0..2 {
                    assert!((sum[n] - turn[n]).abs() < 0.004, "{turn:?} became {sum:?}");
                }
                assert_eq!(a.pay(time), [128; 2], "it stops");
            }
        }
    }

    #[test]
    fn small_moves_add_up_and_large_ones_stop_soon() {
        let (time, mut a, mut sum) = (1.0 / 60.0, Aim::NEW, 0.0);
        for _ in 0..600 {
            a.add([0.0002, 0.0]);
            sum += turned(a.pay(time), time)[0];
        }
        assert!((sum - 0.12).abs() < 0.01, "{sum}");
        a.add([50.0, 0.0]);
        assert_eq!(a.pay(time)[0], 255);
        let more = (0..100).take_while(|_| a.pay(time) != [128; 2]).count();
        assert!(more < 30, "{more} pictures");
    }

    #[test]
    #[cfg(feature = "desktop")]
    fn a_sensor_at_rest_turns_nothing() {
        let (mut r, mut last) = (Rest::NEW, [9.0; 2]);
        for n in 0..1000 {
            last = r.clean([1.5 + (n % 3) as f32 * 0.1, -0.8], 0.004);
        }
        assert!(last.iter().all(|v| v.abs() < 0.3), "{last:?}");
        // A turn is not taken for rest, however even it is.
        for _ in 0..1000 {
            last = r.clean([41.5, -0.8], 0.004);
        }
        assert!((last[0] - 40.0).abs() < 0.3, "{last:?}");
    }
}
