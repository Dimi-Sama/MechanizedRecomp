//! `mech`: disc and executable inspection, regional comparison, recompilation and self-checks.

mod report;

use anyhow::{Context, Result, bail, ensure};
use mech_analysis::functions::Code;
use mech_analysis::{Analysis, Exit, analyze, matching};
use mech_codegen::needs::Needs;
use mech_disc::pack::Source;
use mech_disc::{Disc, bhd5, iso, sfo};
use mech_elf::{Elf, SelfHeader};
use mech_ppu::decode;
use rayon::prelude::*;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Instant;

const USAGE: &str = "\
mech audit <disc.iso> <decrypted EBOOT.elf> <manifest.json>   describe a disc and its executable
mech extract <disc.iso> </PATH/ON/DISC> <output file>         copy one file out of a disc image
mech compare <a.iso> <a.elf> <b.iso> <b.elf> <report.md>      compare two regional builds
mech report <manifest.json>... <report directory>             write the readable reports
mech recompile <EBOOT.elf> <output file>                      compile the PPU code to native code
mech check <EBOOT.elf> [every Nth function] [seed]            compare native code with the interpreter
mech bench <EBOOT.elf> [every Nth function] [seed]            time native code against the interpreter
mech link <EBOOT.elf> <module.prx>...                         link firmware modules and describe their code
mech run <disc.iso> <EBOOT.elf> <data folder> <decrypted SDATA folder> [folder with the update]";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["audit", iso, elf, out] => audit(iso, elf, out),
        ["extract", iso, path, out] => extract(iso, path, out),
        ["compare", ai, ae, bi, be, out] => compare([ai, bi], [ae, be], out),
        ["report", manifests @ .., dir] if !manifests.is_empty() => report::write(manifests, Path::new(dir)),
        ["recompile", elf, out] => recompile(elf, out),
        ["link", elf, prx @ ..] => link(elf, prx),
        ["check", elf, rest @ ..] => check(elf, rest),
        ["run", disc, executable, data, sdata, update @ ..] => mech_runtime::run(mech_runtime::Config {
            disc: disc.into(),
            executable: Source::File(executable.into()),
            data: data.into(),
            sdata: std::fs::read_dir(sdata)?
                .flatten()
                .map(|e| (e.file_name().to_string_lossy().into_owned(), Source::File(e.path())))
                .collect(),
            update: match update {
                [] => None,
                [folder, ..] => {
                    let version = mech_disc::game_files::check_disc(Path::new(disc)).map_err(anyhow::Error::msg)?;
                    let found = mech_disc::game_files::find_update(Path::new(folder), version);
                    Some(found.context("there is no whole update in this folder")?)
                }
            },
        })
        .map(|never| match never {}),
        ["bench", elf, rest @ ..] => bench(elf, rest),
        _ => bail!("usage:\n{USAGE}"),
    }
}

fn load(path: &str) -> Result<(Elf, Analysis)> {
    let elf = Elf::parse(std::fs::read(path).with_context(|| path.to_string())?)?;
    let analysis = analyze(&elf, &elf.imports()?);
    Ok((elf, analysis))
}

#[derive(Serialize)]
struct FileEntry {
    path: String,
    size: u64,
    extents: usize,
    sha256: String,
    magic: String,
}

#[derive(Serialize)]
struct SpuEntry {
    file_offset: usize,
    size: usize,
    entry: u32,
    sha256: String,
    words: usize,
    /// Words in executable segments that are not instructions; these segments also hold constants.
    not_instructions: usize,
}

#[derive(Serialize)]
struct Executable {
    sha256: String,
    entry: u64,
    segments: Vec<mech_elf::Segment>,
    process: Option<mech_elf::ProcParam>,
    imports: BTreeMap<String, Vec<String>>,
    toc_bases: Vec<(u32, usize)>,
    descriptors: usize,
    functions: usize,
    instructions: usize,
    undecodable: usize,
    jump_tables: usize,
    import_stubs: usize,
    unresolved_jumps: Vec<u32>,
    unreached_words: usize,
    padding_words: usize,
    /// Reached instructions by mnemonic.
    census: BTreeMap<&'static str, usize>,
    interpreted_by_design: Vec<&'static str>,
    untranslated: Vec<&'static str>,
    spu: Vec<SpuEntry>,
    spu_census: BTreeMap<&'static str, usize>,
    middleware: BTreeMap<&'static str, Vec<String>>,
}

