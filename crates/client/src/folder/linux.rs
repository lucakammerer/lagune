//! What only Linux does in this way: it says which file is which, what happens in the folders, and who
//! may read a file.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::File,
    io::{self, ErrorKind},
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    thread,
    time::Duration,
};

use engine::FileId;
use name_to_handle_at::{AT_EMPTY_PATH, MountId, name_to_handle_at};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{
        Dir, FsWord, Mode, OFlags, Stat, XattrFlags, fgetxattr, fremovexattr, fsetxattr, fstat,
        fstatfs,
        inotify::{self, CreateFlags, ReadFlags, WatchFlags},
        openat, syncfs,
    },
    io::Errno,
};

use super::{Event, Found, Stamp, Time, mounted_key};
use crate::keys::Key;

/// `a` and `A` are two names.
pub(super) const TAKES_SIMILAR_NAMES: bool = false;

/// There is no Finder, so these are names like any other.
pub(super) const FINDER_FILES: &[&str] = &[];
pub(super) const HAS_FINDER: bool = false;

/// There is an event as soon as a program writes to a file.
pub(super) const PAUSE_PER_FILE: Option<Duration> = None;

/// They are about the folder itself, wherever it is.
pub(super) const EVENTS_NAME_PLACES: bool = false;

/// They are there as soon as something has happened.
pub(super) const HAS_LATE_EVENTS: bool = false;

/// No program can change what a handle has.
pub(super) const KEYS_HAVE_DATES: bool = false;

/// Disks that can swap two files: ext4, XFS, Btrfs, F2FS and the memory.
const CAN_SWAP: [FsWord; 5] = [0xef53, 0x5846_5342, 0x9123_683e, 0xf2f5_2010, 0x0102_1994];

/// Whether a sync may refuse the disk of `root`, although it was possible to look at it. Only trying it would
/// say that for sure.
pub(crate) fn may_refuse(root: &OwnedFd) -> io::Result<bool> {
    Ok(!CAN_SWAP.contains(&fstatfs(root)?.f_type))
}

/// The file system that the synced folder is on, and where that is mounted.
pub(super) struct Disk {
    pub device: u64,
    mount: MountId,
}

impl Disk {
    pub fn of(root: &OwnedFd, path: &Path) -> io::Result<Self> {
        let handle = name_to_handle_at(root, Path::new(""), AT_EMPTY_PATH);
        let (_, mount) = handle.map_err(|error| {
            let message = format!("the disk of {path:?} cannot say which file is which: {error}");
            io::Error::new(error.kind(), message)
        })?;
        Ok(Self {
            device: fstat(root)?.st_dev,
            mount,
        })
    }

    /// The key of `name` in `folder`, which looks like `stat`. `None` if there is nothing any more.
    pub fn key(&self, folder: &OwnedFd, name: &OsStr, stat: &Stat) -> io::Result<Option<Key>> {
        if stat.st_dev == self.device {
            match name_to_handle_at(folder, name.as_ref(), 0) {
                Ok((key, mount)) if mount == self.mount => return Ok(Some(key.handle.into())),
                Ok(_) => {} // From elsewhere on this disk, so it is only here while it is mounted.
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        Ok(Some(mounted_key(stat)))
    }
}

pub(super) fn key_of(folder: &OwnedFd) -> io::Result<Key> {
    Ok(name_to_handle_at(folder, Path::new(""), AT_EMPTY_PATH)?
        .0
        .handle
        .into())
}

/// The same for the folder by which the synced one is recognised.
pub(super) fn mark_of(folder: &OwnedFd) -> io::Result<Key> {
    key_of(folder)
}

/// Why the system does not let us into the synced folder.
pub(super) fn explain(error: Errno) -> io::Error {
    error.into()
}

/// Whether the content is elsewhere, and reading it would bring it back.
pub(super) fn is_placeholder(_: &Stat) -> bool {
    false
}

/// Fails for `name` in `folder` if [`is_placeholder`].
pub(super) fn check_before_opening(_: &OwnedFd, _: &OsStr) -> io::Result<()> {
    Ok(())
}

/// Where the system says what happens in the folders.
pub(super) struct Events {
    /// `None` if it does not.
    inotify: Option<OwnedFd>,
    /// The folder that each of these is about.
    watches: BTreeMap<i32, FileId>,
}

impl Events {
    pub fn new() -> Self {
        Self {
            inotify: inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).ok(),
            watches: BTreeMap::new(),
        }
    }

    /// Returns when something has happened, or after `timeout`. Says whether something may have
    /// happened.
    pub fn wait(&self, timeout: Duration, _: &Found) -> bool {
        let Some(inotify) = &self.inotify else {
            thread::sleep(timeout);
            return false;
        };
        let count = poll(
            &mut [PollFd::new(inotify, PollFlags::IN)],
            Timespec::try_from(timeout).ok().as_ref(),
        );
        // If this fails, the next scan just comes earlier.
        count != Ok(0)
    }

    /// Makes the system say from now on what happens in `folder`. False if it does not, for example
    /// because it does that only for a limited number of folders.
    pub fn watch(&mut self, folder: &OwnedFd, id: FileId, _: bool) -> bool {
        let flags = WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::MOVE;
        let flags = flags | WatchFlags::MODIFY | WatchFlags::ATTRIB;
        // By its name, it could be another one by now.
        let path = format!("/proc/self/fd/{}", folder.as_raw_fd());
        let inotify = self.inotify.as_ref();
        let watch = inotify.and_then(|inotify| inotify::add_watch(inotify, path, flags).ok());
        watch.is_some_and(|watch| {
            self.watches.insert(watch, id);
            true
        })
    }

    /// Watches only those folders any longer that `is_used` names.
    pub fn retain(&mut self, is_used: impl Fn(FileId) -> bool) {
        self.watches.retain(|&watch, id| {
            let is_used = is_used(*id);
            if !is_used && let Some(inotify) = &self.inotify {
                // This fails if the folder does not exist any more.
                let _ = inotify::remove_watch(inotify, watch);
            }
            is_used
        });
    }

    /// The next few. Empty if there is none for now.
    pub fn read(&self, _: &Found) -> io::Result<Vec<Event>> {
        let mut read = Vec::new();
        let Some(inotify) = &self.inotify else {
            return Ok(read);
        };
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(inotify, &mut buffer);
        loop {
            let event = match events.next() {
                Err(Errno::AGAIN) => return Ok(read),
                event => event?,
            };
            let flags = event.events();
            if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                read.push(Event::Dropped);
            }
            if let Some(&id) = self.watches.get(&event.wd()) {
                let name = event.file_name();
                read.push(Event::In {
                    id,
                    name: name.map(|name| OsStr::from_bytes(name.to_bytes()).to_owned()),
                    is_new: flags.intersects(ReadFlags::CREATE | ReadFlags::MOVED_TO),
                });
            }
            // Nothing read has to mean that nothing waits. These may all be of watches that ended.
            if events.is_buffer_empty() && !read.is_empty() {
                return Ok(read);
            }
        }
    }

