use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    iter,
    mem::MaybeUninit,
    os::{
        fd::OwnedFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt, symlink},
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Barrier,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use client::{Folder, Reason};
use engine::{Content, FileId, Kind, Node, Op, Synced, Tree};
use rustix::{
    fs::inotify::{self, CreateFlags, WatchFlags},
    time::{ClockId, clock_gettime},
};

const FOLDERS: [&str; 3] = ["d", "e", "f"];

/// A synced folder and what its device knows.
struct Device {
    path: PathBuf,
    folder: Folder,
    synced: Synced,
    remote: Tree,
    last_id: u128,
}

impl Device {
    /// With an empty folder of its own, which stays there for whoever looks into a failure.
    fn new(test: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("outside")).unwrap();
        let path = path.join("synced");
        fs::create_dir(&path).unwrap();
        Self {
            folder: Folder::open(&path).unwrap(),
            path,
            synced: Synced::default(),
            remote: Tree::default(),
            last_id: 0,
        }
    }

    /// Three folders with an `x` each, which are synced.
    fn with_three_folders(test: &str) -> Self {
        let mut device = Self::new(test);
        for folder in FOLDERS {
            fs::create_dir(device.path.join(folder)).unwrap();
            device.write(&format!("{folder}/x"), folder);
        }
        device.sync();
        device
    }

    /// Scans them, and `change` happens when the first one was read already, the second one is just
    /// being read and the third one comes later.
    fn scan_during(&mut self, change: &dyn Fn(&Path, [&str; 3])) -> io::Result<()> {
        for folder in FOLDERS {
            self.write(&format!("{folder}/new"), folder);
        }
        let mut order = Vec::new();
        self.folder.scan(&self.synced, &self.remote, &mut |path| {
            let mut folders = FOLDERS.into_iter();
            order.extend(folders.find(|folder| path == format!("{folder}/new")));
            if let [first, second] = order[..] {
                let is_last = |folder: &&str| ![first, second].contains(folder);
                order.extend(FOLDERS.into_iter().find(is_last));
                change(&self.path, [first, second, order[2]]);
            }
            self.last_id += 1;
            FileId(self.last_id)
        })
    }

    fn try_scan(&mut self) -> io::Result<()> {
        self.folder.scan(&self.synced, &self.remote, &mut |_| {
            self.last_id += 1;
            FileId(self.last_id)
        })
    }

    fn scan(&mut self) {
        self.try_scan().unwrap();
    }

    /// Scans, and then the server has everything that is not ignored.
    fn sync(&mut self) {
        self.scan();
        self.synced = Synced::default();
        self.remote = Tree::default();
        for op in engine::plan(&Tree::default(), self.folder.local()) {
            let Op::Create { id, .. } = op else {
                panic!("{op:?} for an empty server");
            };
            if !self.folder.ignored().contains(&id) {
                self.remote.apply(&op).unwrap();
                self.synced.apply(&op);
            }
        }
    }

    /// The id of what is in the synced folder itself.
    fn id(&self, name: &str) -> FileId {
        let mut nodes = self.folder.local().iter();
        let found = nodes.find(|(_, node)| node.parent == FileId::ROOT && node.name == name);
        found.unwrap_or_else(|| panic!("no {name:?}")).0
    }

    /// What the first file `name` had when it was read, in any folder.
    fn found(&self, name: &str) -> Kind {
        let mut nodes = self.folder.local().iter();
        let found = nodes.find(|(_, node)| node.name == name);
        found.unwrap_or_else(|| panic!("no {name:?}")).1.kind
    }

    /// Where the last scan saw everything.
    fn paths(&self) -> BTreeSet<String> {
        let tree = self.folder.local();
        let path = |node: &Node| {
            let nodes = iter::successors(Some(node), |node| tree.get(node.parent));
            let mut names: Vec<_> = nodes.map(|node| &*node.name).collect();
            names.reverse();
            names.join("/")
        };
        tree.iter().map(|(_, node)| path(node)).collect()
    }

    fn paths_on_disk(&self) -> BTreeSet<String> {
        fn visit(folder: &Path, within: &str, paths: &mut BTreeSet<String>) {
            for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
                let path = format!("{within}{}", entry.file_name().display());
                if path == ".cloud-unfinished" {
                    continue;
                }
                if entry.file_type().unwrap().is_dir() {
                    visit(&entry.path(), &format!("{path}/"), paths);
                }
                paths.insert(path);
            }
        }
        let mut paths = BTreeSet::new();
        visit(&self.path, "", &mut paths);
        paths
    }

    /// The names of what cannot be synced, and why.
    fn left_out(&self) -> Vec<(&str, Reason)> {
        let left_out = self.folder.left_out().iter();
        let name = |id| &*self.folder.local().get(id).unwrap().name;
        let mut names: Vec<_> = left_out.map(|(id, why)| (name(*id), why.clone())).collect();
        names.sort_by_key(|(name, _)| *name);
        names
    }

    fn write(&self, path: &str, bytes: impl AsRef<[u8]>) {
        fs::write(self.path.join(path), bytes).unwrap();
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path.join(path)).unwrap()
    }

    fn set_mode(&self, path: &str, mode: u32) {
        fs::set_permissions(self.path.join(path), fs::Permissions::from_mode(mode)).unwrap();
    }

    /// The bytes of every file that the user can find.
    fn contents(&self) -> BTreeSet<String> {
        fn visit(folder: &Path, contents: &mut BTreeSet<String>) {
            for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
                if entry.file_name() == ".cloud-unfinished" {
                    continue;
                }
                if entry.file_type().unwrap().is_dir() {
                    visit(&entry.path(), contents);
                } else {
                    contents.insert(fs::read_to_string(entry.path()).unwrap());
                }
            }
        }
        let mut contents = BTreeSet::new();
        visit(&self.path, &mut contents);
        contents
    }
}

