//! What the buttons of a controller mean in the launcher.

use crate::window::Action;
use gilrs::{Axis, Button, EventType, Gilrs};
use std::time::{Duration, Instant};

/// How long a direction is held before it repeats, and how fast it does then.
const FIRST: Duration = Duration::from_millis(420);
const NEXT: Duration = Duration::from_millis(110);
/// Steam shows some controllers a second time, as one of its own. What both say within this time was pushed once.
const TWICE: Duration = Duration::from_millis(60);

enum Event {
    Pressed(Button),
    Released(Button),
    Moved(Axis, f32),
    Gone,
}

#[derive(Default)]
struct Pad {
    /// What repeats, and when it does so next.
    held: Option<(Action, Instant)>,
    /// The stick is not back in the middle yet.
    pushed: bool,
    last: Option<(usize, Action, Instant)>,
}
impl Pad {
    fn event(&mut self, from: usize, e: Event, now: Instant) -> Option<Action> {
        let action = match e {
            Event::Pressed(b) => match b {
                Button::DPadUp => Action::Move(-1),
                Button::DPadDown => Action::Move(1),
                Button::DPadLeft => Action::Change(-1),
                Button::DPadRight => Action::Change(1),
                Button::LeftTrigger => Action::Page(-1),
                Button::RightTrigger => Action::Page(1),
                Button::South | Button::Start => Action::Use,
                Button::East => Action::Leave,
                _ => return None,
            },
            // Once for each push of the stick.
            Event::Moved(a @ (Axis::LeftStickX | Axis::LeftStickY), v) => {
                if v.abs() < 0.3 && self.pushed {
                    (self.pushed, self.held) = (false, None);
                }
                if v.abs() < 0.7 || std::mem::replace(&mut self.pushed, true) {
                    return None;
                }
                let way = v.signum() as isize;
                if a == Axis::LeftStickX { Action::Change(way) } else { Action::Move(-way) }
            }
            Event::Released(Button::DPadUp | Button::DPadDown) | Event::Gone => {
                self.held = None;
                return None;
            }
            _ => return None,
        };
        let twice = self.last.is_some_and(|(f, a, t)| f != from && a == action && now - t < TWICE);
        if twice {
            return None;
        }
        self.last = Some((from, action, now));
        self.held = matches!(action, Action::Move(_)).then_some((action, now + FIRST));
        Some(action)
    }

    /// What repeats now.
    fn again(&mut self, now: Instant) -> Option<Action> {
        let (action, at) = self.held.as_mut().filter(|h| h.1 <= now)?;
        *at = now + NEXT;
        Some(*action)
    }
}

/// Listens to all controllers until `take` returns false.
pub fn listen(mut take: impl FnMut(Action) -> bool) {
    let Ok(mut g) = Gilrs::new() else { return };
    let mut pad = Pad::default();
    loop {
        let wait = pad.held.map(|h| h.1.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
        let action = match g.next_event_blocking(wait) {
            Some(e) => {
                let what = match e.event {
                    EventType::ButtonPressed(b, _) => Event::Pressed(b),
                    EventType::ButtonReleased(b, _) => Event::Released(b),
                    EventType::AxisChanged(a, v, _) => Event::Moved(a, v),
                    EventType::Disconnected => Event::Gone,
                    _ => continue,
                };
                pad.event(e.id.into(), what, Instant::now())
            }
            None => pad.again(Instant::now()),
        };
        if action.is_some_and(|a| !take(a)) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_direction_repeats_until_it_is_let_go() {
        let (mut p, t) = (Pad::default(), Instant::now());
        assert_eq!(p.event(0, Event::Pressed(Button::DPadDown), t), Some(Action::Move(1)));
        assert_eq!(p.again(t + FIRST / 2), None);
        assert_eq!(p.again(t + FIRST), Some(Action::Move(1)));
        assert_eq!(p.again(t + FIRST + NEXT / 2), None);
        assert_eq!(p.again(t + FIRST + NEXT), Some(Action::Move(1)));
        p.event(0, Event::Released(Button::DPadDown), t + FIRST + NEXT);
        assert_eq!(p.again(t + FIRST * 9), None);
        // Settings do not run away.
        assert_eq!(p.event(0, Event::Pressed(Button::DPadRight), t), Some(Action::Change(1)));
        assert_eq!(p.again(t + FIRST * 9), None);
    }

    #[test]
    fn the_stick_counts_once_for_each_push() {
        let (mut p, t) = (Pad::default(), Instant::now());
        assert_eq!(p.event(0, Event::Moved(Axis::LeftStickY, 0.5), t), None);
        assert_eq!(p.event(0, Event::Moved(Axis::LeftStickY, 0.8), t), Some(Action::Move(-1)));
        assert_eq!(p.event(0, Event::Moved(Axis::LeftStickY, 1.0), t), None);
        assert_eq!(p.again(t + FIRST), Some(Action::Move(-1)));
        assert_eq!(p.event(0, Event::Moved(Axis::LeftStickY, 0.1), t), None);
        assert_eq!(p.again(t + FIRST * 9), None);
        assert_eq!(p.event(0, Event::Moved(Axis::LeftStickX, -1.0), t), Some(Action::Change(-1)));
    }

    #[test]
    fn one_push_that_two_controllers_report() {
        let (mut p, t) = (Pad::default(), Instant::now());
        let press = || Event::Pressed(Button::South);
        assert_eq!(p.event(0, press(), t), Some(Action::Use));
        assert_eq!(p.event(1, press(), t + TWICE / 2), None);
        // The same controller can be as fast as it likes.
        assert_eq!(p.event(0, press(), t + TWICE / 2), Some(Action::Use));
        assert_eq!(p.event(1, press(), t + TWICE * 2), Some(Action::Use));
    }
}