    /// Something in `folder` is gone, but maybe the system does not say so yet. It holds a lock from the
    /// change until the event is there, and whoever reads the folder has to wait for that.
    pub fn wait_for_news(&self, folder: &OwnedFd) {
        if let Ok(mut entries) = Dir::read_from(folder) {
            entries.next();
        }
    }
}

/// What time it is for the file system. Its clock stands still for some milliseconds or more, so
/// a later change can get this time too, but never an earlier one. `None` if it does not say.
pub(super) fn time(root: &OwnedFd) -> Option<Time> {
    // This file has no name and disappears at once.
    let flags = OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC;
    let file = openat(root, ".", flags, Mode::empty()).ok()?;
    Some(Stamp::of(&fstat(&file).ok()?).changed)
}

/// Linux never takes the name of one file for that of another one.
pub(super) fn forget_names(_: &OwnedFd, _: &str, _: &OwnedFd) {}

/// In which folder a missing file is now. Nobody has to ask, see [`Events::wait_for_news`].
pub(super) fn folder_of(_: &OwnedFd, _: &Key, _: bool, _: &Found) -> io::Result<Option<FileId>> {
    Ok(None)
}

/// See [`KEYS_HAVE_DATES`].
pub(crate) fn has_older_date(_: &Key, _: &Key) -> bool {
    false
}

/// What of a key no program can change, here all of it.
pub(crate) fn lasting(key: &Key) -> &[u8] {
    key
}

/// Whether the folder that is open here does not exist any more.
pub(super) fn is_deleted(folder: &OwnedFd) -> Result<bool, Errno> {
    Ok(fstat(folder)?.st_nlink == 0)
}

/// Makes sure that [`sync_disk`] includes the bytes of a file that a scan has just read. It does anyway.
pub(super) fn sync_read(_: &File) -> Result<(), Errno> {
    Ok(())
}

/// Returns when everything on the disk of `root` survives a power failure.
pub(super) fn sync_disk(root: &OwnedFd) -> Result<(), Errno> {
    syncfs(root)
}

/// Where Linux has the rights of single users and groups.
const ACL: &str = "system.posix_acl_access";

pub(super) type Acl = Vec<u8>;

/// The access control list of `file`. Empty if there is none.
pub(super) fn acl(file: &File) -> Result<Acl, Errno> {
    let mut acl = vec![0; 1 << 16]; // It cannot be larger.
    let len = match fgetxattr(file, ACL, &mut acl[..]) {
        Err(Errno::NODATA | Errno::OPNOTSUPP) => 0,
        len => len?,
    };
    acl.truncate(len);
    Ok(acl)
}

pub(super) fn set_acl(file: &File, acl: &[u8]) -> Result<(), Errno> {
    if !acl.is_empty() {
        return fsetxattr(file, ACL, acl, XattrFlags::empty());
    }
    // It may have got one from the folder in which it was created.
    match fremovexattr(file, ACL) {
        Err(Errno::NODATA | Errno::OPNOTSUPP) => Ok(()),
        result => result,
    }
}

/// Extended attributes are not kept here.
#[derive(PartialEq, Eq)]
#[derive(Clone)]
pub(super) struct Attributes;

pub(super) fn attributes(_: &File) -> io::Result<Attributes> {
    Ok(Attributes)
}

pub(super) fn set_attributes(_: &File, _: &Attributes) -> io::Result<()> {
    Ok(())
}

/// Only macOS has them.
pub(super) fn has_resource_fork(_: &Stat) -> bool {
    false
}

/// Only for disks with [`TAKES_SIMILAR_NAMES`].
pub(super) fn composed(text: &str) -> String {
    text.into()
}

/// Nobody else may look into a folder with the mode for that, whatever the one that it is in says.
pub(super) fn make_private(_: &OwnedFd) -> io::Result<()> {
    Ok(())
}

/// Whoever may change a folder may delete what is in it.
pub(super) fn unprotect(_: &OwnedFd, _: &str) -> io::Result<()> {
    Err(Errno::ACCESS.into())
}
