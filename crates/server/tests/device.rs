//! Real devices, each with its own folder, and the real server.

mod common;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
};

use client::{Device, Error, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::Op;
use oorandom::Rand64;
use protocol::Refusal;

/// A device that can be stopped and started again.
struct Computer {
    folder: PathBuf,
    url: String,
    number: i64,
    token: [u8; 32],
    device: Option<Device>,
}

impl Computer {
    fn new(process: &Process, folder: &Path, name: &str) -> Self {
        let (number, token) = client::login(&process.url(), "ada", PASSWORD, name).unwrap();
        let folder = folder.join(name);
        fs::create_dir_all(folder.join("synced")).unwrap();
        let mut computer = Self {
            folder,
            url: process.url(),
            number,
            token,
            device: None,
        };
        computer.start();
        computer
    }

    fn start(&mut self) {
        self.device = None;
        self.device = Some(self.open().unwrap());
    }

    fn open(&self) -> io::Result<Device> {
        let [state, synced] = ["state", "synced"].map(|name| self.folder.join(name));
        let server = Remote::new(&self.url, &self.token);
        Device::open(&state, &synced, server, self.number)
    }

    fn sync(&mut self) {
        self.device.as_mut().unwrap().sync().unwrap();
    }

    fn path(&self, path: &str) -> PathBuf {
        self.folder.join("synced").join(path)
    }

    fn write(&self, path: &str, bytes: &str) {
        fs::write(self.path(path), bytes).unwrap();
    }

    /// Every path with its bytes, or none if it is a folder.
    fn files(&self) -> BTreeMap<String, Option<String>> {
        fn visit(folder: &Path, within: &str, files: &mut BTreeMap<String, Option<String>>) {
            for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
                let path = format!("{within}{}", entry.file_name().display());
                if path == ".cloud-unfinished" {
                    continue;
                }
                if entry.file_type().unwrap().is_dir() {
                    visit(&entry.path(), &format!("{path}/"), files);
                    files.insert(path, None);
                } else {
                    files.insert(path, Some(fs::read_to_string(entry.path()).unwrap()));
                }
            }
        }
        let mut files = BTreeMap::new();
        visit(&self.path(""), "", &mut files);
        files
    }
}

/// What the server did, as a device of its own that only looks.
struct Observer {
    server: Remote,
    requests: Cell<i64>,
}

impl Observer {
    fn new(process: &Process) -> Self {
        let (_, token) = client::login(&process.url(), "ada", PASSWORD, "observer").unwrap();
        Self {
            server: Remote::new(&process.url(), &token),
            requests: Cell::new(0),
        }
    }

    fn journal(&self) -> Vec<Op> {
        self.requests.update(|number| number + 1);
        let entries = self.server.sync(self.requests.get(), 0, &Vec::new());
        entries.unwrap().into_iter().map(|(_, op)| op).collect()
    }
}

/// Passes everything on between a device and the server, and counts it.
struct Line {
    url: String,
    /// The bytes that went to the server, and those that came from it.
    counts: [Arc<AtomicUsize>; 2],
}

impl Line {
    fn new(process: &Process) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let line = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            counts: Default::default(),
        };
        let (address, counts) = (process.address.clone(), line.counts.clone());
        thread::spawn(move || {
            for device in listener.incoming().map(Result::unwrap) {
                let server = TcpStream::connect(&address).unwrap();
                let ways = [(&device, &server), (&server, &device)];
                for ((from, to), count) in ways.into_iter().zip(&counts) {
                    let [from, to] = [from, to].map(|stream| stream.try_clone().unwrap());
                    let count = count.clone();
                    thread::spawn(move || pass_on(from, to, &count));
                }
            }
        });
        line
    }

    /// Starts to count again.
    fn take(&self) -> [usize; 2] {
        let counts = self.counts.each_ref();
        counts.map(|count| count.swap(0, Ordering::Relaxed))
    }
}

