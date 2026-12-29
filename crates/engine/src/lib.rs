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
/// Only for a review: the mistake that the engine makes on purpose.
pub static MISTAKE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// From 40 to 49 they only happen on a computer that went back.
pub static PAUSED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn makes(mistake: u32) -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    MISTAKE.load(Relaxed) == mistake && !(mistake / 10 == 4 && PAUSED.load(Relaxed))
}

pub use map::Map;
pub use merge::{Aside, Held, Record, Synced, merge, with_ignored};
pub use plan::{batch_len, plan};
pub use scan::Scan;
pub use tree::{Content, Error, FileId, Kind, Node, Op, Tree};