fn content(bytes: &str) -> Content {
    Content(blake3::hash(bytes.as_bytes()).into())
}

fn create(id: u128, parent: FileId, name: &str, bytes: Option<&str>) -> Op {
    Op::Create {
        id: FileId(id),
        parent,
        name: name.into(),
        kind: bytes.map_or(Kind::Folder, |bytes| Kind::File(content(bytes))),
    }
}

/// `ext4` gives a new file the inode of the one that was deleted last, often within the same tick
/// of the clock. If it passed for the old file, a new `.env` would be sent although a rule matches
/// it.
#[test]
fn a_new_file_with_the_inode_of_a_deleted_one_is_another_file() {
    let mut device = Device::new("inodes");
    device.write("a", "0");
    device.scan();
    for number in 1..100 {
        let old = device.id("a");
        fs::remove_file(device.path.join("a")).unwrap();
        device.write("a", number.to_string());
        device.scan();
        assert_ne!(device.id("a"), old, "after {number} new files");
    }
}

#[test]
fn a_file_or_folder_keeps_its_id_when_it_moves() {
    let mut device = Device::new("moves");
    fs::create_dir(device.path.join("d")).unwrap();
    device.write("d/x", "x");
    device.write("a", "a");
    device.scan();
    let (folder, file) = (device.id("d"), device.id("a"));
    fs::rename(device.path.join("d"), device.path.join("e")).unwrap();
    fs::rename(device.path.join("a"), device.path.join("b")).unwrap();
    device.write("b", "edited");
    device.scan();
    assert_eq!((device.id("e"), device.id("b")), (folder, file));
    assert_eq!(device.folder.local().iter().count(), 3);
}

/// Otherwise the device would go on with an id that means something else for the others.
#[test]
fn a_new_id_is_not_forgotten_although_the_file_is_unchanged() {
    let mut device = Device::new("new-id");
    device.write("a", "a");
    thread::sleep(Duration::from_millis(50));
    device.scan();
    device.folder.change_id(device.id("a"), FileId(99));
    device.scan();
    assert_eq!(device.id("a"), FileId(99));
}

/// The clock for the times of files stands still for up to 10 ms, so a file that was saved again
/// right after a scan can look as if nothing had happened.
#[test]
fn a_change_in_the_same_tick_as_the_scan_is_noticed() {
    let mut device = Device::new("tick");
    for number in 0..2000 {
        let bytes = format!("{number:04}");
        device.write("a", &bytes);
        device.scan();
        assert_eq!(device.found("a"), Kind::File(content(&bytes)), "{number}");
    }
}

/// As `cp -p` or an unpacked archive does.
#[test]
fn a_change_that_sets_the_old_date_is_noticed() {
    let mut device = Device::new("old-date");
    device.write("a", "old");
    thread::sleep(Duration::from_millis(50));
    device.scan();
    let path = device.path.join("a");
    let date = fs::metadata(&path).unwrap().modified().unwrap();
    device.write("a", "new");
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(date).unwrap();
    device.scan();
    assert_eq!(device.found("a"), Kind::File(content("new")));
}

/// Some databases write to memory that the system saves to the file later. The times of the file
/// then change only with the first write.
#[test]
fn a_verification_finds_a_change_that_left_size_and_times_as_they_were() {
    const WRITER: &str = "
import mmap, sys
file = open(sys.argv[1], 'r+b')
memory = mmap.mmap(file.fileno(), 0)
for line in sys.stdin:
    memory[:] = line.strip().encode()
    print(flush=True)
";
    type Notice = fn(&mut Device);
    let verify: Notice = |device| device.folder.verify();
    // Whatever needs the content notices it too. Then a scan like any other has to find it, or the
    // device would try the same again and again.
    let upload: Notice = |device| assert!(device.folder.read(device.id("a")).unwrap().is_none());
    let delete: Notice = |device| {
        let op = Op::Delete { id: device.id("a") };
        assert!(!device.folder.apply(&op, &mut io::empty()).unwrap());
    };
    for notice in [verify, upload, delete] {
        let mut device = Device::new("memory");
        let path = device.path.join("a");
        device.write("a", "zero");
        let mut writer = Command::new("python3")
            .args(["-c", WRITER])
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = writer.stdin.take().unwrap();
        let mut done = BufReader::new(writer.stdout.take().unwrap()).lines();
        let mut write = |bytes: &str| {
            writeln!(input, "{bytes}").unwrap();
            done.next().unwrap().unwrap();
            let metadata = fs::metadata(&path).unwrap();
            (
                metadata.len(),
                metadata.modified().unwrap(),
                metadata.ctime_nsec(),
            )
        };
        // Again if the system has just saved it, because then it notices the next write.
        loop {
            let before = write("old!");
            thread::sleep(Duration::from_millis(50));
            device.scan();
            if write("new!") == before {
                break;
            }
        }
        // Also if its folder was read again meanwhile because of something else.
        for _ in 0..2 {
            device.scan();
            device.write("other", "new");
            device.scan();
        }
        assert_eq!(
            device.found("a"),
            Kind::File(content("old!")),
            "it was read"
        );
        notice(&mut device);
        device.scan();
        assert_eq!(device.found("a"), Kind::File(content("new!")));
        drop(input);
        writer.wait().unwrap();
    }
}

