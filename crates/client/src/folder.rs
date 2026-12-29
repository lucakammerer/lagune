//! The synced folder on a disk of Linux.

use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs::File,
    io::{self, ErrorKind, Read, Seek},
    iter,
    mem::{self, MaybeUninit},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Duration,
};

use engine::{
    Content, FileId, IgnoreFiles, Kind, Map, Node, Op, RULE_FILES, Rules, Scan, Synced, Tracked,
    Tree, UNFINISHED,
};
use name_to_handle_at::{AT_EMPTY_PATH, MountId, name_to_handle_at};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{
        Access, AtFlags, CWD, Dir, FileType, FlockOperation, Gid, Mode, OFlags, RenameFlags, Stat,
        XattrFlags, accessat, fchmod, fchown, fgetxattr, flock, fremovexattr, fsetxattr, fstat,
        fsync,
        inotify::{self, CreateFlags, ReadFlags, WatchFlags},
        mkdirat, openat, renameat_with, statat, syncfs, unlinkat,
    },
    io::Errno,
    path::Arg,
};

use crate::keys::{Changes, Key, Keys};

/// What this program is still making, in [`UNFINISHED`]. Its user has never seen it.
const PARTIAL: &str = "partial";
/// Where the old version of a file is until it is deleted, in that folder too. It has its name.
const COMPLETE: &str = "complete";
/// Where the user finds what nobody can assign after the process was killed.
const RECOVERED: &str = "recovered";

/// How many threads read files at once after a restart, see [`Folder::read_ahead`].
const READERS: usize = 4;
/// How large such a file may be. For larger ones it is best to read one after the other.
const SMALL: i64 = 1 << 20;

/// How the key of everything starts that is mounted in the synced folder.
const MOUNTED: &[u8] = b"other disk";

/// Why something is not synced although no rule says so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Its name is not Unicode. This is the real one, the tree has one that looks similar.
    Name(OsString),
    /// It is a symbolic link.
    Link,
    /// It is neither a file nor a folder.
    Special,
    /// It is on another disk that is mounted here, or elsewhere on the same one.
    OtherDisk,
    /// It is a Git repository, but nobody can tell what Git tracks in it.
    Repository,
    /// It is not possible to read it, or the rules in it.
    Unreadable(ErrorKind),
}

impl Display for Reason {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            Self::Name(name) => write!(f, "its name is not Unicode: {name:?}"),
            Self::Link => write!(f, "it is a symbolic link"),
            Self::Special => write!(f, "it is neither a file nor a folder"),
            Self::OtherDisk => write!(f, "it is on another disk"),
            Self::Repository => write!(
                f,
                "it is a Git repository, but it is not possible to read what Git tracks in it"
            ),
            Self::Unreadable(error) => write!(f, "it is not possible to read it: {error}"),
        }
    }
}

/// Nanoseconds since 1970, by the clock of the file system. There are not enough of them for all times,
/// but two that look the same are 584 years apart.
type Time = i64;

fn time(seconds: i64, nanoseconds: i64) -> Time {
    seconds
        .wrapping_mul(1_000_000_000)
        .wrapping_add(nanoseconds)
}

/// What usually shows that a file was changed. There is one for every file, so it has to be small.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    /// Another file can get it later, but `changed` is later then too.
    inode: u64,
    size: i64,
    modified: Time,
    /// Programs can set `modified` to whatever they like, but not this one.
    changed: Time,
}

impl Reason {
    /// Whether something synced may still be there behind this. A link or a pipe has taken its place, and
    /// what is only called like it has another one.
    fn is_hiding(&self) -> bool {
        !matches!(self, Self::Name(_) | Self::Link | Self::Special)
    }
}

impl Stamp {
    fn of(stat: &Stat) -> Self {
        Self {
            inode: stat.st_ino,
            size: stat.st_size,
            modified: time(stat.st_mtime, stat.st_mtime_nsec as i64),
            changed: time(stat.st_ctime, stat.st_ctime_nsec as i64),
        }
    }
}

/// Where Linux has the rights of single users and groups.
const ACL: &str = "system.posix_acl_access";

/// Who may read and write a file.
#[derive(PartialEq, Eq)]
struct Rights {
    group: Gid,
    /// With an ACL, what this says about the group is only the most that the ACL can give.
    mode: Mode,
    /// Empty if there is none.
    acl: Vec<u8>,
}

impl Rights {
    /// `None` if nobody can say.
    fn of(folder: &OwnedFd, name: &str) -> Option<Self> {
        let file = open_file(folder, name.as_ref()).ok()??;
        let stat = fstat(&file).ok()?;
        let mut acl = vec![0; 1 << 16]; // It cannot be larger.
        let len = match fgetxattr(&file, ACL, &mut acl[..]) {
            Err(Errno::NODATA | Errno::OPNOTSUPP) => 0,
            len => len.ok()?,
        };
        acl.truncate(len);
        Some(Self {
            group: Gid::from_raw(stat.st_gid),
            mode: Mode::from_raw_mode(stat.st_mode),
            acl,
        })
    }

    fn give(&self, file: &File) -> Result<(), Errno> {
        // Nobody runs these bytes with the rights of somebody else. The system takes that away too when
        // a file is written to.
        let mode = self.mode - (Mode::SUID | Mode::SGID);
        let mode = match fchown(file, None, Some(self.group)) {
            // The user is not in that group, or it has no number in this container. What it may do is
            // not for another one, and what it may not do is now not for all others either.
            Err(Errno::PERM | Errno::INVAL) => mode - Mode::RWXG - self.refused_to_group(),
            result => result.map(|()| mode)?,
        };
        if self.acl.is_empty() {
            // It may have got one from the folder in which it was created.
            match fremovexattr(file, ACL) {
                Ok(()) | Err(Errno::NODATA | Errno::OPNOTSUPP) => {}
                Err(error) => return Err(error),
            }
        } else {
            fsetxattr(file, ACL, &self.acl, XattrFlags::empty())?;
        }
        fchmod(file, mode)
    }

    /// What all others may do, but not the group.
    fn refused_to_group(&self) -> Mode {
        if !self.acl.is_empty() {
            return Mode::RWXO; // The list may give the group less than `mode` says.
        }
        let group = (self.mode & Mode::RWXG).bits() >> 3;
        Mode::RWXO - Mode::from_bits_truncate(group)
    }
}

/// Reads and changes the synced folder.
pub struct Folder {
    root: OwnedFd,
    /// The file system that it is on, and where that is mounted.
    disk: u64,
    mount: MountId,
    found: Found,
    keys: Keys,
    /// What the scans that failed since the last one have read, as long as the file looks like this.
    /// Otherwise a device that tries again and again would read all files every time.
    kept: BTreeMap<FileId, (Stamp, Content)>,
    /// Something was found or done here, but nobody knows whether it survives a power failure.
    is_unsafe: bool,
    /// The key of the folder [`UNFINISHED`], see [`Folder::mark`].
    mark: Option<Key>,
    /// Nothing in the folder may change.
    only_looks: bool,
    /// What another look at the same folder has read, see [`Folder::only_look`].
    read_before: Contents,
    /// Where the system says what happens in the folders. `None` if it does not.
    events: Option<OwnedFd>,
    /// The folder that each of these is about.
    watches: BTreeMap<i32, FileId>,
    /// One of them said that something happened after the last scan began to read.
    has_news: bool,
    /// And that this was about a file with rules.
    has_new_rules: bool,
}

/// The content of every file that need not be read as long as it looks like this.
pub(crate) type Contents = BTreeMap<Key, (Stamp, Content)>;

/// What the last scan found, with what was done since.
#[derive(Clone)]
struct Found {
    local: Tree,
    ignored: BTreeSet<FileId>,
    left_out: BTreeMap<FileId, Reason>,
    /// What is ignored although no rule matches it any more.
    without_rule: BTreeSet<FileId>,
    /// The files that need not be read again as long as they look like this.
    stamps: Map<FileId, Stamp>,
    /// The folders that have to be read again. All others need not be as long as there is no event.
    /// After a scan, only what [`Found::is_open`].
    unsettled: BTreeSet<FileId>,
    /// Those that a scan has not read yet. What is in them is only where it was before.
    unread: BTreeSet<FileId>,
    /// No scan has found this. After a restart, the first one begins with what the server has.
    is_guess: bool,
}

impl Folder {
    /// Fails if the folder does not exist or its file system cannot do what is needed here: say which
    /// file is which, and swap two of them. Fails with [`ErrorKind::WouldBlock`] if it is open already.
    pub fn open(path: &Path) -> io::Result<Self> {
        let folder = Self::lock(path)?;
        try_swap(&folder.root).map_err(|error| {
            let message = match error.raw_os_error().map(Errno::from_raw_os_error) {
                Some(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
                    "its disk cannot swap two files, so no new version of a file could arrive"
                }
                _ => "cannot write to it",
            };
            io::Error::new(error.kind(), format!("{path:?}: {message}: {error}"))
        })?;
        Ok(folder)
    }

