//! What only macOS does in this way: it says which file is which, what happens in the folders, and who
//! may read a file.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::{self, File},
    io::{self, ErrorKind},
    mem,
    os::{
        fd::{AsFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
#[cfg(debug_assertions)]
use std::{env, sync::LazyLock};

use engine::{FileId, UNFINISHED};
use exacl::AclEntry;
use fsevents::Stream;
use rustix::{
    fs::{
        AtFlags, Dir, Mode, OFlags, Stat, XattrFlags, fcntl_fullfsync, fgetxattr, fgetxattr_query,
        flistxattr, flistxattr_query, fsetxattr, fstat, fstatfs, fsync, getpath, getxattr,
        getxattr_query, linkat, openat, stat, statat, unlinkat,
    },
    io::Errno,
    time::{ClockId, clock_gettime},
};
use unicode_normalization::UnicodeNormalization;

use super::{Event, Found, MOUNTED, PARTIAL, Reason, Time, entries, mounted_key, open_folder};
use crate::keys::Key;

/// The disk takes `a` and `A` for the same name, or at least the two ways to write an `ä`.
pub(super) const TAKES_SIMILAR_NAMES: bool = true;

/// What the Finder writes into folders: how it shows them, and their picture.
pub(super) const FINDER_FILES: &[&str] = &[".DS_Store", "Icon\r"];
pub(super) const HAS_FINDER: bool = true;

/// Set for a file or folder whose content is elsewhere (`SF_DATALESS`). Whoever reads it waits until the
/// program that has it has brought it back.
const DATALESS: u32 = 0x4000_0000;

/// Where a file has its resource fork, which some old programs use for content.
const RESOURCE_FORK: &str = "com.apple.ResourceFork";

/// What only the system may write, whenever it likes: which program made a file, and which may open it.
const SYSTEM_ATTRIBUTES: [&[u8]; 2] = [b"com.apple.provenance", b"com.apple.macl"];

/// The files that a flush of the events creates in [`UNFINISHED`], with a number behind this.
const MARKER: &str = "flush-";

/// So often in a row the events are flushed because something has moved on. Then a program does that all the
/// time, and the scan has to look without them.
const FLUSHES: usize = 10;

/// How long the device does without events after a flush has failed. Each one can take ten seconds until then.
const DEAF: Duration = Duration::from_secs(600);

/// There is no event as long as a program that writes to a file has it open. So all are looked at now and
/// then. That takes some microseconds for each, and never more than about a hundredth of a processor.
pub(super) const PAUSE_PER_FILE: Option<Duration> = Some(Duration::from_millis(1));

/// What came into a folder while that was elsewhere has an event about that other place. So whenever a folder
/// moves, anything may have come with it.
pub(super) const EVENTS_NAME_PLACES: bool = true;

/// To hear of the last ones takes about 20 milliseconds. That is too long to do it for every file.
pub(super) const HAS_LATE_EVENTS: bool = true;

/// See [`has_older_date`].
pub(super) const KEYS_HAVE_DATES: bool = true;

/// How long the clock for the times of files may stand still.
const TICK: Time = 20_000_000;

/// Whether a sync may refuse the disk of `root`, although it was possible to look at it. [`Disk::of`] takes only
/// APFS, which can do everything.
pub(crate) fn may_refuse(_: &OwnedFd) -> io::Result<bool> {
    Ok(false)
}

/// The file system that the synced folder is on.
pub(super) struct Disk {
    pub device: i32,
}

impl Disk {
    pub fn of(root: &OwnedFd, path: &Path) -> io::Result<Self> {
        let kind = fstatfs(root)?.f_fstypename.map(|sign| sign as u8);
        let kind = String::from_utf8_lossy(&kind);
        let kind = kind.trim_end_matches('\0');
        if kind != "apfs" {
            let message = format!(
                "{path:?} is on a disk with {kind:?}. Only APFS can say which file is which and swap two \
                 of them"
            );
            return Err(io::Error::new(ErrorKind::Unsupported, message));
        }
        Dir::read_from(root)
            .and_then(|mut entries| entries.next().transpose())
            .map_err(explain)?;
        let path = path.canonicalize()?;
        for folder in path.ancestors() {
            if let Some(program) = program_of(folder) {
                let message = format!(
                    "{program} syncs {folder:?} already. Two programs that sync the same files would \
                     undo what the other one does"
                );
                return Err(io::Error::new(ErrorKind::Unsupported, message));
            }
        }
        Ok(Self {
            device: fstat(root)?.st_dev,
        })
    }

    /// The key of `name` in `folder`, which looks like `stat`. `None` if there is nothing any more.
    pub fn key(&self, _: &OwnedFd, _: &OsStr, stat: &Stat) -> io::Result<Option<Key>> {
        Ok(Some(match stat.st_dev == self.device {
            true => key(stat),
            false => mounted_key(stat),
        }))
    }
}

/// APFS counts the numbers up and never uses one again, unless the whole disk goes back to an older state. Then
/// a new file has another time of creation.
fn key(stat: &Stat) -> Key {
    let key = [
        stat.st_ino.to_le_bytes(),
        stat.st_birthtime.to_le_bytes(),
        if super::breaks("nanoseconds") { 0_i64 } else { stat.st_birthtime_nsec }.to_le_bytes(),
    ];
    key.concat().into()
}

/// The number in a key, and the time of creation. `None` for what is on another disk.
fn parts_of(key: &Key) -> Option<(u64, [i64; 2])> {
    let (&[number, seconds, nanoseconds], []) = key.as_chunks() else {
        return None;
    };
    let date = [seconds, nanoseconds].map(i64::from_le_bytes);
    (!key.starts_with(MOUNTED)).then_some((u64::from_le_bytes(number), date))
}

/// Whether two keys differ only in the time of creation, and `new` has the earlier one. That goes back too if
/// a program gives a file an older date, but never forward.
pub(crate) fn has_older_date(old: &Key, new: &Key) -> bool {
    let (Some((number, before)), Some((other, now))) = (parts_of(old), parts_of(new)) else {
        return false;
    };
    number == other && now < before
}

/// What of a key no program can change.
pub(crate) fn lasting(key: &Key) -> &[u8] {
    match parts_of(key) {
        Some((number, _)) => &key[..size_of_val(&number)],
        None => key,
    }
}

/// Fails if somebody would have to bring back first what is in `folder`.
pub(super) fn key_of(folder: &OwnedFd) -> io::Result<Key> {
    let stat = fstat(folder)?;
    check_is_here(&stat)?;
    Ok(key(&stat))
}

/// The same for the folder by which the synced one is recognised. The first folders on two disks can have
/// the same number, but not together with the time when they were created.
pub(super) fn mark_of(folder: &OwnedFd) -> io::Result<Key> {
    Ok(key(&fstat(folder)?))
}

/// The other program that syncs what is in `folder`, by what it leaves there.
fn program_of(folder: &Path) -> Option<&'static str> {
    if folder.ends_with("Library/CloudStorage") {
        return Some("a cloud program");
    }
    // The second one is on the desktop and the documents if they are in iCloud.
    let has = |name: &str| getxattr(folder, name, &mut [0; 1024][..]).is_ok();
    if folder.ends_with("Library/Mobile Documents") || has("com.apple.icloud.desktop") {
        return Some("iCloud");
    }
    if has("com.apple.file-provider-domain-id") {
        return Some("a cloud program");
    }
    fs::read_dir(folder).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name();
        let name = name.to_str()?;
        let is_database = name.starts_with(".sync_") || name.starts_with("._sync_");
        if is_database && name.ends_with(".db") || name == ".nextcloudsync.log" {
            return Some("Nextcloud");
        }
        // The home folder has a folder `.dropbox`, which is something else.
        let is_dropbox = name == ".dropbox.cache"
            || name == ".dropbox" && entry.file_type().is_ok_and(|it| it.is_file());
        is_dropbox.then_some("Dropbox")
    })
}