#[derive(Serialize)]
struct Manifest {
    image_bytes: u64,
    image_sha256: String,
    disc_id: String,
    volume_id: String,
    regions: Vec<iso::Region>,
    param_sfo: BTreeMap<String, String>,
    eboot_self: SelfHeader,
    files: Vec<FileEntry>,
    archive_records: usize,
    archive_payload_bytes: u64,
    executable: Executable,
}

fn sha(bytes: &[u8]) -> String {
    iso::hash(&mut &bytes[..]).expect("reading memory cannot fail")
}

/// Text that names a library, with the strings that prove it.
const MIDDLEWARE: [(&str, &[&str]); 9] = [
    ("Dantelion2 (FromSoftware engine)", &["Dantelion2", "DLGfx", "DLRuntime"]),
    ("Havok", &["Havok", "hkpWorld", "hkaAnimation"]),
    ("FMOD", &["FMOD", "fmod_"]),
    ("Lua", &["Lua 5", "$Lua"]),
    ("PlayStation Edge", &["EDGE ZLIB", "edgeZlib", "EdgeGeom", "edgeGeom"]),
    ("zlib", &["inflate 1.", "deflate 1."]),
    ("CRI Middleware", &["CRIWARE", "CRI Middleware"]),
    ("Bink", &["Bink"]),
    ("Scaleform", &["Scaleform", "GFx"]),
];

fn middleware(elf: &Elf) -> BTreeMap<&'static str, Vec<String>> {
    let texts: Vec<&[u8]> = elf.data.split(|c| !(0x20..0x7f).contains(c)).filter(|s| s.len() >= 5).collect();
    let mut out = BTreeMap::new();
    for (name, keys) in MIDDLEWARE {
        let hits: Vec<String> = texts
            .iter()
            .filter(|t| keys.iter().any(|k| t.windows(k.len()).any(|w| w == k.as_bytes())))
            .map(|t| String::from_utf8_lossy(&t[..t.len().min(80)]).into_owned())
            .collect();
        if !hits.is_empty() {
            out.insert(name, hits.into_iter().take(3).collect());
        }
    }
    out
}

fn describe(elf: &Elf, a: &Analysis) -> Result<Executable> {
    let code = Code::new(elf);
    let mut census: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut ops = std::collections::BTreeSet::new();
    let mut untranslated = std::collections::BTreeSet::new();
    for pc in a.functions.values().flat_map(|f| &f.ranges).flat_map(|r| (r.0..r.1).step_by(4)) {
        let i = code.get(pc).unwrap();
        let Some(op) = decode(i) else { continue };
        *census.entry(op.mnemonic()).or_default() += 1;
        ops.insert(op);
        if mech_codegen::effects::effects(op, i).is_none() {
            untranslated.insert(op.mnemonic());
        }
    }
    let exits: Vec<&Exit> = a.functions.values().flat_map(|f| &f.exits).collect();
    let mut imports: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for i in elf.imports()? {
        let name = i.name.map_or_else(|| format!("{:#010x}", i.nid), str::to_string);
        imports.entry(i.module).or_default().push(name);
    }
    let mut spu_census: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut spu = Vec::new();
    for s in elf.spu_images() {
        let words = s.code(elf).into_iter().flat_map(|c| c.1.chunks_exact(4));
        let (mut n, mut bad) = (0, 0);
        for w in words {
            n += 1;
            match mech_spu::decode(u32::from_be_bytes(w.try_into().unwrap())) {
                Some(m) => *spu_census.entry(m).or_default() += 1,
                None => bad += 1,
            }
        }
        let sha256 = sha(s.bytes(elf));
        spu.push(SpuEntry {
            file_offset: s.file_offset,
            size: s.size,
            entry: s.entry,
            sha256,
            words: n,
            not_instructions: bad,
        });
    }
    Ok(Executable {
        sha256: sha(&elf.data),
        entry: elf.entry,
        segments: elf.segments.clone(),
        process: elf.proc_param()?,
        imports,
        toc_bases: a.tocs.clone(),
        descriptors: a.descriptors.len(),
        functions: a.functions.len(),
        instructions: census.values().sum(),
        undecodable: a.functions.values().map(|f| f.undecodable.len()).sum(),
        jump_tables: exits.iter().filter(|e| matches!(e, Exit::Table(..))).count(),
        import_stubs: exits.iter().filter(|e| matches!(e, Exit::Import(..))).count(),
        unresolved_jumps: exits.iter().filter_map(|e| if let Exit::Unknown(p) = e { Some(*p) } else { None }).collect(),
        unreached_words: a.unreached.iter().map(|u| (u.1 - u.0) as usize / 4).sum(),
        padding_words: a.padding_words,
        census,
        interpreted_by_design: ops
            .iter()
            .filter(|o| mech_codegen::effects::interpreted(**o))
            .map(|o| o.mnemonic())
            .collect(),
        untranslated: untranslated.into_iter().collect(),
        spu,
        spu_census,
        middleware: middleware(elf),
    })
}