/// A download during which the user does something.
struct Meanwhile<F: FnMut()>(&'static [u8], F);

impl<F: FnMut()> Read for Meanwhile<F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !self.0.is_empty() {
            self.1();
        }
        self.0.read(buffer)
    }
}

/// A download can take minutes. What the user saves in that time must stay.
#[test]
fn a_download_does_not_replace_what_was_saved_meanwhile() {
    type Change = fn(&Path);
    let edit: Change = |path| fs::write(path, "mine").unwrap();
    let save_as_new_file: Change = |path| {
        let new = path.with_file_name("../outside/new");
        fs::write(&new, "mine").unwrap();
        fs::rename(new, path).unwrap();
    };
    let delete: Change = |path| fs::remove_file(path).unwrap();
    let cases = [
        ("edit", edit, true),
        ("save", save_as_new_file, true),
        ("delete", delete, false),
        ("create", edit, true),
    ];
    for (name, change, is_kept) in cases {
        let mut device = Device::new(&format!("meanwhile-{name}"));
        let path = device.path.join("a");
        let op = if name == "create" {
            device.scan();
            create(9, FileId::ROOT, "a", Some("new"))
        } else {
            device.write("a", "old");
            device.sync();
            let (id, content) = (device.id("a"), content("new"));
            Op::Edit { id, content }
        };
        let mut bytes = Meanwhile(b"new", || change(&path));
        assert!(!device.folder.apply(&op, &mut bytes).unwrap(), "{name}");
        device.remote.apply(&op).unwrap();
        device.scan();
        let expected = is_kept.then(|| "mine".to_string());
        assert_eq!(device.contents(), expected.into_iter().collect(), "{name}");
    }
}

/// The user moves the folder out of the sync during the download. What is in it is no longer ours.
#[test]
fn a_download_changes_nothing_in_a_folder_that_left_meanwhile() {
    for is_new in [true, false] {
        let mut device = Device::new("leaves");
        fs::create_dir(device.path.join("d")).unwrap();
        device.write("d/x", "x");
        device.sync();
        let folder = device.id("d");
        let op = if is_new {
            create(9, folder, "new", Some("new"))
        } else {
            let mut nodes = device.folder.local().iter();
            let (id, _) = nodes.find(|(id, _)| *id != folder).unwrap();
            let content = content("new");
            Op::Edit { id, content }
        };
        let [inside, outside] = ["d", "../outside/d"].map(|path| device.path.join(path));
        let mut bytes = Meanwhile(b"new", || fs::rename(&inside, &outside).unwrap());
        assert!(!device.folder.apply(&op, &mut bytes).unwrap(), "{op:?}");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1, "{op:?}");
        assert_eq!(fs::read_to_string(outside.join("x")).unwrap(), "x");
        device.scan();
        assert_eq!(device.paths_on_disk(), BTreeSet::new());
    }
}

/// The user saves at the very moment at which the file is deleted or moved.
#[test]
fn a_deletion_or_move_does_not_lose_what_is_saved_at_that_moment() {
    let mut device = Device::new("moment");
    let new = device.path.join("../outside/new");
    for number in 0..1000 {
        device.write("a", "old");
        device.sync();
        let id = device.id("a");
        let op = match number % 2 {
            0 => Op::Delete { id },
            _ => Op::Move {
                id,
                parent: FileId::ROOT,
                name: "b".into(),
            },
        };
        let mine = format!("mine {number}");
        fs::write(&new, &mine).unwrap();
        let start = Barrier::new(2);
        let path = device.path.join("a");
        thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                fs::rename(&new, path).unwrap();
            });
            start.wait();
            device.folder.apply(&op, &mut io::empty()).unwrap();
        });
        device.scan();
        assert!(device.contents().contains(&mine), "{number}: {op:?}");
        for name in ["a", "b"] {
            let _ = fs::remove_file(device.path.join(name));
        }
    }
}

#[test]
fn a_damaged_or_broken_download_is_never_visible() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("no network"))
        }
    }
    let mut device = Device::new("damaged");
    device.write("a", "old");
    device.sync();
    let (id, content) = (device.id("a"), content("new"));
    let new = create(9, FileId::ROOT, "b", Some("new"));
    for op in [Op::Edit { id, content }, new] {
        assert!(device.folder.apply(&op, &mut &b"net"[..]).is_err());
        let mut halfway = b"ne".chain(Broken);
        assert!(device.folder.apply(&op, &mut halfway).is_err());
        assert_eq!(device.contents(), BTreeSet::from(["old".into()]));
    }
    // The next attempt has everything.
    let op = Op::Edit { id, content };
    assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
    assert_eq!(device.read("a"), "new");
}

