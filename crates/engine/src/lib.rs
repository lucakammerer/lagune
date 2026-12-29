//! Sync engine: compares the remote, local and last synced trees and derives operations.
#![no_std]

extern crate alloc;

mod foreign;
mod ignore;
mod map;
mod merge;
mod plan;
mod scan;
mod tree;

pub use foreign::{Repositories, UNFINISHED, is_never_synced};
pub use ignore::{IgnoreFiles, RULE_FILES, Rules, Said, Tracked};
pub use map::Map;
pub use merge::{Aside, Held, Record, Synced, merge, with_ignored};
pub use plan::{batch_len, plan};
pub use scan::Scan;
pub use tree::{Content, Error, FileId, Kind, Node, Op, Tree};