const ARCHIVE_INDEX: &str = "/PS3_GAME/USRDIR/BIND/DVDBND5_LAYER0.BHD";
const ARCHIVE_DATA: &str = "/PS3_GAME/USRDIR/BIND/DVDBND_LAYER0.BDT";

fn archive(disc: &Disc) -> Result<Vec<bhd5::Record>> {
    let index = bhd5::parse(&disc.read(disc.find(ARCHIVE_INDEX).context("archive index")?)?)?;
    let size = disc.find(ARCHIVE_DATA).context("archive data")?.size;
    for r in &index {
        ensure!(r.offset + r.size as u64 <= size, "archive record {:#x} is outside the archive", r.hash);
    }
    Ok(index)
}

fn audit(iso_path: &str, elf_path: &str, out: &str) -> Result<()> {
    let disc = Disc::open(Path::new(iso_path))?;
    let (elf, analysis) = load(elf_path)?;
    let (image, files) = rayon::join(
        || iso::hash(&mut std::fs::File::open(iso_path)?),
        || {
            // One handle per file, so that the readers do not share a file position.
            disc.entries
                .par_iter()
                .map(|e| {
                    let d = Disc::open(Path::new(iso_path))?;
                    let mut head = Vec::new();
                    d.file(e).take(4).read_to_end(&mut head)?;
                    let magic = head.iter().map(|b| if b.is_ascii_graphic() { *b as char } else { '.' }).collect();
                    let sha256 = d.sha256(e)?;
                    Ok(FileEntry { path: e.path.clone(), size: e.size, extents: e.extents.len(), sha256, magic })
                })
                .collect::<Result<Vec<_>>>()
        },
    );
    let get = |p: &str| disc.find(p).with_context(|| format!("{p} is missing"));
    let records = archive(&disc)?;
    let eboot_self = SelfHeader::parse(&disc.read(get("/PS3_GAME/USRDIR/EBOOT.BIN")?)?)?;
    ensure!(eboot_self.elf_size as usize == elf.data.len(), "the ELF is not the one inside this disc's EBOOT.BIN");
    let manifest = Manifest {
        image_bytes: disc.image_bytes,
        image_sha256: image?,
        disc_id: disc.disc_id.clone(),
        volume_id: disc.volume_id.clone(),
        regions: disc.regions.clone(),
        param_sfo: sfo::parse(&disc.read(get("/PS3_GAME/PARAM.SFO")?)?)?,
        eboot_self,
        files: files?,
        archive_records: records.len(),
        archive_payload_bytes: records.iter().map(|r| r.size as u64).sum(),
        executable: describe(&elf, &analysis)?,
    };
    std::fs::write(out, serde_json::to_string_pretty(&manifest)? + "\n")?;
    println!(
        "{}: {} files, {} functions -> {out}",
        manifest.disc_id,
        manifest.files.len(),
        manifest.executable.functions
    );
    Ok(())
}