fn pass_on(mut from: TcpStream, mut to: TcpStream, count: &AtomicUsize) {
    let mut bytes = [0; 1 << 16];
    while let Ok(len @ 1..) = from.read(&mut bytes) {
        count.fetch_add(len, Ordering::Relaxed);
        if to.write_all(&bytes[..len]).is_err() {
            break;
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

/// Two devices, each with a line of its own.
fn with_lines(process: &Process, folder: &Path) -> [(Computer, Line); 2] {
    ["first", "second"].map(|name| {
        let line = Line::new(process);
        let mut computer = Computer::new(process, folder, name);
        computer.url.clone_from(&line.url);
        computer.start();
        (computer, line)
    })
}

/// Writes a file on the first device, and syncs both. The bytes that the first one sent for it, and
/// those that the second one received.
fn travel(devices: &mut [(Computer, Line); 2], bytes: &[u8]) -> [usize; 2] {
    fs::write(devices[0].0.path("a"), bytes).unwrap();
    for (computer, _) in &mut *devices {
        computer.sync();
    }
    assert!(fs::read(devices[1].0.path("a")).unwrap() == bytes);
    let [[sent, _], [_, received]] = devices.each_ref().map(|(_, line)| line.take());
    [sent, received]
}

/// A server with an account for a test, and the folder for its devices.
fn start(test: &str) -> (Process, PathBuf) {
    let folder = empty_folder(test);
    let server = folder.join("server");
    fs::create_dir(&server).unwrap();
    create_account(&server, "ada");
    (Process::start(&server), folder)
}

/// Its disk is not mounted, so there is an empty folder in its place, or an old copy of it. All files
/// look deleted or new, but nobody deleted them.
#[test]
fn if_the_folder_is_another_one_nothing_is_deleted() {
    let (process, folder) = start("not-mounted");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("a", "a");
    fs::create_dir(first.path("d")).unwrap();
    first.write("d/x", "x");
    first.sync();
    first.device = None;
    let files = first.files();

    let [synced, away] = ["synced", "away"].map(|name| first.folder.join(name));
    fs::rename(&synced, &away).unwrap();
    let assert_refused = |first: &Computer| {
        let error = first.open().err().expect("it is another folder");
        assert_eq!(error.kind(), ErrorKind::NotFound, "{error}");
    };
    assert_refused(&first);
    fs::create_dir(&synced).unwrap();
    assert_refused(&first);
    // Another synced folder has all that this one has, except for the files.
    fs::create_dir_all(synced.join(".cloud-unfinished/complete")).unwrap();
    assert_refused(&first);
    fs::remove_dir_all(&synced).unwrap();
    let copied = Command::new("cp").arg("-a").args([&away, &synced]).status();
    assert!(copied.unwrap().success());
    fs::remove_file(first.path("a")).unwrap();
    assert_refused(&first);

    let mut second = Computer::new(&process, &folder, "second");
    second.sync();
    assert_eq!(second.files(), files);
    fs::remove_dir_all(&synced).unwrap();
    fs::rename(&away, &synced).unwrap();
    first.start();
    first.sync();
    second.sync();
    assert_eq!([first.files(), second.files()], [files.clone(), files]);
}

/// What the user does while nothing runs is no less than what they do later.
#[test]
fn a_device_that_starts_again_recognises_its_files() {
    let (process, folder) = start("restart");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    first.write("own", "1");
    second.write("from the other one", "2");
    first.sync();
    second.sync();
    second.write("own", "edited by the other one");
    second.sync();
    first.sync();
    let observer = Observer::new(&process);
    assert_eq!(observer.journal().len(), 3);

    first.device = None;
    fs::rename(first.path("own"), first.path("moved")).unwrap();
    fs::rename(first.path("from the other one"), first.path("moved too")).unwrap();
    first.write("moved", "edited again");
    first.write("moved too", "edited");
    first.start();
    first.sync();
    let later = &observer.journal()[3..];
    let is_move = |op: &&Op| matches!(op, Op::Move { .. });
    let is_edit = |op: &&Op| matches!(op, Op::Edit { .. });
    assert_eq!(later.iter().filter(is_move).count(), 2, "{later:?}");
    assert_eq!(later.iter().filter(is_edit).count(), 2, "{later:?}");
    assert_eq!(later.len(), 4, "{later:?}");
}

/// A file that moves to where the first scan has already been is not deleted, although this process has
/// never seen it before.
#[test]
fn a_file_that_moves_while_a_device_starts_never_looks_deleted() {
    let (process, folder) = start("moving");
    let mut first = Computer::new(&process, &folder, "first");
    let folders = ["d", "e", "f"].map(|name| first.path(name));
    for folder in &folders {
        fs::create_dir(folder).unwrap();
    }
    first.write("d/moving", "it");
    first.sync();
    let is_done = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            let places = folders.each_ref().map(|folder| folder.join("moving"));
            for (old, new) in places.iter().zip(places.iter().cycle().skip(1)).cycle() {
                if is_done.load(Ordering::Relaxed) {
                    break;
                }
                fs::rename(old, new).unwrap();
            }
        });
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            for _ in 0..100 {
                first.start();
                // It may be somewhere else whenever the device needs it.
                let _ = first.device.as_mut().unwrap().sync();
            }
        }));
        is_done.store(true, Ordering::Relaxed);
        result.unwrap();
    });
    let journal = Observer::new(&process).journal();
    let is_deletion = |op: &&Op| matches!(op, Op::Delete { .. });
    assert_eq!(journal.iter().find(is_deletion), None);
}

