//! How much of the processor there is to use.

use std::path::Path;

/// Keep in step with mech_codegen::program::FEATURES, including for cached programs.
pub fn check() -> anyhow::Result<()> {
    macro_rules! require {
        ($($name:tt),*) => {
            ensure_features(&[$(($name, is_x86_feature_detected!($name))),*])
        }
    }
    require!("sse3", "ssse3", "sse4.1", "sse4.2", "popcnt", "avx", "avx2", "fma", "bmi1", "bmi2", "lzcnt")
}
fn ensure_features(features: &[(&str, bool)]) -> anyhow::Result<()> {
    let missing: Vec<_> = features.iter().filter_map(|&(name, ok)| (!ok).then_some(name)).collect();
    anyhow::ensure!(missing.is_empty(), "This CPU or OS lacks required x86-64 features: {}", missing.join(", "));
    Ok(())
}
#[test]
fn lists_only_missing_features() {
    let error = ensure_features(&[("avx2", true), ("fma", false), ("bmi2", false)]).unwrap_err();
    assert!(error.to_string().ends_with(": fma, bmi2"));
}

/// How many threads may prepare things in the background without getting in the way.
pub fn spare() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 4).clamp(1, 4))
}

/// Does long work on all threads of the processor. If that ended the program the last time, which `note` still says then,
/// it takes a quarter of them, and after that one: some computers make mistakes when all of them are busy, and this work is
/// often the hardest that they ever had to do.
pub fn gently<T: Send>(note: &Path, work: impl FnOnce() -> anyhow::Result<T> + Send) -> anyhow::Result<T> {
    let failed = std::fs::read_to_string(note).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0u32);
    // Where this cannot be written, every start is like the first.
    let _ = note.parent().map(std::fs::create_dir_all);
    let _ = std::fs::write(note, failed.saturating_add(1).to_string());
    let threads = threads_after(failed, std::thread::available_parallelism().map_or(1, |n| n.get()));
    if failed > 0 {
        eprintln!(
            "note: the preparation did not end the last {failed} times; now on {threads} threads, which takes longer"
        );
    }
    let done = rayon::ThreadPoolBuilder::new().num_threads(threads).build()?.install(work);
    let _ = std::fs::remove_file(note);
    done
}
fn threads_after(failed: u32, all: usize) -> usize {
    match failed {
        0 => all,
        1 => (all / 4).max(1),
        _ => 1,
    }
}
#[test]
fn work_that_ended_the_program_gets_fewer_threads() {
    let note = std::env::temp_dir().join(format!("mech-preparing-{}", std::process::id()));
    let threads = || gently(&note, || Ok(rayon::current_num_threads())).unwrap();
    let all = threads();
    assert!(!note.exists());
    let crash = || std::panic::catch_unwind(|| gently::<()>(&note, || panic!("on purpose"))).unwrap_err();
    crash();
    crash();
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "2");
    assert_eq!((threads(), threads()), (1, all));
    assert_eq!([0, 1, 2, 9].map(|n| threads_after(n, 16)), [16, 4, 1, 1]);
    assert_eq!(threads_after(1, 2), 1);
}