fn extract(iso_path: &str, path: &str, out: &str) -> Result<()> {
    let disc = Disc::open(Path::new(iso_path))?;
    let e = disc.find(path).with_context(|| format!("{path} is not on the disc"))?;
    let mut to = std::fs::File::create_new(out).with_context(|| format!("creating {out}"))?;
    println!("{} bytes", std::io::copy(&mut disc.file(e), &mut to)?);
    Ok(())
}

fn compare(isos: [&str; 2], elfs: [&str; 2], out: &str) -> Result<()> {
    let (l, r) = (load(elfs[0])?, load(elfs[1])?);
    let (m, _) = matching::compare((&l.0, &l.1), (&r.0, &r.1));
    let spu = |e: &Elf| -> Vec<String> { e.spu_images().iter().map(|s| sha(s.bytes(e))).collect() };
    let (ls, rs) = (spu(&l.0), spu(&r.0));
    let spu_same = ls.iter().filter(|h| rs.contains(h)).count();

    let discs = [Disc::open(Path::new(isos[0]))?, Disc::open(Path::new(isos[1]))?];
    let index = |d: &Disc| -> Result<BTreeMap<u32, bhd5::Record>> {
        Ok(archive(d)?.into_iter().map(|r| (r.hash, r)).collect())
    };
    let (a, b) = (index(&discs[0])?, index(&discs[1])?);
    let common: Vec<_> = a.values().filter_map(|x| Some((*x, *b.get(&x.hash)?))).collect();
    let same: Vec<u64> = common
        .par_chunks(64)
        .map(|part| {
            let read = |n: usize, r: &bhd5::Record, buf: &mut Vec<u8>, d: &Disc| -> Result<()> {
                let e = d.find(ARCHIVE_DATA).with_context(|| format!("archive of disc {n}"))?;
                let mut f = d.file(e);
                f.seek(SeekFrom::Start(r.offset))?;
                buf.resize(r.size as usize, 0);
                Ok(f.read_exact(buf)?)
            };
            let d = [Disc::open(Path::new(isos[0]))?, Disc::open(Path::new(isos[1]))?];
            let (mut x, mut y) = (Vec::new(), Vec::new());
            let mut out = Vec::new();
            for (p, q) in part.iter().filter(|(p, q)| p.size == q.size) {
                read(0, p, &mut x, &d[0])?;
                read(1, q, &mut y, &d[1])?;
                if x == y {
                    out.push(p.size as u64);
                }
            }
            Ok(out)
        })
        .collect::<Result<Vec<_>>>()?
        .concat();
    let total: u64 = a.values().map(|r| r.size as u64).sum();
    let hex = |v: &[u32]| v.iter().map(|x| format!("`{x:#x}`")).collect::<Vec<_>>().join(", ");
    let percent = |n: usize, d: usize| 100.0 * n as f64 / d as f64;
    let (ln, rn) = (&discs[0].disc_id, &discs[1].disc_id);
    let mut t = format!(
        "# Regional comparison: {ln} and {rn}\n\nGenerated by `mech compare`. Both executables are the ones on the discs, without updates.\n\n## PPU code\n\n| | Count |\n|---|---|\n"
    );
    for (k, v) in [
        (format!("Functions in {ln}"), m.left_functions.to_string()),
        (format!("Functions in {rn}"), m.right_functions.to_string()),
        (
            "Same instructions once linker-filled fields are blanked".into(),
            format!("{} ({:.3} %)", m.equal_normal_form, percent(m.equal_normal_form, m.left_functions)),
        ),
        (
            "Of those, every direct call and jump also leads to a matching function".into(),
            m.targets_consistent.to_string(),
        ),
        ("Of those, identical bytes".into(), m.identical_bytes.to_string()),
    ] {
        t += &format!("| {k} | {v} |\n");
    }
    t += &format!(
        "\nWithout a counterpart in {ln}: {}\n\nWithout a counterpart in {rn}: {}\n\n",
        hex(&m.unmatched_left),
        hex(&m.unmatched_right)
    );
    t += "Most common address shifts:\n\n| Shift | Functions |\n|---|---|\n";
    for (s, n) in m.shifts.iter().take(6) {
        t += &format!("| {s:+#x} | {n} |\n");
    }
    t += "\nA match says the instructions are the same. The contents of the TOC slots they use are not compared yet, so sharing\ncompiled functions between regions still needs that check.\n";
    t += &format!("\n## SPU programs\n\n{spu_same} of {} embedded SPU images are byte-identical.\n", ls.len());
    t += &format!(
        "\n## Game archive\n\n| | Files | Bytes |\n|---|---|---|\n| In {ln} | {} | {total} |\n| In {rn} | {} | {} |\n| Same path hash in both | {} | |\n| Same content in both | {} | {} ({:.2} % of {ln}) |\n",
        a.len(),
        b.len(),
        b.values().map(|r| r.size as u64).sum::<u64>(),
        common.len(),
        same.len(),
        same.iter().sum::<u64>(),
        100.0 * same.iter().sum::<u64>() as f64 / total as f64
    );
    std::fs::write(out, &t)?;
    println!("{t}");
    Ok(())
}