/// A virtual machine goes back to a snapshot, or the disk of a computer to a backup. Or only what the
/// device stored is from there. The server still has what this device did since, and its user never
/// took that back.
#[test]
fn a_device_that_forgot_what_it_did_undoes_nothing() {
    for is_whole_disk in [true, false] {
        let (process, folder) = start(&format!("forgotten-{is_whole_disk}"));
        let mut first = Computer::new(&process, &folder, "first");
        let mut second = Computer::new(&process, &folder, "second");
        // Moved out and back, because the file that comes back is the same one and not a new one.
        let [state, backup, out] = ["state", "backup", "out"].map(|name| first.folder.join(name));
        first.write("edited", "old");
        first.write("deleted", "deleted");
        first.sync();
        first.device = None;
        fs::copy(&state, &backup).unwrap();
        first.start();
        first.write("edited", "new");
        first.write("new", "new");
        fs::rename(first.path("deleted"), &out).unwrap();
        first.sync();
        second.sync();
        let files = second.files();

        first.device = None;
        fs::copy(&backup, &state).unwrap();
        if is_whole_disk {
            first.write("edited", "old");
            fs::remove_file(first.path("new")).unwrap();
            fs::rename(&out, first.path("deleted")).unwrap();
        }
        first.start();
        first.sync();
        second.sync();
        let mut now = second.files();
        assert_eq!(first.files(), now);
        if !is_whole_disk {
            // The device cannot know that it is the same file.
            let copy = now.remove("new (conflict)");
            assert_eq!(copy.flatten().as_deref(), Some("new"));
        }
        assert_eq!(now, files);

        first.write("later", "later");
        first.sync();
        second.sync();
        assert!(second.files().contains_key("later"));
    }
}

/// All files would be new, or look deleted.
#[test]
fn a_device_that_lost_its_state_does_nothing() {
    let (process, folder) = start("lost-state");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("a", "a");
    first.sync();
    let observer = Observer::new(&process);
    let journal = observer.journal();
    first.device = None;
    fs::remove_file(first.folder.join("state")).unwrap();
    for is_empty in [false, true] {
        if is_empty {
            fs::remove_file(first.path("a")).unwrap();
        }
        // However often it tries.
        for _ in 0..10 {
            first.start();
            let result = first.device.as_mut().unwrap().sync();
            assert!(matches!(result, Err(Error::Disk(_))), "{result:?}");
        }
        assert_eq!(observer.journal(), journal);
    }
}

/// Of two versions, the one of this device is only in a copy until that is sent. The other one is
/// large, and while it arrives, the user deletes the copy.
#[test]
fn a_download_does_not_replace_what_lost_its_copy_meanwhile() {
    let (process, folder) = start("copy");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    first.write("a", "old");
    first.sync();
    second.sync();
    first.write("a", &"large".repeat(2 << 20));
    first.sync();
    second.write("a", "mine");
    // So that it begins with the download and not with sending the copy.
    second.start();
    let [copy, partial] = ["a (conflict)", ".cloud-unfinished/partial"].map(|it| second.path(it));
    thread::scope(|scope| {
        scope.spawn(|| {
            let is_arriving = || fs::metadata(&partial).is_ok_and(|file| file.len() > 1 << 20);
            while !is_arriving() {
                thread::yield_now();
            }
            fs::remove_file(copy).unwrap();
        });
        second.sync();
    });
    let files = second.files();
    let has_mine = files.values().flatten().any(|bytes| bytes == "mine");
    assert!(has_mine, "{:?}", files.keys());
}

