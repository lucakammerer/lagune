//! What only macOS does in this way: it says which file is which, what happens in the folders, and who
//! may read a file.

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, ErrorKind},
    os::fd::{AsFd, OwnedFd},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use engine::FileId;
use exacl::AclEntry;
use rustix::{
    fs::{AtFlags, Dir, Stat, fcntl_fullfsync, fstat, fstatfs, fsync, getxattr, statat},
    io::Errno,
    time::{ClockId, clock_gettime},
};

use super::{Event, Reason, Time, mounted_key};
use crate::keys::Key;

/// The disk takes `a` and `A` for the same name, or at least the two ways to write an `ä`.
pub(super) const TAKES_SIMILAR_NAMES: bool = true;

/// What the Finder writes into folders: how it shows them, and their picture.
pub(super) const FINDER_FILES: &[&str] = &[".DS_Store", "Icon\r"];

/// Set for a file or folder whose content is elsewhere (`SF_DATALESS`). Whoever reads it waits until the
/// program that has it has brought it back.
const DATALESS: u32 = 0x4000_0000;

/// How long the clock for the times of files may stand still.
const TICK: Time = 20_000_000;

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

/// APFS never uses a number again.
fn key(stat: &Stat) -> Key {
    stat.st_ino.to_le_bytes().into()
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
    let stat = fstat(folder)?;
    let mark = [
        stat.st_ino.to_le_bytes(),
        stat.st_birthtime.to_le_bytes(),
        stat.st_birthtime_nsec.to_le_bytes(),
    ];
    Ok(mark.concat().into())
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
    stat.st_flags & DATALESS != 0
}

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

/// Where the system says what happens in the folders. It does not yet, so every scan looks at everything.
pub(super) struct Events;

impl Events {
    pub fn new() -> Self {
        Self
    }

    /// Returns when something has happened, or after `timeout`. Says whether something may have
    /// happened.
    pub fn wait(&self, timeout: Duration) -> bool {
        thread::sleep(timeout);
        false
    }

    pub fn watch(&mut self, _: &OwnedFd, _: FileId) -> bool {
        false
    }

    pub fn retain(&mut self, _: impl Fn(FileId) -> bool) {}

    pub fn read(&self) -> io::Result<Vec<Event>> {
        Ok(Vec::new())
    }
}

/// Something in `folder` is gone, but maybe the system does not say so yet.
pub(super) fn wait_for_event(_: &OwnedFd) {}

/// What time it is for the file system. A later change can get this time too, but never an earlier one.
pub(super) fn time(_: &OwnedFd) -> Option<Time> {
    let now = clock_gettime(ClockId::Realtime);
    Some(super::time(now.tv_sec, now.tv_nsec) - TICK)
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

/// Where the system has this file by its number. By its name, it could be another one by now.
fn place(file: impl AsFd) -> Result<PathBuf, Errno> {
    let stat = fstat(file)?;
    Ok(format!("/.vol/{}/{}", stat.st_dev, stat.st_ino).into())
}

/// A new folder gets the access control list of the one that it is in, whatever its mode says.
pub(super) fn make_private(folder: &OwnedFd) -> io::Result<()> {
    set_acl(folder, &[])
}
