//! What `lagune sync` says about the last sync, or the current one. It keeps that in a file beside the
//! state.

use std::{
    fs::{self, File},
    io::{self, ErrorKind},
    path::{self, Path, PathBuf},
    process,
    time::{Duration, Instant, SystemTime},
};

use client::{Change, Device, Error, RECENT, Why, running};
use serde::{Deserialize, Serialize};

/// How often it changes during a sync.
const INTERVAL: Duration = Duration::from_secs(1);

/// As long as this file is there, the sync is paused.
pub fn pause(state: &Path) -> PathBuf {
    state.join("paused")
}

/// The file. Its date is when the sync began that it is about.
fn path(state: &Path, number: i64) -> PathBuf {
    state.join(format!("{number}.status"))
}

/// The file whose date is when `lagune sync` last showed that it goes on.
fn alive(state: &Path) -> PathBuf {
    state.join("alive")
}

/// If this fails, nobody hears of it, which is what the file is for.
pub fn go_on(state: &Path) {
    let _ = File::create(alive(state)).and_then(|file| file.set_modified(SystemTime::now()));
}

/// A new process can have the number of the last one, and then what that said would seem to be from this one.
/// What it did stays known.
pub fn begin(state: &Path, number: i64) -> io::Result<()> {
    go_on(state);
    let path = path(state, number);
    let known: Known = serde_json::from_str(&fs::read_to_string(&path)?)?;
    let date = fs::metadata(&path)?.modified()?;
    let known = Known {
        process: 0,
        ..known
    };
    store(&path, &super::json(&known), date)
}

pub struct Status {
    path: PathBuf,
    folder: String,
    /// What was done before this process, the newest first.
    before: Vec<Change>,
    /// What is in the file, and since when.
    written: Option<(String, Instant)>,
}

/// What is in the file.
#[derive(Serialize, Deserialize)]
struct Known {
    /// The number of the process that wrote it.
    process: u32,
    folder: String,
    changes_left: usize,
    /// The sync has come to its end.
    is_over: bool,
    /// Why not everything was possible.
    reason: Option<Why>,
    not_synced: Vec<LeftOut>,
    recent: Vec<Change>,
}

#[derive(Serialize, Deserialize)]
struct LeftOut {
    path: String,
    #[serde(flatten)]
    why: Why,
}

/// For other programs. New versions may add something, but change nothing that is there.
#[derive(Serialize)]
pub struct All {
    state: &'static str,
    /// `lagune sync` runs, whatever `state` says.
    running: bool,
    /// Where the web app is.
    server: Option<String>,
    folder: Option<String>,
    /// How many seconds ago the sync began that this is about. What changed after that is not in it.
    age: Option<u64>,
    /// How many seconds ago `lagune sync` last showed that it goes on, if it runs. It does that every ten
    /// seconds, unless it is stopped or has been waiting for something for two minutes.
    silent: Option<u64>,
    /// None if nobody knows yet, because the folder is still being read.
    changes_left: Option<usize>,
    reason: Option<Why>,
    not_synced: Vec<LeftOut>,
    recent: Vec<Change>,
}