/// The process was killed after a file was taken out of its place, before it knew whether that was
/// still the right one.
#[test]
fn what_a_killed_process_left_behind_is_not_lost() {
    let mut device = Device::new("killed");
    device.write("a", "old");
    device.sync();
    let unfinished = device.path.join(".cloud-unfinished");
    let complete = unfinished.join("complete");
    fs::create_dir_all(&complete).unwrap();
    fs::rename(device.path.join("a"), complete.join("a")).unwrap();
    fs::write(complete.join("b"), "new").unwrap();
    fs::write(unfinished.join("partial"), "half of a down").unwrap();
    let (id, content) = (device.id("a"), content("new"));
    device.remote.apply(&Op::Edit { id, content }).unwrap();
    device.scan();
    assert_eq!(device.contents(), BTreeSet::new(), "the server has both");
    assert!(!unfinished.join("partial").exists());

    for number in 0..2 {
        fs::create_dir_all(&complete).unwrap();
        fs::write(complete.join("a"), format!("mine {number}")).unwrap();
        device.scan();
    }
    let expected = ["mine 0", "mine 1"].map(String::from);
    assert_eq!(device.contents(), BTreeSet::from(expected));
    assert_eq!(device.read("recovered/a"), "mine 0");
}

#[test]
fn what_cannot_be_synced_is_left_out_and_says_why() {
    let mut device = Device::new("left-out");
    fs::write(device.path.join("../outside/secret"), "secret").unwrap();
    symlink("../outside", device.path.join("link")).unwrap();
    let fifo = device.path.join("fifo");
    let status = Command::new("mkfifo").arg(fifo).status().unwrap();
    assert!(status.success());
    let no_text = OsStr::from_bytes(b"caf\xe9");
    fs::write(device.path.join(no_text), "1").unwrap();
    device.write("caf\u{fffd}", "2");
    device.write("private", "3");
    device.set_mode("private", 0);
    let _ = fs::create_dir(device.path.join("closed"));
    device.set_mode("closed", 0);
    // The second time, everything looks as it did before. For that, it has to be older than the scan.
    thread::sleep(Duration::from_millis(50));
    let results = [device.try_scan(), device.try_scan()];
    device.set_mode("closed", 0o700);
    results.into_iter().for_each(Result::unwrap);
    let denied = Reason::Unreadable(io::ErrorKind::PermissionDenied);
    let expected = [
        ("caf\u{fffd}\u{fffd}", Reason::Name(no_text.into())),
        ("closed", denied.clone()),
        ("fifo", Reason::Special),
        ("link", Reason::Link),
        ("private", denied),
    ];
    assert_eq!(device.left_out(), expected);
    assert_eq!(device.folder.ignored().len(), expected.len());
    assert_eq!(device.folder.local().iter().count(), expected.len() + 1);

    // If a file from the server needs the name, a link can make room. A name that is only shown
    // like that is not really taken.
    let synced = device.id("caf\u{fffd}");
    assert!(!device.folder.ignored().contains(&synced));
    let shown = device.id("caf\u{fffd}\u{fffd}");
    for (id, name) in [(shown, "new"), (device.id("link"), "link (conflict)")] {
        let (parent, name) = (FileId::ROOT, name.into());
        let op = Op::Move { id, parent, name };
        assert!(device.folder.apply(&op, &mut io::empty()).unwrap());
    }
    assert!(device.path.join(no_text).exists());
    assert!(device.path.join("link (conflict)").is_symlink());
}

/// If it only disappeared from the scan, it would be deleted on all other devices.
#[test]
fn what_is_synced_and_cannot_be_read_is_not_deleted() {
    let mut device = Device::new("unreadable");
    fs::create_dir(device.path.join("d")).unwrap();
    device.write("d/x", "x");
    device.write("a", "a");
    device.sync();
    for name in ["d", "a"] {
        device.set_mode(name, 0);
        let result = device.try_scan();
        device.set_mode(name, 0o700);
        let error = result.unwrap_err();
        assert!(error.to_string().contains(name), "{error}");
        assert_eq!(device.folder.local().iter().count(), 3);
    }
    device.scan();
}

/// The user moved a folder away and left a link to it, or made a new one with the same name.
#[test]
fn a_download_changes_nothing_in_the_place_of_another_folder() {
    for is_link in [true, false] {
        let mut device = Device::new("links");
        fs::create_dir(device.path.join("d")).unwrap();
        device.write("d/x", "x");
        device.sync();
        let folder = device.id("d");
        let nodes = device.folder.local().iter();
        let ids: Vec<_> = nodes.map(|(id, _)| id).collect();
        let file = *ids.iter().find(|id| **id != folder).unwrap();
        let outside = device.path.join("../outside/d");
        fs::rename(device.path.join("d"), &outside).unwrap();
        let new = device.path.join("d");
        if is_link {
            symlink(&outside, new).unwrap();
        } else {
            fs::create_dir(new).unwrap();
        }
        let content = content("new");
        for op in [
            create(9, folder, "new", Some("new")),
            Op::Edit { id: file, content },
            Op::Delete { id: file },
        ] {
            assert!(!device.folder.apply(&op, &mut &b"new"[..]).unwrap());
        }
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        assert_eq!(fs::read_to_string(outside.join("x")).unwrap(), "x");
        assert_eq!(
            fs::read_dir(device.path.join("d")).unwrap().count(),
            usize::from(is_link)
        );
    }
}

