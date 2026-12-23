//! What a PPU executable contains: its functions, how control leaves them, and which instructions they use.

pub mod functions;
pub mod matching;

pub use functions::{Analysis, Exit, Function, analyze};
