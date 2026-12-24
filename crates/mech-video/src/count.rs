//! Counts of the pixels that pass the depth test. Programs draw a simple shape to learn how much of something is seen.
//!
//! The console writes a count when its chip gets there. Here the answer comes back when the host's chip has finished the
//! frame. Until then the memory of the report keeps its last value, which is the same report of an earlier picture.

use crate::Renderer;
use anyhow::Result;
use ash::vk;
use std::collections::HashMap;

/// Queries a frame can hold. The game makes about 20 counts per picture.
pub const QUERIES: u32 = 1024;

struct Report {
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
    /// The query that is open in the pass in work.
    open: Option<u32>,
    finished: Vec<(u32, u32)>,
}

impl Counts {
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
    /// The count so far belongs to this address. [`counted`](Self::counted) gives it after a later flip.
    pub fn report(&mut self, address: u32) {
        self.end_query();
        let count = self.counts.current;
        let parts = self.counts.parts.get(&count).map_or(0, Vec::len);
        self.counts.reports.push(Report { address, count, parts });
    }
    /// Addresses of reports and their counts, each once.
    pub fn counted(&mut self) -> Vec<(u32, u32)> {
        std::mem::take(&mut self.counts.finished)
    }

    /// Before a draw, inside its pass.
    pub(crate) fn begin_query(&mut self) {
        if !self.counts.on || self.counts.open.is_some() {
            return;
        }
        let f = self.now();
        let (n, main, pool) = (f.queries.len() as u32, f.main, f.query_pool);
        if n == QUERIES {
            return self.note("more counts of pixels than a frame can hold".into());
        }
        let flags = vk::QueryControlFlags::PRECISE;
        // SAFETY: the query was reset when the frame began and is used once in it; a pass is open, and ends after it.
        unsafe { self.gpu.device.cmd_begin_query(main, pool, n, flags) };
        let count = self.counts.current;
        let parts = self.counts.parts.entry(count).or_default();
        parts.push(None);
        let part = parts.len() - 1;
        self.now().queries.push((count, part));
        self.counts.open = Some(n);
    }
    pub(crate) fn end_query(&mut self) {
        if let Some(n) = self.counts.open.take() {
            let f = self.now();
            let (main, pool) = (f.main, f.query_pool);
            // SAFETY: this query was begun in the pass that is still open.
            unsafe { self.gpu.device.cmd_end_query(main, pool, n) };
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
            for ((count, part), v) in std::mem::take(&mut self.frames[n].queries).into_iter().zip(found) {
                if let Some(p) = self.counts.parts.get_mut(&count) {
                    p[part] = Some(v);
                }
            }
        }
        self.answer();
        Ok(())
    }
    fn answer(&mut self) {
        let c = &mut self.counts;
        let (parts, finished) = (&c.parts, &mut c.finished);
        c.reports.retain(|r| {
            let known = parts.get(&r.count).map_or(&[][..], |p| &p[..r.parts]);
            let sum = known.iter().try_fold(0u32, |a, p| p.map(|p| a.saturating_add(p)));
            if let Some(v) = sum {
                finished.push((r.address, v));
            }
            sum.is_none()
        });
        // Counts are numbered in order, so nothing asks for those before the oldest report again.
        let oldest = c.reports.iter().map(|r| r.count).min().unwrap_or(c.current);
        c.parts.retain(|n, _| *n >= oldest);
    }
}
