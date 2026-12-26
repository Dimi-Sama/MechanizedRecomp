//! Turns PPU functions straight into native code with Cranelift. There is no generated source and no object file: the
//! result is one relocatable block of code and a table that says where each guest function starts in it.

pub mod effects;
pub mod needs;
pub mod program;
pub mod run;
pub mod spu;
pub mod stored;
pub mod translate;

pub use program::{Image, Stats, compile, compile_functions};