/// What to do if the system does not let us into the synced folder.
pub(super) fn explain(error: Errno) -> io::Error {
    if error != Errno::PERM {
        return error.into();
    }
    let message = "macOS does not let this program into the folder. That can be allowed in the System \
                   Settings, under Privacy & Security, Files & Folders";
    io::Error::new(ErrorKind::PermissionDenied, message)
}

/// Whether the content is elsewhere, and reading it would bring it back.
pub(super) fn is_placeholder(stat: &Stat) -> bool {
    #[cfg(debug_assertions)]
    if stat.st_flags & *TEST_FLAG != 0 {
        return true;
    }
    stat.st_flags & DATALESS != 0
}

/// In a test, `LAGUNE_DATALESS` is one more flag for that, because nobody else can set the real one.
#[cfg(debug_assertions)]
static TEST_FLAG: LazyLock<u32> = LazyLock::new(|| {
    let flag = env::var("LAGUNE_DATALESS").ok();
    flag.and_then(|flag| flag.parse().ok()).unwrap_or(0)
});

/// Fails for `name` in `folder` if [`is_placeholder`].
pub(super) fn check_before_opening(folder: &OwnedFd, name: &OsStr) -> io::Result<()> {
    match statat(folder, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => check_is_here(&stat),
        Err(_) => Ok(()), // Opening it says why.
    }
}

