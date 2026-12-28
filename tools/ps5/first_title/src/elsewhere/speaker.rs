//! Stands for the sound output in the test on a PC, which has none.
use super::Shared;
pub fn open() -> anyhow::Result<((), Shared)> {
    anyhow::bail!("only on the console")
}
