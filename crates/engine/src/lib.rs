//! Sync engine: compares the remote, local and last synced trees and derives operations.
#![no_std]

extern crate alloc;

mod tree;

pub use tree::{Content, Error, FileId, Kind, Node, Tree};
