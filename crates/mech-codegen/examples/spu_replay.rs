//! Measures and checks regions of SPU programs with states kept by `samples` of `MECH_CONTROL`:
//! `spu_replay <folder> [share] [plain]`. Checks all of them, then measures the regions that take this share of the
//! time. `plain` leaves out what regions assume. With `REPLAY_CODE=<folder>` the host's instructions of the measured
//! regions are written there as `<address>-<number>.bin`.

use mech_codegen::spu::{Library, sample::Sample};
use rayon::prelude::*;
use std::collections::BTreeMap;

#[derive(Default)]
struct Sum {
    pc: u32,
    size: usize,
    ticks: u64,
    states: u32,
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let folder = std::path::Path::new(args.get(1).expect("spu_replay <folder> [share]"));
    let share = args.get(2).map_or(Ok(0.9), |n| n.parse())?;
    let mut library = Library::new(false);
    library.plain = args.get(3).is_some();
    let mut counts: BTreeMap<u32, f64> = BTreeMap::new();
    for l in std::fs::read_to_string(folder.join("counts.txt"))?.lines() {
        let (n, times) = l.split_once(' ').unwrap_or((l, "0"));
        counts.insert(n.parse()?, times.parse()?);
    }
    let mut files: Vec<_> = std::fs::read_dir(folder)?.map(|f| f.map(|f| f.path())).collect::<Result<_, _>>()?;
    files.retain(|f| f.extension().is_some_and(|e| e == "state"));
    files.sort();
    let number = |f: &std::path::Path| f.file_stem()?.to_string_lossy().split('-').next()?.parse::<u32>().ok();
    let check = |f: &std::path::PathBuf| Ok((f.clone(), Sample::read(f)?.measure(&library, 3, true)?));
    let rough = files.par_iter().map(check).collect::<anyhow::Result<Vec<_>>>()?;
    let wrong: Vec<_> = rough.iter().filter_map(|(f, m)| Some((f, m, m.wrong.as_ref()?))).collect();
    for (f, m, e) in wrong.iter().take(20) {
        println!("{}: region {:#x}: {}", f.display(), m.pc, e.chars().take(600).collect::<String>());
    }
    let wrong = wrong.len();
    let mut back: BTreeMap<u32, usize> = BTreeMap::new();
    for (_, m) in rough.iter().filter(|r| r.1.back > 0) {
        *back.entry(m.pc).or_default() += 1;
    }
    if !back.is_empty() {
        println!("states with a single that is no number to the host: {back:x?}");
    }
    // The rough times, taken while everything else ran, only say which regions to look at.
    let mut parts: BTreeMap<u32, f64> = BTreeMap::new();
    for (f, m) in &rough {
        let n = number(f).unwrap_or(0);
        *parts.entry(n).or_default() += m.ticks as f64 * counts[&n];
    }
    let mut parts: Vec<_> = parts.into_iter().collect();
    parts.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut rest = parts.iter().map(|p| p.1).sum::<f64>() * share;
    parts.retain(|p| {
        rest -= p.1;
        rest + p.1 > 0.0
    });
    let mut sums: BTreeMap<u32, Sum> = BTreeMap::new();
    let mut sizes: BTreeMap<u32, usize> = BTreeMap::new();
    for f in &files {
        let n = number(f).unwrap_or(0);
        if parts.iter().any(|p| p.0 == n) {
            let m = Sample::read(f)?.measure(&library, 15, false)?;
            if let Some(to) = std::env::var_os("REPLAY_CODE") {
                std::fs::write(std::path::Path::new(&to).join(format!("{:05x}-{n:04}.bin", m.pc)), &m.code)?;
                let path = Sample::read(f)?.path(m.end)?;
                let text: String = path.iter().map(|(pc, n)| format!("{pc:05x} {n}\n")).collect();
                std::fs::write(std::path::Path::new(&to).join(format!("{:05x}-{n:04}.path", m.pc)), text)?;
            }
            sizes.insert(n, m.code.len());
            let s = sums.entry(n).or_default();
            (s.pc, s.size, s.ticks, s.states) = (m.pc, m.instructions, s.ticks + m.ticks, s.states + 1);
        }
    }
    // Each region counts as often as it was entered.
    let mut list: Vec<_> = sums.iter().map(|(n, s)| (s.ticks as f64 / s.states as f64 * counts[n], n, s)).collect();
    list.sort_by(|a, b| b.0.total_cmp(&a.0));
    let all: f64 = list.iter().map(|l| l.0).sum();
    for (ticks, n, s) in list.iter() {
        let each = s.ticks / s.states as u64;
        println!(
            "{:05x} {:4} instructions: {:7} times, {each:7} ticks each, {:4.1}%",
            s.pc,
            s.size,
            counts[n],
            ticks * 100.0 / all
        );
    }
    let bytes: usize = sizes.values().sum();
    println!("{bytes} host bytes in the measured regions");
    let entries: f64 = counts.values().sum();
    println!(
        "{} states, {} regions, {entries} entries, {:.0} million ticks, {wrong} wrong",
        files.len(),
        list.len(),
        all / 1e6
    );
    Ok(())
}
