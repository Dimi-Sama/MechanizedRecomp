//! Read-only access to PlayStation 3 disc images.
//!
//! Nothing here writes to an image, and nothing needs a full extraction: files are read in place through
//! [`DiscFile`], which stitches ISO 9660 multi-extent files back together.

pub mod bhd5;
pub mod game_files;
pub mod iso;
pub mod pack;
pub mod sfo;

pub use iso::{Disc, DiscFile, Entry, Region};
