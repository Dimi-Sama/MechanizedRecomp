//! Counts of the pixels that pass the depth test. Programs draw a simple shape to learn how much of something is seen.
//!
//! The console writes a count when its chip gets there. Here the answer comes back when the host's chip has finished the
//! frame, and the game may look earlier. It finds a guess then. What it counts are boxes around objects, so the answer for
//! a box at nearly the same place in one of the last pictures is a good one. If there is none, the object counts as seen:
//! one that is drawn for nothing does no harm, but one that is missing can be seen.
//!
//! The sun is counted too, and there the number matters: its glare is as bright as many of its pixels are seen. A guess is
//! the last known number for this reason. The sun has an address of its own, while those of the boxes go around in a ring.

use crate::Renderer;
use crate::record::Command;
use anyhow::Result;
use ash::vk;
use std::collections::{HashMap, VecDeque};

/// Queries a frame can hold. The game makes about 20 counts per picture.
pub const QUERIES: u32 = 1024;

/// Where a box is on the screen, as the vertex program's first constants have it: three edges and a corner.
type Place = [[f32; 4]; 4];
/// A guess for something that is seen.
const SEEN: u32 = 0x1_0000;
/// Pictures for which an answer is of use. The game asks about each box again after 7 or 8 pictures.
const RECENT: u64 = 12;
/// Pictures after which an address may belong to something else. The ring of the boxes goes around in about 20.
const SAME: u64 = 6;

struct Report {
    place: Place,
    picture: u64,
    /// Where the runtime writes the count.
    address: u32,
    count: u64,
    /// Only this many of the count's queries were made before the report.
    parts: usize,
}
#[derive(Default)]
pub struct Counts {
    on: bool,
    /// The count in work. Setting it back to zero begins another one.
    current: u64,
    /// Results of the queries of each count, as far as they are known.
    parts: HashMap<u64, Vec<Option<u32>>>,
    reports: Vec<Report>,
    /// Boxes of the last pictures, and how many of their pixels were seen.
    known: VecDeque<(u64, Place, u32)>,
    /// For each address, the picture of its last answer and the answer.
    answers: HashMap<u32, (u64, u32)>,
    /// The last box that was drawn while counting.
    place: Place,
    /// The query that is open in the pass in work.
    open: Option<u32>,
    finished: Vec<(u32, u32)>,
}

/// Whether two boxes can be the same one, seen from places not far from each other.
fn are_near(a: &Place, b: &Place) -> bool {
    let near = |a: &[f32; 4], b: &[f32; 4]| {
        let (mut size, mut between) = (0.0, 0.0);
        for (a, b) in a.iter().zip(b) {
            size += a * a;
            between += (a - b) * (a - b);
        }
        between <= size * (0.05 * 0.05)
    };
    // The corner first: it differs for nearly all others.
    near(&a[3], &b[3]) && a.iter().zip(b).all(|(a, b)| near(a, b))
}

impl Counts {
    fn guess(&self, address: u32, place: &Place, picture: u64) -> u32 {
        // An address that comes again so soon always belongs to the same thing.
        if let Some(a) = self.answers.get(&address).filter(|a| a.0 + SAME >= picture) {
            return a.1;
        }
        // The last one that was seen, if any was.
        let mut hidden = false;
        for k in self.known.iter().rev().filter(|k| are_near(place, &k.1)) {
            if k.2 != 0 {
                return k.2;
            }
            hidden = true;
        }
        if hidden { 0 } else { SEEN }
    }
    /// The open query, which someone else ends.
    pub(crate) fn leave_open(&mut self) -> Option<u32> {
        self.open.take()
    }
}

impl Renderer {
    pub fn count(&mut self, on: bool) {
        self.end_query();
        self.counts.on = on;
    }
    pub fn count_from_zero(&mut self) {
        self.end_query();
        self.counts.current += 1;
    }
    /// The count so far belongs to this address. [`counted`](Self::counted) gives it after a later flip. Returns a guess.
    pub fn report(&mut self, address: u32) -> u32 {
        self.end_query();
        let count = self.counts.current;
        let parts = self.counts.parts.get(&count).map_or(0, Vec::len);
        let (place, picture) = (self.counts.place, self.flips);
        self.counts.reports.push(Report { place, picture, address, count, parts });
        // Without a draw there is nothing to be seen.
        if parts == 0 { 0 } else { self.counts.guess(address, &place, picture) }
    }
    /// Addresses of reports and their counts, each once.
    pub fn counted(&mut self) -> Vec<(u32, u32)> {
        std::mem::take(&mut self.counts.finished)
    }