#[test]
fn both_names_of_a_hard_link_are_files_of_their_own() {
    let mut device = Device::new("hard-links");
    device.write("a", "1");
    fs::hard_link(device.path.join("a"), device.path.join("b")).unwrap();
    device.scan();
    let (a, b) = (device.id("a"), device.id("b"));
    assert_ne!(a, b);
    for _ in 0..2 {
        device.scan();
        assert_eq!((device.id("a"), device.id("b")), (a, b));
    }
    let (gone, stays) = if a > b { ("a", "b") } else { ("b", "a") };
    fs::remove_file(device.path.join(gone)).unwrap();
    device.scan();
    fs::rename(device.path.join(stays), device.path.join("c")).unwrap();
    device.scan();
    assert_eq!(device.id("c"), a.min(b));
}

/// It would be a second file until the next scan, and be sent as one.
#[test]
fn a_file_that_moves_during_a_scan_is_found_once() {
    let mut device = Device::new("during-scan");
    device.write("a", "a");
    device.sync();
    let id = device.id("a");
    for folder in ["d", "e"] {
        fs::create_dir(device.path.join(folder)).unwrap();
        device.write(&format!("{folder}/new"), folder);
    }
    let old = device.path.join("a");
    let mut last_id = 100;
    let mut new_id = |path: &str| {
        // The other folder comes later.
        let other = match path {
            "d/new" => "e/a",
            _ => "d/a",
        };
        if path.ends_with("new") && old.exists() {
            fs::rename(&old, device.path.join(other)).unwrap();
        }
        last_id += 1;
        FileId(last_id)
    };
    let folder = &mut device.folder;
    folder
        .scan(&device.synced, &device.remote, &mut new_id)
        .unwrap();
    assert!(!old.exists());
    assert_eq!(device.folder.local().iter().count(), 5);
    device.scan();
    assert_eq!(device.folder.local().iter().count(), 5);
    assert_ne!(device.folder.local().get(id).unwrap().parent, FileId::ROOT);
}

/// The folders that the system says somebody reads.
struct Readers {
    events: OwnedFd,
    folders: BTreeMap<i32, String>,
}

impl Readers {
    fn new(device: &Device, folders: &[&str]) -> Self {
        let events = inotify::init(CreateFlags::NONBLOCK).unwrap();
        let folders = folders.iter().map(|folder| {
            let path = device.path.join(folder);
            let watch = inotify::add_watch(&events, path, WatchFlags::ACCESS).unwrap();
            (watch, folder.to_string())
        });
        Self {
            folders: folders.collect(),
            events,
        }
    }

    /// Since the last call.
    fn next(&self) -> Vec<&str> {
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(&self.events, &mut buffer);
        let events = iter::from_fn(|| {
            let event = events.next().ok()?;
            Some((event.wd(), event.file_name().is_some()))
        });
        // With a name it is about something in the folder.
        let events = events.filter(|(_, has_name)| !has_name);
        let found: BTreeSet<_> = events.map(|(watch, _)| &*self.folders[&watch]).collect();
        found.into_iter().collect()
    }
}

#[test]
fn a_change_is_found_by_reading_only_its_folder() {
    let mut device = Device::new("events");
    for folder in ["a", "a/deep", "b", "c"] {
        fs::create_dir(device.path.join(folder)).unwrap();
        device.write(&format!("{folder}/x"), folder);
    }
    device.sync();
    let readers = Readers::new(&device, &["", "a", "a/deep", "b", "c"]);
    device.scan();
    assert_eq!(readers.next(), [""; 0], "nothing changed");

    type Change = fn(&mut Device);
    let edit: Change = |device| device.write("a/deep/x", "edited");
    let make_folder: Change = |device| fs::create_dir(device.path.join("c/new")).unwrap();
    let write_in_it: Change = |device| device.write("c/new/x", "in a new folder");
    let rename: Change = |device| {
        fs::rename(device.path.join("a/deep/x"), device.path.join("b/y")).unwrap();
    };
    let delete: Change = |device| fs::remove_file(device.path.join("a/x")).unwrap();
    let download: Change = |device| {
        let op = create(99, device.id("b"), "z", Some("new"));
        assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
    };
    for (change, expected) in [
        (edit, &["a/deep"][..]),
        (make_folder, &["c"]),
        (write_in_it, &[]),
        (rename, &["a/deep", "b"]),
        (delete, &["a"]),
        // The first one creates the folder for what is unfinished.
        (download, &["", "b"]),
    ] {
        change(&mut device);
        device.scan();
        assert_eq!(readers.next(), expected);
        assert_eq!(device.paths(), device.paths_on_disk());
        readers.next(); // This test has just read all of them.
    }
}

/// How long this thread has been running. Unlike a clock, it does not count what other programs do.
fn cpu_time() -> Duration {
    clock_gettime(ClockId::ThreadCPUTime).try_into().unwrap()
}

