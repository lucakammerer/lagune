//! The calls with which the client changes a disk. In a build for tests, any of them can fail or end the
//! process. On Linux `strace` can do that too, but macOS has nothing like it.

use std::os::fd::AsFd;

#[cfg(target_os = "macos")]
use rustix::fs::fcntl_fullfsync as sync;
#[cfg(not(target_os = "macos"))]
use rustix::fs::fsync as sync;
use rustix::{
    fs::{self, AtFlags, Mode, RenameFlags},
    io::Errno,
    path::Arg,
};

/// Called before each of them.
#[cfg(not(debug_assertions))]
pub(crate) fn step() -> Result<(), Errno> {
    Ok(())
}

/// Called before each of them. `LAGUNE_STEP` says what happens there: `kill` or `full`, a space, and the
/// number of the call.
#[cfg(debug_assertions)]
pub(crate) fn step() -> Result<(), Errno> {
    use std::{
        env, process,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use rustix::process::{Signal, getpid, kill_process};

    static NUMBER: AtomicUsize = AtomicUsize::new(1);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed).to_string();
    let step = env::var("LAGUNE_STEP").unwrap_or_default();
    match step.split_once(' ') {
        Some(("full", at)) if at == number => Err(Errno::NOSPC),
        Some(("kill", at)) if at == number => {
            let _ = kill_process(getpid(), Signal::KILL);
            process::abort()
        }
        _ => Ok(()),
    }
}

/// When this returns, what happened in this file or folder survives a power failure. On macOS `fsync` alone
/// leaves it in the memory of the disk.
pub(crate) fn fsync(file: impl AsFd) -> Result<(), Errno> {
    step()?;
    sync(file)
}

pub(crate) fn mkdirat(folder: impl AsFd, name: impl Arg, mode: Mode) -> Result<(), Errno> {
    step()?;
    fs::mkdirat(folder, name, mode)
}

pub(crate) fn renameat(
    from: impl AsFd,
    old: impl Arg,
    to: impl AsFd,
    new: impl Arg,
) -> Result<(), Errno> {
    step()?;
    fs::renameat(from, old, to, new)
}

pub(crate) fn renameat_with(
    from: impl AsFd,
    old: impl Arg,
    to: impl AsFd,
    new: impl Arg,
    flags: RenameFlags,
) -> Result<(), Errno> {
    step()?;
    fs::renameat_with(from, old, to, new, flags)
}

pub(crate) fn unlinkat(folder: impl AsFd, name: impl Arg, flags: AtFlags) -> Result<(), Errno> {
    step()?;
    fs::unlinkat(folder, name, flags)
}
