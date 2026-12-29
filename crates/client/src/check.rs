//! What a sync would leave behind in a folder or do differently from what its user may expect. Finds that with
//! the scan of the sync itself, so both decide alike.

use std::{
    cmp::Reverse,
    collections::HashMap,
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs, io,
    os::fd::OwnedFd,
    path::Path,
    rc::Rc,
};

use engine::{FileId, Kind, Node, Synced, Tree, is_never_synced};
use rustix::fs::{Access, AtFlags, CWD, FileType, Stat, accessat, readlinkat, statat};
use unicode_normalization::UnicodeNormalization;

use crate::{
    Folder, Reason,
    folder::{entries, may_refuse, open_folder},
    keys::Keys,
};

/// How many lines there are of each kind, unless somebody wants all.
const LINES: usize = 10;

/// In characters. Windows allows 260 for the whole path, and the synced folder is somewhere too.
const LONG: usize = 200;

/// How much there is of something.
#[derive(Clone, Copy, Default)]
struct Size {
    files: usize,
    bytes: u64,
    /// Nobody could look at some of it.
    is_least: bool,
}

impl Size {
    fn add(&mut self, other: Self) {
        self.files += other.files;
        self.bytes += other.bytes;
        self.is_least |= other.is_least;
    }

    fn of_file(stat: &Stat) -> Self {
        Self {
            files: 1,
            bytes: stat.st_size.unsigned_abs(),
            is_least: false,
        }
    }

    fn unknown() -> Self {
        Self {
            is_least: true,
            ..Self::default()
        }
    }
}

impl Display for Size {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        let least = if self.is_least { "at least " } else { "" };
        write!(f, "{least}{}, files: {}", units(self.bytes), self.files)
    }
}

/// Never more than it is.
fn units(bytes: u64) -> String {
    let units = [
        (1_000_000_000_000, "TB"),
        (1_000_000_000, "GB"),
        (1_000_000, "MB"),
        (1000, "KB"),
    ];
    match units.into_iter().find(|(unit, _)| bytes >= *unit) {
        Some((unit, name)) => format!("{}.{} {name}", bytes / unit, bytes % unit * 10 / unit),
        None => format!("{bytes} B"),
    }
}

/// Everything of one kind.
#[derive(Default)]
struct Section {
    count: usize,
    size: Size,
    /// The largest first, then by their paths. Not all of them, if nobody wants to see all.
    lines: Vec<(Reverse<u64>, String)>,
}

impl Section {
    fn add(&mut self, limit: usize, size: Size, line: String) {
        self.count += 1;
        self.size.add(size);
        self.lines.push((Reverse(size.bytes), line));
        // There can be hundreds of thousands.
        if self.lines.len() >= limit.saturating_mul(2) {
            self.lines.sort_unstable();
            self.lines.truncate(limit);
        }
    }

    fn describe(&mut self, limit: usize, title: &str, text: &mut String) {
        if self.count == 0 {
            return;
        }
        self.lines.sort_unstable();
        self.lines.truncate(limit);
        *text += &format!("\n{title}\n");
        for (_, line) in &self.lines {
            *text += &format!("  {line}\n");
        }
        if self.count > self.lines.len() {
            let more = self.count - self.lines.len();
            *text += &format!("  and {more} more, which --all shows\n");
        }
    }
}

#[derive(Default)]
struct Found {
    limit: usize,
    folders: usize,
    synced: Size,
    absent: Section,
    by_rule: Section,
    git: Section,
    links: Section,
    other: Section,
    clouds: Section,
    alike: Section,
    forbidden: Section,
    long: Section,
    linked: Section,
    forks: Section,
}

/// Says what in the folder a sync would not take, or not as it is there, before the first one. With `all`,
/// every single thing, otherwise the largest. Changes nothing, and asks no server. Reads all files like
/// the first sync, so it also finds those that the disk cannot read any more.
///
/// # Errors
/// If a sync could not even open the folder.
pub fn check(path: &Path, all: bool) -> io::Result<String> {
    let mut folder = Folder::open_to_look(path, None, Keys::default())?;
    let mut last = 0;
    let mut new_id = |_: &str| {
        last += 1;
        FileId(last)
    };
    folder.scan(&Synced::default(), &Tree::default(), &mut new_id)?;
    let mut found = Found {
        limit: if all { usize::MAX } else { LINES },
        ..Found::default()
    };
    let root = open_folder(CWD, path)?;
    let doubts = doubts(&root)?;
    found.look_above(&path.canonicalize()?);
    found.walk(&folder, root);
    Ok(found.describe(&doubts))
}