/// The file system takes the name, but not with the remark that it needs after a conflict.
#[test]
fn a_conflict_about_a_long_name_holds_up_nothing() {
    let (process, folder) = start("long");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    let [edited, new] = ["e", "n"].map(|name| format!("{name}{}.txt", "ä".repeat(125)));
    first.write(&edited, "old");
    first.sync();
    second.sync();
    for (computer, bytes) in [(&mut first, "first"), (&mut second, "second")] {
        computer.write(&edited, bytes);
        computer.write(&new, bytes);
        computer.write(bytes, bytes);
        computer.sync();
    }
    first.sync();
    let files = first.files();
    assert_eq!(files, second.files());
    let count = |bytes| files.values().flatten().filter(|it| *it == bytes).count();
    assert_eq!([count("first"), count("second")], [3, 3], "{files:?}");
}

/// For example the log of another program. It never is what the scan has just seen.
#[test]
fn a_file_that_changes_all_the_time_holds_up_no_other_one() {
    let (process, folder) = start("busy");
    let mut first = Computer::new(&process, &folder, "first");
    // Also those that come later in the plan, whatever their ids are.
    for number in 0..20 {
        first.write(&number.to_string(), "quiet");
    }
    first.write("busy", &"0".repeat(4 << 20));
    let is_done = AtomicBool::new(false);
    let mut file = File::options().append(true).open(first.path("busy"));
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            while !is_done.load(Ordering::Relaxed) {
                file.as_mut().unwrap().write_all(b"1").unwrap();
            }
        });
        let result = first.device.as_mut().unwrap().sync();
        is_done.store(true, Ordering::Relaxed);
        result
    });
    let Err(Error::Disk(error)) = result else {
        panic!("{result:?}, but nothing says what is not synced");
    };
    assert!(error.to_string().contains("busy"), "{error}");
    let mut second = Computer::new(&process, &folder, "second");
    second.sync();
    assert_eq!(second.files().len(), 20);

    first.sync();
    second.sync();
    assert_eq!(first.files(), second.files());
}

/// The other device has all other chunks already, in the old file.
#[test]
fn only_what_changed_in_a_file_travels_to_either_side() {
    let (process, folder) = start("changed-chunks");
    let mut devices = with_lines(&process, &folder);
    let mut rng = Rand64::new(1);
    let mut bytes: Vec<_> = (0..16 << 20).map(|_| rng.rand_u64() as u8).collect();
    travel(&mut devices, &bytes);
    bytes.insert(bytes.len() / 2, 7);
    let [sent, received] = travel(&mut devices, &bytes);
    assert!(sent < bytes.len() / 2, "{sent} sent");
    assert!(received < bytes.len() / 2, "{received} received");
}

/// Like the empty parts in the image of a disk.
#[test]
fn a_chunk_that_is_in_a_file_many_times_is_fetched_once() {
    let (process, folder) = start("equal-chunks");
    let mut devices = with_lines(&process, &folder);
    // Four times the largest chunk.
    let bytes = vec![0; 16 << 20];
    let [_, received] = travel(&mut devices, &bytes);
    assert!(received < bytes.len() / 2, "{received} received");
}