fn recompile(elf_path: &str, out: &str) -> Result<()> {
    let t = Instant::now();
    let (elf, analysis) = load(elf_path)?;
    let analyzed = t.elapsed();
    let image = mech_codegen::compile(&elf, &analysis, true, |_| true)?;
    let s = &image.stats;
    // Not loadable yet: a header with the version, source hash and dispatch table comes with the runtime.
    std::fs::write(out, &image.code)?;
    println!("analysis {analyzed:.2?}, total {:.2?}", t.elapsed());
    println!("{} of {} functions compiled, {} guest instructions", s.compiled, s.functions, s.guest_instructions);
    println!(
        "{} bytes of native code, {:.1} per guest instruction",
        s.code_bytes,
        s.code_bytes as f64 / s.guest_instructions as f64
    );
    println!("left to the interpreter: {:?}", s.interpreted);
    println!(
        "unresolved indirect jumps: {}",
        analysis.functions.values().flat_map(|f| &f.exits).filter(|e| matches!(e, Exit::Unknown(_))).count()
    );
    if !s.failed.is_empty() {
        bail!("not compiled: {:?}", s.failed);
    }
    Ok(())
}

fn check(elf_path: &str, rest: &[&str]) -> Result<()> {
    let every: usize = rest.first().map_or(Ok(1), |s| s.parse())?;
    let seed: u64 = rest.get(1).map_or(Ok(1), |s| s.parse())?;
    let (elf, analysis) = load(elf_path)?;
    let code = Code::new(&elf);
    let words = analysis
        .functions
        .values()
        .flat_map(|f| &f.ranges)
        .flat_map(|r| (r.0..r.1).step_by(4))
        .filter_map(|p| code.get(p))
        .map(|i| i.0);
    let r = mech_validation::instructions::check(words, 12, 300, seed)?;
    println!(
        "instructions: {} kinds, {} encodings, {} cases, {} equal except NaN bits, {} mismatches",
        r.kinds,
        r.words,
        r.cases,
        r.nan_only,
        r.mismatches.len()
    );
    r.mismatches.iter().take(20).for_each(|m| println!("  {m}"));
    let list: Vec<u32> = analysis.functions.keys().copied().step_by(every.max(1)).collect();
    // As the game runs it, but with nonsense in all registers that are said to have no meaning any more. Then with all
    // registers kept up to date, so that all of them can be compared.
    let mut needs = Needs::new(&analysis, &code);
    needs.spoil = true;
    for needs in [Some(&needs), None] {
        functions(&elf, &analysis, needs, &list, seed)?;
    }
    ensure!(r.mismatches.is_empty(), "native code and interpreter disagree");
    Ok(())
}

