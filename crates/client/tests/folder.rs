use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    fs,
    io::{self, BufRead, BufReader, Read, Seek, Write},
    iter,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, chown, symlink},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Barrier,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
#[cfg(target_os = "linux")]
use std::{mem::MaybeUninit, os::fd::OwnedFd};

use client::{Folder, Reason};
use engine::{Content, FileId, Kind, Node, Op, Synced, Tree};
#[cfg(target_os = "linux")]
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use rustix::{
    fs::{XattrFlags, getxattr, setxattr},
    io::Errno,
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

    /// Whether the first file `name` is ignored, in any folder.
    fn ignores(&self, name: &str) -> bool {
        let mut nodes = self.folder.local().iter();
        let found = nodes.find(|(_, node)| node.name == name);
        let (id, _) = found.unwrap_or_else(|| panic!("no {name:?}"));
        self.folder.ignored().contains(&id)
    }

    /// Where the last scan saw everything.
    fn paths(&self) -> BTreeSet<String> {
        let nodes = self.folder.local().iter();
        nodes.map(|(_, node)| self.path_of(node)).collect()
    }

    fn path_of(&self, node: &Node) -> String {
        let above = |node: &&Node| self.folder.local().get(node.parent);
        let mut names: Vec<_> = iter::successors(Some(node), above)
            .map(|node| &*node.name)
            .collect();
        names.reverse();
        names.join("/")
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

    /// What every file that is synced had when it was read, by path.
    fn files(&self) -> BTreeMap<String, Kind> {
        let files = self.folder.local().iter().filter(|(id, node)| {
            let is_file = node.kind != Kind::Folder;
            is_file && !self.folder.ignored().contains(id)
        });
        let files = files.map(|(_, node)| (self.path_of(node), node.kind));
        files.collect()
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

/// Runs the test `name` again in a process in which `fault` happens to every system call for `path`.
/// False in that process.
fn runs_with_fault(name: &str, path: &str, fault: &str) -> bool {
    runs_with_faults(name, &["-P", path], fault)
}

/// The same for every system call that `filter` takes.
fn runs_with_faults(name: &str, filter: &[&str], fault: &str) -> bool {
    if env::var_os("HAS_FAULT").is_some() {
        return false;
    }
    let output = Command::new("strace")
        .args(["-f", "-qq", "-e", &format!("inject={fault}")])
        .args(filter)
        .arg("-o")
        .arg(Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.trace")))
        .arg(env::current_exe().unwrap())
        .args(["--exact", name, "--include-ignored"])
        .env("HAS_FAULT", "1")
        .output()
        .expect("this test needs strace");
    let told = String::from_utf8(output.stdout).unwrap();
    assert!(told.contains("1 passed; 0 failed"), "{fault}: {told}");
    true
}

/// Runs the test `name` again in a process with `value` in the environment as `variable`. False in that
/// process.
#[cfg(target_os = "macos")]
fn runs_with(name: &str, variable: &str, value: &str) -> bool {
    if env::var_os(variable).is_some() {
        return false;
    }
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", name])
        .env(variable, value)
        .output()
        .unwrap();
    let told = String::from_utf8_lossy(&output.stdout);
    assert!(told.contains("1 passed; 0 failed"), "{told}");
    true
}

#[cfg(target_os = "macos")]
fn protect(path: &Path, args: &[&str]) {
    let status = Command::new("chmod").args(args).arg(path).status();
    assert!(status.unwrap().success(), "{args:?}");
}

/// As if it had been created then.
#[cfg(target_os = "macos")]
fn set_older_date(path: &Path) {
    let mut command = Command::new("touch");
    let status = command.args(["-t", "200001010000"]).arg(path).status();
    assert!(status.unwrap().success());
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

/// The new version must not be readable for more people than the user wants by now.
#[test]
fn a_download_keeps_the_permissions_that_a_file_got_meanwhile() {
    let mut device = Device::new("meanwhile-private");
    device.write("a", "old");
    device.set_mode("a", 0o644);
    device.sync();
    let (id, content) = (device.id("a"), content("new"));
    let op = Op::Edit { id, content };
    let path = device.path.join("a");
    let make_private = || fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut bytes = Meanwhile(b"new", make_private);
    if !device.folder.apply(&op, &mut bytes).unwrap() {
        device.remote.apply(&op).unwrap();
        device.scan();
        assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
    }
    assert_eq!(device.read("a"), "new");
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
}

/// Nobody can say then whether it is still the old one, so it has to stay where it is.
#[test]
fn a_file_that_becomes_unreadable_during_a_download_stays() {
    let mut device = Device::new("meanwhile-unreadable");
    device.write("a", "old");
    device.sync();
    let (id, content) = (device.id("a"), content("new"));
    let op = Op::Edit { id, content };
    let path = device.path.join("a");
    let lock = || fs::set_permissions(&path, fs::Permissions::from_mode(0o0)).unwrap();
    let _ = device.folder.apply(&op, &mut Meanwhile(b"new", lock));
    device.remote.apply(&op).unwrap();
    let error = device.try_scan().unwrap_err();
    assert!(error.to_string().contains("\"a\" is synced"), "{error}");
    device.set_mode("a", 0o600);
    assert_eq!(device.read("a"), "old");
    device.scan();
    assert_eq!(device.contents(), BTreeSet::from(["old".into()]));
}

/// Puts `new` in the place of `path`, as programs do. While two files swap places, macOS can say that there is
/// no such file, but not for longer.
fn save_as(new: &Path, path: &Path) {
    let start = Instant::now();
    while let Err(error) = fs::rename(new, path) {
        let is_known = cfg!(target_os = "macos") && error.kind() == io::ErrorKind::NotFound;
        assert!(is_known && start.elapsed().as_secs() < 10, "{error}");
    }
}

/// The user saves at the very moment at which a new version replaces the file. Only once in every second
/// round, because whoever saves again and again has the last version anyway.
#[test]
fn a_new_version_does_not_replace_what_is_saved_at_that_moment() {
    let mut device = Device::new("moment-of-edit");
    let new = device.path.join("../outside/new");
    let path = device.path.join("a");
    let mut time = Duration::ZERO;
    for number in 0..300 {
        device.write("a", "old");
        device.sync();
        let (id, content) = (device.id("a"), content("new"));
        let op = Op::Edit { id, content };
        let start = Barrier::new(2);
        let is_over = AtomicBool::new(false);
        let is_once = number % 2 == 0;
        // At another step of what took so long in the last round.
        let wait = time * (number % 50) / 50;
        let last = thread::scope(|scope| {
            let user = scope.spawn(|| {
                start.wait();
                let begin = Instant::now();
                while is_once && begin.elapsed() < wait {}
                for save in 0.. {
                    let mine = format!("mine {number} {save}");
                    fs::write(&new, &mine).unwrap();
                    save_as(&new, &path);
                    if is_once || is_over.load(Ordering::Relaxed) {
                        return mine;
                    }
                }
                unreachable!()
            });
            start.wait();
            let begin = Instant::now();
            device.folder.apply(&op, &mut &b"new"[..]).unwrap();
            time = begin.elapsed();
            is_over.store(true, Ordering::Relaxed);
            user.join().unwrap()
        });
        device.remote.apply(&op).unwrap();
        device.scan();
        assert!(device.contents().contains(&last), "{number}: {last}");
        fs::remove_dir_all(&device.path).unwrap();
        fs::create_dir(&device.path).unwrap();
        device.folder = Folder::open(&device.path).unwrap();
    }
}

/// Such as a database or a virtual machine.
#[test]
#[ignore = "only a lease (F_SETLEASE) shows that a file is still open, and rustix has none"]
fn a_program_that_keeps_a_file_open_loses_nothing() {
    let mut device = Device::new("kept-open");
    device.write("a", "old");
    device.sync();
    let mut program = fs::File::options()
        .append(true)
        .open(device.path.join("a"))
        .unwrap();
    let (id, content) = (device.id("a"), content("new"));
    let op = Op::Edit { id, content };
    device.folder.apply(&op, &mut &b"new"[..]).unwrap();
    program.write_all(b" and mine").unwrap();
    let contents = device.contents();
    let is_kept = contents.iter().any(|bytes| bytes.contains("mine"));
    assert!(is_kept, "{contents:?}");
}

/// Otherwise a large file arrives again with every sync, only to find out each time that its folder may
/// not be changed.
#[test]
fn nothing_is_downloaded_that_cannot_get_its_place() {
    let mut device = Device::new("no-place");
    fs::create_dir(device.path.join("d")).unwrap();
    device.write("d/x", "x");
    device.sync();
    let folder = device.id("d");
    let file = {
        let mut nodes = device.folder.local().iter();
        nodes.find(|(id, _)| *id != folder).unwrap().0
    };
    let content = content("new");
    let ops = [
        create(9, folder, "new", Some("new")),
        Op::Edit { id: file, content },
    ];
    device.set_mode("d", 0o500);
    let results = ops.map(|op| {
        let mut is_read = false;
        let mut bytes = Meanwhile(b"new", || is_read = true);
        let is_done = device.folder.apply(&op, &mut bytes).unwrap_or(false);
        (is_done, is_read)
    });
    device.set_mode("d", 0o700);
    assert_eq!(results, [(false, false); 2]);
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
    // The scan that gave it back has seen it already.
    assert!(device.paths().contains("recovered 2/a"));
}

/// The user put a folder or a link in the place of the file at the moment at which the process took it
/// out of there, and then the process was killed. No scan may fail because of that, and what is in the
/// folder is the user's.
#[test]
fn a_folder_or_link_that_a_killed_process_took_away_is_given_back() {
    let mut device = Device::new("killed-other-kind");
    let complete = device.path.join(".cloud-unfinished/complete");
    fs::create_dir_all(complete.join("a")).unwrap();
    fs::write(complete.join("a/x"), "mine").unwrap();
    symlink("nowhere", complete.join("b")).unwrap();
    fs::create_dir(complete.join("empty")).unwrap();
    device.scan();
    assert_eq!(device.read("recovered/a/x"), "mine");
    assert!(device.path.join("recovered/b").is_symlink());
    assert!(!device.path.join("recovered/empty").exists());
}

/// The user had put it in the place of a file at the moment when that was taken out. Before, every
/// scan failed after that.
#[test]
fn whatever_a_killed_process_took_out_is_given_back() {
    let mut device = Device::new("killed-odd");
    device.scan();
    let complete = device.path.join(".cloud-unfinished/complete");
    fs::create_dir_all(complete.join("folder")).unwrap();
    fs::write(complete.join("folder/x"), "mine").unwrap();
    symlink("nowhere", complete.join("link")).unwrap();
    fs::write(complete.join("private"), "secret").unwrap();
    fs::set_permissions(complete.join("private"), fs::Permissions::from_mode(0o0)).unwrap();
    fs::create_dir(complete.join("empty")).unwrap();
    device.scan();
    assert!(!device.path.join("recovered/empty").exists());
    device.set_mode("recovered/private", 0o600);
    assert!(device.path.join("recovered/link").is_symlink());
    fs::remove_file(device.path.join("recovered/link")).unwrap();
    device.scan();
    let expected = ["mine", "secret"].map(String::from);
    assert_eq!(device.contents(), BTreeSet::from(expected));
}

/// The first download fails because there is no space even for the folder that it needs.
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS has no strace")]
fn a_full_disk_does_not_stop_the_scans() {
    const NAME: &str = "a_full_disk_does_not_stop_the_scans";
    if runs_with_fault(NAME, "complete", "mkdirat:error=ENOSPC") {
        return;
    }
    let mut device = Device::new("full");
    device.write("b", "old");
    device.sync();
    let (id, content) = (device.id("b"), content("new"));
    let op = Op::Edit { id, content };
    let error = device.folder.apply(&op, &mut &b"new"[..]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    device.write("a", "mine");
    device.scan();
    assert_eq!(device.paths(), BTreeSet::from(["a", "b"].map(String::from)));
}

/// For Linux it is an empty folder until the device lets go of it.
#[test]
fn a_synced_folder_that_was_deleted_does_not_look_empty() {
    let mut device = Device::new("root-deleted");
    device.write("a", "a");
    device.sync();
    let before = device.folder.local().clone();
    for is_new in [false, true] {
        let _ = fs::remove_dir_all(&device.path);
        if is_new {
            fs::create_dir(&device.path).unwrap();
        }
        let error = device.try_scan().unwrap_err();
        assert!(error.to_string().contains("deleted"), "{error}");
        assert_eq!(*device.folder.local(), before);
    }
}

/// The first scan leaves it out. The next one must not take its stamp for that of a file it knows.
#[test]
fn an_unreadable_file_stays_left_out() {
    let mut device = Device::new("still-unreadable");
    device.write("private", "secret");
    device.set_mode("private", 0);
    thread::sleep(Duration::from_millis(50));
    let denied = Reason::Unreadable(io::ErrorKind::PermissionDenied);
    for number in 0..3 {
        device.scan();
        assert_eq!(device.left_out(), [("private", denied.clone())], "{number}");
    }
    device.set_mode("private", 0o600);
    device.scan();
    assert_eq!(device.left_out(), []);
    assert_eq!(device.found("private"), Kind::File(content("secret")));
}

/// The disk could not read the file once. That it can by now causes no event.
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS has no strace")]
fn a_file_that_could_not_be_read_once_is_read_again() {
    const NAME: &str = "a_file_that_could_not_be_read_once_is_read_again";
    // Only the scan calls it by its name alone.
    if runs_with_fault(NAME, "read-later", "openat:error=EIO:when=1") {
        return;
    }
    let mut device = Device::new("read-again");
    device.write("read-later", "x");
    device.scan();
    assert_eq!(device.left_out().len(), 1);
    device.scan();
    assert_eq!(device.left_out(), []);
    assert_eq!(device.found("read-later"), Kind::File(content("x")));
}

/// Such as an `sshfs` whose server is gone, or one of another user.
#[test]
#[ignore = "without its key it can have no id, so the whole scan fails"]
fn a_mounted_disk_that_does_not_answer_is_left_out() {
    const NAME: &str = "a_mounted_disk_that_does_not_answer_is_left_out";
    if runs_with_fault(NAME, "stale-mount", "newfstatat:error=ENOTCONN") {
        return;
    }
    let mut device = Device::new("stale");
    fs::create_dir(device.path.join("stale-mount")).unwrap();
    device.write("a", "a");
    device.scan();
    assert_eq!(device.found("a"), Kind::File(content("a")));
    assert_eq!(device.left_out().len(), 1);
}

/// What the user moved into it is still there, but nobody can see that.
#[test]
#[ignore = "a new folder that cannot be read is left out without asking what is missing"]
fn what_moved_into_an_unreadable_folder_does_not_look_deleted() {
    let mut device = Device::new("moved-into-unreadable");
    device.write("a", "a");
    device.sync();
    let id = device.id("a");
    let new = device.path.join("project");
    fs::create_dir(&new).unwrap();
    fs::rename(device.path.join("a"), new.join("a")).unwrap();
    // Git writes such an index with `core.splitIndex`.
    fs::create_dir(new.join(".git")).unwrap();
    fs::write(new.join(".git/index"), "nobody can read this").unwrap();
    let result = device.try_scan();
    assert!(result.is_err() || device.folder.local().get(id).is_some());
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "APFS takes no name that is not Unicode")]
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

/// It is the same folder or file as before, and its user has deleted nothing.
#[test]
#[cfg_attr(target_os = "macos", ignore = "APFS takes no name that is not Unicode")]
fn what_is_synced_and_gets_a_name_that_is_not_unicode_does_not_look_deleted() {
    let mut device = Device::with_three_folders("renamed-without-unicode");
    let paths = device.paths_on_disk();
    for (path, new) in [("d", &b"caf\xe9"[..]), ("d/x", &b"d/caf\xe9"[..])] {
        let [old, new] = [OsStr::new(path), OsStr::from_bytes(new)].map(|it| device.path.join(it));
        fs::rename(&old, &new).unwrap();
        for _ in 0..2 {
            let error = device.try_scan().unwrap_err();
            assert!(error.to_string().contains("caf"), "{error}");
            assert_eq!(device.folder.local().iter().count(), paths.len());
            assert!(device.folder.ignored().is_empty());
        }
        // Another name is enough.
        fs::rename(&new, &old).unwrap();
        device.scan();
        assert_eq!(device.paths_on_disk(), paths);
    }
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

/// Many programs save a file by replacing it with a new one. Nobody has synced that one yet, but if it
/// were only left out, the old one would look deleted.
#[test]
fn a_new_version_that_cannot_be_read_is_not_a_deletion() {
    let mut device = Device::new("unreadable-version");
    device.write("a", "old");
    device.sync();
    device.write("new", "new");
    device.set_mode("new", 0);
    fs::rename(device.path.join("new"), device.path.join("a")).unwrap();
    let result = device.try_scan();
    device.set_mode("a", 0o600);
    let error = result.unwrap_err();
    assert!(error.to_string().contains("\"a\""), "{error}");
}

/// A build in a container deletes its folder and makes it again, with files that only itself can read.
#[test]
fn a_new_version_in_a_folder_that_was_made_again_is_not_a_deletion() {
    let mut device = Device::new("made-again");
    let folder = device.path.join("d");
    fs::create_dir_all(folder.join("e")).unwrap();
    device.write("d/e/x", "old");
    device.sync();
    // The second one also after a scan that failed.
    for _ in 0..2 {
        fs::remove_dir_all(&folder).unwrap();
        fs::create_dir_all(folder.join("e")).unwrap();
        device.write("d/e/x", "new");
        device.set_mode("d/e/x", 0);
        let result = device.try_scan();
        device.set_mode("d/e/x", 0o600);
        let error = result.unwrap_err();
        assert!(error.to_string().contains("\"d/e/x\""), "{error}");
    }
    // Without it, the user has deleted the old one.
    fs::remove_file(folder.join("e/x")).unwrap();
    device.scan();
}

/// The same if that is not where the server has the old one now, or where it was synced last. For its
/// device, a folder that is mounted over another one looks just like the closed one here.
#[test]
fn what_is_hidden_does_not_look_deleted_wherever_it_was() {
    type Change = fn(&mut Device);
    let moved_there: Change = |device| {
        let (id, parent, name) = (device.id("a"), FileId::ROOT, "b".into());
        device.remote.apply(&Op::Move { id, parent, name }).unwrap();
        device.write("new", "new");
        device.set_mode("new", 0);
        fs::rename(device.path.join("new"), device.path.join("a")).unwrap();
    };
    let moved_here: Change = |device| {
        fs::rename(device.path.join("a"), device.path.join("c")).unwrap();
        device.scan();
        device.write("new", "new");
        device.set_mode("new", 0);
        fs::rename(device.path.join("new"), device.path.join("c")).unwrap();
    };
    let moved_into_a_new_folder: Change = |device| {
        fs::create_dir(device.path.join("d")).unwrap();
        fs::rename(device.path.join("a"), device.path.join("d/a")).unwrap();
        device.scan();
        fs::rename(device.path.join("d"), device.path.join("../outside/d")).unwrap();
        fs::create_dir(device.path.join("d")).unwrap();
        device.set_mode("d", 0);
    };
    let new_folder_is_closed: Change = |device| {
        fs::create_dir(device.path.join("d")).unwrap();
        fs::rename(device.path.join("a"), device.path.join("d/a")).unwrap();
        device.scan();
        device.set_mode("d", 0);
    };
    for (change, name) in [
        (moved_there, "a"),
        (moved_here, "c"),
        (moved_into_a_new_folder, "d"),
        (new_folder_is_closed, "d"),
    ] {
        let mut device = Device::new("hidden");
        device.write("a", "old");
        device.sync();
        change(&mut device);
        // Not only the first time.
        let results = [(); 2].map(|()| device.try_scan());
        device.set_mode(name, 0o700);
        for result in results {
            let error = result.expect_err(name);
            assert!(error.to_string().contains(&format!("{name:?}")), "{error}");
        }
    }
}

/// A block of a folder is damaged. `ext4` lists what is in the others and reports nothing, but it does
/// when asked for a file in that block. Here the file is really gone, and strace gives that answer to
/// the last question about it.
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS has no strace")]
fn what_a_damaged_folder_does_not_list_is_not_deleted() {
    const INNER: &str = "LAGUNE_TEST_DAMAGED";
    const NAME: &str = "in a damaged block";
    if env::var_os(INNER).is_some() {
        let mut device = Device::new("damaged-folder");
        fs::create_dir(device.path.join("d")).unwrap();
        device.write("d/other", "other");
        device.write(&format!("d/{NAME}"), "a");
        device.sync();
        fs::remove_file(device.path.join("d").join(NAME)).unwrap();
        let error = device.try_scan().unwrap_err().to_string();
        assert!(error.contains(NAME), "{error}");
        return;
    }
    if Command::new("strace").arg("-V").output().is_err() {
        println!("skipped, because there is no strace");
        return;
    }
    let trace = Path::new(env!("CARGO_TARGET_TMPDIR")).join("damaged-folder.trace");
    let run = |fault: &str| {
        let output = Command::new("strace")
            .args(["-f", "-qq", "-P", NAME, "-o"])
            .arg(&trace)
            .args(["-e", "trace=newfstatat", "-e", fault])
            .arg(env::current_exe().unwrap())
            .args([
                "--exact",
                "what_a_damaged_folder_does_not_list_is_not_deleted",
            ])
            .env(INNER, "1")
            .output();
        String::from_utf8(output.unwrap().stdout).unwrap()
    };
    // This only counts how often it asks. Nothing is wrong yet, so there it fails.
    run("signal=none");
    let questions = fs::read_to_string(&trace).unwrap().lines().count();
    let fault = format!("inject=newfstatat:error=EBADMSG:when={questions}");
    let told = run(&fault);
    assert!(told.contains("1 passed; 0 failed"), "{told}");
}

/// The same if the system still knows the name from the last scan. Then it answers without a look at the
/// disk, and the answer is that the file is there. It can also be a folder with something synced in it
/// that is not synced itself yet.
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS has no strace")]
fn what_is_there_but_not_listed_is_not_deleted() {
    const NAME: &str = "what_is_there_but_not_listed_is_not_deleted";
    let folder = fs::canonicalize(env!("CARGO_TARGET_TMPDIR")).unwrap();
    // Only this name does not list anything.
    let damaged = folder.join("not-listed/synced/damaged");
    if runs_with_fault(NAME, damaged.to_str().unwrap(), "getdents64:retval=0") {
        return;
    }
    for is_in_new_folder in [false, true] {
        let mut device = Device::new("not-listed");
        fs::create_dir(device.path.join("d")).unwrap();
        device.write("d/x", "x");
        device.sync();
        let mut missing = "\"x\"";
        if is_in_new_folder {
            fs::create_dir(device.path.join("d/new")).unwrap();
            fs::rename(device.path.join("d/x"), device.path.join("d/new/x")).unwrap();
            device.scan();
            missing = "\"new\"";
        }
        fs::rename(device.path.join("d"), device.path.join("damaged")).unwrap();
        device.folder.verify();
        let result = device.try_scan();
        // Otherwise nobody could delete what is in it either.
        fs::rename(device.path.join("damaged"), device.path.join("d")).unwrap();
        let error = result.unwrap_err().to_string();
        assert!(error.contains(missing), "{error}");
    }
}

/// The user makes a new folder, moves something synced into it and gives it to another program, all between
/// two scans. No scan has seen where it went, so it looks deleted, and the others lose it.
#[test]
#[ignore = "nothing tells this apart from a deletion, and to stop at every new closed folder is a decision"]
fn what_moved_into_a_closed_folder_does_not_look_deleted() {
    let mut device = Device::new("moved-into-closed");
    device.write("a", "a");
    device.sync();
    fs::create_dir(device.path.join("d")).unwrap();
    fs::rename(device.path.join("a"), device.path.join("d/a")).unwrap();
    device.set_mode("d", 0);
    let result = device.try_scan();
    device.set_mode("d", 0o700);
    assert!(result.is_err(), "the scan says nothing");
}

/// The same, but one scan has seen where it went. Since then the folder got another name too, so nothing is
/// left in any place where the file was.
#[test]
fn what_is_in_a_folder_that_was_renamed_and_closed_does_not_look_deleted() {
    let mut device = Device::new("renamed-and-closed");
    device.write("a", "a");
    device.sync();
    fs::create_dir(device.path.join("d")).unwrap();
    fs::rename(device.path.join("a"), device.path.join("d/a")).unwrap();
    device.scan();
    fs::rename(device.path.join("d"), device.path.join("e")).unwrap();
    device.set_mode("e", 0);
    let result = device.try_scan();
    device.set_mode("e", 0o700);
    assert!(result.is_err(), "the scan says nothing");
    device.scan();
    assert_eq!(device.paths(), ["e", "e/a"].map(String::from).into());
}

/// A scan does not read again what looks unchanged. A file that nobody can read would then count as
/// synced from the second scan on, with a content that it never had.
#[test]
fn a_file_that_nobody_can_read_is_left_out_by_every_scan() {
    let mut device = Device::new("unreadable-again");
    device.write("a", "a");
    device.set_mode("a", 0);
    // Otherwise it is read again anyway, because the clock for the times of files stands still.
    thread::sleep(Duration::from_millis(50));
    let denied = Reason::Unreadable(io::ErrorKind::PermissionDenied);
    for _ in 0..3 {
        device.scan();
        assert_eq!(device.left_out(), [("a", denied.clone())]);
    }
    device.set_mode("a", 0o600);
    device.scan();
    assert_eq!(device.found("a"), Kind::File(content("a")));
    assert!(device.left_out().is_empty());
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

/// Whichever name is read first: the others must not take its id. Otherwise an ignored one would
/// count as the synced one that was renamed, and be sent.
#[test]
fn a_new_name_of_a_hard_link_is_not_the_old_file() {
    let mut device = Device::new("ignored-link");
    device.write(".gitignore", "*.secret\n");
    device.write("config", "1");
    device.sync();
    let id = device.id("config");
    for number in 0..20 {
        let name = format!("{number}.secret");
        fs::hard_link(device.path.join("config"), device.path.join(name)).unwrap();
    }
    // Some file systems list what is new at the end.
    fs::rename(device.path.join("config"), device.path.join("moving")).unwrap();
    fs::rename(device.path.join("moving"), device.path.join("config")).unwrap();
    device.scan();
    assert_eq!(device.id("config"), id);
    assert_eq!(device.folder.ignored().len(), 20);
}

/// The first scan after a restart begins with what the server has. Another device may have moved
/// something there that is still in its old place here, and only that place says which name is which.
#[test]
#[cfg_attr(target_os = "macos", ignore = "APFS takes no name that is not Unicode")]
fn after_a_restart_no_name_of_a_hard_link_has_the_id_of_another() {
    let mut device = Device::new("restarted-links");
    fs::create_dir(device.path.join("p")).unwrap();
    fs::create_dir_all(device.path.join("q/d")).unwrap();
    device.write("a", "1");
    let link = |name: &str| {
        fs::hard_link(device.path.join("a"), device.path.join(name)).unwrap();
    };
    link("b");
    link("q/d/c");
    // This scan fails at the end. As after a restart, the ids are known then, but no place.
    let no_text = device.path.join("q/d").join(OsStr::from_bytes(b"\xe9"));
    fs::write(&no_text, "").unwrap();
    let mut synced = Synced::default();
    let create = |id: u128, parent, name: &str, kind| Op::Create {
        id: FileId(id),
        parent,
        name: name.into(),
        kind,
    };
    synced.apply(&create(1, FileId::ROOT, "old", Kind::Folder));
    let mut ids = BTreeMap::new();
    let failed = device.folder.scan(&synced, &device.remote, &mut |path| {
        let is_last = path.ends_with(char::REPLACEMENT_CHARACTER);
        let id = FileId(if is_last { 1 } else { ids.len() as u128 + 2 });
        ids.insert(path.to_string(), id);
        id
    });
    failed.unwrap_err();
    assert!(device.folder.local().iter().next().is_none());
    fs::remove_file(&no_text).unwrap();
    ids.retain(|_, id| *id != FileId(1));
    assert_eq!(ids.len(), 6, "{ids:?}");

    let content = Kind::File(Content(blake3::hash(b"1").into()));
    for (path, id) in &ids {
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        let is_file = ["a", "b", "c"].contains(&name);
        let kind = if is_file { content } else { Kind::Folder };
        let parent = ids.get(parent).copied().unwrap_or(FileId::ROOT);
        let op = create(id.0, parent, name, kind);
        device.remote.apply(&op).unwrap();
        device.synced.apply(&op);
    }
    let moves = [
        ("a", FileId::ROOT, "other"),
        ("b", FileId::ROOT, "a"),
        ("a", FileId::ROOT, "b"),
        ("q/d", ids["p"], "d"),
    ];
    for (path, parent, name) in moves {
        let (id, name) = (ids[path], name.into());
        device.remote.apply(&Op::Move { id, parent, name }).unwrap();
    }
    // Nobody knows this one yet.
    link("new");
    device.last_id = 100;
    device.scan();
    for (path, id) in ids {
        let node = device.folder.local().get(id);
        let found = node.map(|node| device.path_of(node));
        assert_eq!(found, Some(path));
    }
}

/// The other one is deleted, but its last sync was in this place, so both ids fit there.
#[test]
fn a_hard_link_in_the_place_of_another_one_has_its_real_name() {
    let mut device = Device::new("replaced-link");
    device.write("a", "1");
    fs::hard_link(device.path.join("a"), device.path.join("b")).unwrap();
    device.sync();
    // Of two that fit, the larger id is taken.
    let (moves, stays) = match device.id("a") > device.id("b") {
        true => ("a", "b"),
        false => ("b", "a"),
    };
    fs::rename(device.path.join(moves), device.path.join("c")).unwrap();
    device.scan();
    fs::rename(device.path.join(stays), device.path.join(moves)).unwrap();
    device.scan();
    fs::remove_file(device.path.join("c")).unwrap();
    device.scan();
    device.write("d", "2");
    device.scan();
    assert_eq!(device.paths(), device.paths_on_disk());
}

/// The tree shows both by the same name. The synced one would count as the one that cannot be synced, and
/// every scan would fail.
#[test]
#[cfg_attr(target_os = "macos", ignore = "APFS takes no name that is not Unicode")]
fn a_hard_link_that_only_looks_like_a_synced_one_is_another_file() {
    let mut device = Device::new("look-alike-link");
    let name = "a\u{fffd}";
    device.write(name, "1");
    device.sync();
    let id = device.id(name);
    let no_text = device.path.join(OsStr::from_bytes(b"a\xff"));
    fs::hard_link(device.path.join(name), no_text).unwrap();
    for _ in 0..2 {
        device.scan();
        assert_eq!(device.id(name), id);
        assert_eq!(device.found(name), Kind::File(content("1")));
        assert_eq!(device.folder.ignored().len(), 1);
    }
}

/// The other name is no text, and the tree has one for it that is not on the disk. So it would look as if
/// that one was renamed, and the synced one could not be synced any more.
#[test]
#[cfg_attr(target_os = "macos", ignore = "APFS takes no name that is not Unicode")]
fn a_renamed_hard_link_is_not_the_one_whose_name_is_no_text() {
    // A rule leaves the second one out.
    for name in [&b"\xff"[..], b"\xff.secret"] {
        let mut device = Device::new("renamed-link");
        device.write(".gitignore", "*.secret\n");
        device.write("a", "1");
        let no_text = device.path.join(OsStr::from_bytes(name));
        fs::hard_link(device.path.join("a"), no_text).unwrap();
        device.sync();
        let id = device.id("a");
        fs::rename(device.path.join("a"), device.path.join("b")).unwrap();
        device.scan();
        assert_eq!(device.id("b"), id);
        assert_eq!(device.folder.ignored().len(), 1);
    }
}

/// Backups and package managers do that. If each name looked at all others in every scan, the second
/// one would take longer than the first, which has to give each of them an id.
#[test]
fn a_file_with_many_names_does_not_hold_up_a_scan() {
    // The last two ends are no text, and a rule leaves the very last out.
    let mut ends: Vec<(&str, &[u8])> = vec![
        ("many-names", &b""[..]),
        ("many-names-no-text", b"\xff"),
        ("many-names-ignored", b"\xff.secret"),
    ];
    // APFS takes no such name.
    ends.truncate(if cfg!(target_os = "macos") { 1 } else { 3 });
    for (test, end) in ends {
        let mut device = Device::new(test);
        device.write(".gitignore", "*.secret\n");
        let path = |number: usize| {
            let name = [number.to_string().as_bytes(), end].concat();
            device.path.join(OsStr::from_bytes(&name))
        };
        fs::write(path(0), "x").unwrap();
        (1..1500).for_each(|number| fs::hard_link(path(0), path(number)).unwrap());
        let [first, second] = [(); 2].map(|()| {
            // Without what the system lets it wait for: on macOS the events can take a second.
            let start = clock_gettime(ClockId::ThreadCPUTime);
            device.scan();
            clock_gettime(ClockId::ThreadCPUTime) - start
        });
        assert!(second < first, "{test}: {first:?}, then {second:?}");
    }
}

/// The user writes the rule before the file. The scan has read the rules before both, and comes to
/// the folder with the file after both.
#[test]
fn a_rule_from_the_time_of_the_scan_counts() {
    for rules in [".gitignore", ".cloudignore", ".laguneignore"] {
        let mut device = Device::with_three_folders("rule-during-scan");
        let change = |path: &Path, [_, _, third]: [&str; 3]| {
            fs::write(path.join(rules), "secret\n").unwrap();
            fs::write(path.join(third).join("secret"), "password").unwrap();
        };
        device.scan_during(&change).unwrap();
        let mut nodes = device.folder.local().iter();
        let secret = nodes.find(|(_, node)| node.name == "secret").unwrap().0;
        assert!(device.folder.ignored().contains(&secret), "{rules}");
    }
}

/// Such as compilers. While something is missing, the scan looks for it behind every event, and that takes
/// longer than to create the next file.
#[test]
#[ignore = "only as many events as at the start could count, but then one more look has to do: a decision"]
fn programs_with_temporary_files_do_not_hold_up_a_scan() {
    const TIME: Duration = Duration::from_secs(10);
    let mut device = Device::new("temporary-files");
    // The scan has to open each of these folders.
    let deep = device.path.join("1/2/3/4/5/6/7/8/9/10/11/12");
    fs::create_dir_all(&deep).unwrap();
    device.write("gone", "x");
    device.sync();
    fs::remove_file(device.path.join("gone")).unwrap();
    let is_over = AtomicBool::new(false);
    let start = Instant::now();
    let time = thread::scope(|scope| {
        // With a single one it depends on chance.
        for name in ["a", "b", "c", "d"] {
            let (path, is_over) = (deep.join(name), &is_over);
            scope.spawn(move || {
                while !is_over.load(Ordering::Relaxed) && start.elapsed() < TIME {
                    fs::write(&path, "").unwrap();
                    fs::remove_file(&path).unwrap();
                }
            });
        }
        thread::sleep(Duration::from_millis(100));
        device.scan();
        is_over.store(true, Ordering::Relaxed);
        start.elapsed()
    });
    assert!(time < TIME, "the scan waited for the programs: {time:?}");
}

/// Folders appear faster than they can be watched, go away and come back, and files are saved in
/// every way. As soon as there is silence, one scan that relies on events knows everything.
#[test]
fn a_scan_after_any_changes_knows_everything() {
    const NAMES: [&str; 3] = ["a", "b", "c"];
    let mut device = Device::new("any-changes");
    let root = device.path.clone();
    let outside = root.join("../outside");
    let mut state = 1_u64;
    let mut random = move |limit: usize| {
        // A small generator from "Numerical Recipes".
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(state >> 33).unwrap() % limit
    };
    for round in 0..150 {
        let is_done = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                for number in 0..200 {
                    let mut path = || {
                        let depth = 1 + random(4);
                        let names = iter::repeat_with(|| NAMES[random(3)]).take(depth);
                        names.fold(root.clone(), |path, name| path.join(name))
                    };
                    let (path, other) = (path(), path());
                    let (away, saved) = (outside.join("away"), outside.join("saved"));
                    let bytes = format!("{round} {number}");
                    // Much of this is impossible, and then nothing happens.
                    let _ = match random(9) {
                        0 | 1 => fs::write(path, bytes),
                        2 | 3 => fs::create_dir_all(path),
                        4 => fs::rename(path, other),
                        5 => fs::write(&saved, bytes).and_then(|()| fs::rename(saved, path)),
                        6 => fs::rename(&path, &away).and_then(|()| {
                            let _ = fs::write(away.join("new"), bytes);
                            let _ = fs::write(away.join("a/new"), "deep");
                            fs::rename(&away, &path)
                        }),
                        7 => fs::remove_file(path),
                        _ if random(4) == 0 => fs::remove_dir_all(path),
                        _ => symlink("a", path),
                    };
                    let _ = fs::remove_dir_all(&away);
                    let _ = fs::remove_file(&away);
                }
                is_done.store(true, Ordering::Relaxed);
            });
            while !is_done.load(Ordering::Relaxed) {
                device.scan();
            }
        });
        device.scan();
        assert_eq!(device.paths(), device.paths_on_disk(), "{round}");
        for (path, kind) in device.files() {
            let bytes = device.read(&path);
            assert_eq!(kind, Kind::File(content(&bytes)), "{round}: {path}");
        }
    }
}

/// The folders that the system says somebody reads.
#[cfg(target_os = "linux")]
struct Readers {
    events: OwnedFd,
    folders: BTreeMap<i32, String>,
}

#[cfg(target_os = "linux")]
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

// Only `inotify` says who reads a folder.
#[cfg(target_os = "linux")]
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
        (download, &["b"]),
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
#[cfg_attr(target_os = "macos", ignore = "macOS has no strace")]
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

/// Changes so much in a folder that the system drops events.
#[cfg(target_os = "linux")]
fn flood(folder: &Path) {
    let limit = fs::read_to_string("/proc/sys/fs/inotify/max_queued_events").unwrap();
    let limit: usize = limit.trim().parse().unwrap();
    // The same event twice in a row counts as one.
    for number in 0..=limit {
        fs::write(folder.join(["y", "z"][number % 2]), "new").unwrap();
    }
}

// It fills the queue of `inotify`.
#[cfg(target_os = "linux")]
#[test]
fn everything_is_scanned_if_the_system_dropped_events() {
    let mut device = Device::new("overflow");
    for folder in ["a", "b", "ignored"] {
        fs::create_dir(device.path.join(folder)).unwrap();
        device.write(&format!("{folder}/x"), "old");
    }
    device.scan();
    device.write(".gitignore", "ignored\n");
    device.scan();
    let readers = Readers::new(&device, &["a", "b"]);

    // Nobody waits for what happens where nothing is synced.
    flood(&device.path.join("ignored"));
    device.write("b/x", "new");
    device.scan();
    assert_eq!(readers.next(), ["b"]);

    flood(&device.path.join("a"));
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
    let into_folder_that_comes_back: Change = |path, [first, second, third]| {
        let (here, away) = (path.join(first), path.join(second).join(first));
        fs::rename(&here, &away).unwrap();
        fs::rename(path.join(third).join("x"), away.join("moved")).unwrap();
        fs::rename(away, here).unwrap();
    };
    for change in [
        into_read_folder,
        into_new_folder,
        with_its_folder,
        as_a_link,
        into_folder_that_moves,
        into_folder_that_comes_back,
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

/// The event about a move can come any time later, for example if the program that moves the file has to wait
/// for a processor just before.
#[cfg(target_os = "macos")]
#[test]
fn a_file_that_moves_during_a_scan_without_an_event_never_looks_deleted() {
    const NAME: &str = "a_file_that_moves_during_a_scan_without_an_event_never_looks_deleted";
    if runs_with(NAME, "LAGUNE_SILENT", "x") {
        return;
    }
    for gets_older_date in [false, true] {
        let mut device = Device::with_three_folders("moves-without-event");
        let synced: Vec<_> = device.folder.local().iter().map(|(id, _)| id).collect();
        let change = |path: &Path, [first, _, third]: [&str; 3]| {
            let old = path.join(third).join("x");
            if gets_older_date {
                set_older_date(&old);
            }
            fs::rename(old, path.join(first).join("x moved")).unwrap();
        };
        device.scan_during(&change).unwrap();
        for id in synced {
            assert!(device.folder.local().get(id).is_some(), "{id:?} is gone");
        }
    }
}

/// Nobody may open it, so the system does not say where it is. It may be anywhere in the folder.
#[cfg(target_os = "macos")]
#[test]
fn an_unreadable_file_that_moves_without_an_event_does_not_look_deleted() {
    const NAME: &str = "an_unreadable_file_that_moves_without_an_event_does_not_look_deleted";
    if runs_with(NAME, "LAGUNE_SILENT", "x") {
        return;
    }
    let mut device = Device::with_three_folders("unreadable-move");
    let synced: Vec<_> = device.folder.local().iter().map(|(id, _)| id).collect();
    let is_all_there = |device: &Device| {
        let local = device.folder.local();
        synced.iter().all(|id| local.get(*id).is_some())
    };
    let change = |path: &Path, [first, _, third]: [&str; 3]| {
        let old = path.join(third).join("x");
        fs::set_permissions(&old, fs::Permissions::from_mode(0o0)).unwrap();
        fs::rename(old, path.join(first).join("x moved")).unwrap();
    };
    device.scan_during(&change).unwrap();
    assert!(is_all_there(&device));
    assert_eq!(device.folder.not_synced().count(), 1);
    // As every synced file that is there and unreadable.
    device.folder.verify();
    let error = device.try_scan().unwrap_err();
    assert!(error.to_string().contains("x moved"), "{error}");
    assert!(is_all_there(&device));
}

/// It is not in the synced folder any more, but the system does not say so.
#[cfg(target_os = "macos")]
#[test]
fn an_unreadable_file_that_left_holds_up_nothing_else() {
    let mut device = Device::with_three_folders("unreadable-left");
    let left = device.path.join("../outside/x");
    device.set_mode("d/x", 0);
    fs::rename(device.path.join("d/x"), &left).unwrap();
    for number in 0..3 {
        device.write("new", number.to_string());
        device.scan();
        let new = Kind::File(content(&number.to_string()));
        assert_eq!(device.found("new"), new);
        assert!(device.paths().contains("d/x"));
        let not_synced: Vec<_> = device.folder.not_synced().collect();
        assert!(matches!(&not_synced[..], [(path, _)] if path == "d/x"));
    }
    // Two files cannot have one place, and nobody can say which of them the others have.
    device.write("d/x", "another");
    let error = device.try_scan().unwrap_err();
    assert!(error.to_string().contains("delete it"), "{error}");
    fs::remove_file(device.path.join("d/x")).unwrap();
    fs::set_permissions(&left, fs::Permissions::from_mode(0o600)).unwrap();
    device.scan();
    assert_eq!(device.paths(), device.paths_on_disk());
}

/// Its access control list does not even let anybody see what it is.
#[cfg(target_os = "macos")]
#[test]
fn what_nobody_may_look_at_holds_up_nothing_else() {
    for list in ["everyone deny readattr", "everyone deny readsecurity"] {
        let mut device = Device::new("hidden");
        device.write("synced", "old");
        device.sync();
        device.write("new", "new");
        fs::create_dir(device.path.join("folder")).unwrap();
        for name in ["synced", "new", "folder"] {
            protect(&device.path.join(name), &["+a", list]);
        }
        let denied = Reason::Unreadable(io::ErrorKind::PermissionDenied);
        for number in 0..3 {
            device.write("other", number.to_string());
            device.scan();
            let other = Kind::File(content(&number.to_string()));
            assert_eq!(device.found("other"), other);
            assert_eq!(device.found("synced"), Kind::File(content("old")));
            let expected = [("folder", denied.clone()), ("new", denied.clone())];
            assert_eq!(device.left_out(), expected, "{list}");
            assert_eq!(device.folder.not_synced().count(), 3);
        }
        // Another one that everybody may look at.
        fs::remove_file(device.path.join("synced")).unwrap();
        device.write("synced", "again");
        device.scan();
        assert_eq!(device.found("synced"), Kind::File(content("again")));
        // The next one could not delete these with all the rest, and that needs no look at them.
        fs::remove_file(device.path.join("new")).unwrap();
        fs::remove_dir(device.path.join("folder")).unwrap();
        device.scan();
        assert!(device.left_out().is_empty());
    }
}

/// The system has it in another folder after every look, and never tells about it.
#[cfg(target_os = "macos")]
#[test]
fn a_file_that_moves_in_every_look_does_not_look_deleted() {
    const NAME: &str = "a_file_that_moves_in_every_look_does_not_look_deleted";
    if runs_with(NAME, "LAGUNE_SILENT", "x") {
        return;
    }
    let mut device = Device::with_three_folders("moves-in-every-look");
    let id = device.folder.local().at(device.id("d"), "x").unwrap();
    device.write("d/other", "");
    device.sync();
    // The folder in which the file is has to be read, and the one that is read first needs something new.
    device.write("d/other", "new");
    device.write("new 0", "");
    let path = device.path.clone();
    let mut number = 0;
    let result = device
        .folder
        .scan(&device.synced, &device.remote, &mut |_| {
            let places = ["d/x", "e/x moved"].map(|place| path.join(place));
            fs::rename(&places[number % 2], &places[1 - number % 2]).unwrap();
            number += 1;
            fs::write(path.join(format!("new {number}")), "").unwrap();
            FileId(1000 + number as u128)
        });
    let is_there = device.folder.local().get(id).is_some();
    assert!(result.is_err() || is_there, "after {number} looks");
}

/// What it dropped can have been about any file.
#[cfg(target_os = "macos")]
#[test]
fn everything_is_scanned_if_macos_dropped_events() {
    const NAME: &str = "everything_is_scanned_if_macos_dropped_events";
    if runs_with(NAME, "LAGUNE_DROPPED", "x") {
        return;
    }
    let mut device = Device::with_three_folders("dropped");
    for number in 0..3 {
        let new = format!("new {number}");
        device.write("d/x", &new);
        device.scan();
        assert_eq!(device.files()["d/x"], Kind::File(content(&new)));
    }
}

/// The first look can watch every folder. The second one finds new folders and reaches the limit for that.
/// Then a file moves to one of them that was read already, and no event says so.
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS has no strace")]
fn a_file_that_moves_to_a_folder_that_nobody_watches_never_looks_deleted() {
    const NAME: &str = "a_file_that_moves_to_a_folder_that_nobody_watches_never_looks_deleted";
    // Four for the first scan, and three for the first look of the second one.
    let fault = "inotify_add_watch:error=ENOSPC:when=8+";
    if runs_with_faults(NAME, &["-e", "trace=inotify_add_watch"], fault) {
        return;
    }
    let mut device = Device::with_three_folders("moves-to-unwatched");
    let synced: Vec<_> = device.folder.local().iter().map(|(id, _)| id).collect();
    for folder in FOLDERS {
        device.write(&format!("{folder}/new"), folder);
    }
    let path = device.path.clone();
    let (mut first_look, mut second_look) = (0, BTreeSet::new());
    let (mut has_moved, mut last_id) = (false, 100);
    let mut new_id = |name: &str| {
        match name.split_once('/') {
            Some((folder, "new")) if FOLDERS.contains(&folder) => {
                first_look += 1;
                if first_look == FOLDERS.len() {
                    for folder in FOLDERS {
                        fs::write(path.join(folder).join("again"), folder).unwrap();
                    }
                    // So many that one of them is read before the last of the others.
                    for number in 0..40 {
                        let folder = path.join(format!("new-{number}"));
                        fs::create_dir(&folder).unwrap();
                        fs::write(folder.join("new"), "").unwrap();
                    }
                    fs::write(path.join(".gitignore"), "nothing").unwrap();
                }
            }
            Some((folder, "again")) => {
                second_look.insert(folder.to_owned());
            }
            Some((to, "new")) if !has_moved => {
                let mut folders = FOLDERS.into_iter();
                let from = folders.find(|folder| !second_look.contains(*folder));
                if let Some(from) = from {
                    fs::rename(path.join(from).join("x"), path.join(to).join("x")).unwrap();
                    has_moved = true;
                }
            }
            _ => {}
        }
        last_id += 1;
        FileId(last_id)
    };
    let folder = &mut device.folder;
    folder
        .scan(&device.synced, &device.remote, &mut new_id)
        .unwrap();
    assert!(has_moved);
    for id in synced {
        assert!(device.folder.local().get(id).is_some(), "{id:?} is gone");
    }
}

/// The first look finds the file, but there is a new rule. During the second one the file moves, and the
/// system drops the event about that. So this is the first look that misses it.
// It fills the queue of `inotify`.
#[cfg(target_os = "linux")]
#[test]
fn a_file_that_moves_during_a_second_look_never_looks_deleted() {
    let mut device = Device::with_three_folders("moves-during-second-look");
    let synced: Vec<_> = device.folder.local().iter().map(|(id, _)| id).collect();
    for folder in FOLDERS {
        device.write(&format!("{folder}/new"), folder);
    }
    let path = device.path.clone();
    let (mut order, mut last_id) = (Vec::new(), 100);
    let mut new_id = |name: &str| {
        if let Some((folder, _)) = name.split_once('/') {
            order.push(folder.to_owned());
            match &order[..] {
                // All of them were read, and have to be read again.
                [_, _, _] => {
                    for folder in FOLDERS {
                        fs::write(path.join(folder).join("again"), folder).unwrap();
                    }
                    fs::write(path.join(".gitignore"), "nothing").unwrap();
                }
                [_, _, _, first, second] => {
                    let is_last = |folder: &&str| folder != first && folder != second;
                    let third = FOLDERS.into_iter().find(is_last).unwrap();
                    flood(&path.join(first));
                    let moved = path.join(first).join("moved");
                    fs::rename(path.join(third).join("x"), moved).unwrap();
                }
                _ => {}
            }
        }
        last_id += 1;
        FileId(last_id)
    };
    let folder = &mut device.folder;
    folder
        .scan(&device.synced, &device.remote, &mut new_id)
        .unwrap();
    assert!(order.len() > 5, "{order:?}");
    for id in synced {
        assert!(device.folder.local().get(id).is_some(), "{id:?} is gone");
    }
}

/// The first look misses the file. The second one finds it, but is not complete, because a folder moves
/// away. During the third one the file moves again. Events are dropped each time, so nobody says so.
// It fills the queue of `inotify`.
#[cfg(target_os = "linux")]
#[test]
fn a_file_that_an_incomplete_look_found_never_looks_deleted() {
    /// In the order in which a look reads them.
    fn folders(path: &Path) -> [String; 3] {
        let entries = fs::read_dir(path).unwrap().map(Result::unwrap);
        let names = entries.map(|entry| entry.file_name().into_string().unwrap());
        let mut names: Vec<_> = names.filter(|name| !name.starts_with('.')).collect();
        names.reverse();
        names.try_into().unwrap()
    }

    let mut device = Device::with_three_folders("found-in-between");
    let path = device.path.clone();
    for folder in FOLDERS {
        // Because of a hard link, every look reads the folder.
        device.write(&format!("{folder}/one name"), folder);
        let [one, other] = ["one name", "other name"].map(|name| path.join(folder).join(name));
        fs::hard_link(one, other).unwrap();
    }
    device.sync();
    let synced: Vec<_> = device.folder.local().iter().map(|(id, _)| id).collect();
    let [first, second, third] = folders(&path);
    for folder in [&first, &third] {
        device.write(&format!("{folder}/look 1"), "");
    }
    let mut file = path.join(&third).join("x");
    let mut move_to = |folder: &str, name: &str| {
        let new = path.join(folder).join(name);
        fs::rename(&file, &new).unwrap();
        file = new;
    };
    let (mut last, mut steps, mut last_id) = (String::new(), 0, 100);
    let mut new_id = |name: &str| {
        if name == format!("{first}/look 1") {
            flood(&path.join(&first));
            move_to(&first, "moved");
            steps += 1;
        } else if name == format!("{third}/look 1") {
            fs::write(path.join(&second).join("look 2"), "").unwrap();
            steps += 1;
        } else if name == format!("{second}/look 2") {
            // It was read already, and this one not yet.
            fs::rename(path.join(&third), path.join("moved")).unwrap();
            let [next, _, unread] = folders(&path);
            move_to(&unread, "moved again");
            fs::write(path.join(&next).join("look 3"), "").unwrap();
            last = next;
            steps += 1;
        } else if name == format!("{last}/look 3") {
            flood(&path.join(&last));
            move_to(&last, "moved at last");
            steps += 1;
        }
        last_id += 1;
        FileId(last_id)
    };
    let folder = &mut device.folder;
    folder
        .scan(&device.synced, &device.remote, &mut new_id)
        .unwrap();
    assert_eq!(steps, 4);
    for id in synced {
        assert!(device.folder.local().get(id).is_some(), "{id:?} is gone");
    }
}

/// What is in a closed folder may change without an event, so every scan has to read the folder above it
/// again. Neither a file that was deleted elsewhere nor a second closed folder must make it wait for ever.
#[test]
fn closed_folders_do_not_keep_a_scan_from_ending() {
    let delete: fn(&Path) = |path| fs::remove_file(path.join("d/x")).unwrap();
    let write: fn(&Path) = |path| fs::write(path.join("d/x"), "new").unwrap();
    for (closed, change) in [
        (&["closed"][..], delete),
        (&["d/closed", "e/closed"], write),
        (&["d/closed", "e/closed"], delete),
    ] {
        let mut device = Device::with_three_folders("closed-folders");
        let path = device.path.clone();
        for folder in closed {
            fs::create_dir(path.join(folder)).unwrap();
            device.set_mode(folder, 0);
        }
        device.scan();
        change(&path);
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            device.scan();
            let _ = sender.send(device.paths());
        });
        let found = receiver.recv_timeout(Duration::from_secs(20));
        // Otherwise nobody can delete them before the next run.
        for folder in closed {
            let mode = fs::Permissions::from_mode(0o700);
            fs::set_permissions(path.join(folder), mode).unwrap();
        }
        let found = found.unwrap_or_else(|_| panic!("the scan should end: {closed:?}"));
        let mut expected = BTreeSet::from(["d", "d/x", "e", "e/x", "f", "f/x"]);
        expected.extend(closed);
        if !path.join("d/x").exists() {
            expected.remove("d/x");
        }
        assert!(found.iter().map(String::as_str).eq(expected), "{found:?}");
    }
}

/// Such as a database. The system drops events in every look at a large folder then.
#[test]
fn a_program_that_writes_all_the_time_does_not_hold_up_a_scan() {
    let mut device = Device::new("busy");
    device.write("gone", "x");
    device.sync();
    for number in 0..20_000 {
        device.write(&number.to_string(), "");
    }
    device.scan();
    fs::remove_file(device.path.join("gone")).unwrap();
    let is_over = AtomicBool::new(false);
    let files = ["data", "log"].map(|name| fs::File::create(device.path.join(name)).unwrap());
    let was_faster = thread::scope(|scope| {
        let program = scope.spawn(|| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(30) {
                for mut file in &files {
                    file.write_all(b"x").unwrap();
                    file.rewind().unwrap();
                }
                if is_over.load(Ordering::Relaxed) {
                    return true;
                }
            }
            false
        });
        // First something is missing, then nothing.
        device.scan();
        device.scan();
        is_over.store(true, Ordering::Relaxed);
        program.join().unwrap()
    });
    assert!(was_faster, "the scan waited for the program");
    assert!(!device.paths().contains("gone"));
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
    // On macOS every scan waits for the system, so several devices do that at the same time.
    let devices = if cfg!(target_os = "macos") { 10 } else { 1 };
    thread::scope(|scope| {
        for number in 0..devices {
            scope.spawn(move || scan_what_always_moves(number, 10_000 / devices));
        }
    });
}

fn scan_what_always_moves(number: usize, scans: usize) {
    let mut device = Device::with_three_folders(&format!("always-moving-{number}"));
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
        let missing = (0..scans).find_map(|number| {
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

/// A device tries again every few seconds, as long as something is wrong.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "macOS does not count what a thread reads"
)]
fn a_scan_that_fails_keeps_what_it_has_read() {
    let mut device = Device::new("fails-again");
    let old = vec![7; 1 << 20];
    for name in ["a", "b"] {
        device.write(name, &old);
    }
    fs::create_dir(device.path.join("d")).unwrap();
    device.write("d/closed", "x");
    device.sync();
    device.set_mode("d/closed", 0o0);
    // Whatever is as old as the scan is read again.
    thread::sleep(Duration::from_millis(50));
    // The system counts what a thread reads.
    let count = || -> u64 {
        let io = fs::read_to_string("/proc/thread-self/io").unwrap();
        let count = io.lines().find_map(|line| line.strip_prefix("rchar: "));
        count.unwrap().parse().unwrap()
    };
    let read = |device: &mut Device| {
        let before = count();
        assert!(device.try_scan().is_err());
        count() - before
    };
    // Twice, because a verification after a failure has to read everything too.
    for _ in 0..2 {
        // As after a start, when nothing is known about the files.
        device.folder.verify();
        assert!(read(&mut device) > 2 << 20);
        for _ in 0..2 {
            let again = read(&mut device);
            assert!(again < 1 << 20, "{again} bytes");
        }
    }
    device.write("a", "new");
    assert!(device.try_scan().is_err());
    device.set_mode("d/closed", 0o600);
    device.scan();
    assert_eq!(device.found("a"), Kind::File(content("new")));
    assert_eq!(
        device.found("b"),
        Kind::File(Content(blake3::hash(&old).into()))
    );
    assert_eq!(device.found("closed"), Kind::File(content("x")));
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

/// The rule comes after the scan that found the file, but before anything was sent. Nothing happened in
/// the folder of the file since.
#[test]
fn a_new_rule_applies_to_what_was_not_sent_yet() {
    let mut device = Device::new("rule-before-sending");
    fs::create_dir(device.path.join("d")).unwrap();
    device.write("d/x.log", "private");
    device.scan();
    assert!(!device.ignores("x.log"));
    device.write(".gitignore", "*.log\n");
    device.scan();
    assert!(device.ignores("x.log"));
}

/// It was sent before there was a rule, but the answer came only after the scan that ignored it.
#[test]
fn what_turns_out_to_be_synced_is_not_ignored_any_more() {
    let mut device = Device::new("synced-after-all");
    fs::create_dir(device.path.join("d")).unwrap();
    device.write("d/x.log", "x");
    device.write(".gitignore", "*.log\n");
    device.scan();
    assert!(device.ignores("x.log"));
    for op in engine::plan(&Tree::default(), device.folder.local()) {
        device.remote.apply(&op).unwrap();
        device.synced.apply(&op);
    }
    device.scan();
    assert!(!device.ignores("x.log"));
    assert_eq!(device.found("x.log"), Kind::File(content("x")));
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
    device.write(".laguneignore", "*.log\n");
    device.scan();
    assert!(device.folder.ignored().contains(&device.id("x.log")));
}

/// Git on Linux does not find it either. So what it would ignore is synced on all other devices.
#[test]
fn a_file_that_is_only_called_like_the_one_with_the_rules_has_none() {
    let mut device = Device::new("similar-rules");
    device.write(".Gitignore", "a");
    device.write("a", "a");
    device.scan();
    assert!(!device.ignores("a"));
    fs::rename(
        device.path.join(".Gitignore"),
        device.path.join(".gitignore"),
    )
    .unwrap();
    device.scan();
    assert!(device.ignores("a"));
}

/// The number of folders that a user can watch is limited, and other programs need some too.
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS has no strace")]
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

/// Linux knows the files on NTFS and network drives by their handles, but cannot swap two of them
/// there. An error in every sync would be all that the user ever sees of a new version.
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS has no strace")]
fn a_disk_that_cannot_swap_files_is_refused() {
    const INNER: &str = "LAGUNE_TEST_NO_SWAP";
    if let Some(path) = env::var_os(INNER) {
        let path = PathBuf::from(path);
        let folder = match Folder::open(&path) {
            Ok(folder) => folder,
            Err(error) => {
                assert!(
                    error.to_string().contains("cannot swap two files"),
                    "{error}"
                );
                return;
            }
        };
        let mut device = Device {
            path,
            folder,
            synced: Synced::default(),
            remote: Tree::default(),
            last_id: 0,
        };
        device.write("a", "old");
        device.sync();
        let (id, content) = (device.id("a"), content("new"));
        let op = Op::Edit { id, content };
        let result = device.folder.apply(&op, &mut &b"new"[..]);
        assert!(matches!(result, Ok(true)), "{result:?}");
        return;
    }
    let path = Device::new("no-swap").path;
    let output = Command::new("strace")
        .args(["-f", "-qq", "-o"])
        .arg(Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-swap.trace"))
        .args(["-e", "inject=renameat2:error=EINVAL"])
        .arg(env::current_exe().unwrap())
        .args(["--exact", "a_disk_that_cannot_swap_files_is_refused"])
        .env(INNER, path)
        .output()
        .expect("this test needs strace");
    let told = String::from_utf8(output.stdout).unwrap();
    assert!(told.contains("1 passed; 0 failed"), "{told}");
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

/// What it had on the device that made it does not travel, so it may be private.
#[test]
fn new_files_and_folders_belong_only_to_their_user() {
    let mut device = Device::new("private");
    device.scan();
    for (op, bytes) in [
        (create(1, FileId::ROOT, "folder", None), &b""[..]),
        (create(2, FileId(1), "file", Some("new")), b"new"),
    ] {
        assert!(device.folder.apply(&op, &mut { bytes }).unwrap());
    }
    let mode = |path: &str| fs::metadata(device.path.join(path)).unwrap().mode() & 0o777;
    assert_eq!([mode("folder"), mode("folder/file")], [0o700, 0o600]);
}

/// Every Mac writes its own. If they were synced, they would change on all devices all the time.
#[cfg(target_os = "macos")]
#[test]
fn what_the_finder_writes_is_left_out() {
    let mut device = Device::new("finder");
    fs::create_dir(device.path.join("d")).unwrap();
    for path in ["d/.DS_Store", "d/Icon\r", ".DS_Store"] {
        device.write(path, "finder");
    }
    device.scan();
    assert_eq!(device.paths(), BTreeSet::from(["d".into()]));
}

/// Otherwise another device could send bytes that others here run as if they were this user.
#[test]
fn a_new_version_does_not_run_as_its_owner() {
    let mut device = Device::new("set-user-id");
    device.write("program", "old");
    device.set_mode("program", 0o6755);
    device.sync();
    let (id, content) = (device.id("program"), content("new"));
    let op = Op::Edit { id, content };
    assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
    let mode = fs::metadata(device.path.join("program")).unwrap().mode();
    assert_eq!(mode & 0o7777, 0o755);
}

/// With such a list, the permissions of the group are only the most that the list can give. Without it,
/// they would let the whole group read what only one other user may.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "its lists are other ones, see the test below"
)]
fn a_new_version_keeps_the_access_control_list() {
    const ACL: &str = "system.posix_acl_access";
    // The kind, the permissions and the id of each: the owner, one user, the group, the most that
    // these two can get, and all others.
    let list = |owner: u16| {
        let entries: [(u16, u16, u32); 5] = [
            (0x01, owner, u32::MAX),
            (0x02, 4, 12345),
            (0x04, 0, u32::MAX),
            (0x10, 4, u32::MAX),
            (0x20, 0, u32::MAX),
        ];
        let mut list = 2_u32.to_le_bytes().to_vec();
        for (kind, permissions, id) in entries {
            list.extend(kind.to_le_bytes());
            list.extend(permissions.to_le_bytes());
            list.extend(id.to_le_bytes());
        }
        list
    };
    let mut device = Device::new("acl");
    device.write("with", "old");
    device.write("without", "old");
    device.set_mode("without", 0o640);
    let set = |path: &Path, name: &str, list: &[u8]| {
        setxattr(path, name, list, XattrFlags::empty()).unwrap();
    };
    set(&device.path.join("with"), ACL, &list(6));
    // What is created in the folder from now on starts with this.
    set(&device.path, "system.posix_acl_default", &list(7));
    device.sync();
    for name in ["with", "without"] {
        let (id, content) = (device.id(name), content("new"));
        let op = Op::Edit { id, content };
        assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
        assert_eq!(device.read(name), "new");
        let path = device.path.join(name);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
        let mut found = [0; 100];
        let found = getxattr(&path, ACL, &mut found[..]).map(|len| found[..len].to_vec());
        let expected = match name {
            "with" => Ok(list(6)),
            _ => Err(Errno::NODATA),
        };
        assert_eq!(found, expected, "{name}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_new_version_keeps_the_access_control_list_of_a_mac() {
    let mut device = Device::new("acl");
    let list = |path: &Path| {
        let output = Command::new("ls").arg("-led").arg(path).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        text.lines().skip(1).map(String::from).collect::<Vec<_>>()
    };
    let allow = |path: &Path, entry: &str| {
        let status = Command::new("chmod").args(["+a", entry]).arg(path).status();
        assert!(status.unwrap().success());
    };
    for name in ["with", "without"] {
        device.write(name, "old");
        device.set_mode(name, 0o600);
    }
    allow(&device.path.join("with"), "everyone deny write");
    allow(&device.path.join("with"), "group:staff allow read,readattr");
    // What is created in the folder from now on starts with this.
    allow(
        &device.path,
        "everyone allow read,file_inherit,directory_inherit",
    );
    fs::remove_dir_all(device.path.join(".cloud-unfinished")).unwrap();
    device.sync();
    for name in ["with", "without"] {
        let path = device.path.join(name);
        let before = list(&path);
        assert_eq!(
            before.len(),
            if name == "with" { 2 } else { 0 },
            "{before:?}"
        );
        let (id, content) = (device.id(name), content("new"));
        let op = Op::Edit { id, content };
        assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
        assert_eq!(device.read(name), "new");
        assert_eq!(list(&path), before, "{name}");
    }
    let op = create(99, FileId::ROOT, "new", Some("new"));
    assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
    assert!(list(&device.path.join("new")).is_empty());
}

/// Otherwise, all users may be able to read what is only for a team.
#[test]
fn a_new_version_belongs_to_the_same_group() {
    let groups = Command::new("id").arg("-G").output().unwrap().stdout;
    let groups = String::from_utf8(groups).unwrap();
    let mut device = Device::new("group");
    // If the user has only one group, this only shows that nothing else happens to it.
    for group in groups
        .split_whitespace()
        .map(|group| group.parse().unwrap())
    {
        let name = &format!("of {group}");
        device.write(name, "old");
        chown(device.path.join(name), None, Some(group)).unwrap();
        device.set_mode(name, 0o640);
        device.sync();
        let (id, content) = (device.id(name), content("new"));
        let op = Op::Edit { id, content };
        assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
        let found = fs::metadata(device.path.join(name)).unwrap();
        assert_eq!((found.gid(), found.mode() & 0o777), (group, 0o640));
    }
}

/// Then the old group may not read it, and the others only if the group could too: whoever is in it is one
/// of them now.
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS has no strace")]
fn a_new_version_that_cannot_belong_to_the_same_group_is_private() {
    const NAME: &str = "a_new_version_that_cannot_belong_to_the_same_group_is_private";
    // As the system calls the file that is open.
    let folder = fs::canonicalize(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let partial = folder.join("other-group/synced/.cloud-unfinished/partial");
    let partial = partial.to_str().unwrap();
    // The second one if the group has no number in a container.
    if runs_with_fault(NAME, partial, "fchown:error=EPERM") {
        runs_with_fault(NAME, partial, "fchown:error=EINVAL");
        return;
    }
    let mut device = Device::new("other-group");
    for (old, new) in [(0o664, 0o604), (0o604, 0o600), (0o745, 0o704)] {
        device.write("a", "old");
        device.set_mode("a", old);
        device.scan();
        let (id, content) = (device.id("a"), content("new"));
        let op = Op::Edit { id, content };
        assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
        let mode = fs::metadata(device.path.join("a")).unwrap().mode();
        assert_eq!(mode & 0o777, new, "{old:o}");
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

/// Git follows the link. A repository whose index nobody finds must not count as one without any.
#[test]
fn an_index_that_is_a_link_says_what_git_tracks_too() {
    let mut device = Device::new("linked_index");
    git(&device.path, &["init", "-q"]);
    device.write(".gitignore", "*.log\n");
    device.write("tracked.log", "1");
    git(&device.path, &["add", "-f", "tracked.log"]);
    let [index, real] = [".git/index", ".git/real"].map(|path| device.path.join(path));
    fs::rename(&index, &real).unwrap();
    symlink("real", &index).unwrap();
    let ls_files = ["ls-files", "--error-unmatch", "tracked.log"];
    git(&device.path, &ls_files);
    device.scan();
    let tracked = device.id("tracked.log");
    assert!(!device.folder.ignored().contains(&tracked));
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

/// For Git it is no repository then, and the rules from above go on.
#[test]
#[ignore = "the adapter and the simulator take every `.git` for a repository"]
fn a_git_folder_that_git_does_not_accept_does_not_end_the_rules() {
    let mut device = Device::new("no_repository");
    git(&device.path, &["init", "-q"]);
    device.write(".gitignore", ".env\n");
    fs::create_dir_all(device.path.join("empty/.git")).unwrap();
    for part in ["objects", "refs"] {
        fs::create_dir_all(device.path.join("no_head/.git").join(part)).unwrap();
    }
    for name in ["empty", "no_head"] {
        device.write(&format!("{name}/.env"), "password");
        // Only from inside, Git looks for a repository there.
        git(&device.path.join(name), &["check-ignore", ".env"]);
    }
    device.scan();
    let nodes = device.folder.local().iter();
    let secrets = nodes.filter(|(_, node)| node.name == ".env");
    let mut sent = secrets.filter(|(id, _)| !device.folder.ignored().contains(id));
    assert_eq!(sent.next(), None);
}

/// Adding a file to Git changes nothing in its folder, so there is no event about it. The index of a
/// worktree is not even in the synced folder here.
#[test]
fn what_git_tracks_later_is_not_ignored_any_more() {
    let mut device = Device::new("tracked_later");
    let repository = device.path.with_file_name("outside");
    git(&repository, &["init", "-q"]);
    git(&repository, &["commit", "-qm", "a", "--allow-empty"]);
    git(
        &repository,
        &["worktree", "add", "-q", "../synced/worktree"],
    );
    let worktree = device.path.join("worktree");
    fs::create_dir_all(worktree.join("dist/deep")).unwrap();
    device.write("worktree/.gitignore", "dist\n");
    device.write("worktree/dist/deep/x", "x");
    device.scan();
    assert!(!device.folder.ignored().contains(&device.id("worktree")));
    let ignored = |device: &Device, name: &str| {
        let mut nodes = device.folder.local().iter();
        let found = nodes.find(|(_, node)| node.name == name);
        found.is_none_or(|(id, _)| device.folder.ignored().contains(&id))
    };
    assert!(ignored(&device, "dist") && ignored(&device, "x"));
    git(&worktree, &["add", "-f", "dist/deep/x"]);
    device.scan();
    assert!(!ignored(&device, "dist") && !ignored(&device, "x"));
}

/// The user syncs only a part of a repository. Git reads the rules above it too.
#[test]
#[ignore = "nobody looks above the synced folder"]
fn rules_above_the_synced_folder_count() {
    let mut device = Device::new("above");
    let repository = device.path.parent().unwrap();
    git(repository, &["init", "-q"]);
    fs::write(repository.join(".gitignore"), ".env\n").unwrap();
    device.write(".env", "password");
    git(&device.path, &["check-ignore", ".env"]);
    device.scan();
    assert!(device.folder.ignored().contains(&device.id(".env")));
}

#[test]
fn a_file_that_moves_after_many_folders_left_does_not_look_deleted() {
    let mut device = Device::new("many-left");
    fs::create_dir(device.path.join("a")).unwrap();
    fs::create_dir(device.path.join("b")).unwrap();
    device.write("a/x", "x");
    // So this folder is read in every scan.
    symlink("nowhere", device.path.join("a/link")).unwrap();
    for number in 0..2000 {
        fs::create_dir_all(device.path.join(format!("many/{number}"))).unwrap();
    }
    device.sync();
    // The system now says of each that it is not watched any more.
    let outside = device.path.with_file_name("outside");
    fs::rename(device.path.join("many"), outside.join("many")).unwrap();
    device.sync();
    fs::rename(device.path.join("a/x"), device.path.join("b/x")).unwrap();
    device.scan();
    assert!(device.paths().contains("b/x"), "{:?}", device.paths());
}

/// Its user has protected a file, and then a new version of it arrives.
#[cfg(target_os = "macos")]
#[test]
fn a_protected_file_does_not_stop_the_others() {
    let mut device = Device::new("protected");
    device.write("a", "old");
    device.sync();
    let path = device.path.join("a");
    let change = |args: &[&str]| {
        let status = Command::new("chmod").args(args).arg(&path).status();
        assert!(status.unwrap().success(), "{args:?}");
    };
    change(&["+a", "everyone deny delete"]);
    device.scan();
    let (id, content) = (device.id("a"), content("new"));
    let op = Op::Edit { id, content };
    let error = device.folder.apply(&op, &mut &b"new"[..]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    device.write("b", "b");
    device.scan();
    assert!(device.paths().contains("b"));
    assert_eq!(device.read("a"), "old");
    change(&["-N"]);
    device.scan();
    assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
    assert_eq!(device.read("a"), "new");
}

/// Only its other name is still where it was, and there is no event about the move.
#[cfg(target_os = "macos")]
#[test]
fn a_hard_link_that_moves_without_an_event_does_not_look_deleted() {
    const NAME: &str = "a_hard_link_that_moves_without_an_event_does_not_look_deleted";
    if runs_with(NAME, "LAGUNE_SILENT", "x") {
        return;
    }
    let mut device = Device::with_three_folders("link-move");
    for folder in FOLDERS {
        let old = device.path.join(folder).join("x");
        fs::hard_link(old, device.path.join("../outside").join(folder)).unwrap();
    }
    device.sync();
    let synced: Vec<_> = device.folder.local().iter().map(|(id, _)| id).collect();
    let result = device.scan_during(&|path, [first, _, third]| {
        let old = path.join(third).join("x");
        fs::rename(old, path.join(first).join("x moved")).unwrap();
        // The system then knows the file by this name.
        fs::read(path.join("../outside").join(third)).unwrap();
    });
    let local = device.folder.local();
    let is_there = synced.iter().all(|id| local.get(*id).is_some());
    assert!(result.is_err() || is_there);
}

/// The system still has the file, so it must not take the name that is gone for one that has only moved.
#[cfg(target_os = "macos")]
#[test]
fn a_deleted_name_of_a_hard_link_is_deleted() {
    for other in ["../outside/x", "e/other"] {
        for last_used in ["d/x", other] {
            let mut device = Device::with_three_folders("link-deleted");
            fs::hard_link(device.path.join("d/x"), device.path.join(other)).unwrap();
            device.sync();
            device.read(last_used);
            fs::remove_file(device.path.join("d/x")).unwrap();
            device.scan();
            assert_eq!(device.paths(), device.paths_on_disk(), "{other}");
        }
    }
}

/// On macOS nobody has to be root for that.
#[cfg(target_os = "macos")]
#[test]
fn what_is_below_a_mounted_disk_is_not_deleted() {
    let mut device = Device::with_three_folders("mounted");
    let image = device.path.join("../outside/image.dmg");
    let place = device.path.join("e");
    let disk_of = |path: &Path| fs::metadata(path).unwrap().dev();
    let disk = disk_of(&place);
    let hdiutil = |args: &[&str], path: &Path| {
        let mut told = String::new();
        // The system may still be busy with the disk.
        for _ in 0..20 {
            let mut command = Command::new("hdiutil");
            let output = command.args(args).arg(path).output().unwrap();
            // It can also say that it failed and have taken out the disk, and then it finds none any more.
            let is_out = args[0] == "detach" && disk_of(&place) == disk;
            if output.status.success() || is_out {
                return;
            }
            told += &String::from_utf8_lossy(&output.stderr);
            thread::sleep(Duration::from_millis(500));
        }
        panic!("{args:?}: {told}");
    };
    // An attempt that failed can leave a part of it.
    hdiutil(&["create", "-ov", "-size", "30m", "-fs", "APFS"], &image);
    let ids: Vec<_> = device.folder.local().iter().map(|(id, _)| id).collect();
    let are_there = |device: &Device| {
        let local = device.folder.local();
        ids.iter().all(|id| local.get(*id).is_some())
    };
    let mount = [
        "attach",
        "-nobrowse",
        "-mountpoint",
        place.to_str().unwrap(),
    ];
    hdiutil(&mount, &image);
    // The event about the disk may come later.
    let _ = device.try_scan();
    let was_there = are_there(&device);
    device.folder.verify();
    let mounted = device.try_scan();
    let is_there = are_there(&device);
    hdiutil(&["detach", "-force"], &place);
    assert!(was_there && is_there && mounted.is_err(), "{mounted:?}");
    let _ = device.try_scan();
    device.scan();
    assert!(are_there(&device));
}

/// Programs of macOS write names in one way, and users write rules in the other. Git takes both for the same.
#[cfg(target_os = "macos")]
#[test]
fn a_rule_with_an_umlaut_counts_for_both_spellings() {
    let mut device = Device::new("umlaut");
    let [short, long] = ["\u{e4}", "a\u{308}"];
    for (folder, rule, name) in [("d", short, long), ("e", long, short), (long, "x", "x")] {
        fs::create_dir(device.path.join(folder)).unwrap();
        device.write(&format!("{folder}/.gitignore"), format!("{rule}.env\n"));
        device.write(&format!("{folder}/{name}.env"), "secret");
        device.write(&format!("{folder}/{name}.txt"), "text");
    }
    device.write(".gitignore", format!("/{short}/*.txt\n"));
    device.scan();
    let ignored = device.folder.ignored().iter();
    let ignored: BTreeSet<_> = ignored
        .map(|id| device.path_of(device.folder.local().get(*id).unwrap()))
        .collect();
    let expected = [
        format!("d/{long}.env"),
        format!("e/{short}.env"),
        format!("{long}/x.env"),
        format!("{long}/x.txt"),
    ];
    assert_eq!(ignored, BTreeSet::from(expected));
}

/// As `touch -t`, `rsync -t` and an unpacked archive do. The file was created earlier then, too.
#[cfg(target_os = "macos")]
#[test]
fn a_file_with_an_older_date_is_the_same_file() {
    let mut device = Device::with_three_folders("older-date");
    fs::hard_link(device.path.join("e/x"), device.path.join("e/y")).unwrap();
    device.sync();
    let before = device.folder.local().clone();
    for path in ["d/x", "d", "e/x", "f"] {
        set_older_date(&device.path.join(path));
        device.scan();
        assert_eq!(*device.folder.local(), before, "{path}");
    }
}

#[cfg(target_os = "macos")]
const TAGS: &str = "com.apple.metadata:_kMDItemUserTags";
#[cfg(target_os = "macos")]
const FORK: &str = "com.apple.ResourceFork";

#[cfg(target_os = "macos")]
fn attribute(path: &Path, name: &str) -> String {
    let mut value = [0; 100];
    let len = getxattr(path, name, &mut value[..]).unwrap();
    String::from_utf8_lossy(&value[..len]).into_owned()
}

/// Such as the tags in the Finder. The resource fork can even be all that a file has.
#[cfg(target_os = "macos")]
#[test]
fn a_new_version_keeps_the_extended_attributes() {
    let mut device = Device::new("attributes");
    device.write("a", "old");
    device.write("b", "old");
    let path = device.path.join("a");
    let set = |name: &str, value: &[u8]| {
        setxattr(&path, name, value, XattrFlags::empty()).unwrap();
    };
    set(TAGS, b"red");
    set(FORK, b"fork");
    device.sync();
    let (id, content) = (device.id("a"), content("new"));
    let op = Op::Edit { id, content };
    assert!(device.folder.apply(&op, &mut &b"new"[..]).unwrap());
    assert_eq!(device.read("a"), "new");
    let attributes = [TAGS, FORK].map(|name| attribute(&path, name));
    assert_eq!(attributes, ["red", "fork"]);
    device.scan();
    let not_synced: Vec<_> = device.folder.not_synced().collect();
    assert_eq!(not_synced.len(), 1, "{not_synced:?}");
    let (name, reason) = &not_synced[0];
    assert!(name == "a" && reason.contains("resource fork"), "{reason}");
}

/// To read it would download it. Only the system can set the flag for that, so here another one has its
/// meaning, `UF_NODUMP`.
#[cfg(target_os = "macos")]
#[test]
fn what_is_only_in_the_cloud_of_another_program_is_left_out() {
    const NAME: &str = "what_is_only_in_the_cloud_of_another_program_is_left_out";
    if runs_with(NAME, "LAGUNE_DATALESS", "1") {
        return;
    }
    let mut device = Device::new("cloud");
    device.write("synced", "1");
    device.sync();
    let send_away = |path: &str| {
        let mut command = Command::new("chflags");
        let status = command.arg("nodump").arg(device.path.join(path)).status();
        assert!(status.unwrap().success());
    };
    fs::create_dir(device.path.join("d")).unwrap();
    device.write("d/x", "x");
    device.write("a", "a");
    ["a", "d"].into_iter().for_each(send_away);
    send_away("synced");
    let error = device.try_scan().unwrap_err();
    assert!(error.to_string().contains("synced"), "{error}");
    assert!(device.paths().contains("synced"));
    fs::remove_file(device.path.join("synced")).unwrap();
    device.scan();
    let left_out = ["a", "d"].map(|name| (name, Reason::Placeholder));
    assert_eq!(device.left_out(), left_out);
    assert!(!device.paths().contains("d/x"));
}

#[cfg(target_os = "macos")]
#[test]
fn an_attribute_that_is_set_during_a_download_stays() {
    for name in [TAGS, FORK] {
        for had_one in [false, true] {
            let mut device = Device::new("attribute-meanwhile");
            device.write("a", "old");
            let path = device.path.join("a");
            let set = |value: &[u8]| setxattr(&path, name, value, XattrFlags::empty()).unwrap();
            if had_one {
                set(b"before");
            }
            device.sync();
            let (id, content) = (device.id("a"), content("new"));
            let op = Op::Edit { id, content };
            let mut bytes = Meanwhile(b"new", || set(b"during"));
            assert!(!device.folder.apply(&op, &mut bytes).unwrap());
            assert_eq!(attribute(&path, name), "during", "{name}, {had_one}");
        }
    }
}

/// The process is killed or the disk is full at any step while a new version takes the place of the old
/// one.
#[cfg(target_os = "macos")]
#[test]
fn a_file_never_loses_its_attributes() {
    const NAME: &str = "a_file_never_loses_its_attributes";
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("attributes-and-kills");
    let (path, ready) = (root.join("synced/a"), root.join("outside/ready"));
    if env::var_os("LAGUNE_STEP").is_some() {
        let mut device = Device::new("attributes-and-kills");
        device.write("a", "old");
        for (name, value) in [(TAGS, "red"), (FORK, "fork")] {
            setxattr(&path, name, value.as_bytes(), XattrFlags::empty()).unwrap();
        }
        fs::write(ready, "").unwrap();
        if device.try_scan().is_ok() {
            let (id, content) = (device.id("a"), content("new"));
            let op = Op::Edit { id, content };
            let _ = device.folder.apply(&op, &mut &b"new"[..]);
        }
        return;
    }
    for fault in ["kill", "full"] {
        let mut versions = BTreeSet::new();
        for step in 1..40 {
            let _ = fs::remove_dir_all(&root);
            let mut command = Command::new(env::current_exe().unwrap());
            command.args(["--exact", NAME]);
            command.env("LAGUNE_STEP", format!("{fault} {step}"));
            command.output().unwrap();
            if ready.exists() {
                let attributes = [TAGS, FORK].map(|name| attribute(&path, name));
                assert_eq!(attributes, ["red", "fork"], "{fault} {step}");
                versions.insert(fs::read_to_string(&path).unwrap());
            }
        }
        assert!(versions.iter().eq(["new", "old"]), "{fault}: {versions:?}");
    }
}

/// Whatever its user forbids, the scan and all others go on.
#[cfg(target_os = "macos")]
#[test]
fn no_protection_of_a_file_stops_the_others() {
    let lists = [
        "delete",
        "delete,writesecurity",
        "delete,writeattr,writeextattr,writesecurity,chown",
        "writeextattr",
        "readextattr",
        "writeattr",
        "writesecurity",
        "write,append",
    ];
    let flags = ["uchg", "uappnd"].map(|flag| (None, Some(flag)));
    let lists = lists.map(|list| (Some(list), None));
    let both = [(Some("delete,writesecurity"), Some("uchg"))];
    for case in lists.into_iter().chain(flags).chain(both) {
        let mut device = Device::new("protections");
        device.write("a", "old");
        let path = device.path.join("a");
        setxattr(&path, TAGS, b"red", XattrFlags::empty()).unwrap();
        device.sync();
        if let Some(list) = case.0 {
            protect(&path, &["+a", &format!("everyone deny {list}")]);
        }
        let set_flags = |flags: &str| {
            let status = Command::new("chflags").arg(flags).arg(&path).status();
            assert!(status.unwrap().success(), "{flags}");
        };
        if let Some(flag) = case.1 {
            set_flags(flag);
        }
        let (id, content) = (device.id("a"), content("new"));
        let op = Op::Edit { id, content };
        for _ in 0..2 {
            let _ = device.folder.apply(&op, &mut &b"new"[..]);
            device.write("b", "b");
            let scanned = device.try_scan();
            assert!(scanned.is_ok(), "{case:?}: {scanned:?}");
        }
        // Otherwise nobody can delete the folder.
        set_flags("nouchg,nouappnd");
        protect(&path, &["-N"]);
    }
}

/// The others have deleted the folder, and at the last scan it had nothing but files of the Finder.
#[cfg(target_os = "macos")]
#[test]
fn a_deleted_folder_keeps_what_was_just_written() {
    for name in ["mine", ".a", ".DS_Store/x"] {
        let mut device = Device::new("just-written");
        fs::create_dir(device.path.join("d")).unwrap();
        device.write("d/Icon\r", "finder");
        device.sync();
        let path = device.path.join("d").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "mine").unwrap();
        let id = device.id("d");
        let _ = device.folder.apply(&Op::Delete { id }, &mut io::empty());
        assert_eq!(fs::read_to_string(path).unwrap(), "mine");
    }
}