    /// Opens the folder without trying to swap anything in it.
    fn lock(path: &Path) -> io::Result<Self> {
        let folder = Self::new(path)?;
        // Two devices would take what the other one downloads for new files of the user. The lock is
        // from the system, so it leaves nothing behind and ends with the process.
        flock(&folder.root, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
            let message = match error {
                Errno::WOULDBLOCK => format!("another program syncs {path:?} already"),
                _ => format!("the disk of {path:?} cannot lock a folder: {error}"),
            };
            io::Error::new(error.kind(), message)
        })?;
        Ok(folder)
    }

    fn new(path: &Path) -> io::Result<Self> {
        let root = open_folder(CWD, path)?;
        let handle = name_to_handle_at(&root, Path::new(""), AT_EMPTY_PATH);
        let (_, mount) = handle.map_err(|error| {
            let message = format!("the disk of {path:?} cannot say which file is which: {error}");
            io::Error::new(error.kind(), message)
        })?;
        Ok(Self {
            disk: fstat(&root)?.st_dev,
            mount,
            root,
            found: Found::new(),
            keys: Keys::default(),
            kept: BTreeMap::new(),
            is_unsafe: true,
            mark: None,
            only_looks: false,
            read_before: Contents::new(),
            events: inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).ok(),
            watches: BTreeMap::new(),
            has_news: false,
            has_new_rules: false,
        })
    }

    /// Opens a folder that a process before this one has synced. `mark` is what [`Folder::mark`] said
    /// then, and `keys` which file has which id.
    ///
    /// # Errors
    /// If it is another folder now, for example because its disk is not mounted. Everything would look
    /// deleted.
    pub(crate) fn open_again(path: &Path, mark: Key, keys: Keys) -> io::Result<Self> {
        Self::lock(path)?.recognise(path, mark, keys)
    }

    /// Opens the folder without a lock and without any change in it, also while another process syncs it.
    /// Only for [`Folder::only_look`]. `mark` is `None` if it was never synced.
    pub(crate) fn open_to_look(path: &Path, mark: Option<Key>, keys: Keys) -> io::Result<Self> {
        let mut folder = Self::new(path)?;
        folder.only_looks = true;
        match mark {
            Some(mark) => folder.recognise(path, mark, keys),
            None => Ok(folder),
        }
    }

    fn recognise(mut self, path: &Path, mark: Key, keys: Keys) -> io::Result<Self> {
        let found = match open_folder(&self.root, UNFINISHED) {
            Err(Errno::NOENT) => None,
            unfinished => Some(key_of(&unfinished?)?),
        };
        if found.as_ref() != Some(&mark) {
            let message = format!(
                "{path:?} is not the folder that was synced before: its {UNFINISHED:?} is another one \
                 or missing. Is the disk mounted?"
            );
            return Err(io::Error::new(ErrorKind::NotFound, message));
        }
        self.mark = found;
        self.keys = keys;
        Ok(self)
    }

    /// From now on, a scan clears up nothing, because another process may be using what is unfinished.
    /// It does not read again what is in `read_before`.
    pub(crate) fn only_look(&mut self, read_before: Contents) {
        self.only_looks = true;
        self.read_before = read_before;
    }

    /// What the last scan has read, for [`Folder::only_look`].
    pub(crate) fn contents(&self) -> Contents {
        let stamps = self.found.stamps.iter();
        let contents = stamps.filter_map(|(&id, stamp)| {
            let content = self.unchanged(id, stamp)?;
            Some((self.keys.get(id)?.clone(), (*stamp, content)))
        });
        contents.collect()
    }

    /// Does an operation only in [`Folder::local`], until the next scan.
    pub(crate) fn pretend(&mut self, op: &Op) -> Result<(), engine::Error> {
        self.found.apply(op)?;
        // There is no event about that, so the scan would take it for what it has read.
        self.found.distrust(op.id());
        Ok(())
    }

    /// By what this folder is recognised after a restart, if that has changed. Its own key would not be
    /// enough: the topmost folders of two disks can have the same one.
    pub(crate) fn mark(&mut self) -> io::Result<Option<Key>> {
        if self.only_looks {
            return Ok(None);
        }
        let mark = key_of(&make_folder(&self.root, UNFINISHED)?)?;
        if self.mark.as_ref() == Some(&mark) {
            return Ok(None);
        }
        fsync(&self.root)?;
        self.mark = Some(mark);
        Ok(self.mark.clone())
    }

    /// Fails if this folder is not at `path` any more, because it was moved, or because another disk is
    /// mounted there now. It is still open, so everything would go on in it. But its user works in the
    /// other one by now, and nobody would sync that.
    pub(crate) fn check_is_at(&self, path: &Path) -> io::Result<()> {
        let place = |folder: &OwnedFd| fstat(folder).map(|stat| (stat.st_dev, stat.st_ino));
        let there = open_folder(CWD, path).and_then(|folder| place(&folder));
        if there.is_ok() && there == place(&self.root) {
            return Ok(());
        }
        let message = format!(
            "the synced folder is not at {path:?} any more. If it was moved, stop this and start it \
             with the new place"
        );
        Err(io::Error::new(ErrorKind::NotFound, message))
    }

    /// Makes sure that whatever was found or done here survives a power failure. Needed before anybody
    /// records it. Otherwise a new file that the disk does not have yet would look deleted after that.
    pub(crate) fn secure(&mut self) -> io::Result<()> {
        if self.is_unsafe {
            syncfs(&self.root)?;
            self.is_unsafe = false;
        }
        Ok(())
    }

    /// What has to be stored since the last call, before anything else is told about these ids.
    pub(crate) fn take_changes(&mut self) -> Changes {
        self.keys.take_changes()
    }

    /// Whether something here has the id `id`, or had it and may be in an ignored folder.
    pub(crate) fn knows(&self, id: FileId) -> bool {
        self.keys.get(id).is_some()
    }

    /// Whether `id` is where and as it was at the last scan.
    pub(crate) fn is_current(&mut self, id: FileId) -> io::Result<bool> {
        Ok(self.find(id)?.is_some())
    }

    /// See [`Tree::share`].
    pub(crate) fn share(&mut self, tree: &Tree) {
        self.found.local.share(tree);
    }

    /// The folder at the last scan, with what [`Folder::apply`] did since.
    pub fn local(&self) -> &Tree {
        &self.found.local
    }

    /// What in it is not synced. If it is a folder, it is empty there, because nobody looked into it.
    pub fn ignored(&self) -> &BTreeSet<FileId> {
        &self.found.ignored
    }

    /// What of that is not synced although no rule says so.
    pub fn left_out(&self) -> &BTreeMap<FileId, Reason> {
        &self.found.left_out
    }

    /// [`Folder::local`] and [`Folder::ignored`], but without what is closed where the server has
    /// something else. Merging would move that away, or make it one with a folder of the server. It
    /// stays, and only what the server has there has to wait, see [`Folder::in_the_way`].
    pub(crate) fn without_closed(
        &self,
        remote: &Tree,
    ) -> (Cow<'_, Tree>, Cow<'_, BTreeSet<FileId>>) {
        let mut local = Cow::Borrowed(self.local());
        let mut ignored = Cow::Borrowed(self.ignored());
        for &id in self.ignored() {
            let node = self.local().get(id);
            let other = node.and_then(|node| remote.at(node.parent, &node.name));
            if other.is_some_and(|other| other != id)
                && self.closed(id).is_some()
                && local.to_mut().apply(&Op::Delete { id }).is_ok()
            {
                ignored.to_mut().remove(&id);
            }
        }
        (local, ignored)
    }

    /// The name of something closed that has the place which `op` needs, and why it stays there.
    pub(crate) fn in_the_way<'a>(&self, op: &'a Op) -> Option<(&'a str, Reason)> {
        let (Op::Create { parent, name, .. } | Op::Move { parent, name, .. }) = op else {
            return None;
        };
        let id = self.local().at(*parent, name)?;
        let reason = self.ignored().contains(&id).then(|| self.closed(id))??;
        // The name that it has in the tree is not really taken.
        (!matches!(reason, Reason::Name(_))).then_some((name.as_str(), reason))
    }

    /// Why `id`, which is ignored, can neither become one with a folder of the server nor make room:
    /// nobody can say what is in that folder, or it is mounted.
    fn closed(&self, id: FileId) -> Option<Reason> {
        let is_folder = self.local().get(id)?.kind == Kind::Folder;
        if self.is_mounted(id) {
            return Some(Reason::OtherDisk);
        }
        if let Some(reason) = self.left_out().get(&id) {
            return is_folder.then(|| reason.clone());
        }
        // There is a rule for it, so no scan looked into it.
        let read = || {
            if let Some(folder) = self.folder(self.local(), id).map_err(unreadable)? {
                read_rules(&folder, None, None)?;
                entries(&folder).map_err(unreadable)?;
            }
            Ok(())
        };
        is_folder.then(read)?.err()
    }

    fn is_mounted(&self, id: FileId) -> bool {
        let key = self.keys.get(id);
        key.is_some_and(|key| key.starts_with(MOUNTED))
    }

    /// The path of everything that is not synced, and why.
    pub fn not_synced(&self) -> impl Iterator<Item = (String, String)> {
        self.ignored().iter().map(|&id| {
            let names = self.local().names(id);
            let reason = match self.left_out().get(&id) {
                Some(reason) => reason.to_string(),
                None if names.last() == Some(&".git") => {
                    "Git's own data is never synced, so commits that were not pushed are only here"
                        .into()
                }
                None if self.found.without_rule.contains(&id) => {
                    "it was left out before and still is, although no rule says so any more. To sync \
                     it, rename it"
                        .into()
                }
                None => "a rule leaves it out".into(),
            };
            (names.join("/"), reason)
        })
    }

    /// Records that something has the id `new` now, see [`engine::merge`]. A new scan is needed if
    /// it is in the tree.
    pub fn change_id(&mut self, old: FileId, new: FileId) {
        self.found.distrust(old);
        self.found.stamps.remove(&old);
        if let Some(key) = self.keys.forget(old) {
            self.keys.know(new, key);
        }
    }

    /// Makes the next scan read everything, also what looks unchanged. Not every change shows in the
    /// times of a file: a program can write to memory that the system saves to the file later.
    pub fn verify(&mut self) {
        self.found.stamps = Map::default();
        self.found.distrust_all();
        self.kept.clear();
    }

    /// Returns when something has happened since the last scan, or after `timeout`. Says whether
    /// something may have happened.
    pub(crate) fn wait(&self, timeout: Duration) -> bool {
        let Some(events) = &self.events else {
            thread::sleep(timeout);
            return false;
        };
        // The system says it only once, and the device also asks during a sync.
        if self.has_news {
            return true;
        }
        let count = poll(
            &mut [PollFd::new(events, PollFlags::IN)],
            Timespec::try_from(timeout).ok().as_ref(),
        );
        // If this fails, the next scan just comes earlier.
        count != Ok(0)
    }

    /// Finds what changed since the last scan. Reads the folders in which something happened, and in
    /// them the files that are new or look changed. `new_id` gives what is new at a path an id that
    /// nothing ever had.
    ///
    /// # Errors
    /// If something that is synced cannot be read. Otherwise it would look deleted. The last scan
    /// still counts then.
    pub fn scan(
        &mut self,
        synced: &Synced,
        remote: &Tree,
        new_id: &mut dyn FnMut(&str) -> FileId,
    ) -> io::Result<()> {
        self.recover(synced, remote)?;
        self.receive(&BTreeSet::new())?;
        (self.has_news, self.has_new_rules) = (false, false);
        let mut before = self.found.clone();
        if self.local().iter().next().is_none() && self.keys.iter().next().is_some() {
            // The first scan after a restart finds more or less what the server has, so it compares the
            // folder with that instead of building the same tree once more.
            self.found.local = remote.clone();
            // Only not where another device moved something. A hard link has the same key everywhere, so
            // its names would take the ids of each other.
            let is_moved = |(id, node): &(FileId, &Node)| {
                let old = synced.get(*id).filter(|_| node.kind != Kind::Folder);
                old.is_some_and(|old| (old.parent, &old.name) != (node.parent, &node.name))
            };
            let moved = remote.iter().filter(is_moved);
            for (id, _) in moved {
                self.found.local.take(id);
            }
            self.found.is_guess = true;
            self.found.distrust_all();
            // Otherwise what is in there would be read once more.
            if self.kept.is_empty() && self.read_before.is_empty() {
                self.read_ahead(synced);
            }
        }
        let (now, is_complete) = match self.walk(synced, remote, new_id) {
            Ok(walked) => walked,
            Err(error) => {
                let failed = mem::replace(&mut self.found, before);
                self.keep(&failed);
                return Err(error);
            }
        };
        self.found = now;
        let result = self.give_back().and_then(|is_new| {
            if is_new {
                self.found.distrust(FileId::ROOT);
            }
            let is_complete = is_complete && !is_new;
            self.look_again(synced, remote, new_id, &before.local, is_complete)?;
            self.check_missing(synced, remote, &before.local)
        });
        if let Err(error) = result {
            // What happened since is not known any more.
            before.distrust_all();
            let failed = mem::replace(&mut self.found, before);
            self.keep(&failed);
            return Err(error);
        }
        self.watches.retain(|&watch, id| {
            let is_used = self.found.is_open(*id);
            if !is_used && let Some(events) = &self.events {
                // This fails if the folder does not exist any more.
                let _ = inotify::remove_watch(events, watch);
            }
            is_used
        });
        // It is not there, so it never got its place, or its user has deleted it.
        for id in self.keys.prepared().keys().copied().collect::<Vec<_>>() {
            self.keys.settle(id, false);
        }
        self.kept.clear();
        Ok(())
    }

    /// Reads the files that are the same as before the restart, several at once. The scan then only looks
    /// at them, and reads all others itself.
    fn read_ahead(&mut self, synced: &Synced) {
        // Whatever changes a file from now on also changes its stamp then.
        let Some(start) = self.time() else {
            return;
        };
        let folders: Vec<_> = self.found.unsettled.iter().copied().collect();
        let next = AtomicUsize::new(0);
        let read = || {
            let mut stamps = Vec::new();
            while let Some(&id) = folders.get(next.fetch_add(1, Ordering::Relaxed)) {
                let Ok(Some(folder)) = self.folder(self.local(), id) else {
                    continue;
                };
                for (id, node) in self.local().children(id) {
                    if synced.get(id) == Some(node)
                        && let Some(stamp) = self.stamp_if_same(&folder, id, node)
                        && stamp.changed < start
                    {
                        stamps.push((id, stamp));
                    }
                }
            }
            stamps
        };
        let most = thread::available_parallelism().map_or(1, usize::from);
        let mut stamps = thread::scope(|scope| {
            // If there cannot be another one, the others do its work.
            let reader = |_| thread::Builder::new().spawn_scoped(scope, read).ok();
            let readers: Vec<_> = (1..most.min(READERS)).filter_map(reader).collect();
            let mut stamps = read();
            for reader in readers {
                stamps.extend(reader.join().expect("it does not panic"));
            }
            stamps
        });
        // Sorted, so that no entry of the map has to make room for another one. The memory for both at once
        // would be too much.
        stamps.sort_unstable_by_key(|(id, _)| Reverse(*id));
        while let Some((id, stamp)) = stamps.pop() {
            self.found.stamps.insert(id, stamp);
            if stamps.len().is_multiple_of(1 << 16) {
                stamps.shrink_to_fit();
            }
        }
    }

    /// How the file `id` looks if it still is `node`, which is in `folder`. `None` also if it is large.
    fn stamp_if_same(&self, folder: &OwnedFd, id: FileId, node: &Node) -> Option<Stamp> {
        let Kind::File(content) = node.kind else {
            return None;
        };
        // To open a pipe would already wake up whoever writes to it.
        let there = look(folder, node.name.as_ref()).ok()??;
        if FileType::from_raw_mode(there.st_mode) != FileType::RegularFile {
            return None;
        }
        let file = open_file(folder, node.name.as_ref()).ok()??;
        let stat = fstat(&file).ok()?;
        let (key, mount) = name_to_handle_at(&file, Path::new(""), AT_EMPTY_PATH).ok()?;
        let known = self.keys.get(id)?;
        let is_same = stat.st_size <= SMALL
            && mount == self.mount
            && known[..] == key.handle[..]
            && hash(&file).ok()? == content;
        is_same.then(|| Stamp::of(&stat))
    }

    /// Remembers what a scan that `failed` has read.
    fn keep(&mut self, failed: &Found) {
        // It began with everything that the last one knew.
        for id in failed.stamps.differences(&self.found.stamps) {
            if let Some(stamp) = failed.stamps.get(&id)
                && let Some(Kind::File(content)) = failed.local.get(id).map(|node| node.kind)
            {
                self.kept.insert(id, (*stamp, content));
            }
        }
    }

    /// Goes through the folders until nothing that is synced and was there `before` is missing only
    /// because it moved to one that was read already, and until no rules changed meanwhile.
    fn look_again(
        &mut self,
        synced: &Synced,
        remote: &Tree,
        new_id: &mut dyn FnMut(&str) -> FileId,
        before: &Tree,
        mut is_complete: bool,
    ) -> io::Result<()> {
        // What only the process before this one has seen.
        let mut known = Vec::new();
        if before.iter().next().is_none() {
            known.extend(self.keys.iter());
        }
        // What the look before did not find either.
        let mut missed = None;
        loop {
            // There may be no event about some of the folders, also about new ones that only this look
            // found, or the system dropped some. One more look for what is missing has to do for them,
            // because that can happen in every look if a program writes all the time.
            let is_told = self.found.unsettled.is_empty();
            let is_missing = |id: &FileId| {
                self.local().get(*id).is_none()
                    && self.keys.get(*id).is_some()
                    && (synced.get(*id).is_some() || remote.get(*id).is_some())
            };
            let expected = before.differences(self.local()).into_iter();
            let expected = expected.chain(known.iter().copied());
            let missing: BTreeSet<_> = expected.filter(is_missing).collect();
            if is_complete {
                let (has_come, is_dropped) = self.receive(&missing)?;
                let is_sure = !is_dropped && (missing.is_empty() || is_told);
                let is_missed = |missed: &BTreeSet<_>| missing.is_subset(missed);
                if !has_come && (is_sure || missed.as_ref().is_some_and(is_missed)) {
                    return Ok(());
                }
            }
            missed = is_complete.then_some(missing);
            (self.has_news, self.has_new_rules) = (false, false);
            (self.found, is_complete) = self.walk(synced, remote, new_id)?;
        }
    }

    /// Whether the rules may be other ones than at the last scan. Without events nobody knows.
    pub(crate) fn has_new_rules(&mut self) -> io::Result<bool> {
        // One about rules can be among the lost ones. Those lost in the last look of a scan do not count:
        // if a program writes all the time, that can happen in every scan, and nothing would be sent.
        let (_, is_dropped) = self.receive(&BTreeSet::new())?;
        Ok(self.has_new_rules || is_dropped)
    }

    /// Fails if something synced only looks deleted: it is still there, or where it was, in `synced`, in
    /// `remote` or at the last scan, something is mounted now, or there is a new version that nobody can
    /// read.
    fn check_missing(&self, synced: &Synced, remote: &Tree, before: &Tree) -> io::Result<()> {
        let mut asked = BTreeSet::new();
        for id in remote.differences(self.local()) {
            // What only the server has does not look deleted.
            let (Some(there), Some(old), None) =
                (remote.get(id), synced.get(id), self.local().get(id))
            else {
                continue;
            };
            // Known to be deleted, and only the server has it back, because it was restored from a backup.
            if !self.knows(id) {
                continue;
            }
            // It may have moved to a new folder that is not synced yet, and that one is hidden now.
            let ways = [
                self.now_on_the_way(id, |id| synced.get(id)),
                self.now_on_the_way(id, |id| before.get(id)),
            ];
            let there = self.local().at(there.parent, &there.name);
            for other in there.into_iter().chain(ways.into_iter().flatten()) {
                // What a rule ignores is not in `left_out`, but can be mounted too.
                let reason = match self.is_mounted(other) {
                    true => Some(Reason::OtherDisk),
                    false => self.left_out().get(&other).cloned(),
                };
                if let Some(reason) = reason.filter(Reason::is_hiding) {
                    return Err(self.found.not_possible(other, &reason));
                }
            }
            self.check_place(id, old, before, &mut asked)?;
        }
        Ok(())
    }

    /// What is now on the way to where `id` was, and there, by the names that `get` knows. Starts with the
    /// folder that is still the same. Its user or a build may have made the others again, so that they
    /// have other ids.
    fn now_on_the_way<'a>(
        &self,
        id: FileId,
        get: impl Fn(FileId) -> Option<&'a Node>,
    ) -> Vec<FileId> {
        let mut names = Vec::new();
        let mut gone = BTreeSet::new();
        let mut above = id;
        while above != FileId::ROOT && self.local().get(above).is_none() {
            // The places in `Synced` can form a circle.
            let Some(node) = get(above).filter(|_| gone.insert(above)) else {
                return Vec::new();
            };
            names.push(&node.name);
            above = node.parent;
        }
        let mut way = vec![above];
        for name in names.into_iter().rev() {
            let Some(next) = self.local().at(above, name) else {
                break;
            };
            way.push(next);
            above = next;
        }
        way
    }

    /// Fails if `id`, which was synced as `old`, is still where it was before, or if nobody can say. If a
    /// part of a folder is damaged, `ext4` lists the rest and reports nothing. Asked for a name in there it
    /// does, unless the system still knows the answer. `asked` are those that are not there any more.
    fn check_place(
        &self,
        mut id: FileId,
        old: &Node,
        before: &Tree,
        asked: &mut BTreeSet<FileId>,
    ) -> io::Result<()> {
        let mut node = before.get(id).unwrap_or(old);
        // If its folder is missing too, that is what has to be asked for.
        while node.parent != FileId::ROOT && self.local().get(node.parent).is_none() {
            id = node.parent;
            let Some(folder) = before.get(id) else {
                return Ok(()); // It was synced, so this happens for itself.
            };
            node = folder;
        }
        // Nobody looked into an ignored folder, so what is in there does not look deleted.
        if self.ignored().contains(&node.parent) || !asked.insert(id) {
            return Ok(());
        }
        let Node { parent, name, .. } = node;
        let found = self.folder(self.local(), *parent).and_then(|folder| {
            let folder = folder.map(|folder| self.look(&folder, name.as_ref()));
            folder.transpose()
        });
        let found = found.map_err(|error| {
            let message = format!("cannot say whether {name:?} is still there: {error}");
            io::Error::new(error.kind(), message)
        })?;
        let is_there = found
            .flatten()
            .is_some_and(|(key, _)| self.keys.ids(&key).any(|other| other == id));
        // Another name of a hard link can have this place by now, and then the scan has seen it.
        if is_there && self.local().at(*parent, name).is_none() {
            let message = format!("{name:?} is still there, but its folder does not list it");
            return Err(io::Error::other(message));
        }
        Ok(())
    }

    /// Makes the system say from now on what happens in `folder`. False if it does not, for example
    /// because it does that only for a limited number of folders.
    fn watch(&mut self, folder: &OwnedFd, id: FileId) -> bool {
        let flags = WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::MOVE;
        let flags = flags | WatchFlags::MODIFY | WatchFlags::ATTRIB;
        // By its name, it could be another one by now.
        let path = format!("/proc/self/fd/{}", folder.as_raw_fd());
        let events = self.events.as_ref();
        let watch = events.and_then(|events| inotify::add_watch(events, path, flags).ok());
        watch.is_some_and(|watch| {
            self.watches.insert(watch, id);
            true
        })
    }

    /// Notes in which folders something happened. Says whether something of `missing` may have come
    /// into one of them, or whether their rules may be other ones now. Then, whether the system dropped
    /// events, so that nobody can say.
    fn receive(&mut self, missing: &BTreeSet<FileId>) -> io::Result<(bool, bool)> {
        let (mut has_come, mut is_dropped) = (false, false);
        let Some(events) = &self.events else {
            return Ok((has_come, is_dropped));
        };
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(events, &mut buffer);
        loop {
            let event = match events.next() {
                Err(Errno::AGAIN) => return Ok((has_come, is_dropped)),
                event => event?,
            };
            if event.events().contains(ReadFlags::QUEUE_OVERFLOW) {
                self.found.distrust_all();
                self.has_news = true;
                is_dropped = true;
            }
            let Some(&id) = self.watches.get(&event.wd()) else {
                continue;
            };
            if self.found.is_open(id) {
                self.found.unsettled.insert(id);
            }
            self.has_news = true;
            let name = event
                .file_name()
                .map(|name| OsStr::from_bytes(name.to_bytes()));
            let is_rules = name.is_some_and(|name| RULE_FILES.iter().any(|file| name == *file));
            has_come |= is_rules;
            self.has_new_rules |= is_rules;
            // One is enough. Otherwise this may never catch up with something that moves all the time.
            if !missing.is_empty()
                && !has_come
                && event
                    .events()
                    .intersects(ReadFlags::CREATE | ReadFlags::MOVED_TO)
                && let Some(name) = name
            {
                has_come = self.may_have(id, name, missing)?;
            }
        }
    }

    /// Whether `name` in the folder `parent` is one of `missing`, or may have one in it.
    fn may_have(
        &self,
        parent: FileId,
        name: &OsStr,
        missing: &BTreeSet<FileId>,
    ) -> io::Result<bool> {
        if parent != FileId::ROOT && self.local().get(parent).is_none() {
            return Ok(false); // It is missing too, or on the way to where it is ignored.
        }
        let Some(folder) = self.folder(self.local(), parent)? else {
            return Ok(true); // It was moved after that.
        };
        let Some((key, stat)) = self.look(&folder, name)? else {
            wait_for_event(&folder); // It says where it is now.
            return Ok(false);
        };
        let mut ids = self.keys.ids(&key);
        let is_folder = FileType::from_raw_mode(stat.st_mode) == FileType::Directory;
        Ok(match is_folder {
            true => ids.all(|id| self.local().get(id).is_none()),
            false => ids.any(|id| missing.contains(&id)),
        })
    }

    /// Reads the folders that are not settled, and applies the rules to what is not synced in the others.
    /// Everything else is as it was. Returns what it found, and false if some of the others have to be
    /// read too.
    fn walk(
        &mut self,
        synced: &Synced,
        remote: &Tree,
        new_id: &mut dyn FnMut(&str) -> FileId,
    ) -> io::Result<(Found, bool)> {
        let mut now = self.found.clone();
        match self.walk_into(&mut now, synced, remote, new_id) {
            Ok(is_complete) => Ok((now, is_complete)),
            Err(error) => {
                self.keep(&now);
                Err(error)
            }
        }
    }

    /// `now` is what the last look found, until this one finds something else.
    fn walk_into(
        &mut self,
        now: &mut Found,
        synced: &Synced,
        remote: &Tree,
        new_id: &mut dyn FnMut(&str) -> FileId,
    ) -> io::Result<bool> {
        let scan = Scan::new(synced, remote);
        let start = self.time();
        let mut is_complete = true;
        let mut linked = Vec::new();
        // What there is to look at in each folder, together with the folders on the way there.
        let mut to_do: BTreeMap<FileId, BTreeSet<FileId>> = BTreeMap::new();
        let undecided = scan.undecided(self.local()).into_iter();
        let undecided = undecided.chain(self.ignored().iter().copied());
        for mut id in undecided.chain(now.unsettled.iter().copied()) {
            while let Some(node) = self.local().get(id)
                && to_do.entry(node.parent).or_default().insert(id)
            {
                id = node.parent;
            }
        }
        // What is in these has to be found again, there or elsewhere. Until then, `now` still has it where
        // it was, because it usually is, and what does not change needs no more memory.
        now.unread = now.unsettled.clone();
        now.is_guess = false;
        let mut lost = Vec::new();
        // With the rules of the folder above.
        let mut folders: Vec<(FileId, Option<Rules>)> = vec![(FileId::ROOT, None)];
        while let Some((parent, above)) = folders.pop() {
            let was_settled = !now.unsettled.contains(&parent);
            let read = || {
                let node = now.local.get(parent);
                let mut deciding = [".git"].into_iter().chain(RULE_FILES);
                if was_settled && deciding.all(|name| now.local.at(parent, name).is_none()) {
                    let rules = rules_below(above, node, IgnoreFiles::default());
                    return Ok(Some((rules, None)));
                }
                let folder = self.folder(&now.local, parent).map_err(unreadable)?;
                let Some(folder) = folder else {
                    return Ok(None); // It was moved or deleted a moment ago.
                };
                // Whatever happens after this and is not seen here causes an event.
                let is_watched = !was_settled && self.watch(&folder, parent);
                let rules = read_rules(&folder, above, node)?;
                if was_settled {
                    return Ok(Some((rules, None)));
                }
                let entries = entries(&folder).map_err(unreadable)?;
                Ok(Some((rules, Some((folder, entries, is_watched)))))
            };
            let (rules, read) = match read() {
                Ok(Some(read)) => read,
                Ok(None) => {
                    // Reading those above again also waits for the event.
                    now.distrust(parent);
                    is_complete = false;
                    continue;
                }
                Err(reason) => {
                    // Read in every look, as with everything that is left out. Otherwise the next one is not
                    // complete, and with two of them that can alternate for ever.
                    if let Some(node) = now.local.get(parent) {
                        now.unsettled.insert(node.parent);
                    }
                    now.leave_out(synced, remote, parent, reason)?;
                    continue;
                }
            };
            if was_settled {
                for id in to_do.remove(&parent).unwrap_or_default() {
                    let Some(node) = now.local.get(id) else {
                        continue;
                    };
                    let (name, is_folder) = (node.name.clone(), node.kind == Kind::Folder);
                    let is_ignored = scan.is_ignored(&rules, id, parent, &name, is_folder);
                    // Nobody knows yet what is in it.
                    let is_new = !is_ignored && now.ignored.contains(&id);
                    if is_new {
                        now.unsettled.insert(parent);
                        is_complete = false;
                    }
                    if is_ignored || is_new {
                        now.ignore(&rules, id, &name, is_folder);
                    } else if is_folder {
                        folders.push((id, Some(rules.clone())));
                    }
                }
                continue;
            }
            let Some((folder, mut entries, mut is_settled)) = read else {
                continue;
            };
            self.is_unsafe = true;
            // Names that only look similar must not take the place of real ones.
            entries.sort_by_key(|name| name.to_str().is_none());
            let mut look_alikes = 0;
            let mut found = Vec::new();
            let children = now.local.children(parent);
            let mut gone: BTreeMap<_, _> = children
                .map(|(id, node)| (OsStr::new(&node.name), id))
                .collect();
            for name in entries {
                if parent == FileId::ROOT && name == UNFINISHED {
                    continue;
                }
                let failed = |error: io::Error| {
                    io::Error::new(error.kind(), format!("cannot look at {name:?}: {error}"))
                };
                let Some(stat) = look(&folder, &name).map_err(failed)? else {
                    wait_for_event(&folder);
                    continue;
                };
                let before = gone.get(&*name).copied();
                // Most files are like this, so nothing else may take long for them.
                if let Some(id) = before
                    && let Some(shown) = name.to_str()
                    && (stat.st_dev, stat.st_nlink) == (self.disk, 1)
                    && now.stamps.get(&id) == Some(&Stamp::of(&stat))
                    && !scan.is_ignored(&rules, id, parent, shown, false)
                {
                    gone.remove(&*name);
                    continue;
                }
                let Some(key) = self.key(&folder, &name, &stat).map_err(failed)? else {
                    wait_for_event(&folder);
                    continue;
                };
                if before.is_some_and(|id| self.keys.get(id) == Some(&key)) {
                    gone.remove(&*name);
                }
                found.push((name, key, stat));
            }
            for id in gone.into_values().collect::<Vec<_>>() {
                now.take(id);
                lost.push(id);
            }
            now.unread.remove(&parent);
            for (name, key, stat) in found {
                let mut shown = name.to_string_lossy().into_owned();
                let file_type = FileType::from_raw_mode(stat.st_mode);
                let is_folder = file_type == FileType::Directory;
                let is_mounted = key.starts_with(MOUNTED);
                let may_be_twice = !is_folder && stat.st_nlink > 1;
                let place = (parent, &*name);
                // The same folder can be mounted in several places.
                let is_shared = is_mounted || may_be_twice;
                let id = self.identify(now, key, place, is_shared, synced, new_id);
                // The one that was here before can have the same key.
                if name.to_str().is_some() && now.local.at(parent, &shown) != id {
                    lost.extend(now.take_at(parent, &shown));
                }
                let Some(id) = id else {
                    is_settled = false;
                    continue;
                };
                // What is ignored may be large, and its content does not matter.
                // But for a hard link that is no text, only the reason says its real name.
                let has_name = name.to_str().is_some() || !may_be_twice;
                let is_ignored = has_name && scan.is_ignored(&rules, id, parent, &shown, is_folder);
                let mut new_stamp = None;
                let content = match file_type {
                    _ if is_ignored => Ok(None),
                    _ if name.to_str().is_none() => Err(Reason::Name(name)),
                    _ if is_mounted => Err(Reason::OtherDisk),
                    FileType::Directory => Ok(None),
                    FileType::RegularFile => {
                        let stamp = Stamp::of(&stat);
                        let content = match self.unchanged(id, &stamp) {
                            None => read_hash(&folder, &name),
                            content => Ok(content),
                        };
                        if let Ok(None) = content {
                            lost.extend(now.take_at(parent, &shown));
                            wait_for_event(&folder);
                            continue;
                        }
                        // Whatever changes it from now on also changes its stamp then. What could not be
                        // read has no content that the next scan could take over.
                        if content.is_ok() && start.is_some_and(|start| stamp.changed < start) {
                            new_stamp = Some(stamp);
                        }
                        content.map_err(unreadable)
                    }
                    FileType::Symlink => Err(Reason::Link),
                    _ => Err(Reason::Special),
                };
                let kind = match &content {
                    _ if is_folder => Kind::Folder,
                    Ok(Some(content)) => Kind::File(*content),
                    _ => Kind::File(Content([0; 32])),
                };
                now.put(id, parent, &mut shown, kind, new_stamp, &mut look_alikes);
                if is_ignored {
                    now.ignore(&rules, id, &shown, is_folder);
                    continue;
                }
                if may_be_twice {
                    linked.push(id);
                }
                // Changes through another name, or in what is left out, cause no event here.
                is_settled &= !may_be_twice && content.is_ok();
                if let Err(reason) = content {
                    now.leave_out(synced, remote, id, reason)?;
                } else if is_folder {
                    if !self.found.is_open(id) {
                        now.unsettled.insert(id);
                    }
                    if now.unsettled.contains(&id) || to_do.contains_key(&id) {
                        folders.push((id, Some(rules.clone())));
                    }
                }
            }
            if is_settled {
                now.unsettled.remove(&parent);
            }
        }
        for folder in mem::take(&mut now.unread) {
            let children: Vec<_> = now.local.children(folder).map(|(id, _)| id).collect();
            children.iter().for_each(|&id| now.take(id));
            lost.extend(children);
        }
        for id in lost {
            if now.local.get(id).is_none() {
                now.close(id);
            }
        }
        let unsettled = mem::take(&mut now.unsettled);
        now.unsettled = unsettled
            .into_iter()
            .filter(|&id| now.is_open(id))
            .collect();
        // One of the names may have been the only one until now.
        let linked: BTreeSet<_> = linked.iter().filter_map(|id| self.keys.get(*id)).collect();
        for key in linked {
            let names = self.keys.ids(key);
            for id in names.filter(|id| !now.ignored.contains(id)) {
                if let Some(node) = now.local.get(id) {
                    is_complete &= !now.unsettled.insert(node.parent);
                }
            }
        }
        if fstat(&self.root)?.st_nlink == 0 {
            // It looks empty, but that is no reason to delete everything on the other devices.
            let message = "the synced folder itself was deleted";
            return Err(io::Error::new(ErrorKind::NotFound, message));
        }
        Ok(is_complete)
    }

    /// What time it is for the file system. Its clock stands still for some milliseconds or more, so
    /// a later change can get this time too, but never an earlier one. `None` if it does not say.
    fn time(&self) -> Option<Time> {
        // This file has no name and disappears at once.
        let flags = OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC;
        let file = openat(&self.root, ".", flags, Mode::empty()).ok()?;
        Some(Stamp::of(&fstat(&file).ok()?).changed)
    }

    /// The content of the file `id` when it was read last if it still has the same stamp.
    fn unchanged(&self, id: FileId, stamp: &Stamp) -> Option<Content> {
        if let Some((kept, content)) = self.kept.get(&id)
            && kept == stamp
        {
            return Some(*content);
        }
        if let Some(Kind::File(content)) = self.local().get(id).map(|node| node.kind)
            && self.found.stamps.get(&id) == Some(stamp)
        {
            return Some(content);
        }
        let (before, content) = self.read_before.get(self.keys.get(id)?)?;
        (before == stamp).then_some(*content)
    }

    /// The id of what is at `place`. `None` if that is used elsewhere in `now` already: it was moved
    /// during the scan.
    fn identify(
        &mut self,
        now: &Found,
        key: Key,
        place: (FileId, &OsStr),
        may_be_twice: bool,
        synced: &Synced,
        new_id: &mut dyn FnMut(&str) -> FileId,
    ) -> Option<FileId> {
        // There can be thousands of names, and what follows looks at all of them for each one.
        if may_be_twice
            && let Some(id) = self.local().at(place.0, &place.1.to_string_lossy())
            && let Some(node) = self.local().get(id)
            && self.real_name(id, node) == place.1
            && let prepared = self.keys.prepared().get(&id)
            && [self.keys.get(id), prepared].contains(&Some(&key))
            && !now.is_used(id, place)
        {
            if let Some(prepared) = prepared {
                self.keys.settle(id, *prepared == key);
            }
            return Some(id);
        }
        let known = self.keys.ids(&key);
        let (used, mut free): (Vec<_>, Vec<_>) = known.partition(|&id| now.is_used(id, place));
        if !used.is_empty() && !may_be_twice {
            return None;
        }
        // Each name of a hard link keeps the id that it had. So does each place of a mounted folder.
        let old = |id: &FileId| self.local().get(*id).or_else(|| synced.get(*id));
        let is_place = |id, old: &Node| (old.parent, self.real_name(id, old)) == place;
        let is_here = |id: &FileId| old(id).is_some_and(|old| is_place(*id, old));
        // This looks at all others too.
        if may_be_twice && !free.iter().any(is_here) {
            free.retain(|&id| !self.is_elsewhere(id, &key, place, synced, now));
        }
        let id = free
            .into_iter()
            .max_by_key(|id| (is_here(id), old(id).is_some()));
        if let Some(id) = id
            && let Some(prepared) = self.keys.prepared().get(&id)
        {
            self.keys.settle(id, *prepared == key);
        }
        Some(id.unwrap_or_else(|| {
            let mut path = now.local.names(place.0);
            let name = place.1.to_string_lossy();
            path.push(&name);
            let id = new_id(&path.join("/"));
            self.keys.know(id, key);
            id
        }))
    }

    /// Whether `id` is another name of the file with this key, and still where it was. After a restart
    /// only `synced` knows where that is. If its folder has not been found yet, nobody can say, and
    /// then it is safer not to take the one for the other.
    fn is_elsewhere(
        &self,
        id: FileId,
        key: &Key,
        place: (FileId, &OsStr),
        synced: &Synced,
        now: &Found,
    ) -> bool {
        let before = self.local().get(id);
        let Some(old) = before.or_else(|| synced.get(id)) else {
            return false;
        };
        let name = self.real_name(id, old);
        if (old.parent, name) == place {
            return false;
        }
        let tree = match before {
            Some(_) if !self.found.is_guess => self.local(),
            _ if !now.has_found(old.parent) => return true,
            _ => &now.local,
        };
        let look = |folder: OwnedFd| self.look(&folder, name);
        let folder = self.folder(tree, old.parent);
        let found = folder.and_then(|folder| folder.map_or(Ok(None), look));
        found.is_ok_and(|found| found.is_some_and(|(found, _)| found == *key))
    }

    /// What `id`, which is `node` in the tree, is called on the disk. If that is no text, the tree has a
    /// name that only looks similar.
    fn real_name<'a>(&'a self, id: FileId, node: &'a Node) -> &'a OsStr {
        match self.left_out().get(&id) {
            Some(Reason::Name(name)) => name,
            _ => OsStr::new(&node.name),
        }
    }

    /// The key of `name` in `folder`, which looks like `stat`. `None` if there is nothing any more.
    fn key(&self, folder: &OwnedFd, name: &OsStr, stat: &Stat) -> io::Result<Option<Key>> {
        if stat.st_dev == self.disk {
            match name_to_handle_at(folder, name.as_ref(), 0) {
                Ok((key, mount)) if mount == self.mount => return Ok(Some(key.handle.into())),
                Ok(_) => {} // From elsewhere on this disk, so it is only here while it is mounted.
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        // Something here may have the same key as something on that disk.
        let key = [stat.st_dev, stat.st_ino].map(u64::to_le_bytes).concat();
        Ok(Some([MOUNTED, &key].concat().into()))
    }

    /// The same with how it looks.
    fn look(&self, folder: &OwnedFd, name: &OsStr) -> io::Result<Option<(Key, Stat)>> {
        let Some(stat) = look(folder, name)? else {
            return Ok(None);
        };
        let key = self.key(folder, name, &stat)?;
        Ok(key.map(|key| (key, stat)))
    }

    /// Opens the folder `id` of `tree`. `None` if it is not there any more. Never follows a link, so
    /// it cannot lead out of the synced folder.
    fn folder(&self, tree: &Tree, id: FileId) -> io::Result<Option<OwnedFd>> {
        let mut folder = self.root.try_clone()?;
        if id == FileId::ROOT {
            return Ok(Some(folder));
        }
        for name in tree.names(id) {
            // To open it would mount a disk that is only mounted when somebody needs it.
            let there = look(&folder, name.as_ref())?;
            if there.is_none_or(|stat| stat.st_dev != self.disk) {
                return Ok(None);
            }
            folder = match open_folder(&folder, name) {
                Ok(folder) => folder,
                Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => return Ok(None),
                Err(error) => return Err(error.into()),
            };
        }
        let is_same = self.keys.get(id) == Some(&key_of(&folder)?);
        Ok(is_same.then_some(folder))
    }

    /// The folder in which `id` is, and its name there. `None` if it is not where and as it was at
    /// the last scan.
    fn find(&mut self, id: FileId) -> io::Result<Option<(OwnedFd, String)>> {
        if let Some((folder, name)) = self.place(id)?
            && self.is_at(&folder, &name, id)?
        {
            return Ok(Some((folder, name)));
        }
        // There may have been no event, but the next scan has to notice it.
        self.found.distrust(id);
        Ok(None)
    }

    /// The folder in which `id` was at the last scan if that is still there, and its name then.
    fn place(&self, id: FileId) -> io::Result<Option<(OwnedFd, String)>> {
        let Some(node) = self.local().get(id) else {
            return Ok(None);
        };
        let folder = self.folder(self.local(), node.parent)?;
        Ok(folder.map(|folder| (folder, node.name.clone())))
    }

    /// Whether `name` in `folder` is `id`, as it was at the last scan.
    fn is_at(&mut self, folder: &OwnedFd, name: &str, id: FileId) -> io::Result<bool> {
        let found = self.look(folder, name.as_ref())?;
        if found.is_none_or(|(key, _)| self.keys.get(id) != Some(&key)) {
            return Ok(false);
        }
        match self.local().get(id).map(|node| node.kind) {
            Some(Kind::File(content)) if !self.ignored().contains(&id) => {
                let is_same = read_hash(folder, name.as_ref())? == Some(content);
                if !is_same {
                    // The same goes for its stamp.
                    self.found.stamps.remove(&id);
                    self.kept.remove(&id);
                }
                Ok(is_same)
            }
            _ => Ok(true),
        }
    }

    /// Whether another file here still has the content that `id` had at the last scan. What is ignored
    /// does not count, because nobody knows its content.
    fn has_copy(&mut self, id: FileId) -> io::Result<bool> {
        let kind = self.local().get(id).map(|node| node.kind);
        let nodes = self.local().iter();
        let copies = nodes.filter(|(other, node)| *other != id && Some(node.kind) == kind);
        let copies = copies.map(|(other, _)| other);
        let copies: Vec<_> = copies.filter(|it| !self.ignored().contains(it)).collect();
        for copy in copies {
            if self.find(copy)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Opens the file `id`. `None` if it is not where and as it was at the last scan. It can still
    /// change while it is read.
    pub fn read(&mut self, id: FileId) -> io::Result<Option<File>> {
        let place = self.find(id)?;
        place.map_or(Ok(None), |(folder, name)| open_file(&folder, name.as_ref()))
    }

    /// Does the next operation of a plan, and nothing by halves, also if the process is killed.
    /// `bytes` are the content that it gives a file. When this returns, it is safely on the disk.
    ///
    /// False if the user was faster, or if the operation relies on one that was left out. Whatever
    /// is there now stays. Also if nobody knows how it ended. A new scan is needed then.
    ///
    /// # Errors
    /// The operation is not possible, for example because the disk is full. Others may still be.
    pub fn apply(&mut self, op: &Op, bytes: &mut dyn Read) -> io::Result<bool> {
        self.apply_after(op, bytes, true, &mut |_| Ok(()))
    }

    /// The same, but calls `store` before anything is visible. After that, the next process knows
    /// everything that has to be known if this one is killed.
    ///
    /// Unless `is_sent`, a new version replaces a file only if another one here has the old content,
    /// for example the copy after a conflict. Its user can delete that during the download.
    pub(crate) fn apply_after(
        &mut self,
        op: &Op,
        bytes: &mut dyn Read,
        is_sent: bool,
        store: &mut dyn FnMut(Changes) -> io::Result<()>,
    ) -> io::Result<bool> {
        let is_done = match op {
            Op::Create { .. } => self.create(op, bytes, None, store)?,
            Op::Edit { id, content } => self.replace(*id, *content, bytes, is_sent, store)?,
            Op::Move { id, parent, name } => {
                store(self.take_changes())?;
                self.rename(*id, *parent, name)?
            }
            Op::Delete { id } => {
                store(self.take_changes())?;
                self.delete(*id)?
            }
        };
        Ok(is_done && self.found.apply(op).is_ok())
    }

    /// Does `op`, which creates a copy of the file `id`. Whoever may not read that one may not read the
    /// copy either. Otherwise as [`Folder::apply_after`].
    pub(crate) fn copy_after(
        &mut self,
        id: FileId,
        op: &Op,
        store: &mut dyn FnMut(Changes) -> io::Result<()>,
    ) -> io::Result<bool> {
        let Some((folder, name)) = self.find(id)? else {
            return Ok(false);
        };
        let rights = Rights::of(&folder, &name);
        let (Some(rights), Some(mut file)) = (rights, open_file(&folder, name.as_ref())?) else {
            return Ok(false);
        };
        let is_done = self.create(op, &mut file, Some(&rights), store)?;
        Ok(is_done && self.found.apply(op).is_ok())
    }

    fn create(
        &mut self,
        op: &Op,
        bytes: &mut dyn Read,
        rights: Option<&Rights>,
        store: &mut dyn FnMut(Changes) -> io::Result<()>,
    ) -> io::Result<bool> {
        let Op::Create {
            id,
            parent,
            name,
            kind,
        } = op
        else {
            return Ok(false);
        };
        let (id, parent) = (*id, *parent);
        let Some(folder) = self.free_place(parent, name)? else {
            return Ok(false);
        };
        may_change(&folder)?;
        let unfinished = self.prepare(id, *kind, bytes, rights, store)?;
        // That can take minutes, and the user may have moved the folder out of here.
        let Some(folder) = self.free_place(parent, name)? else {
            clear(&unfinished)?;
            return Ok(false);
        };
        if let Err(error) = relocate(&unfinished, PARTIAL, &folder, name) {
            clear(&unfinished)?;
            return was_faster(error);
        }
        self.keys.settle(id, true);
        Ok(self.is_safe(fsync(&folder)))
    }

    fn replace(
        &mut self,
        id: FileId,
        content: Content,
        bytes: &mut dyn Read,
        is_sent: bool,
        store: &mut dyn FnMut(Changes) -> io::Result<()>,
    ) -> io::Result<bool> {
        let Some((folder, name)) = self.find(id)? else {
            return Ok(false);
        };
        may_change(&folder)?;
        let Some(rights) = Rights::of(&folder, &name) else {
            return Ok(false);
        };
        let kind = Kind::File(content);
        let unfinished = self.prepare(id, kind, bytes, Some(&rights), store)?;
        // As in `create`.
        let Some((folder, _)) = self.place(id)? else {
            clear(&unfinished)?;
            self.found.distrust(id);
            return Ok(false);
        };
        // What is about to be there may be the only version of its user, unlike what is `PARTIAL`.
        let complete = make_folder(&unfinished, COMPLETE)?;
        relocate(&unfinished, PARTIAL, &complete, &name)?;
        let exchange = || renameat_with(&complete, &name, &folder, &name, RenameFlags::EXCHANGE);
        if let Err(error) = exchange() {
            unlinkat(&complete, &name, AtFlags::empty())?;
            return was_faster(error);
        }
        // From here on, the next scan has to find out what is there if something goes wrong.
        let is_same = self.is_at(&complete, &name, id);
        let is_same = is_same.and_then(|is_same| Ok(is_same && (is_sent || self.has_copy(id)?)));
        if !is_same.unwrap_or(false) || Rights::of(&complete, &name) != Some(rights) {
            // The user saved it during the download, changed the only copy or decided who may read it.
            let _ = exchange();
            return Ok(false);
        }
        let is_removed = fsync(&folder).and_then(|()| unlinkat(&complete, &name, AtFlags::empty()));
        if !self.is_safe(is_removed) {
            return Ok(false);
        }
        self.keys.settle(id, true);
        Ok(true)
    }

    fn rename(&mut self, id: FileId, parent: FileId, name: &str) -> io::Result<bool> {
        if let Some(Reason::Name(_)) = self.left_out().get(&id) {
            // The name that it has in the tree is not really taken.
            return Ok(true);
        }
        let (Some((from, old)), Some(to)) = (self.find(id)?, self.free_place(parent, name)?) else {
            return Ok(false);
        };
        if let Err(error) = relocate(&from, &old, &to, name) {
            return was_faster(error);
        }
        Ok(self.is_safe(fsync(&to).and_then(|()| fsync(&from))))
    }

    fn delete(&mut self, id: FileId) -> io::Result<bool> {
        let Some((folder, name)) = self.find(id)? else {
            return Ok(false);
        };
        if self.local().get(id).map(|node| node.kind) == Some(Kind::Folder) {
            // Nothing happens if there is something in it.
            if let Err(error) = unlinkat(&folder, &name, AtFlags::REMOVEDIR) {
                return was_faster(error);
            }
        } else {
            let complete = make_folder(&make_folder(&self.root, UNFINISHED)?, COMPLETE)?;
            if let Err(error) = relocate(&folder, &name, &complete, &name) {
                return was_faster(error);
            }
            // As above.
            let is_same = self.is_at(&complete, &name, id);
            if !is_same.unwrap_or(false) {
                // The user saved it a moment ago.
                let _ = relocate(&complete, &name, &folder, &name);
                return Ok(false);
            }
            if unlinkat(&complete, &name, AtFlags::empty()).is_err() {
                return Ok(false);
            }
        }
        self.keys.forget(id);
        Ok(self.is_safe(fsync(&folder)))
    }

    /// Whether what was just done survives a power failure. If nobody knows, the next scan has to make
    /// sure of that.
    fn is_safe(&mut self, result: Result<(), Errno>) -> bool {
        self.is_unsafe |= result.is_err();
        result.is_ok()
    }

    /// The folder `parent` if there is no `name` in it.
    fn free_place(&mut self, parent: FileId, name: &str) -> io::Result<Option<OwnedFd>> {
        let Some(folder) = self.folder(self.local(), parent)? else {
            // If another disk was mounted there, no event says so.
            self.found.distrust(parent);
            return Ok(None);
        };
        let is_free = self.look(&folder, name.as_ref())?.is_none();
        Ok(is_free.then_some(folder))
    }

    /// Makes what gets a place as `id`, and stores that it is about to be `id`. Returns the folder in
    /// which it is [`PARTIAL`].
    fn prepare(
        &mut self,
        id: FileId,
        kind: Kind,
        bytes: &mut dyn Read,
        rights: Option<&Rights>,
        store: &mut dyn FnMut(Changes) -> io::Result<()>,
    ) -> io::Result<OwnedFd> {
        let unfinished = make_folder(&self.root, UNFINISHED)?;
        let mut prepare = || {
            match kind {
                Kind::File(content) => download(&unfinished, content, bytes, rights)?,
                Kind::Folder => mkdirat(&unfinished, PARTIAL, Mode::from_raw_mode(0o777))?,
            }
            self.keys.settle(id, false);
            if let Some((key, _)) = self.look(&unfinished, PARTIAL.as_ref())? {
                self.keys.prepare(id, key);
            }
            store(self.take_changes())
        };
        let result = prepare();
        if result.is_err() {
            // Otherwise it takes up space until the next scan.
            let _ = clear(&unfinished);
        }
        result.map(|()| unfinished)
    }

    /// Where a process that was killed may have left something to clear up.
    fn unfinished(&self) -> io::Result<Option<OwnedFd>> {
        match open_folder(&self.root, UNFINISHED) {
            _ if self.only_looks => Ok(None),
            Err(Errno::NOENT) => Ok(None),
            unfinished => Ok(Some(unfinished?)),
        }
    }

    /// Clears up after a process that was killed. A file that it took out of its place is deleted
    /// if the server has it. For the others see [`Folder::give_back`].
    fn recover(&mut self, synced: &Synced, remote: &Tree) -> io::Result<()> {
        let Some(unfinished) = self.unfinished()? else {
            return Ok(());
        };
        clear(&unfinished)?;
        let complete = match make_folder(&unfinished, COMPLETE) {
            // Then there is nothing in it either, and the scan may find what makes room.
            Err(error) if is_full(&error) => return Ok(()),
            complete => complete?,
        };
        for name in entries(&complete)? {
            // `None` for what the user had put in the place of a file, or made unreadable.
            let content = read_hash(&complete, &name).unwrap_or(None);
            if content.is_none() && unlinkat(&complete, &*name, AtFlags::REMOVEDIR).is_ok() {
                continue; // An empty folder.
            }
            let key = self.look(&complete, &name)?.map(|(key, _)| key);
            let ids: Vec<_> = key.iter().flat_map(|key| self.keys.ids(key)).collect();
            let old = ids.iter().filter_map(|id| synced.get(*id));
            let mut nodes = remote.iter().map(|(_, node)| node).chain(old);
            if content.is_some_and(|content| nodes.any(|node| node.kind == Kind::File(content))) {
                unlinkat(&complete, &*name, AtFlags::empty())?;
            } else {
                // If a new version took its place, that one has its id.
                ids.into_iter().for_each(|id| self.keys.settle(id, true));
            }
        }
        Ok(())
    }

    /// Whatever [`Folder::recover`] left is deleted if the last scan found the same content, for example
    /// in the copy after a conflict. Otherwise the user gets it back, but nobody knows where it was.
    /// Says whether there is something new in the folder then.
    fn give_back(&self) -> io::Result<bool> {
        let Some(unfinished) = self.unfinished()? else {
            return Ok(false);
        };
        let complete = match open_folder(&unfinished, COMPLETE) {
            Err(Errno::NOENT) => return Ok(false),
            complete => complete?,
        };
        let mut is_empty = true;
        for name in entries(&complete)? {
            let kind = read_hash(&complete, &name).unwrap_or(None).map(Kind::File);
            let is_same = |(id, node): (FileId, &Node)| {
                Some(node.kind) == kind && !self.ignored().contains(&id)
            };
            if self.local().iter().any(is_same) {
                unlinkat(&complete, &*name, AtFlags::empty())?;
            } else {
                is_empty = false;
            }
        }
        if is_empty {
            return Ok(false);
        }
        for number in 1.. {
            let name = match number {
                1 => RECOVERED.to_string(),
                _ => format!("{RECOVERED} {number}"),
            };
            match relocate(&unfinished, COMPLETE, &self.root, &name) {
                Err(Errno::EXIST) => {}
                result => {
                    result?;
                    break;
                }
            }
        }
        fsync(&self.root)?;
        Ok(true)
    }
}

impl Found {
    fn new() -> Self {
        Self {
            local: Tree::default(),
            ignored: BTreeSet::new(),
            left_out: BTreeMap::new(),
            without_rule: BTreeSet::new(),
            stamps: Map::default(),
            unsettled: BTreeSet::from([FileId::ROOT]),
            unread: BTreeSet::new(),
            is_guess: false,
        }
    }

    fn apply(&mut self, op: &Op) -> Result<(), engine::Error> {
        self.local.apply(op)?;
        match op {
            Op::Create { id, kind, .. } if *kind == Kind::Folder => _ = self.unsettled.insert(*id),
            Op::Delete { id } => _ = self.unsettled.remove(id),
            _ => {}
        }
        Ok(())
    }

    /// Notes that `id` was found in this place. If something else is there, `name` becomes longer.
    /// `look_alikes` counts how often, for the whole folder, so that nobody tries again what is taken.
    fn put(
        &mut self,
        id: FileId,
        parent: FileId,
        name: &mut String,
        kind: Kind,
        stamp: Option<Stamp>,
        look_alikes: &mut usize,
    ) {
        let is_same = |node: &Node| (node.parent, &node.name, node.kind) == (parent, name, kind);
        if self.local.get(id).is_some_and(is_same) {
            self.decide_again(id);
        } else {
            self.take(id);
            let create = |name: &String| Op::Create {
                id,
                parent,
                name: name.clone(),
                kind,
            };
            let len = name.len();
            while self.local.apply(&create(name)).is_err() {
                name.truncate(len);
                name.push(char::REPLACEMENT_CHARACTER);
                if *look_alikes > 0 {
                    name.push_str(&look_alikes.to_string());
                }
                *look_alikes += 1;
            }
        }
        match stamp {
            Some(stamp) if self.stamps.get(&id) == Some(&stamp) => {}
            Some(stamp) => self.stamps.insert(id, stamp),
            None => _ = self.stamps.remove(&id),
        }
    }

    /// Forgets whether and why `id` is not synced.
    fn decide_again(&mut self, id: FileId) {
        self.ignored.remove(&id);
        self.left_out.remove(&id);
        self.without_rule.remove(&id);
    }

    /// Whether a scan knows already that the folder `id` is in its place.
    fn has_found(&self, id: FileId) -> bool {
        let is_found = |node: &Node| !self.unread.contains(&node.parent);
        id == FileId::ROOT || self.local.get(id).is_some_and(is_found)
    }

    /// Whether a scan has found `id` already, and not at `place`. What is no text is never what already
    /// has the name that looks like it.
    fn is_used(&self, id: FileId, place: (FileId, &OsStr)) -> bool {
        let is_elsewhere = |node: &Node| (node.parent, OsStr::new(&node.name)) != place;
        self.has_found(id) && self.local.get(id).is_some_and(is_elsewhere)
    }

    /// Whether `id` is a folder that is synced.
    fn is_open(&self, id: FileId) -> bool {
        let is_folder = |node: &Node| node.kind == Kind::Folder;
        id == FileId::ROOT
            || self.local.get(id).is_some_and(is_folder) && !self.ignored.contains(&id)
    }

    /// Takes `id` out, but not what is in it.
    fn take(&mut self, id: FileId) {
        self.local.take(id);
        self.decide_again(id);
        self.stamps.remove(&id);
    }

    /// The same for what is called `name` in `parent`, if anything is.
    fn take_at(&mut self, parent: FileId, name: &str) -> Option<FileId> {
        let id = self.local.at(parent, name)?;
        self.take(id);
        Some(id)
    }

    /// Forgets what is in `id`, because nobody looks there any more. If a folder from there turns up
    /// elsewhere, it has to be read.
    fn close(&mut self, id: FileId) {
        let mut folders = vec![id];
        while let Some(folder) = folders.pop() {
            self.unsettled.insert(folder);
            let children: Vec<_> = self.local.children(folder).map(|(id, _)| id).collect();
            children.iter().for_each(|&id| self.take(id));
            folders.extend(children);
        }
    }

    /// `rules` are those of the folder in which `id` is.
    fn ignore(&mut self, rules: &Rules, id: FileId, name: &str, is_folder: bool) {
        self.close(id);
        self.stamps.remove(&id);
        self.left_out.remove(&id);
        self.ignored.insert(id);
        match rules.is_ignored(name, is_folder) {
            true => self.without_rule.remove(&id),
            false => self.without_rule.insert(id),
        };
    }

    /// Makes the next scan read the folder `id` and those above it.
    fn distrust(&mut self, id: FileId) {
        let mut next = Some(id);
        while let Some(id) = next {
            if self.is_open(id) {
                self.unsettled.insert(id);
            }
            next = self.local.get(id).map(|node| node.parent);
        }
    }

    /// Makes the next scan read every folder.
    fn distrust_all(&mut self) {
        let ids = self.local.iter().map(|(id, _)| id);
        let folders = ids.filter(|&id| self.is_open(id));
        self.unsettled = iter::once(FileId::ROOT).chain(folders).collect();
    }

    /// Notes why `id` is not synced. Fails if it is already and may be the same as before.
    fn leave_out(
        &mut self,
        synced: &Synced,
        remote: &Tree,
        id: FileId,
        reason: Reason,
    ) -> io::Result<()> {
        let node = self.local.get(id);
        let there = node.and_then(|node| remote.at(node.parent, &node.name));
        let is_synced = match reason {
            Reason::Link | Reason::Special => false,
            // It has only got another name, and the one in the tree is not the real one.
            Reason::Name(_) => synced.get(id).is_some(),
            // If the server has it as `id`, this device has it from there. For what else was here, see
            // [`Folder::check_missing`].
            _ => synced.get(id).is_some() || there == Some(id),
        };
        if id == FileId::ROOT || is_synced {
            return Err(self.not_possible(id, &reason));
        }
        self.close(id);
        self.left_out.insert(id, reason);
        self.ignored.insert(id);
        Ok(())
    }

    fn not_possible(&self, id: FileId, reason: &Reason) -> io::Error {
        let path = self.local.names(id).join("/");
        let message = format!("{path:?} is synced, but that is not possible any more: {reason:?}");
        io::Error::other(message)
    }
}

fn unreadable(error: io::Error) -> Reason {
    Reason::Unreadable(error.kind())
}

/// The rules for what is in `folder`, which is `node`. `above` are those of the folder it is in.
fn read_rules(
    folder: &OwnedFd,
    above: Option<Rules>,
    node: Option<&Node>,
) -> Result<Rules, Reason> {
    let read_with = |path: &Path, flags| -> io::Result<Option<Vec<u8>>> {
        let Some(mut file) = open_file_with(folder, path.as_ref(), flags)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    };
    let read = |path: &Path| read_with(path, OFlags::NOFOLLOW);
    let [gitignore, cloudignore, laguneignore] = RULE_FILES.map(|name| read(name.as_ref()));
    let gitignore = gitignore.map_err(unreadable)?.unwrap_or_default();
    let cloudignore = cloudignore.map_err(unreadable)?.unwrap_or_default();
    let laguneignore = laguneignore.map_err(unreadable)?.unwrap_or_default();
    let mut repository = None;
    if statat(folder, ".git", AtFlags::SYMLINK_NOFOLLOW).is_ok() {
        let mut git = PathBuf::from(".git");
        // In a submodule or another worktree, that is a file which says where the folder is.
        if let Some(link) = read(&git).map_err(unreadable)?
            && let Some(path) = link.strip_prefix(b"gitdir: ")
        {
            git = OsStr::from_bytes(path.trim_ascii_end()).into();
            open_folder(folder, &*git).map_err(|_| Reason::Repository)?;
        }
        // Git follows a link here, and the index can be outside of the synced folder anyway.
        let index = read_with(&git.join("index"), OFlags::empty());
        let index = index.map_err(|_| Reason::Repository)?;
        let tracked = index.map_or(Some(Tracked::default()), |index| Tracked::parse(&index));
        repository = Some(tracked.ok_or(Reason::Repository)?);
    }
    let files = IgnoreFiles {
        gitignore: &gitignore,
        cloudignore: &cloudignore,
        laguneignore: &laguneignore,
        repository,
    };
    Ok(rules_below(above, node, files))
}

/// The same with the bytes of the files that decide.
fn rules_below(above: Option<Rules>, node: Option<&Node>, files: IgnoreFiles) -> Rules {
    match (above, node) {
        (Some(above), Some(node)) => above.enter(&node.name, files),
        _ => Rules::new(files),
    }
}

fn open_folder(folder: impl AsFd, path: impl Arg) -> Result<OwnedFd, Errno> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    openat(folder, path, flags, Mode::empty())
}

/// Opens the folder `name`, which only this program uses. Creates it if it is not there. Nobody else
/// may look into it, because what is in it can come from a private folder.
fn make_folder(folder: &OwnedFd, name: &str) -> io::Result<OwnedFd> {
    match mkdirat(folder, name, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => Ok(open_folder(folder, name)?),
        Err(error) => Err(error.into()),
    }
}

/// Fails if the file system cannot swap two files, such as NTFS and network drives. No other way to put a
/// new version in the place of a file keeps what its user saves at that moment, also after a kill.
fn try_swap(root: &OwnedFd) -> io::Result<()> {
    let unfinished = make_folder(root, UNFINISHED)?;
    let names = ["swapped", "swapped too"];
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let create = |name| openat(&unfinished, name, flags, Mode::RUSR | Mode::WUSR).map(drop);
    let result = names.into_iter().try_for_each(create).and_then(|()| {
        let [one, other] = names;
        renameat_with(&unfinished, one, &unfinished, other, RenameFlags::EXCHANGE)
    });
    for name in names {
        // If this fails or the process is killed, they are still where nothing is ever synced.
        let _ = unlinkat(&unfinished, name, AtFlags::empty());
    }
    Ok(result?)
}

/// How `name` in `folder` looks, without following a link. `None` if there is nothing.
fn look(folder: &OwnedFd, name: &OsStr) -> io::Result<Option<Stat>> {
    match statat(folder, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// `None` if there is no file, but maybe something else.
fn open_file(folder: &OwnedFd, name: &OsStr) -> io::Result<Option<File>> {
    open_file_with(folder, name, OFlags::NOFOLLOW)
}

fn open_file_with(folder: &OwnedFd, name: &OsStr, flags: OFlags) -> io::Result<Option<File>> {
    // Without `NONBLOCK`, a pipe would wait for somebody who writes to it.
    let flags = flags | OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    match openat(folder, name, flags, Mode::empty()) {
        Ok(file) => {
            let file = File::from(file);
            let is_file = file.metadata()?.is_file();
            Ok(is_file.then_some(file))
        }
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::NXIO) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn read_hash(folder: &OwnedFd, name: &OsStr) -> io::Result<Option<Content>> {
    let file = open_file(folder, name)?;
    file.map(|file| hash(&file)).transpose()
}

fn hash(file: &File) -> io::Result<Content> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(file)?;
    Ok(Content(hasher.finalize().into()))
}

fn key_of(folder: &OwnedFd) -> io::Result<Key> {
    Ok(name_to_handle_at(folder, Path::new(""), AT_EMPTY_PATH)?
        .0
        .handle
        .into())
}

/// Fails if nothing in `folder` may be changed. Asked before a download, which can be large. Otherwise
/// all of it would arrive again with every sync, only to fail then.
fn may_change(folder: &OwnedFd) -> Result<(), Errno> {
    let access = Access::WRITE_OK | Access::EXEC_OK;
    accessat(folder, ".", access, AtFlags::empty())
}

/// Something in `folder` is gone, but maybe the system does not say so yet. It holds a lock from the
/// change until the event is there, and whoever reads the folder has to wait for that.
fn wait_for_event(folder: &OwnedFd) {
    if let Ok(mut entries) = Dir::read_from(folder) {
        entries.next();
    }
}

fn entries(folder: &OwnedFd) -> io::Result<Vec<OsString>> {
    let names = Dir::read_from(folder)?.map(|entry| {
        let entry = entry?;
        Ok(OsStr::from_bytes(entry.file_name().to_bytes()).to_owned())
    });
    let names: io::Result<Vec<_>> = names.collect();
    names.map(|mut names| {
        names.retain(|name| name != "." && name != "..");
        names
    })
}

/// Writes [`PARTIAL`] in `unfinished`, so that it survives a power failure.
fn download(
    unfinished: &OwnedFd,
    content: Content,
    bytes: &mut dyn Read,
    rights: Option<&Rights>,
) -> io::Result<()> {
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::TRUNC;
    let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = openat(unfinished, PARTIAL, flags, Mode::from_raw_mode(0o666))?;
    let mut file = File::from(file);
    io::copy(bytes, &mut file)?;
    file.rewind()?;
    if hash(&file)? != content {
        let message = "other bytes than expected";
        return Err(io::Error::new(ErrorKind::InvalidData, message));
    }
    if let Some(rights) = rights {
        rights.give(&file)?;
    }
    file.sync_all()
}

/// Deletes [`PARTIAL`] in `unfinished`, whatever it is.
fn clear(unfinished: &OwnedFd) -> Result<(), Errno> {
    let clear = |flags| match unlinkat(unfinished, PARTIAL, flags) {
        Err(Errno::NOENT) => Ok(()),
        result => result,
    };
    match clear(AtFlags::empty()) {
        Err(Errno::ISDIR) => clear(AtFlags::REMOVEDIR),
        result => result,
    }
}

/// Never replaces anything.
fn relocate(from: &OwnedFd, old: &str, to: &OwnedFd, new: &str) -> Result<(), Errno> {
    renameat_with(from, old, to, new, RenameFlags::NOREPLACE)
}

fn is_full(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded
    )
}

/// Whether `error` only says that the disk is not as it was any more.
fn was_faster(error: Errno) -> io::Result<bool> {
    match error {
        Errno::NOENT | Errno::EXIST | Errno::NOTEMPTY | Errno::NOTDIR => Ok(false),
        error => Err(error.into()),
    }
}
