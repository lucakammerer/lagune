//! Sync engine: compares the remote, local and last synced trees and derives operations.
#![no_std]

extern crate alloc;

mod merge;
mod plan;
mod tree;

pub use merge::{Aside, Synced, merge};
pub use plan::{batch_len, plan};
pub use tree::{Content, Error, FileId, Kind, Node, Op, Tree};
