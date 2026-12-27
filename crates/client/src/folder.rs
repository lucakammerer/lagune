//! The synced folder on a disk of Linux.

use std::{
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
    thread,
    time::Duration,
};

use engine::{
    Content, FileId, IgnoreFiles, Kind, Map, Node, Op, RULE_FILES, Rules, Scan, Synced, Tracked,
    Tree,
};
use name_to_handle_at::{AT_EMPTY_PATH, name_to_handle_at};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fs::{
        AtFlags, CWD, Dir, FileType, Mode, OFlags, RenameFlags, Stat, fchmod, fstat, fsync,
        inotify::{self, CreateFlags, ReadFlags, WatchFlags},
        mkdirat, openat, renameat_with, statat, syncfs, unlinkat,
    },
    io::Errno,
    path::Arg,
};

use crate::keys::{Changes, Key, Keys};

/// What has no place yet, or was just taken out of it. It is never synced.
const UNFINISHED: &str = ".cloud-unfinished";
/// What this program is still making, in that folder. Its user has never seen it.
const PARTIAL: &str = "partial";
/// Where the old version of a file is until it is deleted, in that folder too. It has its name.
const COMPLETE: &str = "complete";
/// Where the user finds what nobody can assign after the process was killed.
const RECOVERED: &str = "recovered";

/// Why something is not synced although no rule says so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Its name is not Unicode. This is the real one, the tree has one that looks similar.
    Name(OsString),
    /// It is a symbolic link.
    Link,
    /// It is neither a file nor a folder.
    Special,
    /// It is on another disk that is mounted here.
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

/// Reads and changes the synced folder.
pub struct Folder {
    root: OwnedFd,
    /// The file system that it is on.
    disk: u64,
    found: Found,
    keys: Keys,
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
}