fn check_is_here(stat: &Stat) -> io::Result<()> {
    if is_placeholder(stat) {
        return Err(io::Error::other(Reason::Placeholder.to_string()));
    }
    Ok(())
}

/// Where the system says what happens in the folders.
pub(super) struct Events {
    /// `None` if it does not. Several threads look at the folder at once, but only one of them ever uses this.
    stream: Option<Mutex<Stream>>,
    /// What it said, but nobody has read yet.
    waiting: Vec<Event>,
    /// Something may have happened that the stream does not have yet.
    is_behind: AtomicBool,
    /// How often the stream was flushed since there was nothing to read.
    flushes: usize,
    /// When a flush failed for the last time.
    failed: Option<Instant>,
}

impl Events {
    pub fn new() -> Self {
        Self {
            stream: None,
            waiting: Vec::new(),
            is_behind: AtomicBool::new(true),
            flushes: 0,
            failed: None,
        }
    }

    /// Returns when something has happened, or after `timeout`. Says whether something may have
    /// happened. What is ignored does not count.
    pub fn wait(&mut self, timeout: Duration, found: &Found) -> bool {
        let start = Instant::now();
        while self.waiting.is_empty() {
            let left = timeout.saturating_sub(start.elapsed());
            let Some(stream) = &mut self.stream else {
                thread::sleep(left);
                return false;
            };
            let heard = stream.get_mut().expect("nobody locks it").wait(left);
            self.note(&heard, found);
            if left.is_zero() {
                break;
            }
        }
        !self.waiting.is_empty()
    }

    /// Makes the system say from now on what happens in `folder`. One stream is enough for all of them,
    /// and it starts with the synced folder itself. False if there is none.
    pub fn watch(&mut self, folder: &OwnedFd, id: FileId, only_looks: bool) -> bool {
        // A flush creates a file.
        let is_possible = !only_looks && self.failed.is_none_or(|time| time.elapsed() >= DEAF);
        if id == FileId::ROOT && self.stream.is_none() && is_possible {
            self.stream = start(folder).ok().map(Mutex::new);
        }
        self.stream.is_some()
    }

    pub fn retain(&mut self, _: impl Fn(FileId) -> bool) {}

    /// What happened until now, or nothing.
    pub fn read(&mut self, found: &Found) -> io::Result<Vec<Event>> {
        if let Some(stream) = &mut self.stream {
            let stream = stream.get_mut().expect("nobody locks it");
            let mut is_lost = false;
            if mem::take(self.is_behind.get_mut()) {
                is_lost = self.flushes == FLUSHES;
                self.flushes += 1;
                if !is_lost && stream.flush().is_err() {
                    (is_lost, self.failed) = (true, Some(Instant::now()));
                }
            }
            let heard = stream.wait(Duration::ZERO);
            #[cfg(debug_assertions)]
            let heard = as_in_a_test(heard);
            self.note(&heard, found);
            if is_lost {
                self.lose();
            }
        }
        let read = mem::take(&mut self.waiting);
        if read.is_empty() {
            (*self.is_behind.get_mut(), self.flushes) = (true, 0);
        }
        Ok(read)
    }

    /// Something in the folder is gone, but maybe the system does not say so yet.
    pub fn wait_for_news(&self, _: &OwnedFd) {
        self.is_behind.store(true, Ordering::Relaxed);
    }

    /// Everything has to be read, and usually the stream starts again with that.
    fn lose(&mut self) {
        self.stream = None;
        self.waiting.push(Event::Dropped);
    }