impl Found {
    fn walk(&mut self, folder: &Folder, root: OwnedFd) {
        let tree = folder.local();
        let mut to_do = vec![(FileId::ROOT, Rc::new(root), OsString::from("."))];
        // Each one is only opened when it is its turn. There can be more than a process may have open.
        while let Some((id, above, name)) = to_do.pop() {
            let Ok(here) = open_folder(&above, &*name).map(Rc::new) else {
                self.synced.is_least = true;
                continue;
            };
            let mut names = HashMap::new();
            for (child, node) in tree.children(id) {
                let path = tree.names(child).join("/");
                self.look_for_program(&path, node);
                if folder.ignored().contains(&child) {
                    let reason = folder.left_out().get(&child);
                    self.leave(&here, id, node, &path, reason);
                    continue;
                }
                self.check_name(&node.name, &path);
                // Not all disks tell these apart.
                let key: String = node.name.nfd().flat_map(char::to_lowercase).collect();
                if let Some(other) = names.insert(key, &node.name) {
                    let line = format!("{path:?} and {other:?}");
                    self.alike.add(self.limit, Size::default(), line);
                }
                if node.kind == Kind::Folder {
                    self.folders += 1;
                    to_do.push((child, here.clone(), OsString::from(&node.name)));
                    continue;
                }
                if is_placeholder(&node.name) {
                    let line = format!("{path:?}");
                    self.absent.add(self.limit, Size::default(), line);
                }
                let stat = statat(&here, &*node.name, AtFlags::SYMLINK_NOFOLLOW);
                let size = stat.as_ref().map_or(Size::unknown(), Size::of_file);
                self.synced.add(size);
                if stat.is_ok_and(|stat| stat.st_nlink > 1) {
                    self.linked.add(self.limit, size, format!("{path:?}"));
                }
                if folder.has_fork(child) {
                    self.forks.add(self.limit, size, format!("{path:?}"));
                }
            }
        }
    }

    /// `node` is in the folder `parent`, which is `here`, and is not synced.
    fn leave(
        &mut self,
        here: &Rc<OwnedFd>,
        parent: FileId,
        node: &Node,
        path: &str,
        reason: Option<&Reason>,
    ) {
        let name = OsStr::new(&node.name);
        let (kind, size, line) = match reason {
            Some(Reason::Link) => {
                let target = match readlinkat(here, name, Vec::new()) {
                    Ok(target) => format!("to {target:?}"),
                    Err(error) => error.to_string(),
                };
                (&mut self.links, Size::default(), target)
            }
            Some(reason) => (&mut self.other, Size::default(), reason.to_string()),
            None => {
                let size = measure(here, name);
                let kind = match is_never_synced(parent, &node.name) {
                    true => &mut self.git,
                    false => &mut self.by_rule,
                };
                (kind, size, size.to_string())
            }
        };
        kind.add(self.limit, size, format!("{path:?}: {line}"));
    }

    fn check_name(&mut self, name: &str, path: &str) {
        if is_forbidden(name) {
            let line = format!("{path:?}");
            self.forbidden.add(self.limit, Size::default(), line);
        }
        let len = path.encode_utf16().count();
        if len > LONG {
            let line = format!("{path:?}: {len}");
            self.long.add(self.limit, Size::default(), line);
        }
    }

    fn look_for_program(&mut self, path: &str, node: &Node) {
        if let Some(program) = program_of(&node.name, node.kind == Kind::Folder) {
            let line = format!("{program}, because of {path:?}");
            self.clouds.add(self.limit, Size::default(), line);
        }
    }

    /// The folder can be in one that another program syncs.
    fn look_above(&mut self, path: &Path) {
        for above in path.ancestors().skip(1) {
            // Whoever may not look into it cannot sync it either.
            let entries = fs::read_dir(above).into_iter().flatten().flatten();
            for entry in entries {
                let is_folder = entry.file_type().is_ok_and(|it| it.is_dir());
                let name = entry.file_name();
                if let Some(program) = name.to_str().and_then(|it| program_of(it, is_folder)) {
                    let line = format!("{program}, because of {:?}", entry.path());
                    self.clouds.add(self.limit, Size::default(), line);
                }
            }
        }
    }

