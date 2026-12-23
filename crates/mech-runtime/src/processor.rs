//! How much of the processor there is to use.

/// How many threads may prepare things in the background without getting in the way.
pub fn spare() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 4).clamp(1, 4))
}
