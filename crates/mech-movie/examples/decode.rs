//! `decode <movie> [output]`: decodes a whole movie and says how long it took. The output gets the planes of every
//! picture one after the other, for comparing with another decoder.
use std::io::Write;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let file = args.next().expect("a movie");
    let mut out = args.next().map(std::fs::File::create).transpose()?.map(std::io::BufWriter::new);
    let mut m = mech_movie::Movie::open(Box::new(std::io::BufReader::new(std::fs::File::open(&file)?)))?;
    let start = std::time::Instant::now();
    let (mut n, mut samples) = (0, 0);
    while let Some(p) = m.picture()? {
        n += 1;
        samples += m.samples(usize::MAX / 16).len();
        if let Some(o) = &mut out {
            p.planes.iter().try_for_each(|p| o.write_all(p))?;
        }
    }
    let channels = m.sound.map_or(1, |s| s.channels);
    println!(
        "{file}: {n} pictures {:?}, {:?} with {} samples, starts {:?}, {:.2} ms per picture",
        m.format(),
        m.sound,
        samples / channels,
        m.starts(),
        start.elapsed().as_secs_f64() * 1e3 / n as f64
    );
    Ok(())
}