/// Also if there are rules, and something that they leave out.
#[test]
fn a_change_among_many_files_does_not_cost_as_much_as_a_look_at_all() {
    let mut device = Device::new("many-files");
    for folder in 0..50 {
        fs::create_dir(device.path.join(folder.to_string())).unwrap();
        for file in 0..100 {
            device.write(&format!("{folder}/{folder}-{file}"), "");
        }
    }
    device.write(".gitignore", "*.log\n");
    device.write("7/out.log", "");
    device.sync();
    let time = |device: &mut Device| {
        let start = cpu_time();
        device.scan();
        cpu_time() - start
    };
    device.folder.verify();
    let for_all = time(&mut device);
    device.write("3/3-3", "edited");
    let for_one = time(&mut device);
    assert_eq!(device.found("3-3"), Kind::File(content("edited")));
    assert!(
        for_one < for_all / 10,
        "took {for_one:?}, and {for_all:?} for all"
    );
}

/// Set in the process whose system calls are counted.
const COUNTED: &str = "COUNTED_SCAN";

/// If the system dropped events, the device looks at every file. Most of that time is spent in system
/// calls, and with 700,000 files each one more adds up.
#[test]
fn a_look_at_an_unchanged_file_is_one_system_call() {
    const FILES: usize = 100;
    if env::var_os(COUNTED).is_some() {
        let mut device = Device::new("system-calls");
        for file in 0..FILES {
            device.write(&format!("unchanged-{file}"), "");
        }
        thread::sleep(Duration::from_millis(50));
        device.sync();
        device.write("changed", "");
        device.scan();
        assert_eq!(device.paths(), device.paths_on_disk());
        return;
    }
    let trace = Path::new(env!("CARGO_TARGET_TMPDIR")).join("system-calls.trace");
    let status = Command::new("strace")
        .args(["-f", "-qq", "-e", "trace=%file,name_to_handle_at", "-o"])
        .arg(&trace)
        .arg(env::current_exe().unwrap())
        .args(["--exact", "a_look_at_an_unchanged_file_is_one_system_call"])
        .env(COUNTED, "")
        .stdout(Stdio::null())
        .status();
    assert!(status.expect("this test needs strace").success());
    let trace = fs::read_to_string(trace).unwrap();
    let (_, scan) = trace.split_once("/changed\"").expect("it is written");
    let looks = scan.matches("\"unchanged-").count();
    assert_eq!(looks, FILES);
}

#[test]
fn everything_is_scanned_if_the_system_dropped_events() {
    let limit = fs::read_to_string("/proc/sys/fs/inotify/max_queued_events").unwrap();
    let limit: usize = limit.trim().parse().unwrap();
    let mut device = Device::new("overflow");
    for folder in ["a", "b", "ignored"] {
        fs::create_dir(device.path.join(folder)).unwrap();
        device.write(&format!("{folder}/x"), "old");
    }
    device.scan();
    device.write(".gitignore", "ignored\n");
    device.scan();
    let readers = Readers::new(&device, &["a", "b"]);
    let path = device.path.clone();
    let flood = |folder: &str| {
        // The same event twice in a row counts as one.
        for number in 0..=limit {
            fs::write(path.join(folder).join(["y", "z"][number % 2]), "new").unwrap();
        }
    };

    // Nobody waits for what happens where nothing is synced.
    flood("ignored");
    device.write("b/x", "new");
    device.scan();
    assert_eq!(readers.next(), ["b"]);

    flood("a");
    device.write("b/x", "newer");
    device.write("b/new", "newer");
    device.scan();
    assert_eq!(readers.next(), ["a", "b"]);
    assert!(device.paths().contains("b/new"));
}

/// It would be deleted on all other devices, and come back with the next scan.
#[test]
fn a_file_that_moves_during_a_scan_never_looks_deleted() {
    type Change = fn(&Path, [&str; 3]);
    let into_read_folder: Change = |path, [first, _, third]| {
        fs::rename(path.join(third).join("x"), path.join(first).join("moved")).unwrap();
    };
    let into_new_folder: Change = |path, [first, _, third]| {
        let new = path.join(first).join("new folder");
        fs::create_dir(&new).unwrap();
        fs::rename(path.join(third).join("x"), new.join("x")).unwrap();
    };
    let with_its_folder: Change = |path, [first, _, third]| {
        fs::rename(path.join(third), path.join(first).join(third)).unwrap();
    };
    let as_a_link: Change = |path, [first, _, third]| {
        let old = path.join(third).join("x");
        fs::hard_link(&old, path.join(first).join("moved")).unwrap();
        fs::remove_file(old).unwrap();
    };
    let into_folder_that_moves: Change = |path, [first, second, third]| {
        fs::rename(path.join(third).join("x"), path.join(first).join("moved")).unwrap();
        fs::rename(path.join(first), path.join(second).join(first)).unwrap();
    };
    for change in [
        into_read_folder,
        into_new_folder,
        with_its_folder,
        as_a_link,
        into_folder_that_moves,
    ] {
        let mut device = Device::with_three_folders("moves-during-scan");
        let synced: Vec<_> = device.folder.local().iter().map(|(id, _)| id).collect();
        device.scan_during(&change).unwrap();
        for id in synced {
            assert!(device.folder.local().get(id).is_some(), "{id:?} is gone");
        }
        device.scan();
        assert_eq!(device.paths(), device.paths_on_disk());
    }
}

