//! Common types and traits for the ff-* crate family.
//!
//! This crate provides shared abstractions used across all ff-* crates,
//! particularly for memory management and buffer pooling.

#![warn(missing_docs)]

mod pool;

pub use pool::{FramePool, PooledBuffer, VecPool};

/// This crate's README, run as doctests so its example cannot fall out of step with the API.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