/// Then half of the new version is put together already.
#[test]
fn a_damaged_chunk_is_noticed_although_the_old_file_has_all_others() {
    fn find(folder: &Path, name: &str) -> Option<PathBuf> {
        let mut paths = fs::read_dir(folder).unwrap().map(|it| it.unwrap().path());
        paths.find_map(|path| match path.is_dir() {
            true => find(&path, name),
            false => path.ends_with(name).then_some(path),
        })
    }
    fn names(bytes: &[u8]) -> BTreeSet<String> {
        let chunks = storage::chunks(bytes).map(Result::unwrap);
        chunks.map(|it| blake3::hash(&it).to_string()).collect()
    }
    let (process, folder) = start("damaged-chunk");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    let mut rng = Rand64::new(1);
    let old: Vec<_> = (0..16 << 20).map(|_| rng.rand_u64() as u8).collect();
    let mut new = old.clone();
    new.insert(old.len() / 2, 7);
    fs::write(first.path("a"), &old).unwrap();
    first.sync();
    second.sync();
    fs::write(first.path("a"), &new).unwrap();
    first.sync();

    let added = (&names(&new) - &names(&old)).pop_first().unwrap();
    let chunk = find(&folder.join("server"), &added).unwrap();
    let bytes = fs::read(&chunk).unwrap();
    for is_there in [true, false] {
        if is_there {
            fs::write(&chunk, "damaged").unwrap();
        } else {
            fs::remove_file(&chunk).unwrap();
        }
        let result = second.device.as_mut().unwrap().sync();
        let is_missing = matches!(result, Err(Error::Refused(Refusal::Missing(_))));
        assert!(is_missing, "{result:?}");
        assert!(fs::read(second.path("a")).unwrap() == old);
        assert!(!second.path(".cloud-unfinished/partial").exists());
    }
    fs::write(&chunk, bytes).unwrap();
    second.sync();
    assert!(fs::read(second.path("a")).unwrap() == new);
}

/// Users of three devices do anything at any time, also while their device does not run.
#[test]
fn devices_have_the_same_files_in_the_end() {
    let (process, folder) = start("random");
    let observer = Observer::new(&process);
    for seed in 0..12 {
        let mut rng = Rand64::new(seed);
        let folder = folder.join(seed.to_string());
        let names = ["one", "two", "three"];
        // Every history goes on with what the ones before left on the server.
        let mut computers = names.map(|name| Computer::new(&process, &folder, name));
        for _ in 0..60 {
            let computer = &mut computers[rng.rand_range(0..3) as usize];
            match rng.rand_range(0..12) {
                0 | 1 => computer.sync(),
                2 => computer.start(),
                _ => change(computer, &mut rng),
            }
        }
        // Everything gets to the server, then to the others. Then nothing is left to do.
        for _ in 0..2 {
            computers.iter_mut().for_each(Computer::sync);
        }
        let journal = observer.journal();
        computers.iter_mut().for_each(Computer::sync);
        let [one, two, three] = computers.each_ref().map(Computer::files);
        assert_eq!(one, two, "seed {seed}");
        assert_eq!(two, three, "seed {seed}");
        assert_eq!(observer.journal(), journal, "seed {seed}");
        assert!(!one.keys().any(|path| path.contains(".cloud-")), "{one:?}");
    }
}

/// Creates, edits, moves or deletes something, if that is possible.
fn change(computer: &Computer, rng: &mut Rand64) {
    let files: Vec<_> = computer.files().into_iter().collect();
    let folders = files.iter().filter(|(_, bytes)| bytes.is_none());
    let mut folders: Vec<_> = folders.map(|(path, _)| format!("{path}/")).collect();
    folders.push(String::new());
    let mut pick = |len: usize| rng.rand_range(0..len as u64) as usize;
    let folder = &folders[pick(folders.len())];
    let new = computer.path(&format!("{folder}{}", ["a", "b", "c", "d.txt"][pick(4)]));
    let what = pick(8);
    let bytes = pick(1000).to_string();
    let old = files.get(pick(files.len() + 1));
    let old = old.map(|(path, _)| computer.path(path));
    // The others fail if there is something else, which is as good as no change.
    let _ = match (what, old) {
        (0..3, _) => fs::write(new, bytes),
        (3, _) => fs::create_dir(new),
        (4, Some(old)) if old.is_file() => fs::write(old, bytes),
        (5 | 6, Some(old)) if !new.exists() => fs::rename(old, new),
        (_, Some(old)) if old.is_dir() => fs::remove_dir_all(old),
        (_, Some(old)) => fs::remove_file(old),
        _ => Ok(()),
    };
}