/// What was in the new folder is known already, but no longer from the moment when that is ignored.
#[test]
fn a_folder_that_leaves_an_ignored_one_during_a_scan_is_not_empty() {
    let mut device = Device::with_three_folders("leaves-ignored");
    let synced: Vec<_> = device.folder.local().iter().map(|(id, _)| id).collect();
    let path = device.path.clone();
    fs::create_dir(path.join("out")).unwrap();
    fs::rename(path.join("d"), path.join("out/d")).unwrap();
    device.scan();
    device.write(".gitignore", "out\n");
    device.write("e/new", "e");
    let mut last_id = 100;
    let mut new_id = |_: &str| {
        // The topmost folder is read before the others.
        let _ = fs::rename(path.join("out/d"), path.join("e/d"));
        last_id += 1;
        FileId(last_id)
    };
    let folder = &mut device.folder;
    folder
        .scan(&device.synced, &device.remote, &mut new_id)
        .unwrap();
    for id in synced {
        assert!(device.folder.local().get(id).is_some(), "{id:?} is gone");
    }
}

/// The event about a move comes a moment after the move itself.
#[test]
fn a_file_that_never_stays_where_it_is_never_looks_deleted() {
    let mut device = Device::with_three_folders("always-moving");
    let synced: Vec<_> = device.folder.local().iter().map(|(id, _)| id).collect();
    let path = device.path.clone();
    let is_done = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            let places = ["d/x", "e/moved", "f/moved", "d/e/moved"].map(|to| path.join(to));
            while !is_done.load(Ordering::Relaxed) {
                fs::rename(&places[0], &places[1]).unwrap();
                fs::rename(&places[1], &places[2]).unwrap();
                fs::rename(path.join("e"), path.join("d/e")).unwrap();
                fs::rename(&places[2], &places[3]).unwrap();
                fs::rename(path.join("d/e"), path.join("e")).unwrap();
                fs::rename(&places[1], &places[0]).unwrap();
            }
        });
        let missing = (0..10_000).find_map(|number| {
            device.scan();
            let is_missing = |id: &&FileId| device.folder.local().get(**id).is_none();
            synced.iter().find(is_missing).map(|id| (number, *id))
        });
        is_done.store(true, Ordering::Relaxed);
        assert_eq!(missing, None);
    });
}

/// It moved to where the scan had been already, and then the second look fails because of another
/// file. The event about the move is gone by then, so the next scan has to find it without one.
#[test]
fn a_scan_that_fails_after_a_file_moved_forgets_nothing() {
    let mut device = Device::with_three_folders("fails-after-move");
    let before = device.folder.local().clone();
    let result = device.scan_during(&|path, [first, _, third]| {
        fs::rename(path.join(third).join("x"), path.join("moved")).unwrap();
        let nobody = fs::Permissions::from_mode(0o0);
        fs::set_permissions(path.join(first).join("x"), nobody).unwrap();
    });
    assert!(result.is_err());
    assert_eq!(*device.folder.local(), before);
    for folder in FOLDERS
        .iter()
        .filter(|folder| device.path.join(folder).join("x").exists())
    {
        device.set_mode(&format!("{folder}/x"), 0o600);
    }
    device.scan();
    assert_eq!(device.paths(), device.paths_on_disk());
}

/// The rules that decide about a folder are often in another one.
#[test]
fn a_rule_applies_in_a_folder_where_nothing_changed() {
    let mut device = Device::new("rules");
    let repository = device.path.join("r");
    fs::create_dir(&repository).unwrap();
    git(&repository, &["init", "-q"]);
    for folder in ["r/d", "r/out"] {
        fs::create_dir(device.path.join(folder)).unwrap();
        device.write(&format!("{folder}/x.log"), "x");
    }
    device.write("r/.gitignore", "*.log\nout\n");
    device.scan();
    assert_eq!(device.found("x.log"), Kind::File(Content([0; 32])));
    // This changes only the index, which is in a folder that is not synced.
    git(&repository, &["add", "-f", "d/x.log"]);
    device.scan();
    assert_eq!(device.found("x.log"), Kind::File(content("x")));
    device.write("r/.gitignore", "");
    device.scan();
    device.write("r/out/x.log", "edited");
    device.scan();
    let mut kinds = device.folder.local().iter().map(|(_, node)| node.kind);
    assert!(kinds.any(|kind| kind == Kind::File(content("edited"))));
}

/// The system says only which name somebody used to change it.
#[test]
fn a_change_through_another_name_of_a_hard_link_is_noticed() {
    // One of them is read first.
    for [old, new] in [["a", "b"], ["b", "a"]] {
        let mut device = Device::new("other-name");
        for folder in [old, new] {
            fs::create_dir(device.path.join(folder)).unwrap();
        }
        let [old, new] = [format!("{old}/x"), format!("{new}/y")];
        device.write(&old, "0");
        device.scan();
        fs::hard_link(device.path.join(old), device.path.join(&new)).unwrap();
        for bytes in ["1", "2", "3"] {
            device.write(&new, bytes);
            device.scan();
            for name in ["x", "y"] {
                assert_eq!(device.found(name), Kind::File(content(bytes)), "{name}");
            }
        }
    }
}

