//! Talks to the servers for online play. This crate knows nothing of the game or its memory.

pub mod rpcn;
mod tls;

pub use tls::Certificate;