fn functions(elf: &Elf, analysis: &Analysis, needs: Option<&Needs>, list: &[u32], seed: u64) -> Result<()> {
    let all: Vec<_> = analysis.functions.values().collect();
    let image = mech_codegen::compile_functions(&Code::new(elf), &all, true, needs)?;
    let d = mech_validation::differential(elf, analysis, &image, needs, list, 3, seed)?;
    println!(
        "functions{}: {} tried, {} compared in {} runs of {} steps, {} different instructions executed, {} mismatches",
        if needs.is_some() { "" } else { " with all registers" },
        d.functions,
        d.covered,
        d.runs_compared,
        d.steps_compared,
        d.instructions_covered,
        d.mismatches.len()
    );
    println!("runs discarded: {:?}", d.discarded);
    d.mismatches.iter().take(20).for_each(|m| println!("  {:#x} {}", m.0, m.1));
    let missed: Vec<_> = d.discarded.keys().filter(|k| k.starts_with("missed code")).collect();
    ensure!(missed.is_empty(), "the analysis is incomplete: {missed:?}");
    ensure!(d.mismatches.is_empty(), "native code and interpreter disagree");
    Ok(())
}

fn bench(elf_path: &str, rest: &[&str]) -> Result<()> {
    let every: usize = rest.first().map_or(Ok(8), |s| s.parse())?;
    let seed: u64 = rest.get(1).map_or(Ok(1), |s| s.parse())?;
    let (elf, analysis) = load(elf_path)?;
    let image = mech_codegen::compile(&elf, &analysis, true, |_| true)?;
    let list: Vec<u32> = analysis.functions.keys().copied().step_by(every.max(1)).collect();
    // Shorter runs measure the clock more than the code.
    let mut t = mech_validation::benchmark(&elf, &analysis, &image, &list, 1000, seed)?;
    ensure!(!t.is_empty(), "no run was long enough to time");
    let sum = |f: fn(&mech_validation::Timing) -> f64| t.iter().map(f).sum::<f64>();
    let (steps, slow, fast) = (sum(|x| x.1 as f64), sum(|x| x.2), sum(|x| x.3));
    println!(
        "{} runs of 1000 or more guest instructions, {steps} instructions in all, one thread, warm caches",
        t.len()
    );
    println!(
        "interpreter {:.3} guest instructions per ns, native {:.3}, ratio {:.1}",
        steps / slow,
        steps / fast,
        slow / fast
    );
    t.sort_by(|a, b| (a.1 as f64 / a.3).total_cmp(&(b.1 as f64 / b.3)));
    let rate = |n: usize| t[n].1 as f64 / t[n].3;
    println!(
        "native per run: slowest {:.2}, median {:.2}, fastest {:.2}",
        rate(0),
        rate(t.len() / 2),
        rate(t.len() - 1)
    );
    for x in t.iter().take(5) {
        println!("  {:#x}: {} instructions, native {:.0} ns, interpreter {:.0} ns", x.0, x.1, x.3, x.2);
    }
    Ok(())
}

/// Links firmware modules into the executable and says how well their code was understood.
fn link(elf_path: &str, prx: &[&str]) -> Result<()> {
    let prx = prx.iter().map(std::fs::read).collect::<std::io::Result<Vec<_>>>()?;
    let l = mech_elf::prx::link(Elf::parse(std::fs::read(elf_path)?)?, &prx)?;
    let a = analyze(&l.elf, &l.imports);
    for m in &l.modules {
        let inside = |p: u32| (m.base..m.end).contains(&p);
        let f: Vec<_> = a.functions.values().filter(|f| inside(f.start)).collect();
        let unknown: Vec<_> = f
            .iter()
            .flat_map(|f| &f.exits)
            .filter_map(|e| if let Exit::Unknown(p) = e { Some(p) } else { None })
            .collect();
        let bad: usize = f.iter().map(|f| f.undecodable.len()).sum();
        println!("{} at {:#x}..{:#x}, toc {:#x}, start {:x?}", m.name, m.base, m.end, m.toc, m.start);
        println!("  {} functions, {bad} undecodable, unknown jumps {unknown:x?}", f.len());
        for f in f.iter().filter(|f| !f.undecodable.is_empty()).take(5) {
            println!("    {:#x}: {:x?}", f.start, &f.undecodable[..f.undecodable.len().min(4)]);
        }
    }
    println!("{} imports left to the runtime", l.imports.len());
    let image = mech_codegen::compile(&l.elf, &a, true, |_| true)?;
    println!("{} of {} functions compiled; {:?}", image.stats.compiled, image.stats.functions, image.stats.failed);
    Ok(())
}