/// Nothing here says that the file changed, so its folder has to be read every time, also when the file
/// looks the same.
#[test]
fn a_change_through_a_name_outside_is_noticed_after_scans_without_one() {
    let mut device = Device::new("name-outside");
    let outside = device.path.with_file_name("outside").join("x");
    fs::write(&outside, "0").unwrap();
    fs::hard_link(&outside, device.path.join("x")).unwrap();
    thread::sleep(Duration::from_millis(50));
    for _ in 0..3 {
        device.scan();
    }
    fs::write(&outside, "1").unwrap();
    device.scan();
    assert_eq!(device.found("x"), Kind::File(content("1")));
}

/// Otherwise it would be sent although its user has just said that it must not be.
#[test]
fn a_new_rule_applies_to_a_file_that_looks_unchanged() {
    let mut device = Device::new("unchanged-rule");
    device.write("x.log", "x");
    thread::sleep(Duration::from_millis(50));
    device.scan();
    assert_eq!(device.found("x.log"), Kind::File(content("x")));
    device.write(".cloudignore", "*.log\n");
    device.scan();
    assert!(device.folder.ignored().contains(&device.id("x.log")));
}

/// The number of folders that a user can watch is limited, and other programs need some too.
#[test]
fn without_events_everything_is_still_found() {
    for fault in [
        "inotify_init1:error=EMFILE",
        "inotify_add_watch:error=ENOSPC",
    ] {
        let output = Command::new("strace")
            .args(["-f", "-qq", "-o"])
            .arg(Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-events.trace"))
            .args(["-e", &format!("inject={fault}")])
            .arg(env::current_exe().unwrap())
            .arg("--exact")
            .args([
                "a_file_that_moves_during_a_scan_never_looks_deleted",
                "a_rule_applies_in_a_folder_where_nothing_changed",
                "a_change_through_another_name_of_a_hard_link_is_noticed",
            ])
            .output()
            .expect("this test needs strace");
        let told = String::from_utf8(output.stdout).unwrap();
        assert!(told.contains("3 passed; 0 failed"), "{fault}: {told}");
    }
}

/// A new version of a script must still be a program, and one that nobody may write stays so.
#[test]
fn a_new_version_keeps_the_permissions() {
    let mut device = Device::new("permissions");
    let modes = [("script", 0o755), ("read-only", 0o444)];
    for (name, mode) in modes {
        device.write(name, "old");
        device.set_mode(name, mode);
    }
    device.sync();
    for (name, mode) in modes {
        let (id, content) = (device.id(name), content("new"));
        let op = Op::Edit { id, content };
        assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
        assert_eq!(device.read(name), "new");
        let metadata = fs::metadata(device.path.join(name)).unwrap();
        assert_eq!(metadata.mode() & 0o777, mode, "{name}");
        // Nobody else can read a private file while it is downloaded.
        let unfinished = fs::metadata(device.path.join(".cloud-unfinished")).unwrap();
        assert_eq!(unfinished.mode() & 0o777, 0o700);
        device.scan();
        assert_eq!(device.id(name), id);
    }
}

/// The kernel takes no path with more than 4,096 bytes at once.
#[test]
fn paths_may_be_longer_than_the_system_takes_at_once() {
    let mut device = Device::new("long");
    device.scan();
    let mut parent = FileId::ROOT;
    for id in 1..=20 {
        let op = create(id, parent, &"x".repeat(255), None);
        assert!(device.folder.apply(&op, &mut io::empty()).unwrap());
        parent = FileId(id);
    }
    let op = create(21, parent, "file", Some("deep"));
    assert!(device.folder.apply(&op, &mut &b"deep"[..]).unwrap());
    let before = device.folder.local().clone();
    device.scan();
    assert_eq!(*device.folder.local(), before);
}

fn git(folder: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "user.name=a", "-c", "user.email=a@b"])
        .args(args)
        .current_dir(folder)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Also in a second worktree, whose index is somewhere else.
#[test]
fn what_git_tracks_is_not_ignored() {
    let mut device = Device::new("git");
    let [repository, worktree] = ["repository", "worktree"].map(|name| device.path.join(name));
    fs::create_dir(&repository).unwrap();
    git(&repository, &["init", "-q"]);
    fs::write(repository.join(".gitignore"), "*.log\n").unwrap();
    fs::write(repository.join("tracked.log"), "1").unwrap();
    git(&repository, &["add", "-f", "."]);
    git(&repository, &["commit", "-qm", "a"]);
    git(&repository, &["worktree", "add", "-q", "../worktree"]);
    for path in [&repository, &worktree] {
        fs::write(path.join("new.log"), "2").unwrap();
    }
    device.scan();
    let nodes = device.folder.local().iter();
    let ignored = nodes.filter(|(id, _)| device.folder.ignored().contains(id));
    let mut ignored: Vec<_> = ignored.map(|(_, node)| &*node.name).collect();
    ignored.sort_unstable();
    assert_eq!(ignored, [".git", ".git", "new.log", "new.log"]);

    // Nobody knows any more what belongs to the project.
    let index = fs::read(repository.join(".git/index")).unwrap();
    device.write("repository/.git/index", "damaged");
    device.sync();
    assert_eq!(device.left_out(), [("repository", Reason::Repository)]);
    device.write("repository/.git/index", index);
    device.scan();
    assert_eq!(device.left_out(), []);
    device.write("worktree/.git", "gitdir: /nowhere");
    assert!(device.try_scan().is_err(), "it is synced already");
}