    fn note(&mut self, heard: &[fsevents::Event], found: &Found) {
        let mut moved = BTreeSet::new();
        for event in heard {
            match event.kind {
                fsevents::Kind::HistoryDone => {}
                fsevents::Kind::Changed => {
                    let Some((id, name)) = place_of(&event.path, found) else {
                        continue;
                    };
                    let shown = name.and_then(OsStr::to_str);
                    let there = shown.and_then(|name| found.local.at(id, name));
                    // There is one event if a folder moves, and none about what is in it. Those from before
                    // have its old place. So nobody knows what happened in it.
                    let mut below = Vec::from_iter(if name.is_some() { there } else { Some(id) });
                    while let Some(id) = below.pop() {
                        if found.is_open(id) && moved.insert(id) {
                            below.extend(found.local.children(id).map(|(id, _)| id));
                        }
                    }
                    self.waiting.push(Event::In {
                        id,
                        name: name.map(OsStr::to_owned),
                        is_new: true,
                    });
                }
                _ => return self.lose(),
            }
        }
        self.waiting.extend(moved.into_iter().map(|id| Event::In {
            id,
            name: None,
            is_new: false,
        }));
    }
}

/// In a test, there is no event about the names that start with `LAGUNE_SILENT`. Of those that start with
/// `LAGUNE_DROPPED`, the system says only that it has dropped some.
#[cfg(debug_assertions)]
fn as_in_a_test(mut heard: Vec<fsevents::Event>) -> Vec<fsevents::Event> {
    let is_about = |event: &fsevents::Event, variable| {
        let name = event.path.file_name().unwrap_or_default();
        let start = env::var_os(variable);
        start.is_some_and(|start| name.as_bytes().starts_with(start.as_bytes()))
    };
    heard.retain(|event| !is_about(event, "LAGUNE_SILENT"));
    for event in &mut heard {
        if is_about(event, "LAGUNE_DROPPED") {
            event.kind = fsevents::Kind::Rescan;
        }
    }
    heard
}

/// The folder in which `path` is, and its name there. If a scan does not know one of the folders on the way,
/// it has to find that one first. `None` if it is in something that is not synced.
fn place_of<'a>(path: &'a Path, found: &Found) -> Option<(FileId, Option<&'a OsStr>)> {
    let mut names = path.iter();
    let mut id = FileId::ROOT;
    let Some(mut name) = names.next() else {
        return Some((id, None));
    };
    if name == UNFINISHED {
        return None;
    }
    for next in names {
        let Some(folder) = name.to_str().and_then(|name| found.local.at(id, name)) else {
            break;
        };
        if !found.is_open(folder) {
            return None;
        }
        (id, name) = (folder, next);
    }
    Some((id, Some(name)))
}

fn start(root: &OwnedFd) -> io::Result<Stream> {
    // A process that was killed may have left some.
    if let Ok(unfinished) = open_folder(root, UNFINISHED) {
        for name in entries(&unfinished)? {
            if name.as_bytes().starts_with(MARKER.as_bytes()) {
                unlinkat(&unfinished, &*name, AtFlags::empty())?;
            }
        }
    }
    let path = getpath(root)?;
    let path = Path::new(OsStr::from_bytes(path.as_bytes()));
    Stream::start(path, &Path::new(UNFINISHED).join(MARKER), fsevents::now())
}

/// What time it is for the file system. A later change can get this time too, but never an earlier one.
pub(super) fn time(_: &OwnedFd) -> Option<Time> {
    let now = clock_gettime(ClockId::Realtime);
    Some(super::time(now.tv_sec, now.tv_nsec) - TICK)
}

/// Makes the system look again where `name` in `folder` is. If two files swap places while another program
/// renames one, it can be wrong about that, and then nobody can replace the file. A new link ends that.
pub(super) fn forget_names(folder: &OwnedFd, name: &str, unfinished: &OwnedFd) {
    if linkat(folder, name, unfinished, PARTIAL, AtFlags::empty()).is_ok() {
        // Otherwise the next scan does it.
        let _ = unlinkat(unfinished, PARTIAL, AtFlags::empty());
    }
}

