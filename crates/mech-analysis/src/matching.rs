//! Finding the same function in two builds.
//!
//! A function's normal form keeps every instruction but blanks the fields a linker fills in: call and jump
//! displacements that leave the function, and offsets from the TOC. Equal normal forms are *candidates*. They become
//! *consistent* only if every call and jump leads to functions that match each other too. TOC slot contents are not
//! compared yet, so consistency is strong evidence and not a proof of equal behaviour.

use crate::functions::{Analysis, Code};
use mech_elf::Elf;
use mech_ppu::{Op, decode};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Normal(Vec<u32>);

struct Shape {
    normal: Normal,
    targets: Vec<u32>,
}

fn shape(a: &Analysis, code: &Code, start: u32) -> Shape {
    let f = &a.functions[&start];
    let (mut words, mut targets) = (Vec::new(), Vec::new());
    for &(from, to) in &f.ranges {
        words.push(from - start);
        for pc in (from..to).step_by(4) {
            let i = code.get(pc).unwrap();
            let op = decode(i);
            let toc_based = i.ra() == 2 && matches!(i.0 >> 26, 14 | 15 | 32..=55 | 58 | 62);
            words.push(match op {
                Some(Op::B | Op::Bc) if !(f.start..f.limit).contains(&i.branch_target(pc)) => {
                    targets.push(i.branch_target(pc));
                    if op == Some(Op::B) { i.0 & 0xfc00_0003 } else { i.0 & 0xffff_0003 }
                }
                _ if toc_based => i.0 & 0xffff_0000,
                _ => i.0,
            });
        }
    }
    Shape { normal: Normal(words), targets }
}

#[derive(Debug, Default, serde::Serialize)]
pub struct MatchReport {
    pub left_functions: usize,
    pub right_functions: usize,
    /// Paired functions with equal normal forms.
    pub equal_normal_form: usize,
    /// Of those, the ones whose every direct target is a pair as well.
    pub targets_consistent: usize,
    /// Of the pairs, how many are the same bytes.
    pub identical_bytes: usize,
    pub unmatched_left: Vec<u32>,
    pub unmatched_right: Vec<u32>,
    /// Address shift between the builds, and how many pairs have it.
    pub shifts: Vec<(i64, usize)>,
}

pub fn compare(l: (&Elf, &Analysis), r: (&Elf, &Analysis)) -> (MatchReport, BTreeMap<u32, u32>) {
    let (lc, rc) = (Code::new(l.0), Code::new(r.0));
    let ls: Vec<(u32, Shape)> = l.1.functions.keys().map(|&s| (s, shape(l.1, &lc, s))).collect();
    let rs: Vec<(u32, Shape)> = r.1.functions.keys().map(|&s| (s, shape(r.1, &rc, s))).collect();

    // Anchors: normal forms that occur once in each build.
    let count = |v: &[(u32, Shape)]| {
        let mut m: HashMap<Normal, (usize, usize)> = HashMap::new();
        for (n, s) in v.iter().enumerate() {
            m.entry(s.1.normal.clone()).or_insert((n, 0)).1 += 1;
        }
        m
    };
    let (lm, rm) = (count(&ls), count(&rs));
    let mut pair: Vec<Option<usize>> = vec![None; ls.len()];
    let mut taken = vec![false; rs.len()];
    for (k, &(i, n)) in &lm {
        if let (1, Some(&(j, 1))) = (n, rm.get(k)) {
            pair[i] = Some(j);
            taken[j] = true;
        }
    }
    // Everything else is paired by growing outwards from the anchors in address order, both ways.
    for forward in [true, false] {
        let order: Vec<usize> = if forward { (0..ls.len()).collect() } else { (0..ls.len()).rev().collect() };
        let mut near: Option<usize> = None;
        for i in order {
            if pair[i].is_none()
                && let Some(p) = near
                && let Some(j) = if forward { Some(p + 1) } else { p.checked_sub(1) }
                && j < rs.len()
                && !taken[j]
                && rs[j].1.normal == ls[i].1.normal
            {
                pair[i] = Some(j);
                taken[j] = true;
            }
            near = pair[i];
        }
    }
    let map: BTreeMap<u32, u32> = pair.iter().enumerate().filter_map(|(i, j)| Some((ls[i].0, rs[(*j)?].0))).collect();

    let mut out = MatchReport { left_functions: ls.len(), right_functions: rs.len(), ..Default::default() };
    let mut shifts: BTreeMap<i64, usize> = BTreeMap::new();
    for (i, (a, s)) in ls.iter().enumerate() {
        let Some(j) = pair[i] else {
            out.unmatched_left.push(*a);
            continue;
        };
        let (b, t) = &rs[j];
        out.equal_normal_form += 1;
        *shifts.entry(*b as i64 - *a as i64).or_default() += 1;
        out.targets_consistent += s.targets.iter().zip(&t.targets).all(|(x, y)| map.get(x) == Some(y)) as usize;
        let bytes = |c: &Code, an: &Analysis, at: u32| -> Vec<u32> {
            let f = &an.functions[&at];
            f.ranges.iter().flat_map(|r| (r.0..r.1).step_by(4)).map(|p| c.get(p).unwrap().0).collect()
        };
        out.identical_bytes += (bytes(&lc, l.1, *a) == bytes(&rc, r.1, *b)) as usize;
    }
    out.unmatched_right = rs.iter().zip(&taken).filter(|(_, t)| !**t).map(|(s, _)| s.0).collect();
    out.shifts = shifts.into_iter().collect();
    out.shifts.sort_by_key(|s| std::cmp::Reverse(s.1));
    out.shifts.truncate(16);
    (out, map)
}
