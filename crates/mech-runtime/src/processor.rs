//! How much of the processor there is to use.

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