impl Folder {
    /// Fails if the folder does not exist or its file system cannot say which file is which.
    pub fn open(path: &Path) -> io::Result<Self> {
        let root = open_folder(CWD, path)?;
        key_of(&root)?;
        Ok(Self {
            disk: fstat(&root)?.st_dev,
            root,
            found: Found::new(),
            keys: Keys::default(),
            is_unsafe: true,
            mark: None,
            only_looks: false,
            read_before: Contents::new(),
            events: inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).ok(),
            watches: BTreeMap::new(),
        })
    }

    /// Opens a folder that a process before this one has synced. `mark` is what [`Folder::mark`] said
    /// then, and `keys` which file has which id.
    ///
    /// # Errors
    /// If it is another folder now, for example because its disk is not mounted. Everything would look
    /// deleted.
    pub(crate) fn open_again(path: &Path, mark: Key, keys: Keys) -> io::Result<Self> {
        let mut folder = Self::open(path)?;
        let found = match open_folder(&folder.root, UNFINISHED) {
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
        folder.mark = found;
        folder.keys = keys;
        Ok(folder)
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
        self.found.apply(op)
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

    /// The path of everything that is not synced, and why.
    pub fn not_synced(&self) -> impl Iterator<Item = (String, String)> {
        self.ignored().iter().map(|&id| {
            let names = names(self.local(), id);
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
    }

    /// Returns when something has happened since the last scan, or after `timeout`. Says whether
    /// something may have happened.
    pub(crate) fn wait(&self, timeout: Duration) -> bool {
        let Some(events) = &self.events else {
            thread::sleep(timeout);
            return false;
        };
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
        let mut before = self.found.clone();
        if self.local().iter().next().is_none() && self.keys.iter().next().is_some() {
            // The first scan after a restart finds more or less what the server has, so it compares the
            // folder with that instead of building the same tree once more.
            self.found.local = remote.clone();
            self.found.distrust_all();
        }
        let (now, is_complete) = match self.walk(synced, remote, new_id) {
            Ok(walked) => walked,
            Err(error) => {
                self.found = before;
                return Err(error);
            }
        };
        self.found = now;
        let result = self.give_back().and_then(|is_new| {
            if is_new {
                self.found.distrust(FileId::ROOT);
            }
            let is_complete = is_complete && !is_new;
            self.look_again(synced, remote, new_id, &before.local, is_complete)
        });
        if let Err(error) = result {
            // What happened since is not known any more.
            before.distrust_all();
            self.found = before;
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
        Ok(())
    }

    /// Goes through the folders until nothing that is synced and was there `before` is missing only
    /// because it moved to one that was read already.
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
        // There may be no event about some of the folders, so one more look has to do for them.
        let mut is_sure = self.found.unsettled.is_empty();
        loop {
            let is_missing = |id: &FileId| {
                self.local().get(*id).is_none()
                    && self.keys.get(*id).is_some()
                    && (synced.get(*id).is_some() || remote.get(*id).is_some())
            };
            let expected = before.differences(self.local()).into_iter();
            let expected = expected.chain(known.iter().copied());
            let missing: BTreeSet<_> = expected.filter(is_missing).collect();
            if is_complete && (missing.is_empty() || !self.receive(&missing)? && is_sure) {
                return Ok(());
            }
            (self.found, is_complete) = self.walk(synced, remote, new_id)?;
            is_sure = true;
        }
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
    /// into one of them.
    fn receive(&mut self, missing: &BTreeSet<FileId>) -> io::Result<bool> {
        let mut has_come = false;
        let Some(events) = &self.events else {
            return Ok(has_come);
        };
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(events, &mut buffer);
        loop {
            let event = match events.next() {
                Err(Errno::AGAIN) => return Ok(has_come),
                event => event?,
            };
            if event.events().contains(ReadFlags::QUEUE_OVERFLOW) {
                self.found.distrust_all();
                has_come = true;
            }
            let Some(&id) = self.watches.get(&event.wd()) else {
                continue;
            };
            if self.found.is_open(id) {
                self.found.unsettled.insert(id);
            }
            // One is enough. Otherwise this may never catch up with something that moves all the time.
            if !missing.is_empty()
                && !has_come
                && event
                    .events()
                    .intersects(ReadFlags::CREATE | ReadFlags::MOVED_TO)
                && let Some(name) = event.file_name()
            {
                has_come = self.may_have(id, OsStr::from_bytes(name.to_bytes()), missing)?;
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
        let scan = Scan::new(synced, remote);
        let mut now = self.found.clone();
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
        let mut unread = now.unsettled.clone();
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
            unread.remove(&parent);
            for (name, key, stat) in found {
                let mut shown = name.to_string_lossy().into_owned();
                let file_type = FileType::from_raw_mode(stat.st_mode);
                let is_folder = file_type == FileType::Directory;
                let may_be_twice = !is_folder && stat.st_nlink > 1;
                let place = (parent, &*shown);
                let is_used = |id| {
                    let is_found = |node: &Node| !unread.contains(&node.parent);
                    let is_elsewhere = |node: &Node| (node.parent, &*node.name) != place;
                    let node = now.local.get(id);
                    node.is_some_and(|node| is_found(node) && is_elsewhere(node))
                };
                let id = self.identify(&now.local, &is_used, key, place, may_be_twice, new_id);
                let Some(id) = id else {
                    if name.to_str().is_some() {
                        lost.extend(now.take_at(parent, &shown));
                    }
                    is_settled = false;
                    continue;
                };
                // What is ignored may be large, and its content does not matter.
                let is_ignored = scan.is_ignored(&rules, id, parent, &shown, is_folder);
                let mut new_stamp = None;
                let content = match file_type {
                    _ if is_ignored => Ok(None),
                    _ if name.to_str().is_none() => Err(Reason::Name(name)),
                    _ if stat.st_dev != self.disk => Err(Reason::OtherDisk),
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
                        // Whatever changes it from now on also changes its stamp then.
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
                now.put(id, parent, &mut shown, kind, new_stamp);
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
        for folder in unread {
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
        for id in linked {
            // One of these may have been the only one until now.
            let key = self.keys.get(id).into_iter();
            let names = key.flat_map(|key| self.keys.ids(key));
            for id in names.filter(|id| !now.ignored.contains(id)) {
                if let Some(node) = now.local.get(id) {
                    is_complete &= !now.unsettled.insert(node.parent);
                }
            }
        }
        Ok((now, is_complete))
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
        if let Some(Kind::File(content)) = self.local().get(id).map(|node| node.kind)
            && self.found.stamps.get(&id) == Some(stamp)
        {
            return Some(content);
        }
        let (before, content) = self.read_before.get(self.keys.get(id)?)?;
        (before == stamp).then_some(*content)
    }

    /// The id of what is at `place`. `None` if that is used elsewhere in `now` already: it was moved
    /// during the scan, or it is a folder that is mounted twice.
    fn identify(
        &mut self,
        now: &Tree,
        is_used: &dyn Fn(FileId) -> bool,
        key: Key,
        place: (FileId, &str),
        may_be_twice: bool,
        new_id: &mut dyn FnMut(&str) -> FileId,
    ) -> Option<FileId> {
        let (used, free): (Vec<_>, Vec<_>) = self.keys.ids(&key).partition(|&id| is_used(id));
        if !used.is_empty() && !may_be_twice {
            return None;
        }
        // Each name of a hard link keeps the id that it had.
        let id = free.into_iter().max_by_key(|&id| {
            let old = self.found.local.get(id);
            let is_here = |old: &Node| (old.parent, &*old.name) == place;
            (old.is_some_and(is_here), old.is_some())
        });
        if let Some(id) = id
            && let Some(prepared) = self.keys.prepared().get(&id)
        {
            self.keys.settle(id, *prepared == key);
        }
        Some(id.unwrap_or_else(|| {
            let mut path = names(now, place.0);
            path.push(place.1);
            let id = new_id(&path.join("/"));
            self.keys.know(id, key);
            id
        }))
    }

    /// The key of `name` in `folder`, which looks like `stat`. `None` if there is nothing any more.
    fn key(&self, folder: &OwnedFd, name: &OsStr, stat: &Stat) -> io::Result<Option<Key>> {
        if stat.st_dev != self.disk {
            // Something here may have the same key as something on that disk.
            let key = [stat.st_dev, stat.st_ino].map(u64::to_le_bytes).concat();
            return Ok(Some([&b"other disk"[..], &key].concat().into()));
        }
        match name_to_handle_at(folder, name.as_ref(), 0) {
            Ok((key, _)) => Ok(Some(key.handle.into())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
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
        for name in names(tree, id) {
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
        if let Some(node) = self.local().get(id)
            && let Some(folder) = self.folder(self.local(), node.parent)?
        {
            let name = node.name.clone();
            if self.is_at(&folder, &name, id)? {
                return Ok(Some((folder, name)));
            }
        }
        // There may have been no event, but the next scan has to notice it.
        self.found.distrust(id);
        Ok(None)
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
            Op::Create {
                id,
                parent,
                name,
                kind,
            } => self.create(*id, *parent, name, *kind, bytes, store)?,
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

    fn create(
        &mut self,
        id: FileId,
        parent: FileId,
        name: &str,
        kind: Kind,
        bytes: &mut dyn Read,
        store: &mut dyn FnMut(Changes) -> io::Result<()>,
    ) -> io::Result<bool> {
        if self.free_place(parent, name)?.is_none() {
            return Ok(false);
        }
        let unfinished = self.prepare(id, kind, bytes, None, store)?;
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
        let old = self.look(&folder, name.as_ref())?;
        let mode = old.map(|(_, stat)| Mode::from_raw_mode(stat.st_mode));
        let unfinished = self.prepare(id, Kind::File(content), bytes, mode, store)?;
        // As in `create`.
        let parent = self.local().get(id).map(|node| node.parent);
        let folder = parent.map_or(Ok(None), |parent| self.folder(self.local(), parent))?;
        let Some(folder) = folder else {
            clear(&unfinished)?;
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
        match is_same.and_then(|is_same| Ok(is_same && (is_sent || self.has_copy(id)?))) {
            Ok(true) => {}
            Ok(false) => {
                // The user saved it during the download, or changed the only copy.
                let _ = exchange();
                return Ok(false);
            }
            Err(_) => return Ok(false),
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
        mode: Option<Mode>,
        store: &mut dyn FnMut(Changes) -> io::Result<()>,
    ) -> io::Result<OwnedFd> {
        let unfinished = make_folder(&self.root, UNFINISHED)?;
        let mut prepare = || {
            match kind {
                Kind::File(content) => download(&unfinished, content, bytes, mode)?,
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
        let complete = make_folder(&unfinished, COMPLETE)?;
        for name in entries(&complete)? {
            let Some(content) = read_hash(&complete, &name)? else {
                // Files are all that is ever here.
                unlinkat(&complete, &*name, AtFlags::REMOVEDIR)?;
                continue;
            };
            let key = self.look(&complete, &name)?.map(|(key, _)| key);
            let ids: Vec<_> = key.iter().flat_map(|key| self.keys.ids(key)).collect();
            let old = ids.iter().filter_map(|id| synced.get(*id));
            let mut nodes = remote.iter().map(|(_, node)| node).chain(old);
            if nodes.any(|node| node.kind == Kind::File(content)) {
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
        let complete = make_folder(&unfinished, COMPLETE)?;
        let mut is_empty = true;
        for name in entries(&complete)? {
            let kind = read_hash(&complete, &name)?.map(Kind::File);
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
    fn put(
        &mut self,
        id: FileId,
        parent: FileId,
        name: &mut String,
        kind: Kind,
        stamp: Option<Stamp>,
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
            while self.local.apply(&create(name)).is_err() {
                name.push(char::REPLACEMENT_CHARACTER);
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
        let place = |node: &Node| (node.parent, node.name.clone());
        let old_place = self.local.get(id).map(place);
        let is_hidden = !matches!(reason, Reason::Name(_) | Reason::Link | Reason::Special);
        let is_there = |(_, node)| Some(place(node)) == old_place;
        if id == FileId::ROOT
            || is_hidden && (synced.get(id).is_some() || remote.iter().any(is_there))
        {
            let path = names(&self.local, id).join("/");
            let message = format!("{path:?} is synced, but not readable any more: {reason:?}");
            return Err(io::Error::other(message));
        }
        self.close(id);
        self.left_out.insert(id, reason);
        self.ignored.insert(id);
        Ok(())
    }
}

/// The names on the way from the root to `id`.
pub(crate) fn names(tree: &Tree, id: FileId) -> Vec<&str> {
    let nodes = iter::successors(tree.get(id), |node| tree.get(node.parent));
    let mut names: Vec<_> = nodes.map(|node| &*node.name).collect();
    names.reverse();
    names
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
    let read = |path: &Path| -> io::Result<Option<Vec<u8>>> {
        let Some(mut file) = open_file(folder, path.as_ref())? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    };
    let [gitignore, cloudignore] = RULE_FILES.map(|name| read(name.as_ref()));
    let gitignore = gitignore.map_err(unreadable)?.unwrap_or_default();
    let cloudignore = cloudignore.map_err(unreadable)?.unwrap_or_default();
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
        let index = read(&git.join("index")).map_err(|_| Reason::Repository)?;
        let tracked = index.map_or(Some(Tracked::default()), |index| Tracked::parse(&index));
        repository = Some(tracked.ok_or(Reason::Repository)?);
    }
    let files = IgnoreFiles {
        gitignore: &gitignore,
        cloudignore: &cloudignore,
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
    // Without `NONBLOCK`, a pipe would wait for somebody who writes to it.
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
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
    mode: Option<Mode>,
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
    if let Some(mode) = mode {
        fchmod(&file, mode)?;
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

/// Whether `error` only says that the disk is not as it was any more.
fn was_faster(error: Errno) -> io::Result<bool> {
    match error {
        Errno::NOENT | Errno::EXIST | Errno::NOTEMPTY | Errno::NOTDIR => Ok(false),
        error => Err(error.into()),
    }
}
