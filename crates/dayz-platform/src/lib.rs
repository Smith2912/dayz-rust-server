//! Reconstructed platform primitives, with evidence scoped per module.
//! This crate does not implement a server, script VM, or game protocol.

#[cfg(windows)]
pub mod cache_lock;

pub mod cache_retry;