/// In which folder the system has the file with this key now. `None` if it was deleted, or is nowhere where it
/// would be synced. The event about a move can come any time after the move itself. With
/// `may_be_older`, an earlier time of creation is no other file.
pub(super) fn folder_of(
    root: &OwnedFd,
    key: &Key,
    may_be_older: bool,
    found: &Found,
) -> io::Result<Option<FileId>> {
    let Some((number, _)) = parts_of(key) else {
        return Ok(None);
    };
    let place = PathBuf::from(format!("/.vol/{}/{number}", fstat(root)?.st_dev));
    let path = || {
        let stat = statat(root, &place, AtFlags::SYMLINK_NOFOLLOW)?;
        let now = self::key(&stat);
        let is_same = now == *key || may_be_older && has_older_date(key, &now);
        // Another program has taken it out of here if its content is elsewhere.
        if !is_same || is_placeholder(&stat) {
            return Ok(None);
        }
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        getpath(openat(root, &place, flags, Mode::empty())?).map(Some)
    };
    let path = match path() {
        Ok(Some(path)) => path,
        // The last one is for the trash, and for folders into which macOS does not let this program.
        Ok(None) | Err(Errno::NOENT | Errno::PERM) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let root = getpath(root)?;
    let [root, path] = [&root, &path].map(|path| Path::new(OsStr::from_bytes(path.as_bytes())));
    let place = path.strip_prefix(root).ok();
    let place = place.and_then(|path| place_of(path, found));
    let is_synced = |name: &OsStr| FINDER_FILES.iter().all(|file| name != *file);
    Ok(place.and_then(|(folder, name)| name.is_none_or(is_synced).then_some(folder)))
}

/// Whether the folder that is open here does not exist any more. Its own number of links does not say that.
pub(super) fn is_deleted(folder: &OwnedFd) -> Result<bool, Errno> {
    match stat(place(folder)?) {
        Err(Errno::NOENT) => Ok(true),
        result => result.map(|_| false),
    }
}

/// Makes sure that [`sync_disk`] includes the bytes of a file that a scan has just read.
pub(super) fn sync_read(file: &File) -> Result<(), Errno> {
    fsync(file)
}

/// Returns when everything on the disk of `root` survives a power failure, except for bytes that nobody
/// read. The disk writes all names and dates together, and what is still in its memory.
pub(super) fn sync_disk(root: &OwnedFd) -> Result<(), Errno> {
    fcntl_fullfsync(root)
}

pub(super) type Acl = Vec<AclEntry>;

/// The access control list of `file`. Empty if there is none.
pub(super) fn acl(file: &File) -> io::Result<Acl> {
    exacl::getfacl(place(file)?, None)
}

pub(super) fn set_acl(file: impl AsFd, acl: &[AclEntry]) -> io::Result<()> {
    exacl::setfacl(&[place(file)?], acl, None)
}

/// The extended attributes of a file, such as its tags in the Finder and its resource fork.
pub(super) type Attributes = BTreeMap<Vec<u8>, Vec<u8>>;

pub(super) fn attributes(file: &File) -> Result<Attributes, Errno> {
    let mut names = vec![0; flistxattr_query(file)?];
    let len = flistxattr(file, &mut names[..])?;
    let names = names[..len].split(|&byte| byte == 0);
    let names = names.filter(|name| !name.is_empty() && !SYSTEM_ATTRIBUTES.contains(name));
    let attributes = names.map(|name| {
        let mut value = vec![0; fgetxattr_query(file, name)?];
        let len = fgetxattr(file, name, &mut value[..])?;
        value.truncate(len);
        Ok((name.to_vec(), value))
    });
    attributes.collect()
}

pub(super) fn set_attributes(file: &File, attributes: &Attributes) -> Result<(), Errno> {
    for (name, value) in attributes {
        match fsetxattr(file, &**name, value, XattrFlags::empty()) {
            // There are more that only the system may write.
            Err(Errno::PERM) => {}
            result => result?,
        }
    }
    Ok(())
}

/// Whether a file, which looks like `stat`, has content beside its bytes.
pub(super) fn has_resource_fork(stat: &Stat) -> bool {
    let place = format!("/.vol/{}/{}", stat.st_dev, stat.st_ino);
    getxattr_query(place, RESOURCE_FORK).is_ok_and(|len| len > 0)
}

/// `text` with one sign for every `ä`, and not an `a` with dots.
pub(super) fn composed(text: &str) -> String {
    text.nfc().collect()
}

/// Where the system has this file by its number. By its name, it could be another one by now.
fn place(file: impl AsFd) -> Result<PathBuf, Errno> {
    let stat = fstat(file)?;
    Ok(format!("/.vol/{}/{}", stat.st_dev, stat.st_ino).into())
}

/// A new folder gets the access control list of the one that it is in, whatever its mode says.
pub(super) fn make_private(folder: &OwnedFd) -> io::Result<()> {
    set_acl(folder, &[])
}

/// Makes it possible to delete `name` in `folder`, whatever its access control list says.
pub(super) fn unprotect(folder: &OwnedFd, name: &str) -> io::Result<()> {
    let stat = statat(folder, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let place = format!("/.vol/{}/{}", stat.st_dev, stat.st_ino);
    exacl::setfacl(&[place], &[], None)
}