    /// Before a draw, inside its pass.
    pub(crate) fn begin_query(&mut self, constants: &[[u32; 4]; 512]) {
        if !self.counts.on {
            return;
        }
        self.counts.place = [0, 1, 2, 3].map(|n| constants[n].map(f32::from_bits));
        if self.counts.open.is_some() {
            return;
        }
        let f = self.now();
        let (n, pool) = (f.queries.len() as u32, f.query_pool);
        if n == QUERIES {
            return self.note("more counts of pixels than a frame can hold".into());
        }
        // The query was reset when the frame began and is used once in it; a pass is open, and ends after it.
        self.later(Command::BeginQuery(pool, n));
        let count = self.counts.current;
        let parts = self.counts.parts.entry(count).or_default();
        parts.push(None);
        let part = parts.len() - 1;
        let [across, down] = self.pass_scale();
        self.now().queries.push((count, part, across * down));
        self.counts.open = Some(n);
    }
    pub(crate) fn end_query(&mut self) {
        if let Some(n) = self.counts.open.take() {
            // It was begun in the pass that is still open.
            let pool = self.now().query_pool;
            self.later(Command::EndQuery(pool, n));
        }
    }

    /// Takes the results of submitted frames that the chip has finished.
    pub(crate) fn collect_counts(&mut self) -> Result<()> {
        for n in 0..self.frames.len() {
            let f = &self.frames[n];
            if !f.submitted || f.queries.is_empty() {
                continue;
            }
            // Before its end, the results could still be those of the frame that used the queries last.
            // SAFETY: the fence was handed over with the frame and is only reset when the frame is reclaimed.
            if !unsafe { self.gpu.device.get_fence_status(f.fence)? } {
                continue;
            }
            let mut found = vec![0u32; f.queries.len()];
            // SAFETY: the frame has ended, and every query in the list was begun and ended in it.
            unsafe {
                self.gpu.device.get_query_pool_results(f.query_pool, 0, &mut found, vk::QueryResultFlags::empty())?
            };
            for ((count, part, scale), v) in std::mem::take(&mut self.frames[n].queries).into_iter().zip(found) {
                if let Some(p) = self.counts.parts.get_mut(&count) {
                    // In the program's pixels, but what is seen stays seen.
                    p[part] = Some(((v as f32 / scale) as u32).max((v != 0) as u32));
                }
            }
        }
        self.answer();
        Ok(())
    }
    fn answer(&mut self) {
        let c = &mut self.counts;
        let (parts, finished, boxes, answers) = (&c.parts, &mut c.finished, &mut c.known, &mut c.answers);
        c.reports.retain(|r| {
            let known = parts.get(&r.count).map_or(&[][..], |p| &p[..r.parts]);
            let sum = known.iter().try_fold(0u32, |a, p| p.map(|p| a.saturating_add(p)));
            if let Some(v) = sum {
                finished.push((r.address, v));
                if r.parts != 0 {
                    boxes.push_back((r.picture, r.place, v));
                    answers.insert(r.address, (r.picture, v));
                }
            }
            sum.is_none()
        });
        let now = self.flips;
        while c.known.front().is_some_and(|k| k.0 + RECENT < now) {
            c.known.pop_front();
        }
        // Counts are numbered in order, so nothing asks for those before the oldest report again.
        let oldest = c.reports.iter().map(|r| r.count).min().unwrap_or(c.current);
        c.parts.retain(|n, _| *n >= oldest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_box_that_was_hidden_is_guessed_to_be() {
        let at = |x: f32| -> Place {
            [
                [-35.0, -0.4, -59.0, -59.0],
                [0.0, 98.0, -0.1, -0.1],
                [81.0, -0.2, -26.0, -26.0],
                [x, -59.0, 1654.0, 1655.0],
            ]
        };
        let mut c = Counts::default();
        let guess = |c: &Counts, place: Place| c.guess(0, &place, 1);
        assert_eq!(guess(&c, at(0.0)), SEEN);
        c.known.push_back((1, at(0.0), 0));
        assert_eq!(guess(&c, at(30.0)), 0);
        assert_eq!(guess(&c, at(300.0)), SEEN);
        c.known.push_back((1, at(20.0), 77));
        c.known.push_back((1, at(20.0), 0));
        assert_eq!(guess(&c, at(30.0)), 77);
        let turned = [at(0.0)[2], at(0.0)[1], at(0.0)[0], at(0.0)[3]];
        assert_eq!(guess(&c, turned), SEEN);
    }
    #[test]
    fn an_address_that_comes_again_soon_keeps_its_count() {
        let mut c = Counts::default();
        let (here, there) = ([[1.0; 4]; 4], [[9.0; 4]; 4]);
        c.answers.insert(16, (10, 3617));
        c.known.push_back((10, there, 0));
        assert_eq!(c.guess(16, &here, 12), 3617);
        // Another address, or the same one after a round through the ring.
        assert_eq!(c.guess(32, &there, 12), 0);
        assert_eq!(c.guess(16, &here, 30), SEEN);
    }
}
