//! The synced folder on a disk.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs::File,
    io::{self, ErrorKind, Read, Seek},
    iter, mem,
    os::{
        fd::{AsFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

use engine::{
    Content, FileId, IgnoreFiles, Kind, Map, Node, Op, RULE_FILES, Rules, Scan, Synced, Tracked,
    Tree, UNFINISHED,
};
use rustix::{
    fs::{
        Access, AtFlags, CWD, Dir, FileType, FlockOperation, Gid, Mode, OFlags, RenameFlags, Stat,
        accessat, fchmod, fchown, flock, fstat, openat, statat,
    },
    io::Errno,
    path::Arg,
};

use crate::{
    keys::{Changes, Key, Keys},
    steps::{fsync, mkdirat, renameat, renameat_with, step, unlinkat},
};
#[cfg(target_os = "linux")]
use linux as system;
#[cfg(target_os = "macos")]
use macos as system;
use system::{Disk, Events, key_of, mark_of};
pub(crate) use system::{has_older_date, lasting, may_refuse};

/// What this program is still making, in [`UNFINISHED`]. Its user has never seen it.
const PARTIAL: &str = "partial";
/// Where the old version of a file is until it is deleted, in that folder too. It has its name.
const COMPLETE: &str = "complete";
/// Where the user finds what nobody can assign after the process was killed.
const RECOVERED: &str = "recovered";

/// The least time between two scans that look at everything, see [`Folder::look_for_open_files`].
const LOOKS: Duration = Duration::from_secs(10);

/// So often in a row a scan reads the folders where the system has what is missing. Then it moves all the
/// time.
const SEARCHES: usize = 10;

/// How many threads read files at once after a restart, see [`Folder::read_ahead`].
const READERS: usize = 4;
/// How large such a file may be. For larger ones it is best to read one after the other.
const SMALL: i64 = 1 << 20;

/// Why a file is in [`Found::unclear`].
const UNCLEAR: &str = "the system does not say where it is or how it looks, so it counts as \
                       unchanged. Allow your user to read it, or delete it";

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
    /// Another program has its content elsewhere, and would have to bring it back first.
    Placeholder,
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
            Self::Placeholder => write!(
                f,
                "its content is only in the cloud of another program, such as iCloud"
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
    // On Linux the nanoseconds have no sign.
    #[allow(clippy::unnecessary_cast)]
    fn of(stat: &Stat) -> Self {
        Self {
            inode: stat.st_ino,
            size: stat.st_size,
            modified: time(stat.st_mtime, stat.st_mtime_nsec as i64),
            changed: time(stat.st_ctime, stat.st_ctime_nsec as i64),
        }
    }
}

/// Who may read and write a file, and what else a new version of it keeps.
#[derive(PartialEq, Eq)]
struct Rights {
    group: Gid,
    /// With an ACL, what this says about the group is only the most that the ACL can give.
    mode: Mode,
    /// Empty if there is none.
    acl: system::Acl,
    attributes: system::Attributes,
}

impl Rights {
    /// `None` if nobody can say.
    fn of(folder: &OwnedFd, name: &str) -> Option<Self> {
        let file = open_file(folder, name.as_ref()).ok()??;
        let stat = fstat(&file).ok()?;
        Some(Self {
            group: Gid::from_raw(stat.st_gid),
            mode: Mode::from_raw_mode(stat.st_mode),
            acl: system::acl(&file).ok()?,
            attributes: system::attributes(&file).ok()?,
        })
    }

    fn give(&self, file: &File) -> io::Result<()> {
        // The access control list may forbid that.
        system::set_attributes(file, &self.attributes)?;
        // Nobody runs these bytes with the rights of somebody else. The system takes that away too when
        // a file is written to.
        let mode = self.mode - (Mode::SUID | Mode::SGID);
        let mode = match fchown(file, None, Some(self.group)) {
            // The user is not in that group, or it has no number in this container. What it may do is
            // not for another one, and what it may not do is now not for all others either.
            Err(Errno::PERM | Errno::INVAL) => mode - Mode::RWXG - self.refused_to_group(),
            result => result.map(|()| mode)?,
        };
        system::set_acl(file, &self.acl)?;
        Ok(fchmod(file, mode)?)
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
    disk: Disk,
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
    events: Events,
    /// One of them said that something happened after the last scan began to read.
    has_news: bool,
    /// And that this was about a file with rules.
    has_new_rules: bool,
    /// How the files with rules looked that were not as at the last scan, see [`Folder::compare_rules`].
    new_rules: BTreeMap<(FileId, &'static str), Option<Stamp>>,
    /// When everything was looked at, see [`Folder::look_for_open_files`].
    looked: Instant,
}

/// What the system said about the folders.
enum Event {
    /// There was something that it does not say any more.
    Dropped,
    /// It happened in the folder `id`.
    In {
        id: FileId,
        /// `None` if it was about the folder itself.
        name: Option<OsString>,
        /// It may have been elsewhere before.
        is_new: bool,
    },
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
    /// The files that have a resource fork.
    with_fork: BTreeSet<FileId>,
    /// The synced files that nobody may look at, or that are gone and nobody may ask where to. They stay as
    /// they were synced.
    unclear: BTreeSet<FileId>,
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
        let root = open_folder(CWD, path).map_err(system::explain)?;
        Ok(Self {
            disk: Disk::of(&root, path)?,
            root,
            found: Found::new(),
            keys: Keys::default(),
            kept: BTreeMap::new(),
            is_unsafe: true,
            mark: None,
            only_looks: false,
            read_before: Contents::new(),
            events: Events::new(),
            has_news: false,
            has_new_rules: false,
            new_rules: BTreeMap::new(),
            looked: Instant::now(),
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
            unfinished => Some(mark_of(&unfinished?)?),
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
        let mark = mark_of(&make_folder(&self.root, UNFINISHED)?)?;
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
            system::sync_disk(&self.root)?;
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
    ///
    /// What the server has from the Finder, for example because a device with Linux sent it, is in there. It stays
    /// out of the folder, but nobody has deleted it.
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
        for id in self.not_here(remote) {
            if let Some(node) = remote.get(id)
                && is_file_of_finder(node)
                && self.found.is_open(node.parent)
            {
                let Node { parent, name, kind } = node.clone();
                let op = Op::Create {
                    id,
                    parent,
                    name,
                    kind,
                };
                // Not if a folder is called like that here.
                let _ = local.to_mut().apply(&op);
            }
        }
        (local, ignored)
    }

    /// What is here and has the name of a file of the Finder on the server.
    pub(crate) fn of_finder_elsewhere(&self, remote: &Tree) -> Vec<FileId> {
        if !system::HAS_FINDER {
            return Vec::new();
        }
        let mut ids = remote.differences(self.local());
        ids.retain(|&id| {
            self.local().get(id).is_some() && remote.get(id).is_some_and(is_file_of_finder)
        });
        ids
    }

    /// What only the server has, if files of the Finder can be among that.
    pub(crate) fn not_here(&self, remote: &Tree) -> Vec<FileId> {
        if !system::HAS_FINDER {
            return Vec::new();
        }
        let mut ids = remote.differences(self.local());
        ids.retain(|&id| self.local().get(id).is_none());
        ids
    }

    /// What has the place that `op` needs, and stays there. It is something closed, or something whose name
    /// is the same for the disk. Also if nobody knows where the file is that `op` is about.
    pub(crate) fn in_the_way(&self, op: &Op) -> Option<String> {
        if self.found.unclear.contains(&op.id()) {
            return Some(UNCLEAR.into());
        }
        let (Op::Create { parent, name, .. } | Op::Move { parent, name, .. }) = op else {
            return None;
        };
        let Some(id) = self.local().at(*parent, name) else {
            let similar = self.similar_name(*parent, name)?;
            // It may be about to get this name itself.
            let is_other = self.local().at(*parent, similar.to_str()?) != Some(op.id());
            return is_other.then(|| {
                format!("{similar:?} has its place, and this disk takes both names for one")
            });
        };
        let reason = self.ignored().contains(&id).then(|| self.closed(id))??;
        // The name that it has in the tree is not really taken.
        (!matches!(reason, Reason::Name(_)))
            .then(|| format!("{name:?} is not synced here and has its place: {reason}"))
    }

    /// See [`similar_name`]. If nobody can say, `None` too.
    fn similar_name(&self, parent: FileId, name: &str) -> Option<OsString> {
        if !system::TAKES_SIMILAR_NAMES {
            return None;
        }
        let folder = self.folder(self.local(), parent).ok()??;
        similar_name(&folder, name.as_ref()).ok()?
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

    /// Whether the file `id` has a resource fork, which is not synced.
    pub(crate) fn has_fork(&self, id: FileId) -> bool {
        self.found.with_fork.contains(&id)
    }

    /// The path of everything that is not synced, and why. Also of files of which a part is not.
    pub fn not_synced(&self) -> impl Iterator<Item = (String, String)> {
        let path = |id| self.local().names(id).join("/");
        let with_fork = self.found.with_fork.iter().map(move |&id| {
            let reason = "its resource fork, a second content that only macOS has, is not synced";
            (path(id), reason.into())
        });
        let unclear = self.found.unclear.iter();
        let unclear = unclear.map(move |&id| (path(id), UNCLEAR.into()));
        let ignored = self.ignored().iter().map(|&id| {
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
        });
        ignored.chain(with_fork).chain(unclear)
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
    pub(crate) fn wait(&mut self, timeout: Duration) -> bool {
        // The system says it only once, and the device also asks during a sync.
        self.has_news && !breaks("late") || self.events.wait(timeout, &self.found)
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
        self.look_for_open_files();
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
        let (now, is_complete) = match self.walk(synced, remote, new_id, &before.local) {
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
        self.events.retain(|id| self.found.is_open(id));
        // It is not there, so it never got its place, or its user has deleted it.
        for id in self.keys.prepared().keys().copied().collect::<Vec<_>>() {
            self.keys.settle(id, false);
        }
        self.kept.clear();
        Ok(())
    }

    /// Makes this scan look at everything if the last time was long ago and the system says nothing about
    /// what a program writes until it closes the file.
    fn look_for_open_files(&mut self) {
        let Some(pause) = system::PAUSE_PER_FILE else {
            return;
        };
        let since = self.looked.elapsed();
        let files = || u32::try_from(self.local().iter().count()).unwrap_or(u32::MAX);
        if since >= LOOKS && since >= pause * files() {
            self.found.distrust_all();
            self.looked = Instant::now();
        }
    }

    /// Reads the files that are the same as before the restart, several at once. The scan then only looks
    /// at them, and reads all others itself.
    fn read_ahead(&mut self, synced: &Synced) {
        // Whatever changes a file from now on also changes its stamp then.
        let Some(start) = system::time(&self.root) else {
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
        let key = self.disk.key(folder, node.name.as_ref(), &stat).ok()??;
        // The scan only notes a resource fork if it reads the file itself.
        let is_same = stat.st_size <= SMALL
            && self.keys.get(id) == Some(&key)
            && !system::has_resource_fork(&stat)
            && hash(&file).ok()? == content;
        if is_same && !self.only_looks {
            system::sync_read(&file).ok()?;
        }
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
        let path = |id| {
            let mut trees = [before, remote].into_iter();
            let tree = trees.find(|tree| tree.get(id).is_some());
            let name = || synced.get(id).map(|node| node.name.clone());
            tree.map(|tree| tree.names(id).join("/")).or_else(name)
        };
        // What the look before did not find either.
        let mut missed = None;
        let mut searches = 0;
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
                    let mut denied = Vec::new();
                    let found = self.search(&missing, before, &path, &mut denied);
                    if found.is_err() || matches!(found, Ok(None)) && !denied.is_empty() {
                        // If a folder hides it that nobody can read, this names the folder.
                        self.check_missing(synced, remote, before)?;
                    }
                    let Some(id) = found? else {
                        for (id, error) in denied {
                            if !self.leave_unclear(id, synced, before) {
                                return Err(error);
                            }
                        }
                        return Ok(());
                    };
                    searches += 1;
                    if searches > SEARCHES {
                        let path = path(id).unwrap_or_default();
                        let message = format!("{path:?} moves all the time");
                        return Err(io::Error::new(ErrorKind::ResourceBusy, message));
                    }
                }
            }
            missed = is_complete.then_some(missing);
            (self.has_news, self.has_new_rules) = (false, false);
            (self.found, is_complete) = self.walk(synced, remote, new_id, before)?;
        }
    }

    /// One of `missing` that the system has in a folder that is synced, if there is any. The next look reads
    /// that folder. For `before` see [`Folder::follow_date`]. `path` is only for errors. Those for which the
    /// system does not say anything get into `denied`.
    fn search(
        &mut self,
        missing: &BTreeSet<FileId>,
        before: &Tree,
        path: &dyn Fn(FileId) -> Option<String>,
        denied: &mut Vec<(FileId, io::Error)>,
    ) -> io::Result<Option<FileId>> {
        let mut first = None;
        for &id in missing {
            let Some(key) = self.keys.get(id) else {
                continue;
            };
            let is_seen = (before.get(id).is_some() || breaks("restart")) && !breaks("elsewhere");
            let folder = system::folder_of(&self.root, key, is_seen, &self.found);
            let folder = folder.map_err(|error| {
                let path = path(id).unwrap_or_default();
                let message = format!(
                    "cannot say where {path:?} is now: {error}. Allow your user to read it, or \
                     delete it"
                );
                io::Error::new(error.kind(), message)
            });
            let folder = match folder {
                Ok(Some(folder)) => folder,
                Ok(None) => continue,
                Err(error) if error.kind() == ErrorKind::PermissionDenied && !breaks("denied") => {
                    denied.push((id, error));
                    continue;
                }
                Err(error) => return Err(error),
            };
            // Another name of a hard link was found there.
            let is_there = |id| {
                self.local()
                    .get(id)
                    .is_some_and(|node| node.parent == folder)
            };
            if !self.keys.ids(key).any(is_there) {
                self.found.unsettled.insert(folder);
                first.get_or_insert(id);
            }
        }
        Ok(first)
    }

    /// Puts the file `id` back where it was, so that it does not look deleted. False if that place is gone or
    /// taken.
    fn leave_unclear(&mut self, id: FileId, synced: &Synced, before: &Tree) -> bool {
        let Some(old) = synced.get(id).filter(|old| old.kind != Kind::Folder) else {
            return false;
        };
        let Node { parent, name, .. } = before.get(id).unwrap_or(old);
        if !self.found.is_open(*parent) || self.local().at(*parent, name).is_some() {
            return false;
        }
        self.found.put_unclear(id, *parent, name, old.kind);
        // The next scan asks again.
        self.found.unsettled.insert(*parent);
        true
    }

    /// Whether the rules for `ids` may be other ones than at the last scan. Without events nobody knows.
    pub(crate) fn has_new_rules(&mut self, ids: &[FileId]) -> io::Result<bool> {
        if system::HAS_LATE_EVENTS {
            let (is_same, is_new) = self.compare_rules(ids);
            if is_new {
                // There may be no event that makes the scan read what they are about.
                self.found.distrust_all();
            }
            if is_same || is_new {
                return Ok(is_new);
            }
        }
        // One about rules can be among the lost ones. Those lost in the last look of a scan do not count:
        // if a program writes all the time, that can happen in every scan, and nothing would be sent.
        let (_, is_dropped) = self.receive(&BTreeSet::new())?;
        Ok(self.has_new_rules || is_dropped)
    }

    /// Whether all files with rules above `ids` look as at the last scan, which is false if nobody can say.
    /// Then, whether one of them looks new. It may be nothing that a scan can read, such as a folder, so that
    /// counts only once.
    fn compare_rules(&mut self, ids: &[FileId]) -> (bool, bool) {
        let mut folders = BTreeSet::new();
        for id in ids {
            let mut id = *id;
            while let Some(node) = self.local().get(id)
                && folders.insert(node.parent)
            {
                id = node.parent;
            }
        }
        let (mut is_same, mut is_new) = (true, false);
        for id in folders {
            let Ok(Some(folder)) = self.folder(self.local(), id) else {
                // It has moved or got an older date, and that may have no event either.
                is_same = false;
                is_new |= !breaks("moved-rules") && self.new_rules.insert((id, ""), None).is_none();
                continue;
            };
            self.new_rules.remove(&(id, ""));
            for name in RULE_FILES {
                let Ok(now) = look(&folder, name.as_ref()) else {
                    is_same = false;
                    continue;
                };
                let now = now.map(|stat| Stamp::of(&stat));
                let before = self.local().at(id, name);
                let stamp = before.and_then(|id| self.found.stamps.get(&id));
                if before.is_some() == now.is_some() && stamp == now.as_ref() {
                    self.new_rules.remove(&(id, name));
                } else {
                    is_same = false;
                    is_new |= self.new_rules.insert((id, name), now) != Some(now);
                }
            }
        }
        (is_same, is_new)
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
        // The scan has seen it if another name of a hard link has this place by now, or if it only got a name
        // that is the same for the disk.
        let is_seen =
            self.local().at(*parent, name).is_some() || self.similar_name(*parent, name).is_some();
        if is_there && !is_seen {
            let message = format!("{name:?} is still there, but its folder does not list it");
            return Err(io::Error::other(message));
        }
        Ok(())
    }

    /// Notes in which folders something happened. Says whether something of `missing` may have come
    /// into one of them, or whether their rules may be other ones now. Then, whether the system dropped
    /// events, so that nobody can say.
    fn receive(&mut self, missing: &BTreeSet<FileId>) -> io::Result<(bool, bool)> {
        let (mut has_come, mut is_dropped) = (false, false);
        loop {
            let events = self.events.read(&self.found)?;
            if events.is_empty() {
                return Ok((has_come, is_dropped));
            }
            for event in events {
                self.has_news = true;
                let Event::In { id, name, is_new } = event else {
                    self.found.distrust_all();
                    is_dropped = true;
                    continue;
                };
                if self.found.is_open(id) {
                    self.found.unsettled.insert(id);
                }
                let is_rules = |name: &OsString| RULE_FILES.iter().any(|file| name == *file);
                let is_rules = name.as_ref().is_some_and(is_rules);
                has_come |= is_rules;
                self.has_new_rules |= is_rules;
                // One is enough. Otherwise this may never catch up with something that moves all the time.
                if !missing.is_empty()
                    && !has_come
                    && is_new
                    && let Some(name) = name
                {
                    has_come = self.may_have(id, &name, missing)?;
                }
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
            self.events.wait_for_news(&folder); // It says where it is now.
            return Ok(false);
        };
        let mut ids = self.keys.ids(&key);
        let is_folder = FileType::from_raw_mode(stat.st_mode) == FileType::Directory;
        Ok(match is_folder {
            true => system::EVENTS_NAME_PLACES || ids.all(|id| self.local().get(id).is_none()),
            false => ids.any(|id| missing.contains(&id)),
        })
    }

    /// Reads the folders that are not settled, and applies the rules to what is not synced in the others.
    /// Everything else is as it was. Returns what it found, and false if some of the others have to be
    /// read too. `before` is from the last scan of this process.
    fn walk(
        &mut self,
        synced: &Synced,
        remote: &Tree,
        new_id: &mut dyn FnMut(&str) -> FileId,
        before: &Tree,
    ) -> io::Result<(Found, bool)> {
        let mut now = self.found.clone();
        match self.walk_into(&mut now, synced, remote, new_id, before) {
            Ok(is_complete) => Ok((now, is_complete)),
            Err(error) => {
                self.keep(&now);
                Err(error)
            }
        }
    }

    /// `now` is what the last look found, until this one finds something else, and `last` is `before`.
    fn walk_into(
        &mut self,
        now: &mut Found,
        synced: &Synced,
        remote: &Tree,
        new_id: &mut dyn FnMut(&str) -> FileId,
        last: &Tree,
    ) -> io::Result<bool> {
        let scan = Scan::new(synced, remote);
        let everything = Rules::new(IgnoreFiles {
            laguneignore: b"*",
            ..IgnoreFiles::default()
        });
        let is_ignored = |rules: &FolderRules, id, parent, name: &str, is_folder: bool| {
            let rules = match rules.composed_ignore(name, is_folder) {
                true => &everything,
                false => &rules.written,
            };
            scan.is_ignored(rules, id, parent, name, is_folder)
        };
        let start = system::time(&self.root);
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
        let mut folders: Vec<(FileId, Option<FolderRules>)> = vec![(FileId::ROOT, None)];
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
                let is_watched =
                    !was_settled && self.events.watch(&folder, parent, self.only_looks);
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
                    let is_ignored = is_ignored(&rules, id, parent, &name, is_folder);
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
            let mut denied = Vec::new();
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
                let stat = match look(&folder, &name) {
                    Ok(Some(stat)) => stat,
                    Ok(None) => {
                        self.events.wait_for_news(&folder);
                        continue;
                    }
                    Err(error) if error.kind() == ErrorKind::PermissionDenied && !breaks("hidden") => {
                        let before = gone.get(&*name).copied();
                        // What only the server has there is something else.
                        let id = before
                            .filter(|id| synced.get(*id).is_some() || remote.get(*id).is_none());
                        let old = id.and_then(|id| synced.get(id));
                        if old.is_some_and(|old| old.kind == Kind::Folder) {
                            return Err(failed(error));
                        }
                        if id.is_some() {
                            gone.remove(&*name);
                        }
                        denied.push((name, id));
                        continue;
                    }
                    Err(error) => return Err(failed(error)),
                };
                let file_type = FileType::from_raw_mode(stat.st_mode);
                if file_type != FileType::Directory && is_from_finder(&name) {
                    continue;
                }
                let before = gone.get(&*name).copied();
                // Most files are like this, so nothing else may take long for them.
                if let Some(id) = before
                    && let Some(shown) = name.to_str()
                    && (stat.st_dev, stat.st_nlink) == (self.disk.device, 1)
                    && now.stamps.get(&id) == Some(&Stamp::of(&stat))
                    && !is_ignored(&rules, id, parent, shown, false)
                {
                    gone.remove(&*name);
                    continue;
                }
                let Some(key) = self.disk.key(&folder, &name, &stat).map_err(failed)? else {
                    self.events.wait_for_news(&folder);
                    continue;
                };
                if system::KEYS_HAVE_DATES {
                    self.follow_date(&key, (parent, &*name), last);
                }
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
            for (name, id) in denied {
                is_settled = false;
                let mut shown = name.to_string_lossy().into_owned();
                if let Some(id) = id
                    && let Some(old) = synced.get(id)
                {
                    now.put_unclear(id, parent, &shown, old.kind);
                    continue;
                }
                let id = id.unwrap_or_else(|| {
                    let mut path = now.local.names(parent);
                    path.push(&shown);
                    new_id(&path.join("/"))
                });
                // Nobody can say what it is. As a folder, it keeps its place whatever the server has there.
                now.put(id, parent, &mut shown, Kind::Folder, None, &mut look_alikes);
                if is_ignored(&rules, id, parent, &shown, true) {
                    now.ignore(&rules, id, &shown, true);
                } else {
                    let reason = Reason::Unreadable(ErrorKind::PermissionDenied);
                    now.leave_out(synced, remote, id, reason)?;
                }
            }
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
                let is_ignored = has_name && is_ignored(&rules, id, parent, &shown, is_folder);
                let mut new_stamp = None;
                let content = match file_type {
                    _ if is_ignored => Ok(None),
                    _ if name.to_str().is_none() => Err(Reason::Name(name)),
                    _ if is_mounted => Err(Reason::OtherDisk),
                    _ if system::is_placeholder(&stat) => Err(Reason::Placeholder),
                    FileType::Directory => Ok(None),
                    FileType::RegularFile => {
                        let stamp = Stamp::of(&stat);
                        let content = match self.unchanged(id, &stamp) {
                            None if self.only_looks => read_hash(&folder, &name),
                            None => read_safely(&folder, &name),
                            content => Ok(content),
                        };
                        if let Ok(None) = content {
                            lost.extend(now.take_at(parent, &shown));
                            self.events.wait_for_news(&folder);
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
                if matches!(content, Ok(Some(_))) && system::has_resource_fork(&stat) {
                    now.with_fork.insert(id);
                }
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
        if system::is_deleted(&self.root)? {
            // It looks empty, but that is no reason to delete everything on the other devices.
            let message = "the synced folder itself was deleted";
            return Err(io::Error::new(ErrorKind::NotFound, message));
        }
        Ok(is_complete)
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

    /// Notes that what is at `place` has this key now, if it is the same file with an older date. Since a restart
    /// that is only likely in the same place, because the whole disk may have gone back to an older state and
    /// given the number to another file. That needs another `root`, and what is in `before` was seen in this one.
    fn follow_date(&mut self, key: &Key, place: (FileId, &OsStr), before: &Tree) {
        let here = self.local().at(place.0, &place.1.to_string_lossy());
        let here = here.filter(|&id| self.keys.has_later_date(id, key));
        let mut ids = Vec::from_iter(here);
        // Otherwise all names of a hard link have it already.
        if self.keys.ids(key).next().is_none() {
            let is_seen = |id: &FileId| (before.get(*id).is_some() || breaks("restart")) && !breaks("elsewhere");
            ids.extend(self.keys.ids_with_later_date(key).filter(is_seen));
        }
        for id in ids {
            self.keys.know(id, key.clone());
        }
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
        let look = |folder: OwnedFd| {
            // Its only name may be spelled in another way now.
            if old.parent == place.0
                && looks_like(name, place.1)
                && similar_name(&folder, name)?.is_some()
            {
                return Ok(None);
            }
            self.look(&folder, name)
        };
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

    /// The key of `name` in `folder` and how it looks. `None` if there is nothing any more.
    fn look(&self, folder: &OwnedFd, name: &OsStr) -> io::Result<Option<(Key, Stat)>> {
        let Some(stat) = look(folder, name)? else {
            return Ok(None);
        };
        let key = self.disk.key(folder, name, &stat)?;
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
            if there.is_none_or(|stat| stat.st_dev != self.disk.device) {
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
        if let Err(error) = relocate(&unfinished, PARTIAL, &complete, &name) {
            // Its rights are those of the old version, and that one may be protected.
            clear(&unfinished)?;
            return Err(error.into());
        }
        let exchange = || renameat_with(&complete, &name, &folder, &name, RenameFlags::EXCHANGE);
        if let Err(error) = exchange() {
            unlinkat(&complete, &name, AtFlags::empty())?;
            return was_faster(error);
        }
        // From here on, the next scan has to find out what is there if something goes wrong.
        let is_same = self.is_at(&complete, &name, id);
        let is_same = is_same.and_then(|is_same| Ok(is_same && (is_sent || self.has_copy(id)?)));
        let mut now = Rights::of(&complete, &name);
        if breaks("attributes") && let Some(now) = &mut now { now.attributes = rights.attributes.clone(); }
        if !is_same.unwrap_or(false) || now != Some(rights) {
            // The user saved it during the download, changed the only copy or decided who may read it.
            let _ = exchange();
            system::forget_names(&complete, &name, &unfinished);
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
        let Some((from, old)) = self.find(id)? else {
            return Ok(false);
        };
        let is_here = self.local().get(id).is_some_and(|it| it.parent == parent);
        if is_here && similar_name(&from, name.as_ref())?.is_some_and(|it| it == *old) {
            // It only gets another spelling, so nothing else can be there.
            if let Err(error) = renameat(&from, &old, &from, name) {
                return was_faster(error);
            }
            return Ok(self.is_safe(fsync(&from)));
        }
        let Some(to) = self.free_place(parent, name)? else {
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
            let mut result = unlinkat(&folder, &name, AtFlags::REMOVEDIR);
            if result == Err(Errno::NOTEMPTY)
                && let Some(within) = self.folder(self.local(), id)?
                && let names = entries(&within)?
                && (names.iter().all(|name| is_from_finder(name)) || breaks("finder-any"))
            {
                for name in &names {
                    unlinkat(&within, name, AtFlags::empty())?;
                }
                result = unlinkat(&folder, &name, AtFlags::REMOVEDIR);
            }
            if let Err(error) = result {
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
                Kind::Folder => mkdirat(&unfinished, PARTIAL, Mode::RWXU)?,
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
            with_fork: BTreeSet::new(),
            unclear: BTreeSet::new(),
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

    /// Notes that the file `id` still counts as what was synced, in this place, see [`Found::unclear`].
    fn put_unclear(&mut self, id: FileId, parent: FileId, name: &str, kind: Kind) {
        self.put(id, parent, &mut name.to_owned(), kind, None, &mut 0);
        self.unclear.insert(id);
    }

    /// Forgets whether and why `id` is not synced, or not all of it.
    fn decide_again(&mut self, id: FileId) {
        self.ignored.remove(&id);
        self.left_out.remove(&id);
        self.without_rule.remove(&id);
        self.with_fork.remove(&id);
        self.unclear.remove(&id);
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
    fn ignore(&mut self, rules: &FolderRules, id: FileId, name: &str, is_folder: bool) {
        self.close(id);
        self.stamps.remove(&id);
        self.decide_again(id);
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
    above: Option<FolderRules>,
    node: Option<&Node>,
) -> Result<FolderRules, Reason> {
    let read_with = |path: &Path, flags| -> io::Result<Option<Vec<u8>>> {
        let Some(mut file) = open_file_with(folder, path.as_ref(), flags)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    };
    let read = |path: &Path| read_with(path, OFlags::NOFOLLOW);
    let [gitignore, cloudignore, laguneignore] = RULE_FILES.map(|name| -> io::Result<_> {
        let bytes = read(name.as_ref())?;
        // Elsewhere, a file with a similar name has no rules.
        let is_other = bytes.is_some() && similar_name(folder, name.as_ref())?.is_some();
        Ok(bytes.filter(|_| !is_other))
    });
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
fn rules_below(above: Option<FolderRules>, node: Option<&Node>, files: IgnoreFiles) -> FolderRules {
    let texts = [files.gitignore, files.cloudignore, files.laguneignore];
    let has_composed = above.as_ref().is_some_and(|above| above.composed.is_some())
        || system::TAKES_SIMILAR_NAMES && texts.iter().any(|text| !text.is_ascii());
    let composed = has_composed.then(|| {
        let texts = texts.map(|text| system::composed(&String::from_utf8_lossy(text)));
        let files = IgnoreFiles {
            gitignore: texts[0].as_bytes(),
            cloudignore: texts[1].as_bytes(),
            laguneignore: texts[2].as_bytes(),
            repository: files.repository.clone(),
        };
        match (&above, node) {
            (Some(above), Some(node)) => {
                let above = above.composed.as_ref().unwrap_or(&above.written);
                above.enter(&system::composed(&node.name), files)
            }
            _ => Rules::new(files),
        }
    });
    let written = match (above, node) {
        (Some(above), Some(node)) => above.written.enter(&node.name, files),
        _ => Rules::new(files),
    };
    FolderRules { written, composed }
}

/// The rules for what is in a folder.
#[derive(Clone)]
struct FolderRules {
    /// As they are in the files.
    written: Rules,
    /// The same with one sign for every `ä`, if they have any. In a name on the disk it can also be an `a` with
    /// dots, and nobody sees the difference.
    composed: Option<Rules>,
}

impl FolderRules {
    fn is_ignored(&self, name: &str, is_folder: bool) -> bool {
        self.written.is_ignored(name, is_folder) || self.composed_ignore(name, is_folder)
    }

    fn composed_ignore(&self, name: &str, is_folder: bool) -> bool {
        let rules = self.composed.as_ref();
        rules.is_some_and(|rules| rules.is_ignored(&system::composed(name), is_folder))
    }
}

pub(crate) fn open_folder(folder: impl AsFd, path: impl Arg) -> Result<OwnedFd, Errno> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    openat(folder, path, flags, Mode::empty())
}

/// Opens the folder `name`, which only this program uses. Creates it if it is not there. Nobody else
/// may look into it, because what is in it can come from a private folder.
fn make_folder(folder: &OwnedFd, name: &str) -> io::Result<OwnedFd> {
    match mkdirat(folder, name, Mode::RWXU) {
        Ok(()) => {
            let folder = open_folder(folder, name)?;
            system::make_private(&folder)?;
            Ok(folder)
        }
        Err(Errno::EXIST) => Ok(open_folder(folder, name)?),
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

/// Whether the Finder writes files with this name. Every Mac has its own, so they are not synced there.
fn is_from_finder(name: &OsStr) -> bool {
    system::FINDER_FILES.iter().any(|file| name == *file)
}

/// The same for something in a tree.
pub(crate) fn is_file_of_finder(node: &Node) -> bool {
    node.kind != Kind::Folder && is_from_finder(node.name.as_ref())
}

/// How `name` in `folder` looks, without following a link. `None` if there is nothing.
fn look(folder: &OwnedFd, name: &OsStr) -> io::Result<Option<Stat>> {
    match statat(folder, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// What `folder` finds as `name` if it lists it with another name. Some disks take `a` and `A` for the same.
fn similar_name(folder: &OwnedFd, name: &OsStr) -> io::Result<Option<OsString>> {
    if !system::TAKES_SIMILAR_NAMES {
        return Ok(None);
    }
    let Some(stat) = look(folder, name)? else {
        return Ok(None);
    };
    let entries = entries(folder)?;
    if entries.iter().any(|entry| entry == name) {
        return Ok(None);
    }
    for entry in entries {
        if looks_like(&entry, name)
            && look(folder, &entry)?.is_some_and(|found| found.st_ino == stat.st_ino)
        {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

/// Whether some disks may take these two names for the same.
fn looks_like(one: &OsStr, other: &OsStr) -> bool {
    !one.is_ascii() || !other.is_ascii() || one.eq_ignore_ascii_case(other)
}

pub(crate) fn breaks(what: &str) -> bool {
    std::env::var("LAGUNE_BREAK").is_ok_and(|it| it == what)
}

/// `None` if there is no file, but maybe something else.
fn open_file(folder: &OwnedFd, name: &OsStr) -> io::Result<Option<File>> {
    open_file_with(folder, name, OFlags::NOFOLLOW)
}

fn open_file_with(folder: &OwnedFd, name: &OsStr, flags: OFlags) -> io::Result<Option<File>> {
    system::check_before_opening(folder, name)?;
    // Without `NONBLOCK`, a pipe would wait for somebody who writes to it.
    let flags = flags | OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    match openat(folder, name, flags, Mode::empty()) {
        Ok(file) => {
            let file = File::from(file);
            let is_file = file.metadata()?.is_file();
            Ok(is_file.then_some(file))
        }
        // The last two are for sockets.
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::NXIO | Errno::OPNOTSUPP) => {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn read_hash(folder: &OwnedFd, name: &OsStr) -> io::Result<Option<Content>> {
    let file = open_file(folder, name)?;
    file.map(|file| hash(&file)).transpose()
}

/// The same, so that [`Folder::secure`] includes these bytes.
fn read_safely(folder: &OwnedFd, name: &OsStr) -> io::Result<Option<Content>> {
    let Some(file) = open_file(folder, name)? else {
        return Ok(None);
    };
    let content = hash(&file)?;
    system::sync_read(&file)?;
    Ok(Some(content))
}

fn hash(file: &File) -> io::Result<Content> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(file)?;
    Ok(Content(hasher.finalize().into()))
}

/// The key of something that is mounted in the synced folder. Something else here may have the same number
/// as something on that disk.
fn mounted_key(stat: &Stat) -> Key {
    let (device, inode) = (stat.st_dev.to_le_bytes(), stat.st_ino.to_le_bytes());
    [MOUNTED, &device, &inode].concat().into()
}

/// Fails if nothing in `folder` may be changed. Asked before a download, which can be large. Otherwise
/// all of it would arrive again with every sync, only to fail then.
fn may_change(folder: &OwnedFd) -> Result<(), Errno> {
    let access = Access::WRITE_OK | Access::EXEC_OK;
    accessat(folder, ".", access, AtFlags::empty())
}

pub(crate) fn entries(folder: &OwnedFd) -> io::Result<Vec<OsString>> {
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

/// Writes [`PARTIAL`] in `unfinished`, so that it survives a power failure. Without `rights`, it is only for
/// its owner.
fn download(
    unfinished: &OwnedFd,
    content: Content,
    bytes: &mut dyn Read,
    rights: Option<&Rights>,
) -> io::Result<()> {
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::TRUNC;
    let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = openat(unfinished, PARTIAL, flags, Mode::RUSR | Mode::WUSR)?;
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
    step()?;
    file.sync_all()
}

/// Deletes [`PARTIAL`] in `unfinished`, whatever it is.
fn clear(unfinished: &OwnedFd) -> io::Result<()> {
    let clear = |flags| match unlinkat(unfinished, PARTIAL, flags) {
        Err(Errno::NOENT) => Ok(()),
        result => result,
    };
    let result = match clear(AtFlags::empty()) {
        // The second one is what macOS says about a folder.
        Err(error @ (Errno::ISDIR | Errno::PERM)) => clear(AtFlags::REMOVEDIR).map_err(|_| error),
        // It has the list of a file that nobody may delete.
        Err(Errno::ACCESS) if system::unprotect(unfinished, PARTIAL).is_ok() => {
            clear(AtFlags::empty())
        }
        result => result,
    };
    result.map_err(|error| {
        let message = format!("cannot delete \"{UNFINISHED}/{PARTIAL}\": {error}");
        io::Error::new(error.kind(), message)
    })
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