    fn describe(mut self, doubts: &str) -> String {
        let mut text = format!(
            "What a sync takes: {}, folders: {}\n{doubts}",
            self.synced, self.folders
        );
        let limit = self.limit;
        let title = format!(
            "Files that are not here: {}. Another program has only put something small in their place, and \
             that is all a sync would take. Let it load them first:",
            self.absent.count
        );
        self.absent.describe(limit, &title, &mut text);
        let title = "Another program syncs this too, or did. Let only one do that, or they undo what the \
                     other one does:";
        self.clouds.describe(limit, title, &mut text);
        let title = format!(
            "A rule in a .gitignore or .laguneignore leaves this out: {}, {}",
            self.by_rule.count, self.by_rule.size
        );
        self.by_rule.describe(limit, &title, &mut text);
        let title = format!(
            "Git repositories: {}. Their files are synced, but never Git's own data, so commits that were \
             not pushed stay only here: {}",
            self.git.count, self.git.size
        );
        self.git.describe(limit, &title, &mut text);
        let title = format!(
            "Symbolic links: {}. They stay here, and nobody follows them, so what is elsewhere is not \
             synced:",
            self.links.count
        );
        self.links.describe(limit, &title, &mut text);
        let title = format!("Left out for another reason: {}", self.other.count);
        self.other.describe(limit, &title, &mut text);
        let title = format!(
            "Files with more than one name (hard links): {}. On the server and on other computers, each \
             name is a file of its own:",
            self.linked.count
        );
        self.linked.describe(limit, &title, &mut text);
        let title = format!(
            "Files with a resource fork, a second content that only macOS has: {}. That part stays \
             only here:",
            self.forks.count
        );
        self.forks.describe(limit, &title, &mut text);
        let title = format!(
            "The same name for a Mac or Windows: {}. Only one of them can be in a folder there:",
            self.alike.count
        );
        self.alike.describe(limit, &title, &mut text);
        let title = format!(
            "Names that Windows does not allow: {}",
            self.forbidden.count
        );
        self.forbidden.describe(limit, &title, &mut text);
        let title = format!(
            "Paths with more than {LONG} characters: {}. Windows allows 260, with the place of the \
             folder:",
            self.long.count
        );
        self.long.describe(limit, &title, &mut text);
        text + "\nThe dates of files, who owns them and who may read or run them are never synced.\n"
    }
}

/// Why a sync may not start, although it was possible to look at the folder.
fn doubts(root: &OwnedFd) -> io::Result<String> {
    let mut text = String::new();
    if accessat(root, ".", Access::WRITE_OK, AtFlags::EACCESS).is_err() {
        text += "You may not write to this folder, so no sync can start here.\n";
    }
    if may_refuse(root)? {
        text += "The sync may refuse this disk: it has to be able to swap two files, and NTFS, exFAT and \
                 network drives cannot.\n";
    }
    Ok(text)
}

/// All that is in `name`, or the file itself. Not what is on another disk.
fn measure(folder: &Rc<OwnedFd>, name: &OsStr) -> Size {
    let mut size = Size::default();
    let mut disk = None;
    let mut to_do = vec![(folder.clone(), name.to_owned())];
    while let Some((above, name)) = to_do.pop() {
        let Ok(stat) = statat(&above, &*name, AtFlags::SYMLINK_NOFOLLOW) else {
            size.is_least = true;
            continue;
        };
        if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
            size.add(Size::of_file(&stat));
            continue;
        }
        let is_here = *disk.get_or_insert(stat.st_dev) == stat.st_dev;
        let read = || {
            let folder = open_folder(&above, &*name)?;
            let names = entries(&folder)?;
            io::Result::Ok((Rc::new(folder), names))
        };
        match read() {
            Ok((folder, names)) if is_here => {
                to_do.extend(names.into_iter().map(|name| (folder.clone(), name)));
            }
            _ => size.is_least = true,
        }
    }
    size
}

/// The one that makes something with this name in the folder that it syncs.
fn program_of(name: &str, is_folder: bool) -> Option<&'static str> {
    let is_database = |start: &str| name.starts_with(start) && name.ends_with(".db");
    match name {
        _ if [".sync_", "._sync_"].into_iter().any(is_database) => Some("Nextcloud or ownCloud"),
        ".dropbox" if !is_folder => Some("Dropbox"),
        ".dropbox.cache" => Some("Dropbox"),
        ".stfolder" => Some("Syncthing"),
        _ => None,
    }
}

/// Whether another program has put this in the place of a file that it has not loaded.
fn is_placeholder(name: &str) -> bool {
    let mut ends = [".nextcloud", ".owncloud"].into_iter();
    ends.any(|end| name.ends_with(end)) || name.starts_with('.') && name.ends_with(".icloud")
}

/// Whether Windows cannot have a file with this name.
fn is_forbidden(name: &str) -> bool {
    let is_sign = |sign: char| sign < ' ' || "<>:\"/\\|?*".contains(sign);
    // Also with an ending: `aux.txt`.
    let start = name.split('.').next().unwrap_or_default();
    let start = start.trim_end().to_ascii_uppercase();
    let is_port = |port: &str| {
        let number = start.strip_prefix(port);
        number.is_some_and(|it| matches!(it.as_bytes(), [b'1'..=b'9']))
    };
    name.contains(is_sign)
        || name.ends_with(['.', ' '])
        || ["CON", "PRN", "AUX", "NUL"].contains(&&*start)
        || is_port("COM")
        || is_port("LPT")
}
