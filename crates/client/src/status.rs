//! What the user can ask about the sync at any time. `client sync` keeps it in a file beside the state,
//! which only that process can open.

use std::{
    fs::{self, File},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use client::{Device, Error};
use rustix::{
    fs::{FlockOperation, fcntl_lock},
    io::Errno,
    process::{Flock, FlockType, fcntl_getlk},
};

/// How often it changes during a sync.
const INTERVAL: Duration = Duration::from_secs(1);

const LOCK: &str = "running";

/// Only one process can have this. It ends with the process.
pub fn lock(state: &Path) -> io::Result<File> {
    let mut options = File::options();
    let file = options.create(true).truncate(false).write(true);
    let file = file.open(state.join(LOCK))?;
    match fcntl_lock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(file),
        Err(Errno::ACCESS | Errno::AGAIN) => {
            let message = "`client sync` is running already";
            Err(io::Error::new(ErrorKind::WouldBlock, message))
        }
        Err(error) => Err(error.into()),
    }
}

/// Only looks, so it is never in the way of a process that wants the lock.
fn is_locked(state: &Path) -> io::Result<bool> {
    match File::open(state.join(LOCK)) {
        Ok(file) => Ok(fcntl_getlk(&file, &Flock::from(FlockType::WriteLock))?.is_some()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// As long as this file is there, the sync is paused.
pub fn pause(state: &Path) -> PathBuf {
    state.join("paused")
}

/// The file. Its date is when the sync began that it is about.
fn path(state: &Path, number: i64) -> PathBuf {
    state.join(format!("{number}.status"))
}

pub struct Status {
    path: PathBuf,
    /// What is in the file, and since when.
    written: Option<(String, Instant)>,
}

impl Status {
    /// For the device `number`.
    pub fn new(state: &Path, number: i64) -> Self {
        Self {
            path: path(state, number),
            written: None,
        }
    }

    /// `result` is that of the last sync, or none during a sync. A pause between two syncs changes
    /// nothing about what is known.
    pub fn update(&mut self, device: &Device, result: Option<&Result<(), Error>>) {
        let is_new = |(_, since): &(String, Instant)| since.elapsed() < INTERVAL;
        let is_over = device.changes_left() == 0;
        let is_enough = match result {
            None => is_over || self.written.as_ref().is_some_and(is_new),
            Some(Err(Error::Paused)) => is_over,
            Some(_) => false,
        };
        if is_enough {
            return;
        }
        let text = describe(device, result);
        let old = self.written.take().filter(|(old, _)| *old == text);
        // If this fails, for example because the disk is full, the sync goes on. The age of what is in
        // the file shows that.
        if self.store(&text, old.is_some(), device.began()).is_ok() {
            self.written = Some((text, Instant::now()));
        }
    }

    fn store(&self, text: &str, is_there: bool, date: SystemTime) -> io::Result<()> {
        if is_there {
            return File::open(&self.path)?.set_modified(date);
        }
        let unfinished = self.path.with_extension("unfinished");
        fs::write(&unfinished, text)?;
        File::open(&unfinished)?.set_modified(date)?;
        fs::rename(unfinished, &self.path)
    }
}

fn describe(device: &Device, result: Option<&Result<(), Error>>) -> String {
    let mut left_out: Vec<_> = device.folder().not_synced().collect();
    left_out.sort_unstable();
    let mut text = match result {
        None | Some(Err(Error::Paused)) => format!(
            "Not everything is synced yet. Changes left: {}\n",
            device.changes_left()
        ),
        Some(Err(error)) => format!("Not everything is synced: {error}\n"),
        Some(Ok(())) if left_out.is_empty() && device.problems().is_empty() => {
            "Everything is synced.\n".into()
        }
        Some(Ok(())) => "Everything is synced, except for this:\n".into(),
    };
    let left_out = left_out.iter().map(|(path, reason)| (path, reason));
    for (path, reason) in device.problems().iter().chain(left_out) {
        text += &format!("  {path:?}: {reason}\n");
    }
    text
}

/// What is known about the device `number`, whether it runs or not.
pub fn read(state: &Path, number: i64) -> io::Result<String> {
    let first = match (is_locked(state)?, pause(state).try_exists()?) {
        (true, false) => "`client sync` is running.",
        (false, false) => "`client sync` is not running, so nothing is synced now.",
        (true, true) => "`client sync` is running, but paused until `client resume`.",
        (false, true) => "`client sync` is not running, and it is paused until `client resume`.",
    };
    let file = match File::open(path(state, number)) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(format!(
                "{first} It has not finished its first look at the folder.\n"
            ));
        }
        file => file?,
    };
    // Nobody knows if the clock was changed.
    let age = file.metadata()?.modified()?.elapsed().unwrap_or_default();
    let text = io::read_to_string(file)?;
    Ok(format!(
        "{first} This is how it was {} ago:\n{text}",
        in_words(age)
    ))
}

fn in_words(time: Duration) -> String {
    match time.as_secs() {
        seconds @ 0..120 => format!("{seconds} s"),
        seconds @ 120..7200 => format!("{} min", seconds / 60),
        seconds => format!("{} h", seconds / 3600),
    }
}