impl Status {
    /// For the device `number`.
    pub fn new(state: &Path, number: i64, folder: &Path) -> Self {
        let path = path(state, number);
        let before = fs::read_to_string(&path).ok();
        let before = before.and_then(|text| serde_json::from_str::<Known>(&text).ok());
        let folder = path::absolute(folder).unwrap_or(folder.into());
        Self {
            path,
            folder: folder.to_string_lossy().into(),
            before: before.map(|known| known.recent).unwrap_or_default(),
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
        let text = super::json(&self.known(device, result));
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
        store(&self.path, text, date)
    }

    fn known(&self, device: &Device, result: Option<&Result<(), Error>>) -> Known {
        let mut left_out: Vec<_> = device.folder().not_synced().collect();
        left_out.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        let problems = device.problems().clone().into_iter();
        let not_synced = problems.chain(left_out);
        let not_synced = not_synced.map(|(path, why)| LeftOut { path, why });
        let mut reason = match result {
            None | Some(Ok(()) | Err(Error::Paused)) => None,
            Some(Err(error)) => Some(Why::from(error)),
        };
        // It is about the first of these, and not about the whole folder.
        if let Some(why) = &mut reason
            && matches!(result, Some(Err(Error::Disk(_))))
            && !device.problems().is_empty()
        {
            why.code = "some".into();
        }
        Known {
            process: process::id(),
            folder: self.folder.clone(),
            changes_left: device.changes_left(),
            is_over: !matches!(result, None | Some(Err(Error::Paused))),
            reason,
            not_synced: not_synced.collect(),
            recent: device
                .recent()
                .chain(&self.before)
                .take(RECENT)
                .cloned()
                .collect(),
        }
    }
}

fn store(path: &Path, text: &str, date: SystemTime) -> io::Result<()> {
    let unfinished = path.with_extension("unfinished");
    fs::write(&unfinished, text)?;
    File::open(&unfinished)?.set_modified(date)?;
    fs::rename(unfinished, path)
}

impl Known {
    fn describe(&self) -> String {
        let mut text = match &self.reason {
            _ if !self.is_over => format!(
                "Not everything is synced yet. Changes left: {}\n",
                self.changes_left
            ),
            Some(Why { text, .. }) => format!("Not everything is synced: {text}\n"),
            None if self.not_synced.is_empty() => "Everything is synced.\n".into(),
            None => "Everything is synced, except for this:\n".into(),
        };
        for LeftOut { path, why } in &self.not_synced {
            text += &format!("  {path:?}: {}\n", why.text);
        }
        text
    }
}

/// What is in the file about the device `number`, and how old that is.
fn stored(state: &Path, number: i64) -> io::Result<Option<(Duration, String)>> {
    let file = match File::open(path(state, number)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    // Nobody knows if the clock was changed.
    let age = age(&file)?;
    Ok(Some((age, io::read_to_string(file)?)))
}

fn age(file: &File) -> io::Result<Duration> {
    Ok(file.metadata()?.modified()?.elapsed().unwrap_or_default())
}

/// What is known about the device `number`, whether it runs or not.
pub fn read(state: &Path, number: i64) -> io::Result<String> {
    let first = match (running(state)?.is_some(), pause(state).try_exists()?) {
        (true, false) => "`lagune sync` is running.",
        (false, false) => "`lagune sync` is not running, so nothing is synced now.",
        (true, true) => "`lagune sync` is running, but paused until `lagune resume`.",
        (false, true) => "`lagune sync` is not running, and it is paused until `lagune resume`.",
    };
    let Some((age, text)) = stored(state, number)? else {
        return Ok(format!(
            "{first} It has not finished its first look at the folder.\n"
        ));
    };
    // An earlier version wrote the sentences themselves.
    let text = serde_json::from_str::<Known>(&text).map_or(text, |known| known.describe());
    Ok(format!(
        "{first} This is how it was {} ago:\n{text}",
        in_words(age)
    ))
}

/// The same for other programs. `login` is the number of the device and its server.
pub fn read_all(state: &Path, login: Option<(i64, &str)>) -> io::Result<All> {
    let process = running(state)?;
    let stored = match login {
        Some((number, _)) => stored(state, number)?,
        None => None,
    };
    let silent = File::open(alive(state)).and_then(|file| age(&file)).ok();
    let known = stored.and_then(|(age, text)| Some((age, serde_json::from_str(&text).ok()?)));
    let (age, known): (_, Option<Known>) = known.unzip();
    // One that has just started still reads the folder, and what it will find is not in the file.
    let is_current = known.as_ref().map(|known| known.process) == process;
    let now = match (&known, process) {
        _ if login.is_none() => "signed_out",
        _ if pause(state).try_exists()? => "paused",
        (_, None) => "stopped",
        (Some(known), _) if is_current && known.is_over && known.reason.is_none() => "synced",
        (Some(known), _) if is_current && known.is_over => "failed",
        _ => "syncing",
    };
    let changes_left = known.as_ref().map(|known| known.changes_left);
    let folder = known.as_ref().map(|known| known.folder.clone());
    let (reason, not_synced, recent) = known.map_or_else(Default::default, |known| {
        (known.reason, known.not_synced, known.recent)
    });
    Ok(All {
        state: now,
        running: process.is_some(),
        server: login.map(|(_, server)| server.into()),
        folder,
        age: age.map(|age| age.as_secs()),
        silent: silent
            .filter(|_| process.is_some())
            .map(|time| time.as_secs()),
        changes_left: changes_left.filter(|_| is_current),
        reason,
        not_synced,
        recent,
    })
}

pub fn in_words(time: Duration) -> String {
    match time.as_secs() {
        seconds @ 0..120 => format!("{seconds} s"),
        seconds @ 120..7200 => format!("{} min", seconds / 60),
        seconds @ 7200..172_800 => format!("{} h", seconds / 3600),
        seconds => format!("{} days", seconds / 86_400),
    }
}
