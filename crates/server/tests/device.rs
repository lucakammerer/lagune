//! Real devices, each with its own folder, and the real server.

mod common;
#[path = "common/cursor.rs"]
mod cursor;
#[path = "common/lock.rs"]
mod lock;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    fs::{self, File, Permissions},
    io::{self, ErrorKind, Read, Write},
    iter,
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
#[cfg(target_os = "macos")]
use std::{fs::FileTimes, os::macos::fs::FileTimesExt};
#[cfg(target_os = "linux")]
use std::{mem::MaybeUninit, os::fd::OwnedFd};

use blake3::Hash;
use client::{Device, Error, Pace, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use cursor::cursor_after;
use engine::{Content, FileId, Kind, Op};
use lock::wait_for_lock;
use oorandom::Rand64;
use protocol::{Batch, Cursor, Refusal, encode};
use rusqlite::Connection;
#[cfg(target_os = "linux")]
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
#[cfg(target_os = "macos")]
use rustix::{
    fs::{Mode, OFlags, open},
    time::{ClockId, clock_gettime},
};
use server::{Accounts, Server, Space};

/// Nothing takes this long, unless it never happens.
const LONG: Duration = Duration::from_secs(60);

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
        wait_for_lock(|| Device::open(&state, &synced, server.clone(), self.number))
    }

    fn sync(&mut self) {
        self.device.as_mut().unwrap().sync().unwrap();
    }

    /// The same if the server was started again. On a busy computer, the first request can get lost,
    /// because the system is late to say that the old connection has ended.
    fn sync_after_restart(&mut self) -> Result<(), Error> {
        let device = self.device.as_mut().unwrap();
        match device.sync() {
            Err(Error::Failed(_)) => device.sync(),
            result => result,
        }
    }

    /// Calls `check` while the device runs, with a message for every sync. Then the device is
    /// revoked, which has to stop it.
    fn while_running(&mut self, pace: Pace, check: impl FnOnce(&Self, &Receiver<()>)) {
        self.while_stepping(pace, || {}, check);
    }

    /// The same, with a call of `before_step` in the middle of a sync before each of its steps.
    fn while_stepping(
        &mut self,
        pace: Pace,
        mut before_step: impl FnMut() + Send + 'static,
        check: impl FnOnce(&Self, &Receiver<()>),
    ) {
        let mut device = self.device.take().unwrap();
        let (sender, syncs) = mpsc::channel();
        let running = thread::spawn(move || {
            device.keep_synced(&pace, &mut |_, result| {
                if result.is_some() {
                    let _ = sender.send(());
                } else {
                    before_step();
                }
            })
        });
        check(self, &syncs);
        let server = Remote::new(&self.url, &self.token);
        server.revoke(self.number).unwrap();
        let start = Instant::now();
        while !running.is_finished() {
            assert!(start.elapsed() < LONG, "it goes on");
            // More than once, because a refusal can get lost when the server hangs up.
            self.write("too late", &format!("{:?}", start.elapsed()));
            thread::sleep(Duration::from_millis(50));
        }
        let error = running.join().unwrap();
        assert!(is_denied(&error), "{error:?}");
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

fn is_denied(error: &Error) -> bool {
    matches!(error, Error::Refused(Refusal::Denied))
}

/// What the server did, as a device of its own that only looks.
struct Observer {
    server: Remote,
    token: [u8; 32],
    requests: Cell<i64>,
}

impl Observer {
    fn new(process: &Process) -> Self {
        let (_, token) = client::login(&process.url(), "ada", PASSWORD, "observer").unwrap();
        Self {
            server: Remote::new(&process.url(), &token),
            token,
            requests: Cell::new(0),
        }
    }

    fn journal(&self) -> Vec<Op> {
        self.entries().into_iter().map(|(_, op)| op).collect()
    }

    fn entries(&self) -> Vec<(i64, Op)> {
        let ask = || self.sync(Cursor::START, &Vec::new());
        // See `Computer::sync_after_restart`.
        ask().or_else(|_| ask()).unwrap()
    }

    fn sync(&self, cursor: Cursor, batch: &Batch) -> Result<Vec<(i64, Op)>, Error> {
        self.requests.update(|number| number + 1);
        self.server.sync(self.requests.get(), cursor, batch)
    }

    /// Whether any file ever had these bytes.
    fn has(&self, bytes: &str) -> bool {
        let content = Content(Hash::into(blake3::hash(bytes.as_bytes())));
        let journal = self.journal();
        journal.iter().any(|op| op.content() == Some(content))
    }

    fn wait_for(&self, bytes: &str) {
        let start = Instant::now();
        while !self.has(bytes) {
            assert!(start.elapsed() < LONG, "no {bytes:?}");
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Does `ops`, in which all files are empty.
    fn send(&self, ops: Vec<Op>) {
        let batch: Batch = ops.into_iter().map(|op| (op, Vec::new())).collect();
        // Whoever has not seen everything may not change anything.
        let entries = self
            .sync(cursor_after(Cursor::START, &self.entries()), &batch)
            .unwrap();
        assert_eq!(entries.len(), batch.len());
    }

    /// Sends something that no device ever would. The server may refuse it. A folder has no bytes.
    fn create(&self, id: u128, parent: u128, name: &str, bytes: Option<&str>) {
        let hash = bytes.map(|bytes| self.server.put(bytes.as_bytes()).unwrap());
        let op = Op::Create {
            id: FileId(id),
            parent: FileId(parent),
            name: name.into(),
            kind: hash.map_or(Kind::Folder, |hash| Kind::File(Content(hash.into()))),
        };
        let batch = vec![(op, hash.into_iter().collect())];
        let _ = self.sync(cursor_after(Cursor::START, &self.entries()), &batch);
    }
}

/// What is between the devices and the server.
struct Line {
    url: String,
    /// How many bytes came from the devices.
    sent: Arc<AtomicUsize>,
    /// And how many from the server.
    received: Arc<AtomicUsize>,
    /// After so many bytes it breaks, no matter who sent them.
    left: Arc<AtomicI64>,
}

impl Line {
    fn new(process: &Process) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let line = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            sent: Arc::default(),
            received: Arc::default(),
            left: Arc::new(i64::MAX.into()),
        };
        let address = process.address.clone();
        let [sent, received] = [&line.sent, &line.received].map(Arc::clone);
        let left = line.left.clone();
        thread::spawn(move || {
            for device in listener.incoming() {
                let device = Arc::new(device.unwrap());
                let server = Arc::new(TcpStream::connect(&address).unwrap());
                for (from, to, passed) in [
                    (device.clone(), server.clone(), sent.clone()),
                    (server, device, received.clone()),
                ] {
                    let left = left.clone();
                    thread::spawn(move || pass(&from, &to, &passed, &left));
                }
            }
        });
        line
    }

    /// The bytes that went to the server, and those that came from it. Starts to count again.
    fn take(&self) -> [usize; 2] {
        [&self.sent, &self.received].map(|count| count.swap(0, Ordering::Relaxed))
    }
}

fn pass(mut from: &TcpStream, mut to: &TcpStream, passed: &AtomicUsize, left: &AtomicI64) {
    let mut buffer = vec![0; 1 << 16];
    while let Ok(len @ 1..) = from.read(&mut buffer) {
        let left = left.fetch_sub(len as i64, Ordering::Relaxed);
        let bytes = &buffer[..len.min(left.max(0) as usize)];
        passed.fetch_add(bytes.len(), Ordering::Relaxed);
        if to.write_all(bytes).is_err() || bytes.len() < len {
            break;
        }
    }
    let _ = from.shutdown(Shutdown::Both);
    let _ = to.shutdown(Shutdown::Both);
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

/// Such as the image of a disk that is mostly empty.
#[test]
fn a_chunk_that_a_file_has_many_times_is_sent_once() {
    let (process, folder) = start("same-chunks");
    let mut computer = Computer::new(&process, &folder, "first");
    let line = Line::new(&process);
    computer.url = line.url.clone();
    computer.start();
    // The largest chunk has 4 MiB.
    fs::write(computer.path("disk"), vec![0; 24 << 20]).unwrap();
    computer.sync();
    let sent = line.sent.load(Ordering::Relaxed);
    assert!((4 << 20..6 << 20).contains(&sent), "{sent} bytes");
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// The device does what it can, and says that something about `name` is not possible.
fn sync_all_but(name: &str, computer: &mut Computer) {
    let error = computer.device.as_mut().unwrap().sync().unwrap_err();
    let Error::Disk(error) = error else {
        panic!("{error:?}");
    };
    let message = error.to_string();
    assert!(message.contains(name), "{message}");
    // That would only be what happens if it tries nevertheless.
    assert!(!message.contains("changes all the time"), "{message}");
}

/// Passes everything on to the server at `address`, but hangs up instead of the answer with this
/// number. Returns its own URL.
fn lose_answer(address: &str, number: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let address = address.to_string();
    thread::spawn(move || {
        let mut answers = 0;
        for client in listener.incoming() {
            let mut client = client.unwrap();
            let mut server = TcpStream::connect(&address).unwrap();
            let [mut from, mut to] = [&client, &server].map(|it| it.try_clone().unwrap());
            thread::spawn(move || io::copy(&mut from, &mut to));
            let mut buffer = [0; 4096];
            while let Ok(len @ 1..) = server.read(&mut buffer) {
                answers += usize::from(buffer.starts_with(b"HTTP/1.1"));
                if answers == number {
                    let _ = client.shutdown(Shutdown::Both);
                    let _ = server.shutdown(Shutdown::Both);
                    return;
                }
                client.write_all(&buffer[..len]).unwrap();
            }
        }
    });
    url
}

fn run(program: &str, args: &[&str]) {
    let status = Command::new(program).args(args).spawn().unwrap().wait();
    assert!(status.unwrap().success(), "{program} {args:?}");
}

/// On macOS it was also created then if it is newer.
fn set_date(path: &Path, year: u32) {
    let date = format!("{year}01010000");
    run("touch", &["-t", &date, path.to_str().unwrap()]);
}

#[cfg(target_os = "macos")]
fn set_created(path: &Path, date: SystemTime) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_times(FileTimes::new().set_created(date)).unwrap();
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
    run(
        "cp",
        &["-a", away.to_str().unwrap(), synced.to_str().unwrap()],
    );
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

/// One bit of what the device knows has changed on the disk, and hides some entries. If a file is missing
/// there on the side of the server, it looks as if another device had deleted it.
#[test]
fn a_device_with_a_damaged_state_deletes_nothing() {
    let (process, folder) = start("damaged-state");
    let mut first = Computer::new(&process, &folder, "first");
    for number in 0..200 {
        first.write(&format!("file {number}"), "bytes");
    }
    first.sync();
    first.device = None;
    let files = first.files();
    let path = first.folder.join("state");
    let state = fs::read(&path).unwrap();
    let mut hidden = 0;
    for (number, page) in state.chunks(4096).enumerate() {
        let is_leaf = page[0] == 10;
        if !is_leaf {
            continue;
        }
        let mut damaged = state.clone();
        // The number of entries in this page.
        damaged[number * 4096 + 4] = page[4] & (page[4] - 1);
        fs::write(&path, damaged).unwrap();
        // If others were missing, the device could send something. For the next page its state would be
        // an old one, and with that it does not sync anyway.
        let query = "SELECT count(*) FROM state WHERE part = 2";
        let database = Connection::open(&path).unwrap();
        let on_server = database.query_row(query, (), |row| row.get::<_, i64>(0));
        drop(database);
        // It is an error if the page looks empty now.
        if on_server == Ok(200) {
            continue;
        }
        // Those that SQLite notices would not show that the device does.
        hidden += usize::from(on_server.is_ok());
        if let Ok(mut device) = first.open() {
            let result = device.sync();
            let len = first.files().len();
            assert_eq!(len, files.len(), "page {number}: {result:?}");
        }
    }
    assert!(hidden > 0);
}

/// Whether this is the process in which the test `name` should happen: one that may mount something,
/// which nobody else sees. If not, runs it in such a process.
fn may_mount(name: &str) -> bool {
    const INNER: &str = "DEVICE_TEST_INNER";
    // On macOS everybody may do that, and everybody sees it.
    if cfg!(target_os = "macos") || env::var_os(INNER).is_some() {
        return true;
    }
    // Only root needs no user namespace for that, and not every system allows one.
    let is_possible = |flags: &&str| {
        let mut command = Command::new("unshare");
        command.args([*flags, "true"]).stderr(Stdio::null());
        command.spawn().unwrap().wait().unwrap().success()
    };
    let Some(flags) = ["-m", "-Urm"].into_iter().find(is_possible) else {
        println!("{name} is skipped, because this user may not mount anything");
        return false;
    };
    let test = env::current_exe().unwrap();
    let mut command = Command::new("unshare");
    command.arg(flags).arg(test);
    command.args(["--exact", name, "--nocapture"]);
    let status = command.env(INNER, "1").spawn().unwrap().wait();
    assert!(status.unwrap().success());
    false
}

/// Something in `folder` that can be mounted: on Linux another folder, on macOS the image of a disk.
fn mountable(folder: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        let image = folder.join("elsewhere.dmg");
        hdiutil(&["create", "-size", "30m", "-fs", "APFS"], &image);
        return image;
    }
    let elsewhere = folder.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    elsewhere
}

fn mount(what: &Path, place: &Path) {
    let path = place.to_str().unwrap();
    if cfg!(target_os = "macos") {
        hdiutil(&["attach", "-nobrowse", "-mountpoint", path], what);
    } else {
        run("mount", &["--bind", what.to_str().unwrap(), path]);
    }
}

fn unmount(place: &Path) {
    if cfg!(target_os = "macos") {
        // Otherwise the disk with all the tests would be taken out.
        let [here, above] = [place, place.parent().unwrap()].map(|it| fs::metadata(it).unwrap());
        assert_ne!(here.dev(), above.dev(), "nothing is mounted at {place:?}");
        let output = Command::new("df").arg(place).output().unwrap();
        let told = String::from_utf8(output.stdout).unwrap();
        let disk = told.split_whitespace().find(|it| it.starts_with("/dev/"));
        hdiutil(&["detach", "-force"], Path::new(disk.unwrap()));
    } else {
        run("umount", &[place.to_str().unwrap()]);
    }
}

/// Tries again as long as the system still uses the disk. The first try can already have taken it out of its
/// folder, so `path` is the disk itself then, and that is gone as soon as nothing is left to do.
fn hdiutil(args: &[&str], path: &Path) {
    for _ in 0..20 {
        let mut command = Command::new("hdiutil");
        let output = command.args(args).arg(path).output().unwrap();
        if output.status.success() || args[0] == "detach" && !path.exists() {
            return;
        }
        let told = String::from_utf8_lossy(&output.stderr);
        assert!(told.contains("busy"), "{args:?}: {told}");
        thread::sleep(Duration::from_millis(500));
    }
    panic!("{args:?}: the disk stays busy");
}

/// Links are not synced, so its user mounted a folder here that is elsewhere on the same disk. After a
/// restart of the computer the device can be faster than that, and then there is only the empty folder
/// below. Nobody deleted anything.
#[test]
fn a_mounted_folder_that_is_missing_after_a_restart_is_not_deleted() {
    if !may_mount("a_mounted_folder_that_is_missing_after_a_restart_is_not_deleted") {
        return;
    }
    let (process, folder) = start("mounted-folder");
    let mut first = Computer::new(&process, &folder, "first");
    let photos = first.path("photos");
    fs::create_dir(&photos).unwrap();
    mount(&mountable(&folder), &photos);
    first.write("photos/x", "x");
    first.sync();

    first.device = None;
    unmount(&photos);
    // It may also refuse to go on. What counts is what the others have.
    first.device = first.open().ok();
    if let Some(device) = &mut first.device {
        let _ = device.sync();
    }
    let journal = Observer::new(&process).journal();
    let is_deletion = |op: &&Op| matches!(op, Op::Delete { .. });
    assert_eq!(journal.iter().find(is_deletion), None);
}

/// The same the other way round: the mount hides something synced. That is still there, and what can be
/// seen now is nothing that the user has put into the folder.
#[test]
fn what_is_below_a_mounted_folder_is_not_deleted() {
    if !may_mount("what_is_below_a_mounted_folder_is_not_deleted") {
        return;
    }
    let (process, folder) = start("mounted-over");
    let mut first = Computer::new(&process, &folder, "first");
    let photos = first.path("photos");
    fs::create_dir(&photos).unwrap();
    first.write("photos/x", "x");
    first.sync();
    let observer = Observer::new(&process);
    let journal = observer.journal();

    first.device = None;
    mount(&mountable(&folder), &photos);
    first.write("photos/y", "y");
    for _ in 0..2 {
        first.start();
        sync_all_but("photos", &mut first);
    }
    assert_eq!(observer.journal(), journal);
    unmount(&photos);
    first.sync();
    assert_eq!(observer.journal(), journal);
}

/// The same folder is mounted in two places, for example for two containers, and only one of these was
/// synced before. The scan sees the other one first.
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "macOS mounts nothing in two places at once"
)]
fn a_folder_that_is_mounted_twice_hides_nothing_silently() {
    if !may_mount("a_folder_that_is_mounted_twice_hides_nothing_silently") {
        return;
    }
    let (process, folder) = start("mounted-twice");
    let mut first = Computer::new(&process, &folder, "first");
    let [new, photos] = ["new", "d/photos"].map(|path| first.path(path));
    let elsewhere = folder.join("elsewhere");
    for path in [&photos, &elsewhere] {
        fs::create_dir_all(path).unwrap();
    }
    first.write("d/photos/x", "x");
    first.sync();
    let observer = Observer::new(&process);
    let journal = observer.journal();

    fs::create_dir(&new).unwrap();
    let [new, photos, elsewhere] = [&new, &photos, &elsewhere].map(|it| it.to_str().unwrap());
    for place in [new, photos] {
        run("mount", &["--bind", elsewhere, place]);
    }
    for _ in 0..2 {
        sync_all_but("photos", &mut first);
        first.start();
    }
    assert_eq!(observer.journal(), journal);
    run("umount", &[photos]);
    first.sync();
    assert_eq!(observer.journal(), journal);
}

/// The server has it, but the answer got lost, and before the next sync something was mounted over it.
/// That looks like the closed folder here. Its device learns only after the scan that it was synced.
#[test]
fn what_was_sent_without_an_answer_does_not_look_deleted() {
    let (process, folder) = start("no-answer");
    let mut first = Computer::new(&process, &folder, "first");
    let data = first.path("data");
    fs::create_dir(&data).unwrap();
    // The first one only says what others did.
    first.url = lose_answer(&process.address, 2);
    first.start();
    let result = first.device.as_mut().unwrap().sync();
    assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
    let observer = Observer::new(&process);
    let journal = observer.journal();
    assert_eq!(journal.len(), 1, "{journal:?}");

    fs::rename(&data, folder.join("elsewhere")).unwrap();
    fs::create_dir(&data).unwrap();
    set_mode(&data, 0);
    first.url = process.url();
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        for _ in 0..2 {
            first.start();
            sync_all_but("data", &mut first);
        }
    }));
    // Otherwise nobody can delete it before the next run.
    set_mode(&data, 0o700);
    result.unwrap();
    assert_eq!(observer.journal(), journal);
}

/// For example because their user has logged in twice. Each one would take what the other one
/// downloads for new files of its user, and both write to the same place in `.cloud-unfinished`.
#[test]
fn two_devices_never_use_the_same_folder_at_once() {
    let (process, folder) = start("same-folder");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("a", "a");
    first.sync();
    let files = first.files();

    let (number, token) = client::login(&process.url(), "ada", PASSWORD, "again").unwrap();
    let state = first.folder.join("other state");
    let server = Remote::new(&process.url(), &token);
    let mut second = Device::open(&state, &first.path(""), server, number);
    if let Err(error) = &second {
        assert!(error.to_string().contains("another program"), "{error}");
    }
    for _ in 0..3 {
        // It may also refuse to start.
        if let Ok(second) = &mut second {
            let _ = second.sync();
        }
        first.sync();
    }
    assert_eq!(first.files(), files);
}

/// It would send the token to all devices, and find a change after every sync, because it has just
/// stored something.
#[test]
fn what_a_device_stores_is_never_in_the_synced_folder() {
    let (process, folder) = start("state-within");
    let first = Computer::new(&process, &folder, "first");
    let state = first.folder.join("new state");
    let server = Remote::new(&first.url, &first.token);
    let result = Device::open(&state, &first.folder, server, first.number);
    let error = result.err().expect("the state is in the folder");
    assert_eq!(error.kind(), ErrorKind::InvalidInput, "{error}");
}

/// The open folder moves along, so the device would go on there and say that all is well, while its user
/// works in the new one that nobody syncs.
#[test]
fn a_device_says_so_if_its_folder_moves_while_it_runs() {
    let (process, folder) = start("moves-meanwhile");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("a", "a");
    first.sync();
    let [synced, away] = ["synced", "away"].map(|name| first.folder.join(name));
    fs::rename(&synced, &away).unwrap();
    for is_new_one_there in [false, true] {
        if is_new_one_there {
            fs::create_dir(&synced).unwrap();
            first.write("b", "b");
        }
        let error = first.device.as_mut().unwrap().sync().unwrap_err();
        assert!(matches!(error, Error::Disk(_)), "{error:?}");
        assert!(error.to_string().contains("not at"), "{error}");
    }
    let new = first.folder.join("new");
    fs::rename(&synced, &new).unwrap();
    fs::rename(&away, &synced).unwrap();
    first.sync();
    assert_eq!(Observer::new(&process).journal().len(), 1);
}

/// Of the same account, for example because two users of a computer share a folder.
#[test]
#[ignore = "nobody notices it, and there are more and more folders in each other"]
fn a_synced_folder_in_another_one_does_not_grow_without_end() {
    let (process, folder) = start("nested");
    let mut outer = Computer::new(&process, &folder, "outer");
    fs::create_dir(outer.path("inner")).unwrap();
    outer.write("a", "a");
    outer.sync();
    let (number, token) = client::login(&process.url(), "ada", PASSWORD, "inner").unwrap();
    let server = Remote::new(&outer.url, &token);
    let state = folder.join("inner state");
    let Ok(mut inner) = Device::open(&state, &outer.path("inner"), server, number) else {
        return;
    };
    let mut counts = Vec::new();
    for _ in 0..6 {
        let _ = inner.sync();
        let _ = outer.device.as_mut().unwrap().sync();
        counts.push(outer.files().len());
    }
    assert_eq!(counts[2], counts[5], "{counts:?}");
}

#[test]
#[ignore = "it does not name the file"]
fn a_device_says_which_file_the_server_has_lost() {
    let (process, folder) = start("lost-chunk");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("a file", "bytes");
    first.sync();
    let hash = blake3::hash(b"bytes").to_hex();
    let mut find = Command::new("find");
    let list = find.arg(folder.join("server")).output().unwrap();
    let list = String::from_utf8(list.stdout).unwrap();
    let is_chunk = |path: &&str| path.replace('/', "").ends_with(&hash[2..]);
    fs::remove_file(list.lines().find(is_chunk).unwrap()).unwrap();
    let mut second = Computer::new(&process, &folder, "second");
    let error = second.device.as_mut().unwrap().sync().unwrap_err();
    assert!(error.to_string().contains("a file"), "{error}");
}

/// Its token is a file of its own, so one can be there without the other.
#[test]
#[ignore = "it takes all of its files for new ones, and everybody has them twice"]
fn a_device_that_only_received_notices_that_its_state_is_gone() {
    let (process, folder) = start("state-gone");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("a", "a");
    first.sync();
    let mut second = Computer::new(&process, &folder, "second");
    second.sync();
    let files = second.files();
    second.device = None;
    fs::remove_file(second.folder.join("state")).unwrap();
    if let Ok(mut device) = second.open() {
        let _ = device.sync();
    }
    assert_eq!(second.files(), files);
}

const HOUR: Duration = Duration::from_secs(3600);

/// What the device does in its folder causes events too. If it answered each of them with one more
/// change, it would never rest.
#[test]
fn a_running_device_rests_until_something_happens() {
    let (process, folder) = start("rest");
    let mut second = Computer::new(&process, &folder, "second");
    fs::create_dir(second.path("d")).unwrap();
    for number in 0..20 {
        second.write(&format!("d/{number}"), &number.to_string());
    }
    second.sync();
    let observer = Observer::new(&process);
    let mut first = Computer::new(&process, &folder, "first");
    first.write("own", "own");
    let pace = Pace {
        scan: HOUR,
        verification: HOUR,
    };
    first.while_running(pace, |first, syncs| {
        syncs.recv_timeout(LONG).unwrap();
        assert_eq!(first.files().len(), 22);
        let mut needless = 0;
        while syncs.recv_timeout(Duration::from_secs(3)).is_ok() {
            needless += 1;
            assert!(needless < 4, "it never rests");
        }
        first.write("d/new", "new");
        observer.wait_for("new");
    });
}

/// Before it sends something new, it asks the system whether there are other rules, and then the system
/// does not say again what else happened.
#[test]
fn a_running_device_notices_what_happens_during_a_sync() {
    let (process, folder) = start("during-sync");
    let observer = Observer::new(&process);
    let mut first = Computer::new(&process, &folder, "first");
    for number in 0..20 {
        first.write(&number.to_string(), &number.to_string());
    }
    let pace = Pace {
        scan: HOUR,
        verification: HOUR,
    };
    let late = first.path("late");
    let mut steps = 0;
    let write_late = move || {
        steps += 1;
        if steps == 10 {
            fs::write(&late, "late").unwrap();
        }
    };
    first.while_stepping(pace, write_late, |_, _| observer.wait_for("late"));
}

/// It only changes the index, and nobody watches the folder `.git`.
#[test]
fn a_running_device_notices_what_git_tracks_from_now_on() {
    let (process, folder) = start("git-add");
    let observer = Observer::new(&process);
    let mut first = Computer::new(&process, &folder, "first");
    let path = first.path("");
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.arg("-C").arg(&path).args(args);
        assert!(command.spawn().unwrap().wait().unwrap().success());
    };
    git(&["init", "--quiet"]);
    first.write(".gitignore", "build");
    first.write("build", "forced");
    let pace = Pace {
        scan: Duration::from_millis(100),
        verification: HOUR,
    };
    first.while_running(pace, |_, syncs| {
        for _ in 0..3 {
            syncs.recv_timeout(LONG).unwrap();
        }
        assert!(observer.has("build"));
        assert!(!observer.has("forced"));
        git(&["add", "-f", "build"]);
        observer.wait_for("forced");
    });
}

/// macOS says nothing about that before the program closes the file.
#[test]
fn a_running_device_notices_what_is_written_to_an_open_file() {
    let (process, folder) = start("open-file");
    let observer = Observer::new(&process);
    let mut first = Computer::new(&process, &folder, "first");
    first.write("log", "old");
    let log = File::options().append(true).open(first.path("log"));
    let mut log = log.unwrap();
    let pace = Pace {
        scan: Duration::from_millis(100),
        verification: HOUR,
    };
    first.while_running(pace, |_, _| {
        observer.wait_for("old");
        log.write_all(b" and new").unwrap();
        observer.wait_for("old and new");
    });
}

/// Looking for what causes no event takes long if there is much to look at, here in the index of a
/// large repository. Then the device does that less often, but what others changed arrives as soon as
/// before, also if the server was away.
#[test]
fn a_running_device_with_much_to_look_at_rests_too() {
    let (process, folder) = start("much-to-look-at");
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(&process, &folder, name));
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.arg("-C").arg(first.path("")).args(args);
        command.stdin(Stdio::piped()).spawn().unwrap()
    };
    assert!(git(&["init", "--quiet"]).wait().unwrap().success());
    let mut index = git(&["update-index", "--index-info"]);
    let mut entries = String::new();
    for number in 1..=400_000 {
        entries += &format!("100644 {number:040x}\tsource/{number}\n");
    }
    let mut stdin = index.stdin.take().unwrap();
    stdin.write_all(entries.as_bytes()).unwrap();
    drop(stdin);
    assert!(index.wait().unwrap().success());

    let pace = Pace {
        scan: Duration::from_millis(100),
        verification: HOUR,
    };
    // It looks again after about 40 seconds.
    let wait_for_rest = |syncs: &Receiver<()>| {
        let mut needless = 0;
        while syncs.recv_timeout(Duration::from_secs(5)).is_ok() {
            needless += 1;
            assert!(needless < 6, "it never rests");
        }
    };
    let wait_until = |problem: &str, is_so: &mut dyn FnMut() -> bool| {
        let start = Instant::now();
        while !is_so() {
            assert!(start.elapsed() < Duration::from_secs(15), "{problem}");
            thread::sleep(Duration::from_millis(50));
        }
    };
    let address = process.address.clone();
    let mut process = Some(process);
    first.while_running(pace, |first, syncs| {
        wait_for_rest(syncs);
        second.write("from afar", "a");
        second.sync();
        let path = first.path("from afar");
        wait_until("nothing arrives", &mut || path.exists());

        wait_for_rest(syncs);
        drop(process.take());
        first.write("from here", "b");
        wait_for_rest(syncs);
        process = Some(Process::start_at(&folder.join("server"), &address));
        let path = second.path("from here");
        wait_until("nothing is sent", &mut || {
            second.sync_after_restart().unwrap();
            path.exists()
        });
    });
}

/// Writes to a file through memory, as some databases do. The system says nothing about that before
/// the file is closed.
const WRITER: &str = "
import mmap, sys
file = open(sys.argv[1], 'r+b')
memory = mmap.mmap(file.fileno(), 0)
memory[:] = b'new'
sys.stdin.read()
";

#[test]
fn a_running_device_verifies_everything_from_time_to_time() {
    let (process, folder) = start("verification");
    let observer = Observer::new(&process);
    let mut first = Computer::new(&process, &folder, "first");
    first.write("a", "old");
    let pace = Pace {
        scan: Duration::from_millis(100),
        verification: Duration::from_secs(5),
    };
    first.while_running(pace, |first, syncs| {
        // Until the folder is not read any more, because nothing has happened in it for a while.
        for _ in 0..4 {
            syncs.recv_timeout(LONG).unwrap();
        }
        let mut command = Command::new("python3");
        command.args(["-c", WRITER]).arg(first.path("a"));
        let mut writer = command.stdin(Stdio::piped()).spawn().unwrap();
        observer.wait_for("new");
        drop(writer.stdin.take());
        assert!(writer.wait().unwrap().success());
    });
}

/// What the user does while nothing runs is no less than what they do later.
#[test]
fn a_device_that_starts_again_recognises_its_files() {
    let (process, folder) = start("restart");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    first.write("own", "1");
    first.write("in its place", "3");
    second.write("from the other one", "2");
    first.sync();
    second.sync();
    second.write("own", "edited by the other one");
    second.sync();
    first.sync();
    let observer = Observer::new(&process);
    assert_eq!(observer.journal().len(), 4);

    first.device = None;
    first.write("in its place", "4");
    fs::rename(first.path("own"), first.path("moved")).unwrap();
    fs::rename(first.path("from the other one"), first.path("moved too")).unwrap();
    first.write("moved", "edited again");
    first.write("moved too", "edited");
    first.start();
    first.sync();
    let later = &observer.journal()[4..];
    let is_move = |op: &&Op| matches!(op, Op::Move { .. });
    let is_edit = |op: &&Op| matches!(op, Op::Edit { .. });
    assert_eq!(later.iter().filter(is_move).count(), 2, "{later:?}");
    assert_eq!(later.iter().filter(is_edit).count(), 3, "{later:?}");
    assert_eq!(later.len(), 5, "{later:?}");
}

/// Tells when somebody opens the file.
#[cfg(target_os = "linux")]
struct Opened(OwnedFd);

#[cfg(target_os = "linux")]
impl Opened {
    fn new(path: &Path) -> Self {
        let events = inotify::init(CreateFlags::NONBLOCK).unwrap();
        inotify::add_watch(&events, path, WatchFlags::OPEN).unwrap();
        Self(events)
    }

    fn has_come(&self) -> bool {
        let mut buffer = [MaybeUninit::uninit(); 4096];
        inotify::Reader::new(&self.0, &mut buffer).next().is_ok()
    }
}

/// The same on macOS, but only for a pipe: whoever writes to it can open it as soon as somebody reads it.
#[cfg(target_os = "macos")]
struct Opened(PathBuf, Receiver<()>);

#[cfg(target_os = "macos")]
impl Opened {
    fn new(path: &Path) -> Self {
        let (sender, opened) = mpsc::channel();
        let pipe = path.to_owned();
        thread::spawn(move || {
            File::options().write(true).open(pipe).unwrap();
            sender.send(()).unwrap();
        });
        // Nobody can see when it waits.
        thread::sleep(Duration::from_millis(500));
        Self(path.into(), opened)
    }

    fn has_come(&self) -> bool {
        let has_come = self.1.try_recv().is_ok();
        if !has_come {
            // This would have shown it.
            let flags = OFlags::RDONLY | OFlags::NONBLOCK;
            drop(open(&self.0, flags, Mode::empty()).unwrap());
            self.1.recv_timeout(LONG).unwrap();
        }
        has_come
    }
}

/// Nothing is synced until the user does something about a file that nobody can read, and the device tries
/// it again every few seconds until then.
#[cfg(target_os = "linux")]
#[test]
fn a_first_scan_that_fails_again_does_not_read_everything_again() {
    let (process, folder) = start("unreadable-at-start");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("closed", "1");
    first.write("open", "2");
    first.sync();
    let closed = first.path("closed");
    let set_mode = |mode| fs::set_permissions(&closed, Permissions::from_mode(mode)).unwrap();
    let open = first.path("open");
    set_mode(0o000);
    first.start();
    let device = first.device.as_mut().unwrap();
    device.sync().unwrap_err();
    let opened = Opened::new(&open);
    device.sync().unwrap_err();
    assert!(!opened.has_come());
    set_mode(0o600);
    first.sync();
}

/// The same on macOS, where nobody says who opens a file. But to read these takes longer than all else.
#[cfg(target_os = "macos")]
#[test]
fn a_first_scan_that_fails_again_does_not_read_everything_again() {
    let (process, folder) = start("unreadable-at-start");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("closed", "1");
    first.write("open", &"2".repeat(1 << 20));
    for number in 0..200 {
        let folder = first.path(&number.to_string());
        fs::create_dir(&folder).unwrap();
        // This needs no space.
        fs::copy(first.path("open"), folder.join("open")).unwrap();
    }
    first.sync();
    fs::set_permissions(first.path("closed"), Permissions::from_mode(0)).unwrap();
    first.start();
    let device = first.device.as_mut().unwrap();
    // Several threads read them, and this one is among those.
    let now = || Duration::try_from(clock_gettime(ClockId::ThreadCPUTime)).unwrap();
    let times = [(); 2].map(|()| {
        let start = now();
        device.sync().unwrap_err();
        now() - start
    });
    assert!(times[1] * 4 < times[0], "{times:?}");
}

/// Whoever writes to a pipe waits until somebody opens it, and what they write is lost if that is the
/// device.
#[test]
fn a_pipe_in_the_place_of_a_file_is_not_opened_after_a_restart() {
    let (process, folder) = start("pipe-at-start");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("pipe", "1");
    first.sync();
    first.device = None;
    let pipe = first.path("pipe");
    fs::remove_file(&pipe).unwrap();
    run("mkfifo", &[pipe.to_str().unwrap()]);
    let opened = Opened::new(&pipe);
    first.start();
    first.sync();
    assert!(!opened.has_come());
}

/// The device takes at most 64 MiB of it at once.
#[test]
fn a_journal_can_be_larger_than_what_a_device_takes_at_once() {
    let (process, folder) = start("large-journal");
    // No disk takes these names, so they are gone again before the end.
    let create = |id: u8, name: String| Op::Create {
        id: FileId(id.into()),
        parent: FileId::ROOT,
        name,
        kind: Kind::Folder,
    };
    let letter = |id: u8| char::from(b'0' + id).to_string();
    let mut ops: Vec<_> = (1..=70)
        .map(|id| create(id, letter(id).repeat(1 << 20)))
        .collect();
    ops.extend((1..=70).map(|id| Op::Delete { id: FileId(id) }));
    ops.push(create(71, "after them".into()));
    let observer = Observer::new(&process);
    let mut cursor = Cursor::START;
    for ops in ops.chunks(4) {
        let batch: Batch = ops.iter().map(|op| (op.clone(), Vec::new())).collect();
        let entries = observer.sync(cursor, &batch).unwrap();
        assert_eq!(entries.len(), batch.len());
        cursor = cursor_after(cursor, &entries);
    }
    let mut first = Computer::new(&process, &folder, "first");
    first.write("mine", "1");
    first.sync();
    let mut second = Computer::new(&process, &folder, "second");
    second.sync();
    for computer in [&first, &second] {
        let files = computer.files();
        assert!(files.keys().eq(["after them", "mine"]), "{files:?}");
    }
    // The disk for the files of the tests is small in the gate.
    drop((first, second, process));
    fs::remove_dir_all(folder).unwrap();
}

/// No other platform can have all of these beside each other. On Linux they are names like any other.
#[test]
#[cfg_attr(target_os = "macos", ignore = "as the name says")]
fn names_that_only_linux_can_have_are_synced() {
    let (process, folder) = start("names");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    let long = "x".repeat(255);
    let names = [
        "a",
        "A",
        "caf\u{e9}",
        "cafe\u{301}",
        "back\\slash",
        "..\\up",
        "a:stream",
        "CON",
        "nul.txt",
        "dot.",
        "space ",
        "new\nline",
        "Icon\r",
        "what?",
        "*",
        "\"",
        "~$open.docx",
        &long,
    ];
    for name in names {
        first.write(name, name);
        fs::create_dir(first.path(&format!("{}+", &name[..name.len().min(200)]))).unwrap();
    }
    first.sync();
    second.sync();
    assert_eq!(second.files().len(), 2 * names.len());
    assert_eq!(second.files(), first.files());
    // Only the case or the Unicode form changes, or two files swap names that differ in no more.
    fs::rename(second.path("CON"), second.path("con")).unwrap();
    for [one, other] in [["a", "A"], ["caf\u{e9}", "cafe\u{301}"]] {
        fs::rename(second.path(one), second.path("swap")).unwrap();
        fs::rename(second.path(other), second.path(one)).unwrap();
        fs::rename(second.path("swap"), second.path(other)).unwrap();
    }
    second.sync();
    first.sync();
    assert_eq!(first.files(), second.files());
    assert_eq!(first.files()["a"].as_deref(), Some("A"));
}

/// The disk of a Mac takes both of each pair for the same. Which one it has must not matter to anybody else.
#[cfg(target_os = "macos")]
#[test]
fn names_that_are_one_here_are_left_out_and_not_deleted() {
    let (process, folder) = start("similar-names");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("mine", "mine");
    first.sync();
    let observer = Observer::new(&process);
    let mut pairs = vec![["\u{e4}", "a\u{308}"]];
    if first.path("MINE").exists() {
        pairs.push(["b", "B"]);
    }
    let mut seconds = Vec::new();
    for (id, [name, similar]) in (1..).step_by(6).zip(pairs.iter().copied()) {
        for (id, name) in [(id, name), (id + 3, similar)] {
            observer.create(id, 0, name, Some(name));
            observer.create(id + 1, 0, &format!("in {name}"), None);
            observer.create(id + 2, id + 1, name, Some(name));
        }
        seconds.extend([(id + 3, "file"), (id + 4, "folder")]);
    }
    let sent = observer.journal().len();
    assert_eq!(sent, 1 + 6 * pairs.len());
    let check = |computer: &Computer, len: usize| {
        let files = computer.files();
        assert_eq!(files.len(), len, "{files:?}");
        for (path, bytes) in files {
            // Each has its own bytes, and its own spelling.
            assert!(bytes.is_none_or(|bytes| path.ends_with(&bytes)), "{path}");
        }
    };
    for _ in 0..3 {
        first.start();
        sync_all_but("both names", &mut first);
        check(&first, 1 + 3 * pairs.len());
        assert_eq!(observer.journal().len(), sent, "{:?}", observer.journal());
    }
    // As soon as there is a place for them, they arrive.
    let moves = seconds.into_iter().map(|(id, name)| Op::Move {
        id: FileId(id),
        parent: FileId::ROOT,
        name: format!("{name} {id}"),
    });
    observer.send(moves.collect());
    first.sync();
    assert_eq!(first.files().len(), 1 + 6 * pairs.len());
}

/// A flush of the events fails here because it cannot create its file. Then nobody knows whether there are new
/// rules, but that must not hold up everything for ever.
#[cfg(target_os = "macos")]
#[test]
fn a_device_syncs_although_it_hears_no_events() {
    let (process, folder) = start("deaf");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("old", "old");
    first.sync();
    let unfinished = first.path(".cloud-unfinished");
    set_mode(&unfinished, 0o500);
    first.write("new", "new");
    first.sync();
    fs::rename(first.path("old"), first.path("moved")).unwrap();
    first.sync();
    fs::remove_file(first.path("moved")).unwrap();
    first.sync();
    set_mode(&unfinished, 0o700);
    let journal = Observer::new(&process).journal();
    let [_, new, moved, deleted] = &journal[..] else {
        panic!("{journal:?}");
    };
    assert!(matches!(new, Op::Create { .. }), "{new:?}");
    assert!(matches!(moved, Op::Move { .. }), "{moved:?}");
    assert!(matches!(deleted, Op::Delete { .. }), "{deleted:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn a_name_can_get_another_spelling() {
    let (process, folder) = start("spelling");
    let mut computers = ["first", "second"].map(|name| Computer::new(&process, &folder, name));
    fs::create_dir(computers[0].path("d")).unwrap();
    for path in ["a", "d/x", "\u{e4}"] {
        computers[0].write(path, "x");
    }
    computers.iter_mut().for_each(Computer::sync);
    let small = ["a", "d", "d/x", "\u{e4}"];
    let large = ["A", "D", "D/x", "\u{c4}"];
    for (from, to) in [(small, large), (large, small)] {
        for number in [0, 1, 3] {
            let [from, to] = [from, to].map(|names| computers[0].path(names[number]));
            fs::rename(from, to).unwrap();
        }
        computers.iter_mut().for_each(Computer::sync);
        for computer in &computers {
            assert!(computer.files().keys().eq(to), "{:?}", computer.files());
        }
        computers.reverse();
    }
    let journal = Observer::new(&process).journal();
    let is_move = |op: &Op| matches!(op, Op::Move { .. });
    assert_eq!(journal.iter().filter(|op| is_move(op)).count(), 6);
    assert_eq!(journal.len(), 4 + 6);
}

/// macOS counts the characters of a name and Linux its bytes. What cannot exist here must not hold up
/// anything else, and above all not look as if it had been deleted here.
#[test]
#[cfg_attr(target_os = "macos", ignore = "it is not too long there")]
fn a_name_that_is_too_long_here_is_left_out_and_not_deleted() {
    let (process, folder) = start("long-names");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("mine", "1");
    let long = "\u{4e2d}".repeat(255);
    let empty = Kind::File(Content(blake3::hash(b"").into()));
    let create = |id, parent, name: &str, kind| Op::Create {
        id: FileId(id),
        parent,
        name: name.to_owned(),
        kind,
    };
    let observer = Observer::new(&process);
    observer.send(vec![
        create(1, FileId::ROOT, &long, Kind::Folder),
        create(2, FileId(1), "in it", empty),
        create(3, FileId::ROOT, &format!("{}.txt", &long[..750]), empty),
        create(4, FileId::ROOT, "other", empty),
    ]);
    for _ in 0..3 {
        first.start();
        let error = first.device.as_mut().unwrap().sync().unwrap_err();
        assert!(matches!(error, Error::Disk(_)), "{error:?}");
        assert!(
            first.files().keys().eq(["mine", "other"]),
            "{:?}",
            first.files()
        );
        assert_eq!(observer.journal().len(), 5, "{:?}", observer.journal());
    }
    // It arrives as soon as it can.
    let rename = |id, name: &str| Op::Move {
        id: FileId(id),
        parent: FileId::ROOT,
        name: name.to_owned(),
    };
    observer.send(vec![rename(1, "folder"), rename(3, "short")]);
    first.sync();
    let names = ["folder", "folder/in it", "mine", "other", "short"];
    assert!(first.files().keys().eq(names), "{:?}", first.files());
    assert_eq!(observer.journal().len(), 7);
}

/// After a restart, only the last sync says which name of a hard link had which id. An ignored one must
/// not get that of the synced one. It would be sent as if that had been renamed.
#[test]
fn after_a_restart_no_ignored_name_of_a_hard_link_is_sent() {
    let (process, folder) = start("hard-links");
    let mut first = Computer::new(&process, &folder, "first");
    first.write(".gitignore", "*.secret\n");
    first.write("config", "1");
    for number in 0..20 {
        let name = first.path(&format!("{number}.secret"));
        fs::hard_link(first.path("config"), name).unwrap();
    }
    // Some file systems list what is new at the end.
    fs::rename(first.path("config"), first.path("moving")).unwrap();
    fs::rename(first.path("moving"), first.path("config")).unwrap();
    first.sync();
    let observer = Observer::new(&process);
    let journal = observer.journal();
    assert_eq!(journal.len(), 2);
    for _ in 0..3 {
        first.start();
        first.sync();
        assert_eq!(observer.journal(), journal);
    }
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

/// The same, but since the backup the device only asked for changes. The server ignores what has a lower
/// number than the last request, and the device must not try all of these until it is heard.
#[test]
fn a_device_that_forgot_its_last_number_is_heard_at_once() {
    let (process, folder) = start("forgotten-number");
    let mut first = Computer::new(&process, &folder, "first");
    first.sync();
    first.device = None;
    let [state, backup] = ["state", "backup"].map(|name| first.folder.join(name));
    fs::copy(&state, &backup).unwrap();
    first.start();
    let start = Instant::now();
    for _ in 0..500 {
        first.sync();
    }
    let many = start.elapsed();
    // A number is the time in milliseconds, but always a new one. So if the last requests took less than a
    // millisecond each, their numbers are ahead of the clock by now, and nobody restores a backup that soon.
    let mut paths = fs::read_dir(folder.join("server")).unwrap();
    let account = paths.find_map(|it| Some(it.unwrap().path()).filter(|it| it.is_dir()));
    let journal = Connection::open(account.unwrap().join("journal.sqlite")).unwrap();
    let latest = "SELECT max(latest) FROM devices";
    let latest: i64 = journal.query_row(latest, (), |row| row.get(0)).unwrap();
    drop(journal);
    let latest = SystemTime::UNIX_EPOCH + Duration::from_millis(latest.try_into().unwrap());
    let ahead = latest.duration_since(SystemTime::now()).unwrap_or_default();
    assert!(ahead < Duration::from_millis(500), "{ahead:?}");
    thread::sleep(ahead + Duration::from_millis(1));

    first.device = None;
    fs::copy(&backup, &state).unwrap();
    first.start();
    first.write("new", "new");
    let start = Instant::now();
    first.sync();
    let one = start.elapsed();
    assert_eq!(Observer::new(&process).journal().len(), 1);
    assert!(one < many / 10, "{one:?} of {many:?}");
}

/// The clock of its computer was years ahead once, and then the computer went back to a snapshot. The
/// server ignores what has a lower number than the last request. Nobody else can say so, because the
/// answer looks as if nothing had happened.
#[test]
fn a_device_whose_requests_are_ignored_says_so() {
    let (process, folder) = start("low-number");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    first.sync();
    let same_login = Remote::new(&process.url(), &first.token);
    let answer = same_login.sync(i64::MAX - 1, Cursor::START, &Vec::new());
    assert_eq!(answer.unwrap(), []);
    for name in ["1", "2", "3"] {
        first.write(&format!("mine {name}"), name);
        second.write(&format!("theirs {name}"), name);
    }
    second.sync();

    let mut device = first.device.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let syncing = thread::spawn(move || sender.send(device.sync()));
    let result = receiver.recv_timeout(Duration::from_secs(30));
    let result = result.expect("the sync comes to an end");
    assert!(matches!(result, Err(Error::Disk(_))), "{result:?}");
    syncing.join().unwrap().unwrap();
    // It still gets what others did.
    assert_eq!(first.files().len(), 6);
    assert_eq!(Observer::new(&process).journal().len(), 3);

    // As a new device, but with what it knew before.
    let login = client::login(&process.url(), "ada", PASSWORD, "again");
    (first.number, first.token) = login.unwrap();
    first.start();
    first.sync();
    second.sync();
    assert_eq!(second.files().len(), 6);
    assert_eq!(second.files(), first.files());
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

/// The same, but there is also a file that a rule leaves out since the last scan. It had the same bytes
/// then, but nobody reads it any more, so nobody knows that its user has changed it too.
#[test]
fn what_is_ignored_does_not_count_as_a_copy() {
    let (process, folder) = start("ignored-copy");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    first.write("a", "old");
    first.sync();
    second.sync();
    first.write("a", &"large".repeat(2 << 20));
    first.sync();
    second.write("a", "mine");
    fs::create_dir(second.path("d")).unwrap();
    second.write("d/ignored", "mine");
    second.start();
    // It finds both, but cannot send them.
    let address = process.address.clone();
    drop(process);
    assert!(second.device.as_mut().unwrap().sync().is_err());
    let process = Process::start_at(&folder.join("server"), &address);
    second.write(".gitignore", "ignored");
    let [copy, ignored, partial] =
        ["a (conflict)", "d/ignored", ".cloud-unfinished/partial"].map(|it| second.path(it));
    thread::scope(|scope| {
        scope.spawn(|| {
            let is_arriving = || fs::metadata(&partial).is_ok_and(|file| file.len() > 1 << 20);
            while !is_arriving() {
                thread::yield_now();
            }
            fs::write(ignored, "other").unwrap();
            fs::remove_file(copy).unwrap();
        });
        second.sync_after_restart().unwrap();
    });
    let files = second.files();
    let has_mine = files.values().flatten().any(|bytes| bytes == "mine");
    let was_sent = Observer::new(&process).has("mine");
    assert!(has_mine || was_sent, "{:?}", files.keys());
}

/// The user sees what the first sync of a large folder sends and writes a rule against it. What was
/// sent until then stays synced, but the rest must not follow, because nobody can take it back.
#[test]
fn a_rule_that_is_written_during_a_sync_counts_for_what_was_not_sent_yet() {
    const FILES: usize = 200;
    let (process, folder) = start("rule-meanwhile");
    let mut first = Computer::new(&process, &folder, "first");
    for number in 0..FILES {
        first.write(&number.to_string(), "x");
    }
    let rules = first.path(".laguneignore");
    let observer = Observer::new(&process);
    let sent = thread::scope(|scope| {
        let user = scope.spawn(move || {
            while observer.journal().is_empty() {
                thread::yield_now();
            }
            fs::write(rules, "*").unwrap();
            observer
        });
        first.sync();
        user.join().unwrap().journal().len()
    });
    assert!(sent < FILES, "it sent everything");
}

/// The same while a single large file is on its way. The others see it only when all of it is there.
#[test]
fn a_rule_that_is_written_while_a_file_is_sent_counts_for_it() {
    let (process, folder) = start("rule-meanwhile-large");
    let mut first = Computer::new(&process, &folder, "first");
    let mut rng = Rand64::new(1);
    let numbers = iter::repeat_with(|| rng.rand_u64().to_le_bytes());
    let bytes: Vec<u8> = numbers.take(4 << 20).flatten().collect();
    fs::write(first.path("large"), bytes).unwrap();
    let rules = first.path(".laguneignore");
    let entries = |path: &Path| fs::read_dir(path).unwrap().map(|it| it.unwrap().path());
    let account = entries(&folder.join("server")).find(|path| path.is_dir());
    let account = account.unwrap();
    // One of the folders for chunks has something in it.
    let has_begun = || {
        let mut folders = entries(&account).filter(|path| path.file_name().unwrap().len() == 2);
        folders.any(|folder| entries(&folder).next().is_some())
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            while !has_begun() {
                thread::yield_now();
            }
            fs::write(&rules, "*").unwrap();
        });
        first.sync();
    });
    let journal = Observer::new(&process).journal();
    assert!(journal.is_empty(), "{journal:?}");
}

/// The copy has the same bytes, so nobody may read it who may not read the file.
#[test]
fn a_copy_after_a_conflict_is_as_private_as_the_file() {
    let (process, folder) = start("private-copy");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    first.write("a", "old");
    first.sync();
    second.sync();
    // Nothing else gives a file this mode.
    set_mode(&second.path("a"), 0o601);
    for (computer, bytes) in [(&mut first, "first"), (&mut second, "second")] {
        computer.write("a", bytes);
        computer.sync();
    }
    for name in ["a", "a (conflict)"] {
        let mode = fs::metadata(second.path(name))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o601, "{name}");
    }
}

/// Such as the log of a database in a folder with many files. Nothing about them is sent, but a new file
/// is.
#[test]
#[ignore = "after lost events the rules may be other ones, so it scans again and again: a decision"]
fn a_program_that_writes_to_ignored_files_does_not_hold_up_a_new_one() {
    let (process, folder) = start("busy-and-ignored");
    let mut first = Computer::new(&process, &folder, "first");
    first.write(".gitignore", "*.log");
    for number in 0..20_000 {
        first.write(&format!("{number}.log"), "");
    }
    first.sync();
    first.write("new", "new");
    let logs = ["a.log", "b.log"].map(|name| File::create(first.path(name)).unwrap());
    let is_over = AtomicBool::new(false);
    let start = Instant::now();
    let is_writing = || !is_over.load(Ordering::Relaxed) && start.elapsed().as_secs() < 30;
    let time = thread::scope(|scope| {
        scope.spawn(|| {
            while is_writing() {
                // Two of them, because the system reports the same event only once in a row.
                for mut log in &logs {
                    log.write_all(b"x").unwrap();
                }
            }
        });
        let result = first.device.as_mut().unwrap().sync();
        let time = start.elapsed();
        is_over.store(true, Ordering::Relaxed);
        result.unwrap();
        time
    });
    assert!(time.as_secs() < 30, "only after the program: {time:?}");
}

/// Another device saves the file by putting a new one in its place. Whoever could not read it here before
/// cannot do so afterwards.
#[test]
#[ignore = "the new version has another id, so it is a new file there: whether it keeps the old one is a decision"]
fn a_file_that_others_save_as_a_new_one_stays_private() {
    let (process, folder) = start("saved-private");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    first.write("a", "old");
    first.sync();
    second.sync();
    // Nothing else gives a file this mode.
    set_mode(&second.path("a"), 0o601);
    first.write("new", "new");
    fs::rename(first.path("new"), first.path("a")).unwrap();
    first.sync();
    second.sync();
    let file = fs::metadata(second.path("a")).unwrap();
    assert_eq!(file.permissions().mode() & 0o777, 0o601);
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

/// A new device already has a file that the rules on the server forbid to send. They arrive with all
/// the other files, in any order.
#[test]
fn a_new_device_sends_nothing_before_it_has_the_rules() {
    let (process, folder) = start("rules");
    let mut first = Computer::new(&process, &folder, "first");
    first.write(".laguneignore", "secret\n");
    for number in 0..20 {
        first.write(&number.to_string(), "text");
    }
    first.sync();
    let mut second = Computer::new(&process, &folder, "second");
    second.write("secret", "password");
    second.write("public", "hello");
    second.sync();
    assert_eq!(second.files().len(), 23);
    let journal = Observer::new(&process).journal();
    let is_sent = |file: &str| {
        let mut ops = journal.iter();
        ops.any(|op| matches!(op, Op::Create { name, .. } if name == file))
    };
    assert_eq!([is_sent("public"), is_sent("secret")], [true, false]);
}

/// One user renames folders and changes the rules for what is in them. The other device gets that one
/// after the other, in any order, and in between no rule matches what must stay there.
#[test]
fn what_is_ignored_stays_so_while_its_folder_and_its_rule_move() {
    let (process, folder) = start("rules-move");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    let rules = |names: &[String]| {
        let lines = names.iter().map(|name| format!("/{name}/.env\n"));
        lines.collect::<String>()
    };
    let eight = [0, 1, 2, 3, 4, 5, 6, 7];
    let [old, new] = ["web", "www"].map(|name| eight.map(|number| format!("{name}{number}")));
    first.write(".gitignore", &rules(&old));
    old.iter()
        .for_each(|name| fs::create_dir(first.path(name)).unwrap());
    first.sync();
    second.sync();
    for (old, new) in old.iter().zip(&new) {
        second.write(&format!("{old}/.env"), "password");
        fs::rename(first.path(old), first.path(new)).unwrap();
    }
    first.write(".gitignore", &rules(&new));
    first.sync();
    second.sync();
    let files = second.files();
    let are_there = new
        .iter()
        .all(|name| files.contains_key(&format!("{name}/.env")));
    assert!(are_there, "{:?}", files.keys());
    let journal = Observer::new(&process).journal();
    let is_secret = |op: &&Op| matches!(op, Op::Create { name, .. } if name == ".env");
    assert_eq!(journal.iter().filter(is_secret).count(), 0);
}

/// As long as the rules cannot get to the disk, what they may forbid is not sent. The user learns why,
/// and it is sent as soon as they are there.
#[test]
fn what_waits_for_rules_says_why() {
    let (process, folder) = start("waiting");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    fs::create_dir(first.path("closed")).unwrap();
    first.sync();
    second.sync();
    first.write("closed/.laguneignore", "secret\n");
    first.sync();
    for file in ["closed/public", "closed/secret", "open"] {
        second.write(file, "text");
    }
    let closed = second.path("closed");
    let set_mode = |mode| fs::set_permissions(&closed, Permissions::from_mode(mode)).unwrap();
    set_mode(0o555);
    let result = second.device.as_mut().unwrap().sync();
    set_mode(0o755);
    let error = format!("{:?}", result.unwrap_err());
    assert!(error.contains(".laguneignore"), "{error}");
    let files = |computer: &Computer| computer.files().into_keys().collect::<Vec<_>>();
    first.sync();
    assert_eq!(files(&first), ["closed", "closed/.laguneignore", "open"]);
    second.sync();
    first.sync();
    let expected = ["closed", "closed/.laguneignore", "closed/public", "open"];
    assert_eq!(files(&first), expected);
}

/// The first user renames a folder in which the second one has just made another one. That one waits for
/// the renaming, and the file in it cannot be sent before. One sync has to send both.
#[test]
fn what_relies_on_something_that_waits_is_sent_right_after_it() {
    let (process, folder) = start("relies");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    // Up- and downloads take turns, so whether the second one sends or gets something first depends on
    // how much it did before.
    for round in 0..4 {
        let [old, new] = ["old", "new"].map(|name| format!("{name}{round}"));
        fs::create_dir(first.path(&old)).unwrap();
        first.sync();
        for file in 0..round {
            second.write(&format!("{round}-{file}"), "text");
        }
        second.sync();
        fs::rename(first.path(&old), first.path(&new)).unwrap();
        first.sync();
        fs::create_dir(second.path(&format!("{old}/folder"))).unwrap();
        second.write(&format!("{old}/folder/file"), "text");
        second.sync();
        first.sync();
        let files = first.files();
        let is_there = files.contains_key(&format!("{new}/folder/file"));
        assert!(is_there, "round {round}: {files:?}");
    }
}

/// Two users take the same names in a folder. The second one may not write to it any more, so nothing
/// in there can make room: neither a file, nor a folder with something in it, nor what is ignored.
#[test]
fn what_cannot_get_out_of_the_way_holds_up_only_its_own_place() {
    let (process, folder) = start("read-only");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    fs::create_dir(first.path("d")).unwrap();
    first.write("d/old", "old");
    first.write("old", "old");
    first.sync();
    second.sync();
    let allow = |computer: &Computer, mode| {
        fs::set_permissions(computer.path("d"), fs::Permissions::from_mode(mode)).unwrap();
    };
    for name in ["d/new", "d/.env", "first"] {
        first.write(name, "first");
    }
    fs::create_dir(first.path("d/folder")).unwrap();
    first.write("d/folder/x", "first");
    first.write("d/old", "edited by the first");
    first.sync();

    second.write(".gitignore", ".env\n");
    second.write("d/.env", "secret");
    fs::rename(second.path("old"), second.path("d/folder")).unwrap();
    fs::create_dir(second.path("d/new")).unwrap();
    second.write("d/new/x", "second");
    second.write("second", "second");
    allow(&second, 0o555);
    let before = second.files();
    // However often it tries, also after a restart.
    let results = [false, false, true].map(|is_new| {
        if is_new {
            second.start();
        }
        second.device.as_mut().unwrap().sync()
    });
    let after = second.files();
    allow(&second, 0o755);
    for result in results {
        let Err(Error::Disk(error)) = result else {
            panic!("{result:?}, but nothing says what is not synced");
        };
        assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{error}");
        let names = ["new", ".env", "folder"].map(|name| format!("{name:?}"));
        let message = error.to_string();
        assert!(names.iter().any(|name| message.contains(name)), "{error}");
    }
    let mut expected = before;
    expected.insert("first".into(), Some("first".into()));
    assert_eq!(after, expected);
    first.sync();
    let files = first.files();
    let bytes = |path: &str| files.get(path).cloned().flatten().unwrap_or_default();
    assert_eq!(bytes("second"), "second", "{files:?}");
    assert_eq!(bytes("old"), "old", "{files:?}");
    assert_eq!(files.len(), 10, "{files:?}");

    second.sync();
    first.sync();
    let mut files = second.files();
    let secret = files.remove("d/.env (conflict)");
    assert_eq!(secret, Some(Some("secret".into())), "{files:?}");
    assert_eq!(files, first.files());
    for (path, bytes) in [
        ("d/new", "first"),
        ("d/new (conflict)/x", "second"),
        ("d/folder/x", "first"),
        ("d/folder (conflict)", "old"),
        ("d/old", "edited by the first"),
    ] {
        assert_eq!(files.get(path), Some(&Some(bytes.into())), "{files:?}");
    }
}

/// Two users have rules in the same two folders. Those of the second one make room in the first folder,
/// but cannot in the other one. So there they still count, but no longer than they say.
#[test]
fn rules_that_cannot_make_room_count_also_if_others_could() {
    let (process, folder) = start("read-only-rules");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    fs::create_dir(first.path("d")).unwrap();
    first.sync();
    second.sync();
    for name in [".gitignore", "d/.gitignore"] {
        first.write(name, "x\n");
        second.write(name, ".env\n");
    }
    first.sync();
    second.write("d/.env", "secret");

    let closed = second.path("d");
    let allow = |mode| fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o555);
    let steps = [None, Some("other\n")].map(|edit| {
        if let Some(rules) = edit {
            second.write("d/.gitignore", rules);
        }
        let result = second.device.as_mut().unwrap().sync();
        first.sync();
        (result, first.path("d/.env").exists())
    });
    allow(0o755);
    let [(before, is_sent_before), (after, is_sent_after)] = steps;
    for result in [before, after] {
        assert!(matches!(result, Err(Error::Disk(_))), "{result:?}");
    }
    assert!(!is_sent_before, "a rule matches it");
    assert!(is_sent_after, "no rule matches it any more");
    second.sync();
    first.sync();
    assert_eq!(first.files(), second.files());
}

/// The same, but the first user has a folder in place of the rules that cannot make room, so nothing would
/// have replaced them. Later it is gone, and they never had to.
#[test]
fn rules_that_did_not_have_to_make_room_after_all_are_not_missed() {
    let (process, folder) = start("read-only-rules-folder");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    fs::create_dir(first.path("d")).unwrap();
    first.sync();
    second.sync();
    first.write(".gitignore", "x\n");
    fs::create_dir(first.path("d/.gitignore")).unwrap();
    first.sync();
    for name in [".gitignore", "d/.gitignore"] {
        second.write(name, ".env\n");
    }
    second.write("d/.env", "secret");
    let closed = second.path("d");
    let allow = |mode| fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o555);
    let result = second.device.as_mut().unwrap().sync();
    allow(0o755);
    assert!(matches!(result, Err(Error::Disk(_))), "{result:?}");

    first.sync();
    assert!(!first.path("d/.env").exists(), "a rule matches it");
    fs::remove_dir(first.path("d/.gitignore")).unwrap();
    first.sync();
    second.write("d/.gitignore", "other\n");
    second.sync();
    first.sync();
    assert!(first.path("d/.env").exists(), "no rule matches it any more");
}

/// The first user turns a folder inside out, and the second one has something in the way of the last step.
#[test]
#[ignore = "a detour begins although it cannot end, so the folder is called `.cloud-…` until then"]
fn nothing_keeps_the_name_of_a_detour_because_something_is_in_the_way() {
    let (process, folder) = start("read-only-detour");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    fs::create_dir_all(first.path("b/p")).unwrap();
    fs::create_dir(first.path("closed")).unwrap();
    first.write("b/p/a", "a");
    first.sync();
    second.sync();
    for (old, new) in [
        ("b/p", "closed/c"),
        ("closed/c/a", "moving"),
        ("b", "closed/c/a"),
        ("moving", "b"),
    ] {
        fs::rename(first.path(old), first.path(new)).unwrap();
    }
    first.sync();
    second.write("closed/c", "mine");
    let closed = second.path("closed");
    let allow = |mode| fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o555);
    let result = second.device.as_mut().unwrap().sync();
    allow(0o755);
    assert!(matches!(result, Err(Error::Disk(_))), "{result:?}");
    let files = second.files();
    assert!(
        !files.keys().any(|path| path.contains(".cloud-")),
        "{files:?}"
    );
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

/// SPEC.md: never file by file. Git runs commands that `config` names, also when a shell only asks for
/// the state of the folder.
#[test]
fn no_repository_gets_from_the_server_to_a_disk() {
    let (process, folder) = start("git");
    let mut second = Computer::new(&process, &folder, "second");
    let observer = Observer::new(&process);
    observer.create(1, 0, ".git", None);
    observer.create(2, 1, "config", Some("[core]\n\tfsmonitor = false\n"));
    let _ = second.device.as_mut().unwrap().sync();
    assert_eq!(second.files(), BTreeMap::new());
}

/// A file called `.git` says where the repository is. If that is nowhere, nobody knows what Git tracks.
#[test]
fn a_git_file_from_the_server_does_not_end_the_sync() {
    let (process, folder) = start("git-file");
    let mut second = Computer::new(&process, &folder, "second");
    let observer = Observer::new(&process);
    observer.create(1, 0, ".git", Some("gitdir: nowhere"));
    let _ = second.device.as_mut().unwrap().sync();
    second.write("a", "a");
    let _ = second.device.as_mut().unwrap().sync();
    let journal = observer.journal();
    let is_a = |op: &Op| matches!(op, Op::Create { name, .. } if name == "a");
    assert!(journal.iter().any(is_a), "{journal:?}");
}

/// No device can have it, so every one would report it for ever, and none could delete it.
#[test]
fn nothing_is_called_like_the_folder_for_what_is_unfinished() {
    let (process, folder) = start("unfinished");
    let mut second = Computer::new(&process, &folder, "second");
    Observer::new(&process).create(1, 0, ".cloud-unfinished", None);
    second.sync();
}

/// An older program only left out what is called exactly `.git`. What it has synced with another case
/// stays on the disks as it is there, but is not synced any more.
#[test]
fn what_was_synced_before_its_name_was_refused_stays_on_the_disks() {
    let (process, folder) = start("synced-before");
    let names = ["first", "second"];
    let mut computers = names.map(|name| Computer::new(&process, &folder, name));
    fs::create_dir(computers[0].path("xGit")).unwrap();
    computers[0].write("xGit/config", "own");
    computers[0].write("a", "a");
    computers.iter_mut().for_each(Computer::sync);
    drop(process);

    // As if that had been its name from the start.
    let server = folder.join("server");
    let mut paths = fs::read_dir(&server).unwrap().map(|it| it.unwrap().path());
    let account = paths.find(|path| path.is_dir()).unwrap();
    let journal = Connection::open(account.join("journal.sqlite")).unwrap();
    let rename = "UPDATE journal SET name = '.Git' WHERE name = 'xGit'";
    assert_eq!(journal.execute(rename, ()).unwrap(), 1);
    drop(journal);
    let process = Process::start(&server);
    let entries = Observer::new(&process).entries();
    for computer in &mut computers {
        computer.device = None;
        let state = Connection::open(computer.folder.join("state")).unwrap();
        let rename = "UPDATE state SET value = unhex(replace(hex(value), hex('xGit'), hex('.Git')))
                      WHERE instr(value, CAST('xGit' AS BLOB)) > 0";
        assert!(state.execute(rename, ()).unwrap() >= 2);
        // It has a hash of every entry too, see `Cursor`.
        let mut cursor = Cursor::START;
        for entry in &entries {
            cursor = cursor.after(entry);
            let key = cursor.seen.to_be_bytes();
            let replace = "UPDATE state SET value = ?1 WHERE part = 4 AND key = ?2";
            let replaced = state.execute(replace, (encode(&cursor.check), &key[..]));
            assert_eq!(replaced.unwrap(), 1);
        }
        drop(state);
        fs::rename(computer.path("xGit"), computer.path(".Git")).unwrap();
        computer.url = process.url();
    }
    computers[1].write(".Git/config", "changed");
    for computer in &mut computers {
        computer.start();
        computer.sync();
    }
    computers.iter_mut().for_each(Computer::sync);

    let configs = computers
        .each_ref()
        .map(|it| it.files()[".Git/config"].clone());
    assert_eq!(configs, ["own", "changed"].map(|it| Some(it.to_string())));
    let mut third = Computer::new(&process, &folder, "third");
    third.sync();
    assert_eq!(third.files().into_keys().collect::<Vec<_>>(), ["a"]);
}

/// All files are saved as new ones, and one of them never is what the scan has just seen. Until the new
/// one can be sent, the others keep the old one, and that holds up no other file.
#[test]
fn what_replaces_a_file_leaves_the_old_one_until_it_is_sent() {
    let (process, folder) = start("replaced");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    let quiet: Vec<_> = (0..20).map(|number| number.to_string()).collect();
    let names = || quiet.iter().map(String::as_str).chain(["busy"]);
    names().for_each(|name| first.write(name, "old"));
    first.sync();
    second.sync();

    fs::create_dir(first.folder.join("new")).unwrap();
    for name in names() {
        let new = first.folder.join("new").join(name);
        let bytes = match name {
            "busy" => "0".repeat(4 << 20),
            _ => "new".into(),
        };
        fs::write(&new, bytes).unwrap();
        fs::rename(new, first.path(name)).unwrap();
    }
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
    assert!(matches!(result, Err(Error::Disk(_))), "{result:?}");
    second.sync();
    let files = second.files();
    for name in names() {
        let expected = if name == "busy" { "old" } else { "new" };
        let bytes = files.get(name).and_then(Option::as_deref);
        assert_eq!(bytes, Some(expected), "{name}");
    }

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

/// Such as the data of a container, which belongs to another user. This device never sent it, so it is
/// only left out. That must stay so if others have a folder with this name.
#[test]
fn a_closed_folder_holds_up_nothing_if_others_have_one_with_its_name() {
    let (process, folder) = start("closed");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    for computer in [&first, &second] {
        fs::create_dir(computer.path("data")).unwrap();
    }
    set_mode(&first.path("data"), 0);
    first.sync();
    second.write("data/x", "x");
    second.write("other", "2");
    second.sync();
    first.write("mine", "1");
    // It may say that something is not possible.
    for _ in 0..3 {
        let _ = first.device.as_mut().unwrap().sync();
    }
    // Whatever it is called by now. Otherwise nobody can delete it before the next run.
    for entry in fs::read_dir(first.path("")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            set_mode(&path, 0o700);
        }
    }
    second.sync();
    assert!(first.path("other").exists(), "nothing arrives any more");
    assert!(second.path("mine").exists(), "nothing is sent any more");
}

/// None of these can become one with the folder of the others, because nobody can say what is in it. It
/// also stays where it is, because other programs may need it there. Only what the others have in its
/// place has to wait, until its user does something about it.
#[test]
fn what_nobody_can_look_into_holds_up_only_its_own_place() {
    type Change = fn(&Path);
    let close: Change = |data| set_mode(data, 0);
    let open: Change = |data| set_mode(data, 0o700);
    let ignore: Change = |data| {
        fs::write(data.with_file_name(".gitignore"), "data\n").unwrap();
        set_mode(data, 0);
    };
    let damage: Change = |data| {
        fs::create_dir(data.join(".git")).unwrap();
        fs::write(data.join(".git/index"), "damaged").unwrap();
    };
    let repair: Change = |data| fs::remove_dir_all(data.join(".git")).unwrap();
    let cases = [
        ("closed", close, open),
        ("ignored", ignore, open),
        ("damaged", damage, repair),
    ];
    for (case, before, after) in cases {
        println!("{case}");
        let (process, folder) = start(&format!("in-the-way-{case}"));
        let mut first = Computer::new(&process, &folder, "first");
        let mut second = Computer::new(&process, &folder, "second");
        fs::create_dir(second.path("data")).unwrap();
        second.write("data/x", "x");
        second.write("other", "2");
        second.sync();
        let data = first.path("data");
        fs::create_dir(&data).unwrap();
        before(&data);
        first.write("mine", "1");
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            sync_all_but("data", &mut first);
            sync_all_but("data", &mut first);
            first.start();
            sync_all_but("data", &mut first);
        }));
        // Otherwise nobody can delete it before the next run.
        after(&data);
        result.unwrap();
        second.sync();
        assert!(first.path("other").exists());
        assert!(second.path("mine").exists());
        first.sync();
        assert_eq!(first.files()["data/x"].as_deref(), Some("x"));
    }
}

/// Others move something synced to where this device has a closed folder. It is still here, so nothing
/// looks deleted, and only this move has to wait.
#[test]
fn a_move_to_a_closed_place_holds_up_only_itself() {
    let (process, folder) = start("moved-to-a-closed-place");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    first.write("a", "1");
    first.sync();
    second.sync();
    let data = first.path("data");
    fs::create_dir(&data).unwrap();
    set_mode(&data, 0);
    fs::rename(second.path("a"), second.path("data")).unwrap();
    second.sync();
    let result = panic::catch_unwind(AssertUnwindSafe(|| {
        sync_all_but("data", &mut first);
        second.write("other", "2");
        second.sync();
        sync_all_but("data", &mut first);
    }));
    // Otherwise nobody can delete it before the next run.
    set_mode(&data, 0o700);
    result.unwrap();
    assert!(first.path("other").exists());
    assert_eq!(fs::read_to_string(first.path("a")).unwrap(), "1");
    assert_eq!(second.files()["data"].as_deref(), Some("1"));
}

/// The first user takes a file out of the sync, and the second one had edited it, so it comes back with its
/// id. By then the first one has it where new rules of the second one forbid it.
#[test]
fn what_was_out_of_the_sync_is_not_sent_when_others_bring_it_back() {
    let (process, folder) = start("brought-back");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    for name in ["out", "web"] {
        fs::create_dir(first.path(name)).unwrap();
    }
    for (path, bytes) in [(".gitignore", "out\n"), ("web/x", "x"), ("a", "old")] {
        first.write(path, bytes);
    }
    first.sync();
    second.sync();
    fs::rename(first.path("a"), first.path("out/a")).unwrap();
    first.sync();
    second.write("a", "edited");
    second.write("web/.gitignore", ".env\n");
    second.sync();
    fs::rename(first.path("out/a"), first.path("web/.env")).unwrap();
    first.write("web/.env", "secret");
    first.sync();
    second.sync();
    let files = second.files();
    let is_sent = files.values().flatten().any(|bytes| bytes == "secret");
    assert!(!is_sent, "{files:?}");
    let mut expected = files;
    expected.insert("out".into(), None);
    expected.insert("web/.env".into(), Some("secret".into()));
    assert_eq!(first.files(), expected);
    assert_eq!(expected["a"].as_deref(), Some("edited"));
}

/// It makes room like an ignored one, because nothing has to be read for that.
#[test]
fn a_file_that_nobody_can_read_makes_room_for_a_synced_one() {
    let (process, folder) = start("unreadable-file");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    first.write("a", "1");
    set_mode(&first.path("a"), 0);
    second.write("a", "2");
    second.sync();
    first.sync();
    assert_eq!(fs::read_to_string(first.path("a")).unwrap(), "2");
    let entries = fs::read_dir(first.path("")).unwrap();
    let files = entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file());
    let contents = files.map(|path| {
        set_mode(&path, 0o600);
        fs::read_to_string(path).unwrap()
    });
    assert_eq!(
        contents.collect::<BTreeSet<_>>(),
        BTreeSet::from(["1".into(), "2".into()])
    );
}

/// Nobody has to do anything about it here, and what needs no space there goes on.
#[test]
fn a_full_server_gets_what_is_left_when_there_is_space_again() {
    let (process, folder) = start("full-server");
    let mut computer = Computer::new(&process, &folder, "first");
    let mut observer = Observer::new(&process);
    computer.write("old", "old");
    computer.write("gone", "gone");
    computer.sync();
    drop(process);

    let free = Arc::new(AtomicU64::new(1_000_000));
    let same = free.clone();
    let space = Space::measured(1_000_000, move || Ok(same.load(Ordering::Relaxed)));
    let accounts = Accounts::open(&folder.join("server")).unwrap();
    // The system does not give the same one away again at once.
    let address = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    let address = address.unwrap().to_string();
    computer.url = format!("http://{address}");
    observer.server = Remote::new(&computer.url, &observer.token);
    thread::spawn(move || server::serve(accounts.with_space(space), &address, None));
    let start = Instant::now();
    while observer.server.devices().is_err() {
        assert!(start.elapsed() < LONG, "the server does not start");
        thread::sleep(Duration::from_millis(10));
    }
    computer.start();

    fs::rename(computer.path("old"), computer.path("renamed")).unwrap();
    fs::remove_file(computer.path("gone")).unwrap();
    fs::create_dir(computer.path("folder")).unwrap();
    computer.write("folder/a", "first");
    computer.write("b", "second");
    let device = computer.device.as_mut().unwrap();
    let result = device.sync();
    assert!(
        matches!(result, Err(Error::Refused(Refusal::Full))),
        "{result:?}"
    );
    // `lagune status` says this.
    let problems: Vec<_> = device.problems().iter().collect();
    assert_eq!(problems.len(), 2, "{problems:?}");
    for (path, reason) in problems {
        assert!(["b", "folder/a"].contains(&&**path), "{path}");
        assert!(reason.contains("disk of the server"), "{reason}");
    }
    let done = observer.journal();
    assert_eq!(done.len(), 5, "{done:?}");
    assert_eq!(computer.files().len(), 4);

    let pace = Pace {
        scan: Duration::from_millis(100),
        verification: HOUR,
    };
    computer.while_running(pace, |computer, syncs| {
        syncs.recv_timeout(LONG).unwrap();
        assert!(!observer.has("first") && !observer.has("second"));
        free.store(2_000_000, Ordering::Relaxed);
        observer.wait_for("first");
        observer.wait_for("second");
        assert_eq!(computer.files().len(), 4);
    });
}

/// Its name in the tree looks like that of the other folder, but on the disk both have a place.
#[test]
#[cfg_attr(target_os = "macos", ignore = "APFS takes no name that is not Unicode")]
fn a_folder_whose_name_is_not_unicode_holds_up_nothing() {
    let (process, folder) = start("no-text");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    let no_text = first.path("").join(OsStr::from_bytes(b"caf\xe9"));
    fs::create_dir(&no_text).unwrap();
    first.sync();
    fs::create_dir(second.path("caf\u{fffd}")).unwrap();
    second.write("caf\u{fffd}/x", "x");
    second.sync();
    first.sync();
    assert!(first.path("caf\u{fffd}/x").exists());
    assert_eq!(fs::read_dir(no_text).unwrap().count(), 0);
}

/// Another device has something at the place where this one has mounted a folder. The mount cannot even
/// be renamed.
#[test]
fn a_mounted_folder_holds_up_only_its_own_place() {
    if !may_mount("a_mounted_folder_holds_up_only_its_own_place") {
        return;
    }
    let (process, folder) = start("mounted-in-the-way");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    let photos = first.path("photos");
    for path in [&photos, &second.path("photos")] {
        fs::create_dir(path).unwrap();
    }
    mount(&mountable(&folder), &photos);
    first.sync();
    second.write("photos/x", "x");
    second.write("other", "2");
    second.sync();
    first.write("mine", "1");
    for _ in 0..2 {
        sync_all_but("photos", &mut first);
    }
    second.sync();
    assert!(first.path("other").exists());
    assert!(second.path("mine").exists());
    // macOS keeps its events on the disk, in `.fseventsd`.
    let names = fs::read_dir(&photos).unwrap();
    let mut names = names.map(|entry| entry.unwrap().file_name());
    assert_eq!(names.find(|name| name != ".fseventsd"), None);
    unmount(&photos);
    first.start();
    first.sync();
    assert_eq!(first.files()["photos/x"].as_deref(), Some("x"));
}

/// Such as a second disk in the computer. While it is not mounted, its place is an empty folder like any
/// other, so that gets synced. A scan cannot see whether something is below the disk that its user moved
/// there since the last one. So it does not guess, and says what is in the way until the disk is gone.
#[test]
fn a_disk_over_a_synced_folder_stops_the_sync_even_if_that_is_empty() {
    if !may_mount("a_disk_over_a_synced_folder_stops_the_sync_even_if_that_is_empty") {
        return;
    }
    let (process, folder) = start("sometimes-mounted");
    let mut first = Computer::new(&process, &folder, "first");
    let disk = first.path("disk");
    fs::create_dir(&disk).unwrap();
    let image = mountable(&folder);
    let mount = || match cfg!(target_os = "macos") {
        true => mount(&image, &disk),
        false => run("mount", &["-t", "tmpfs", "none", disk.to_str().unwrap()]),
    };
    mount();
    first.write("moved", "1");
    first.sync();
    unmount(&disk);
    first.sync();
    let observer = Observer::new(&process);
    let journal = observer.journal();

    fs::rename(first.path("moved"), disk.join("moved")).unwrap();
    mount();
    for _ in 0..2 {
        sync_all_but("disk", &mut first);
        first.start();
    }
    assert_eq!(observer.journal(), journal);
    unmount(&disk);
    first.sync();
    let is_deletion = |op: &Op| matches!(op, Op::Delete { .. });
    assert!(!observer.journal().iter().any(is_deletion));

    // This is how its user gets out of that.
    fs::rename(disk.join("moved"), first.path("moved")).unwrap();
    fs::remove_dir(&disk).unwrap();
    first.sync();
    fs::create_dir(&disk).unwrap();
    mount();
    first.write("mine", "1");
    first.sync();
    assert!(first.path("moved").exists());
    unmount(&disk);
}

/// Passes everything on to `server`, and creates `pause` when a device asks for a chunk.
fn pause_during_a_download(server: String, pause: PathBuf) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    thread::spawn(move || {
        for mut device in listener.incoming().map(Result::unwrap) {
            let mut server = TcpStream::connect(&server).unwrap();
            let mut answers = (server.try_clone().unwrap(), device.try_clone().unwrap());
            thread::spawn(move || io::copy(&mut answers.0, &mut answers.1));
            let pause = pause.clone();
            thread::spawn(move || {
                let mut buffer = [0; 10_000];
                while let Ok(len @ 1..) = device.read(&mut buffer) {
                    if buffer.starts_with(b"POST /get ") {
                        File::create(&pause).unwrap();
                    }
                    server.write_all(&buffer[..len]).unwrap();
                }
            });
        }
    });
    address
}

/// The server lost a chunk, and the pause begins while the device asks for it. What comes next in the
/// plan does not need the server.
#[test]
fn a_pause_also_begins_after_something_that_is_not_possible() {
    const FOLDERS: usize = 50;
    let (process, folder) = start("pause");
    let mut first = Computer::new(&process, &folder, "first");
    first.write("lost", "lost");
    for number in 0..FOLDERS {
        fs::create_dir(first.path(&number.to_string())).unwrap();
    }
    first.sync();
    let lost = blake3::hash(b"lost").to_string();
    let found = Command::new("find")
        .arg(folder.join("server"))
        .args(["-type", "f", "-name", &format!("*{}", &lost[2..]), "-print"])
        .arg("-delete")
        .output();
    assert!(!found.unwrap().stdout.is_empty(), "the chunk is not there");

    let mut second = Computer::new(&process, &folder, "second");
    let pause = folder.join("paused");
    let server = process.url().replace("http://", "");
    let url = format!("http://{}", pause_during_a_download(server, pause.clone()));
    let server = Remote::new(&url, &second.token).paused_by(pause.clone());
    let [state, synced] = ["state", "synced"].map(|name| second.folder.join(name));
    second.device = None;
    let open = || Device::open(&state, &synced, server.clone(), second.number);
    let mut device = wait_for_lock(open).unwrap();
    // How much was left before the last step, and after it.
    let mut before = 0;
    let pace = Pace {
        scan: HOUR,
        verification: HOUR,
    };
    let (sender, paused) = mpsc::channel();
    thread::spawn(move || {
        device.keep_synced(&pace, &mut |device, result| match result {
            None => before = device.changes_left(),
            Some(_) => drop(sender.send((before, device.changes_left()))),
        })
    });
    let (before, after) = paused.recv_timeout(LONG).unwrap();
    assert!(pause.exists());
    // The file was left out, and nothing came after it.
    assert_eq!(after, before - 1);
}

/// Its user goes on during the pause, and what could not get out of the way before can do so after it.
#[test]
fn a_pause_forgets_nothing_that_could_not_get_out_of_the_way() {
    let (process, folder) = start("pause-held");
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(&process, &folder, name));
    fs::create_dir(first.path("d")).unwrap();
    first.write("d/a", "old");
    first.sync();
    second.sync();
    first.write("d/a", "first");
    for number in 0..5 {
        first.write(&number.to_string(), "new");
    }
    first.sync();
    second.write("d/a", "second");
    let closed = second.path("d");
    let mode = |mode| fs::set_permissions(&closed, Permissions::from_mode(mode));
    mode(0o500).unwrap();

    let pause = folder.join("paused");
    let server = Remote::new(&second.url, &second.token).paused_by(pause.clone());
    let [state, synced] = ["state", "synced"].map(|name| second.folder.join(name));
    second.device = None;
    let open = || Device::open(&state, &synced, server.clone(), second.number);
    let mut device = wait_for_lock(open).unwrap();
    let pace = Pace {
        scan: HOUR,
        verification: HOUR,
    };
    let (sender, syncs) = mpsc::channel();
    let mut was_paused = false;
    let to_pause = pause.clone();
    thread::spawn(move || {
        device.keep_synced(&pace, &mut |device, result| match result {
            None if !was_paused && !device.problems().is_empty() => {
                File::create(&to_pause).unwrap();
                was_paused = true;
            }
            None => {}
            Some(result) => {
                let is_paused = matches!(result, Err(Error::Paused));
                let _ = sender.send((is_paused, device.changes_left()));
            }
        })
    });
    let (is_paused, left) = syncs.recv_timeout(LONG).unwrap();
    assert!(is_paused && left > 0, "{is_paused}, {left}");
    assert_eq!(second.files()["d/a"].as_deref(), Some("second"));

    second.write("d/a", "second, during the pause");
    mode(0o700).unwrap();
    fs::remove_file(&pause).unwrap();
    let start = Instant::now();
    loop {
        first.sync();
        let files = first.files();
        if files.contains_key("d/a (conflict)") && files == second.files() {
            assert_eq!(files["d/a"].as_deref(), Some("first"));
            let copy = files["d/a (conflict)"].as_deref();
            assert_eq!(copy, Some("second, during the pause"));
            assert_eq!(files.len(), 8, "{files:?}");
            return;
        }
        assert!(start.elapsed() < LONG, "{files:?}, {:?}", second.files());
        thread::sleep(Duration::from_millis(50));
    }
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

/// A request can get lost, or its answer, or only the end of one. Nobody knows then what the server did,
/// and the user goes on meanwhile.
#[test]
fn a_line_that_breaks_at_any_moment_does_no_harm() {
    let (process, folder) = start("breaking");
    let observer = Observer::new(&process);
    let line = Line::new(&process);
    let mut broken = 0;
    for seed in 0..12 {
        let mut rng = Rand64::new(seed);
        let folder = folder.join(seed.to_string());
        let mut computers = ["one", "two"].map(|name| Computer::new(&process, &folder, name));
        for computer in &mut computers {
            computer.url = line.url.clone();
            computer.start();
            computer.sync();
        }
        // If only one has a user, nothing may ever change there without them.
        let is_alone = seed % 2 == 0;
        for _ in 0..60 {
            let number = rng.rand_range(0..2) as usize;
            let computer = &mut computers[number];
            match rng.rand_range(0..12) {
                0..4 => {
                    let before = computer.files();
                    let left = rng.rand_range(0..2000) as i64;
                    line.left.store(left, Ordering::Relaxed);
                    let result = computer.device.as_mut().unwrap().sync();
                    line.left.store(i64::MAX, Ordering::Relaxed);
                    match result {
                        Ok(()) => {}
                        Err(Error::Failed(_)) => broken += 1,
                        result => panic!("seed {seed} {result:?}"),
                    }
                    if is_alone && number == 0 {
                        assert_eq!(computer.files(), before, "seed {seed}");
                    }
                }
                4 => computer.start(),
                _ if is_alone && number == 1 => {}
                _ => change(computer, &mut rng),
            }
        }
        let before = computers[0].files();
        for _ in 0..2 {
            computers.iter_mut().for_each(Computer::sync);
        }
        let journal = observer.journal();
        computers.iter_mut().for_each(Computer::sync);
        let [one, two] = computers.each_ref().map(Computer::files);
        assert_eq!(one, two, "seed {seed}");
        assert!(!is_alone || one == before, "seed {seed} {one:?} {before:?}");
        assert_eq!(observer.journal(), journal, "seed {seed}");
    }
    assert!(broken > 50, "only {broken} times");
}

/// A server that can be restored from a backup. The devices do not notice that it was away.
struct Restorable {
    process: Option<Process>,
    folder: PathBuf,
}

impl Restorable {
    fn new(process: Process, folder: &Path) -> Self {
        let process = Some(process);
        let folder = folder.into();
        Self { process, folder }
    }

    fn process(&self) -> &Process {
        self.process.as_ref().unwrap()
    }

    /// Replaces one of the folders by a copy of the other one while the server does not run.
    fn copy(&mut self, from: &str, to: &str) {
        let address = self.process().address.clone();
        self.process = None;
        let [from, to] = [from, to].map(|name| self.folder.join(name));
        if to.exists() {
            fs::remove_dir_all(&to).unwrap();
        }
        let copied = Command::new("cp").arg("-a").args([from, to]).status();
        assert!(copied.unwrap().success());
        let server = self.folder.join("server");
        self.process = Some(Process::start_at(&server, &address));
    }

    fn back_up(&mut self) {
        self.copy("server", "backup");
    }

    fn restore(&mut self) {
        self.copy("backup", "server");
    }
}

/// Everything that happened since the backup is as if it had happened now, once and for both devices.
/// If somebody was faster than them, the journal looks as if it was only longer than before.
#[test]
fn what_a_restored_server_has_forgotten_is_sent_again() {
    for has_grown in [false, true] {
        let (process, folder) = start(&format!("restored-{has_grown}"));
        let mut server = Restorable::new(process, &folder);
        let [mut first, mut second, mut third] =
            ["first", "second", "third"].map(|name| Computer::new(server.process(), &folder, name));
        fs::create_dir(first.path("d")).unwrap();
        for name in [
            "same",
            "edited",
            "moved",
            "deleted",
            "d/deleted",
            "contested",
        ] {
            first.write(name, name);
        }
        for computer in [&mut first, &mut second, &mut third] {
            computer.sync();
        }
        server.back_up();
        first.write("edited", "1");
        first.write("contested", "1");
        first.write("new", "new");
        fs::rename(first.path("moved"), first.path("moved here")).unwrap();
        fs::remove_file(first.path("deleted")).unwrap();
        fs::remove_dir_all(first.path("d")).unwrap();
        first.sync_after_restart().unwrap();
        second.write("edited", "2");
        second.write("new too", "new too");
        second.sync_after_restart().unwrap();
        first.sync_after_restart().unwrap();
        let mut expected = first.files();
        assert_eq!(second.files(), expected);

        server.restore();
        if has_grown {
            for number in 0..20 {
                third.write(&format!("{number}"), "by the third");
            }
            third.write("contested", "3");
            third.sync_after_restart().unwrap();
            for number in 0..20 {
                expected.insert(format!("{number}"), Some("by the third".into()));
            }
            expected.insert("contested".into(), Some("3".into()));
            expected.insert("contested (conflict)".into(), Some("1".into()));
        }
        // What has nothing to do with the backup goes on too.
        second.write("same", "edited later");
        expected.insert("same".into(), Some("edited later".into()));
        let [state, synced] = ["state", "synced"].map(|name| first.folder.join(name));
        let remote = Remote::new(&first.url, &first.token);
        let plan = Device::plan_only(&state, &synced, remote, first.number).unwrap();
        let plan = plan.to_string();
        assert!(plan.contains("\"edited\": new version"), "{plan}");
        assert!(!plan.contains("\"same\""), "{plan}");

        // Only one of them knows nothing but what it stored.
        first.start();
        for _ in 0..2 {
            for computer in [&mut first, &mut second, &mut third] {
                computer.sync_after_restart().unwrap();
            }
        }
        for computer in [&first, &second, &third] {
            assert_eq!(computer.files(), expected);
        }
        let observer = Observer::new(server.process());
        let journal = observer.journal();
        first.sync_after_restart().unwrap();
        second.sync_after_restart().unwrap();
        assert_eq!(observer.journal(), journal);
    }
}

/// What was synced at the time of the backup is no reason to send what is ignored in its place now, or
/// what became of it. And what was synced later stays so, whatever rule came after it.
#[test]
fn a_restored_server_changes_nothing_about_what_is_ignored() {
    let (process, folder) = start("restored-rules");
    let mut server = Restorable::new(process, &folder);
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(server.process(), &folder, name));
    for name in ["deleted.env", "moved.env", "a", "b"] {
        first.write(name, name);
    }
    first.sync();
    second.sync();
    server.back_up();

    first.write("later.env", "later");
    first.sync_after_restart().unwrap();
    first.write(".gitignore", "*.env\nbuild\n");
    fs::create_dir(first.path("build")).unwrap();
    fs::remove_file(first.path("deleted.env")).unwrap();
    fs::rename(first.path("moved.env"), first.path("moved")).unwrap();
    for name in ["a", "b"] {
        fs::rename(first.path(name), first.path(&format!("build/{name}"))).unwrap();
    }
    first.sync_after_restart().unwrap();
    for name in ["deleted.env", "moved.env"] {
        first.write(name, "secret");
    }
    fs::rename(first.path("build/a"), first.path("a.env")).unwrap();
    first.write("a.env", "secret");
    first.sync_after_restart().unwrap();
    second.sync_after_restart().unwrap();
    let [files, others] = [first.files(), second.files()];

    server.restore();
    first.sync_after_restart().unwrap();
    fs::rename(first.path("build/b"), first.path("b.env")).unwrap();
    first.write("b.env", "secret");
    for _ in 0..2 {
        first.sync_after_restart().unwrap();
        second.sync_after_restart().unwrap();
    }
    let observer = Observer::new(server.process());
    assert!(!observer.has("secret"));
    assert!(observer.has("later"));
    assert_eq!(second.files(), others);
    let mut expected = files;
    expected.remove("build/b");
    expected.insert("b.env".into(), Some("secret".into()));
    assert_eq!(first.files(), expected);
}

/// Its user had taken a file out of the sync, and the backup still has it. Then they put it where the rules
/// of another user forbid it, which this device does not have yet. It is no new version of the old file.
#[test]
fn what_was_out_of_the_sync_follows_the_rules_of_others_after_a_restore() {
    let (process, folder) = start("restored-other-rules");
    let mut server = Restorable::new(process, &folder);
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(server.process(), &folder, name));
    first.write(".gitignore", "out\n");
    first.write("a", "old");
    fs::create_dir(first.path("web")).unwrap();
    first.write("web/x", "x");
    first.sync();
    second.sync();
    server.back_up();

    fs::create_dir(first.path("out")).unwrap();
    fs::rename(first.path("a"), first.path("out/a")).unwrap();
    first.sync_after_restart().unwrap();
    second.sync_after_restart().unwrap();
    assert!(!second.path("a").exists());

    server.restore();
    second.write("web/.gitignore", ".env\n");
    second.sync_after_restart().unwrap();
    fs::rename(first.path("out/a"), first.path("web/.env")).unwrap();
    first.write("web/.env", "secret");
    for _ in 0..2 {
        first.sync_after_restart().unwrap();
        second.sync_after_restart().unwrap();
    }
    assert!(!Observer::new(server.process()).has("secret"));
    assert_eq!(fs::read(first.path("web/.env")).unwrap(), b"secret");
}

/// The user had deleted the rules after the backup and writes new ones. The device sends both at once, so
/// it must not wait until it has the old ones again. No other device is there to delete those.
#[test]
fn new_rules_do_not_wait_for_deleted_ones_that_are_back() {
    let (process, folder) = start("restored-new-rules");
    let mut server = Restorable::new(process, &folder);
    let mut first = Computer::new(server.process(), &folder, "first");
    first.write("a", "a");
    first.write(".gitignore", "*.env\n");
    first.sync();
    server.back_up();
    fs::remove_file(first.path(".gitignore")).unwrap();
    first.sync_after_restart().unwrap();

    server.restore();
    first.write(".gitignore", "other\n");
    first.write("new", "new");
    first.sync_after_restart().unwrap();
    let mut second = Computer::new(server.process(), &folder, "second");
    second.sync();
    let files = second.files();
    assert_eq!(files.len(), 3, "{files:?}");
    assert_eq!(first.files(), files);
}

/// Others deleted the folder. One device still has it, because of what is ignored in it, but it has not
/// become a new folder by that. The rules went with the folder in one case.
#[test]
fn a_restored_server_does_not_bring_back_a_folder_that_was_left() {
    let cases = [false, true].map(|is_old| [".gitignore", "web/.gitignore"].map(|it| (is_old, it)));
    for (is_old, rules) in cases.into_iter().flatten() {
        let name = rules.replace('/', "-");
        let (process, folder) = start(&format!("restored-left-{is_old}-{name}"));
        let mut server = Restorable::new(process, &folder);
        let [mut first, mut second] =
            ["first", "second"].map(|name| Computer::new(server.process(), &folder, name));
        if !is_old {
            first.write("old", "old");
            first.sync();
            second.sync();
            server.back_up();
        }
        fs::create_dir(first.path("web")).unwrap();
        first.write(rules, ".env\n");
        first.write("web/x", "x");
        first.sync_after_restart().unwrap();
        second.sync_after_restart().unwrap();
        second.write("web/.env", "secret");
        second.sync();
        if is_old {
            server.back_up();
        }
        fs::remove_dir_all(first.path("web")).unwrap();
        first.sync_after_restart().unwrap();
        second.sync_after_restart().unwrap();
        let [files, others] = [first.files(), second.files()];
        assert!(others.contains_key("web/.env") && !others.contains_key("web/x"));

        server.restore();
        for _ in 0..2 {
            second.sync_after_restart().unwrap();
            first.sync_after_restart().unwrap();
        }
        let observer = Observer::new(server.process());
        assert!(!observer.has("secret"));
        assert_eq!(second.files(), others, "{is_old}, {rules}");
        assert_eq!(first.files(), files, "{is_old}, {rules}");
    }
}

/// The second device knew more than what it had in its folder, both when the backup was made and when
/// it was restored. What it did not have yet is no change by its user, but what only it still has is
/// not old either.
#[test]
fn a_device_that_was_behind_a_restored_server_undoes_nothing() {
    let (process, folder) = start("restored-behind");
    let mut server = Restorable::new(process, &folder);
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(server.process(), &folder, name));
    for name in ["d", "e"] {
        fs::create_dir(first.path(name)).unwrap();
    }
    for name in ["d/before", "d/after", "d/deleted", "d/moved", "e/both"] {
        first.write(name, "1");
    }
    first.sync();
    second.sync();
    let allow = |second: &Computer, name, mode| {
        fs::set_permissions(second.path(name), fs::Permissions::from_mode(mode)).unwrap();
    };
    allow(&second, "d", 0o555);
    first.write("d/before", "2");
    first.write("d/new", "new");
    fs::remove_file(first.path("d/deleted")).unwrap();
    fs::rename(first.path("d/moved"), first.path("moved")).unwrap();
    first.sync();
    second.device.as_mut().unwrap().sync().unwrap_err();
    server.back_up();
    first.write("d/after", "2");
    first.write("e/both", "2");
    first.sync_after_restart().unwrap();
    second.sync_after_restart().unwrap_err();
    allow(&second, "e", 0o555);
    first.write("e/both", "3");
    first.sync_after_restart().unwrap();
    second.sync_after_restart().unwrap_err();
    let mut expected = first.files();
    assert_eq!(second.files()["d/before"], Some("1".into()));
    assert_eq!(second.files()["e/both"], Some("2".into()));

    server.restore();
    for name in ["d", "e"] {
        allow(&second, name, 0o755);
    }
    for _ in 0..2 {
        second.sync_after_restart().unwrap();
        first.sync_after_restart().unwrap();
    }
    // Nobody knows any more that the third version came after the second one.
    expected.insert("e/both".into(), Some("2".into()));
    expected.insert("e/both (conflict)".into(), Some("3".into()));
    assert_eq!(first.files(), expected);
    assert_eq!(second.files(), expected);
}

/// Somebody took the wrong backup at first. In the better one, the first device finds what it did
/// itself, although it has gone back behind that because of the older one.
#[test]
fn a_newer_backup_after_an_older_one_loses_nothing() {
    let (process, folder) = start("restored-twice");
    let mut server = Restorable::new(process, &folder);
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(server.process(), &folder, name));
    first.write("a", "0");
    first.write("deleted", "0");
    first.sync();
    second.sync();
    server.copy("server", "older");
    first.write("a", "1");
    first.write("new", "1");
    fs::remove_file(first.path("deleted")).unwrap();
    first.sync_after_restart().unwrap();
    server.copy("server", "newer");
    first.write("a", "2");
    first.sync_after_restart().unwrap();
    second.sync_after_restart().unwrap();

    for backup in ["older", "newer"] {
        server.copy(backup, "server");
        first.write("later", backup);
        first.sync_after_restart().unwrap();
        second.sync_after_restart().unwrap();
        first.sync_after_restart().unwrap();
        let files = first.files();
        assert_eq!(second.files(), files);
        let has = |bytes: &str| files.values().flatten().any(|other| other == bytes);
        assert!(["2", backup].into_iter().all(has), "{files:?}");
        assert_eq!(files["new"].as_deref(), Some("1"));
        assert!(!files.contains_key("deleted"), "{files:?}");
    }
}

/// Brings back the first version of `path`.
fn restore_first(computer: &Computer, path: &str) {
    let server = Remote::new(&computer.url, &computer.token);
    let version = server.versions(path).unwrap().pop().unwrap();
    server.restore(path, version.number).unwrap();
}

/// A device still has a folder that others deleted, or a file where they have none, because it is
/// ignored. An earlier version that comes back there does not take it along.
#[test]
fn an_earlier_version_sends_nothing_that_is_ignored() {
    let (process, folder) = start("versions-ignored");
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(&process, &folder, name));
    fs::create_dir(first.path("web")).unwrap();
    for (path, bytes) in [
        ("web/.gitignore", ".env\n"),
        ("web/x", "x"),
        (".env", "old"),
    ] {
        first.write(path, bytes);
    }
    first.sync();
    second.sync();
    second.write("web/.env", "secret");
    second.sync();
    fs::remove_dir_all(first.path("web")).unwrap();
    fs::remove_file(first.path(".env")).unwrap();
    first.write(".laguneignore", "/.env\n");
    first.sync();
    second.sync();
    second.write(".env", "another secret");
    second.sync();

    restore_first(&first, "web/x");
    restore_first(&first, ".env");
    for _ in 0..2 {
        second.sync();
        first.sync();
    }
    let observer = Observer::new(&process);
    assert!(!observer.has("secret") && !observer.has("another secret"));
    let [first, second] = [first.files(), second.files()];
    let get = |path| second.get(path).cloned().flatten();
    assert_eq!(get("web/.env").as_deref(), Some("secret"));
    assert_eq!(get("web/x").as_deref(), Some("x"));
    assert_eq!(get(".env").as_deref(), Some("old"));
    assert_eq!(get(".env (conflict)").as_deref(), Some("another secret"));
    assert_eq!(first.len(), 4, "{first:?}");
}

/// Its user has what is ignored in the place of the earlier version again.
#[test]
#[ignore = "a decision: what comes back at a path that is ignored by now is synced from then on"]
fn what_replaces_an_earlier_version_at_an_ignored_path_is_not_sent() {
    let (process, folder) = start("versions-replaced");
    let mut computer = Computer::new(&process, &folder, "first");
    computer.write(".env", "old");
    computer.sync();
    fs::remove_file(computer.path(".env")).unwrap();
    computer.write(".gitignore", ".env\n");
    computer.sync();
    computer.write(".env", "secret");
    computer.sync();
    restore_first(&computer, ".env");
    computer.sync();
    fs::rename(computer.path(".env (conflict)"), computer.path(".env")).unwrap();
    computer.sync();
    assert!(!Observer::new(&process).has("secret"));
}

/// The first device never learned that the server got its last version. The better backup has the same
/// version from before, but that is an older one, and what came after it must not replace the last.
/// `is_rewound` says whether the server has lost something that came before the last version.
fn lose_the_answer_and_restore_a_newer_backup(is_rewound: bool) {
    let (process, folder) = start(&format!("restored-lost-answer-{is_rewound}"));
    let mut server = Restorable::new(process, &folder);
    let mut first = Computer::new(server.process(), &folder, "first");
    first.write("a", "0");
    // The server knows these bytes, so it does not have to ask for them.
    first.write("same", "1");
    first.sync();
    server.copy("server", "older");
    for bytes in ["1", "2"] {
        first.write("a", bytes);
        first.sync_after_restart().unwrap();
    }
    server.copy("server", "newer");
    server.copy("older", "server");
    // The first answer only says what others did, or that the journal is another one. Then the second one
    // has all of it.
    let number = if is_rewound { 2 } else { 3 };
    if is_rewound {
        first.sync_after_restart().unwrap();
    }
    first.write("a", "1");
    let observer = Observer::new(server.process());
    let len = observer.journal().len();
    first.url = lose_answer(&server.process().address, number);
    first.start();
    let result = first.device.as_mut().unwrap().sync();
    assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
    assert_eq!(observer.journal().len(), len + 1);

    server.copy("newer", "server");
    first.url = server.process().url();
    first.start();
    first.sync_after_restart().unwrap();
    let mut files = first.files();
    files.remove("same");
    let has = |bytes: &str| files.values().flatten().any(|other| other == bytes);
    assert!(["1", "2"].into_iter().all(has), "{files:?}");
}

#[test]
fn an_older_version_in_a_newer_backup_is_not_the_answer_that_got_lost() {
    lose_the_answer_and_restore_a_newer_backup(true);
}

#[test]
#[ignore = "the journal looks as if it was only longer: a decision, see \"A restored server\" in DECISIONS.md"]
fn an_older_version_right_after_the_last_known_entry_is_not_the_answer_either() {
    lose_the_answer_and_restore_a_newer_backup(false);
}

/// Its user has deleted a folder, and by now there is a closed one in its place. The backup still has the
/// old one. The device knows that it was deleted, so nothing only looks as if.
#[test]
fn a_closed_folder_in_place_of_a_deleted_one_does_not_hold_up_a_restored_server() {
    let (process, folder) = start("restored-closed");
    let mut server = Restorable::new(process, &folder);
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(server.process(), &folder, name));
    let data = first.path("data");
    fs::create_dir(&data).unwrap();
    first.write("data/x", "x");
    first.sync();
    second.sync();
    server.back_up();
    fs::remove_dir_all(&data).unwrap();
    first.sync_after_restart().unwrap();
    second.sync_after_restart().unwrap();
    fs::create_dir(&data).unwrap();
    set_mode(&data, 0);
    first.sync();
    server.restore();
    first.write("mine", "1");
    second.write("other", "2");
    let results = panic::catch_unwind(AssertUnwindSafe(|| {
        [(); 3].map(|()| {
            // It may say that something is not possible.
            let result = first.sync_after_restart();
            second.sync_after_restart().unwrap();
            result.map_err(|error| error.to_string())
        })
    }));
    // Otherwise nobody can delete it before the next run.
    set_mode(&data, 0o700);
    let results = results.unwrap();
    second.sync();
    assert!(first.path("other").exists(), "nothing arrives: {results:?}");
    assert!(second.path("mine").exists(), "nothing is sent: {results:?}");
    assert!(!second.path("data").exists(), "it is back: {results:?}");
}

/// The first backup is from before the device sent anything, and there was nothing to send again.
#[test]
#[ignore = "nothing that is stored tells this apart from a device that has lost its state"]
fn a_backup_after_an_empty_one_stops_nobody() {
    let (process, folder) = start("restored-empty");
    let mut server = Restorable::new(process, &folder);
    let mut first = Computer::new(server.process(), &folder, "first");
    server.copy("server", "older");
    first.write("a", "a");
    first.sync_after_restart().unwrap();
    server.copy("server", "newer");
    server.copy("older", "server");
    fs::remove_file(first.path("a")).unwrap();
    first.sync_after_restart().unwrap();
    server.copy("newer", "server");
    first.write("later", "later");
    first.sync_after_restart().unwrap();
    let files = first.files();
    assert!(
        files.contains_key("a") && files.contains_key("later"),
        "{files:?}"
    );
}

/// What is left of the plan relies on a folder that the server has lost in the meantime.
#[test]
fn a_server_can_be_restored_in_the_middle_of_a_sync() {
    let (process, folder) = start("restored-meanwhile");
    let mut server = Restorable::new(process, &folder);
    let observer = Observer::new(server.process());
    let mut first = Computer::new(server.process(), &folder, "first");
    first.write("old", "old");
    first.sync();
    server.back_up();
    fs::create_dir(first.path("d")).unwrap();
    for number in 0..5 {
        first.write(&format!("d/{number}"), &number.to_string());
    }
    let mut device = first.device.take().unwrap();
    let (sender, results) = mpsc::channel();
    // The server stays in this thread, which ends it.
    let (goes_on, restored) = mpsc::channel();
    let pace = Pace {
        scan: Duration::from_millis(100),
        verification: HOUR,
    };
    thread::spawn(move || {
        let mut is_restored = false;
        device.keep_synced(&pace, &mut |device, result| {
            if let Some(result) = result {
                // See `Computer::sync_after_restart`.
                let is_fine = matches!(result, Ok(()) | Err(Error::Failed(_)));
                let _ = sender.send(Some((is_restored && result.is_ok(), is_fine)));
            } else if device.changes_left() == 2 && !is_restored {
                sender.send(None).unwrap();
                restored.recv().unwrap();
                is_restored = true;
            }
        })
    });
    loop {
        let Some((is_done, is_fine)) = results.recv_timeout(LONG).unwrap() else {
            server.restore();
            goes_on.send(()).unwrap();
            continue;
        };
        assert!(is_fine);
        if is_done {
            break;
        }
    }
    assert_eq!(observer.journal().len(), 7);
}

/// Like `devices_have_the_same_files_in_the_end`, but the server forgets what happened since the last
/// backup now and then. Whatever a device replaces or deletes must be on the server as it is then.
#[test]
fn devices_lose_nothing_when_the_server_is_restored() {
    for seed in 0..8 {
        let (process, folder) = start(&format!("random-restored-{seed}"));
        let mut server = Restorable::new(process, &folder);
        let observer = Observer::new(server.process());
        let mut rng = Rand64::new(seed);
        let mut computers =
            ["one", "two", "three"].map(|name| Computer::new(server.process(), &folder, name));
        server.back_up();
        let sync = |computer: &mut Computer| {
            let before = computer.files();
            computer.sync_after_restart().unwrap();
            let after = computer.files();
            let has = |bytes: &&String| after.values().flatten().any(|other| other == *bytes);
            for bytes in before.values().flatten().filter(|bytes| !has(bytes)) {
                assert!(observer.has(bytes), "seed {seed}: {bytes:?} is lost");
            }
        };
        for _ in 0..80 {
            let computer = &mut computers[rng.rand_range(0..3) as usize];
            match rng.rand_range(0..32) {
                0..6 => sync(computer),
                6..8 => computer.start(),
                8 => server.back_up(),
                9 | 10 => server.restore(),
                _ => change(computer, &mut rng),
            }
        }
        server.restore();
        for _ in 0..2 {
            computers.iter_mut().for_each(sync);
        }
        let journal = observer.journal();
        computers.iter_mut().for_each(sync);
        let [one, two, three] = computers.each_ref().map(Computer::files);
        assert_eq!(one, two, "seed {seed}");
        assert_eq!(two, three, "seed {seed}");
        assert_eq!(observer.journal(), journal, "seed {seed}");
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

/// It has the names of all files, also of those that nobody else on this computer may see.
#[test]
fn only_its_user_can_read_the_state() {
    let (process, folder) = start("state-is-private");
    let mut computer = Computer::new(&process, &folder, "first");
    computer.write("a", "0");
    computer.sync();
    for name in ["state", "state-wal", "state-shm"] {
        let metadata = fs::metadata(folder.join("first").join(name)).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o077, 0, "{name}");
    }
}

/// The disk of the server is not large enough for every version, so its owner lets old ones go. What
/// the files are now has to stay, and whoever was away meanwhile needs none of the versions in between.
#[test]
fn a_device_that_was_away_for_longer_than_versions_stay_still_syncs() {
    const DAY: u64 = 24 * 60 * 60;
    let (process, folder) = start("end-of-history");
    let mut first = Computer::new(&process, &folder, "first");
    let mut second = Computer::new(&process, &folder, "second");
    for name in ["edited", "edited by both", "deleted", "unchanged"] {
        first.write(name, &format!("first version, {name}"));
    }
    first.sync();
    second.sync();
    second.device = None;
    second.write("edited by both", "edited by the second");
    for bytes in ["in between", "last version"] {
        first.write("edited", bytes);
        first.write("edited by both", bytes);
        first.sync();
    }
    fs::remove_file(first.path("deleted")).unwrap();
    first.sync();
    first.device = None;

    let address = process.address.clone();
    drop(process);
    let server = folder.join("server");
    let entries = fs::read_dir(&server).unwrap().map(|it| it.unwrap().path());
    let account = entries.into_iter().find(|path| path.is_dir()).unwrap();
    let open = Server::open(&account).unwrap();
    let is_there = |bytes: &str| open.store.get(&blake3::hash(bytes.as_bytes())).is_ok();
    let old = [
        "first version, edited",
        "first version, deleted",
        "in between",
    ];
    let today = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs();
    for days in [0, 99, 100, 130] {
        open.collect((today + days * DAY + 60) as i64, Some(100))
            .unwrap();
        let are_there = old.map(is_there);
        assert_eq!(are_there, [days < 130; 3], "after {days} days");
        let current = ["last version", "first version, unchanged"].map(is_there);
        assert_eq!(current, [true; 2], "after {days} days");
        // What cannot be restored any more is not offered either.
        let versions = open.versions("edited").unwrap().len();
        assert_eq!(versions, if days < 130 { 3 } else { 1 });
        assert_eq!(open.deleted().unwrap().len(), usize::from(days < 130));
    }
    drop(open);

    let process = Process::start_at(&server, &address);
    second.start();
    second.sync_after_restart().unwrap();
    first.start();
    first.sync_after_restart().unwrap();
    let mut new = Computer::new(&process, &folder, "new");
    new.sync();
    let files = [
        ("edited", "last version"),
        ("edited by both", "last version"),
        ("edited by both (conflict)", "edited by the second"),
        ("unchanged", "first version, unchanged"),
    ];
    let files: BTreeMap<_, _> = files
        .into_iter()
        .map(|(path, bytes)| (path.to_owned(), Some(bytes.to_owned())))
        .collect();
    assert_eq!(
        [first.files(), second.files(), new.files()],
        [files.clone(), files.clone(), files]
    );
}

/// How much is in a folder and all those in it.
fn size(folder: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(folder) else {
        return 0;
    };
    let sizes = entries.flatten().map(|entry| match entry.file_type() {
        Ok(kind) if kind.is_dir() => size(&entry.path()),
        _ => entry.metadata().map_or(0, |it| it.len()),
    });
    sizes.sum()
}

/// A file for which there is not enough space must not take the space of all others.
#[test]
fn a_file_that_is_too_large_leaves_space_for_small_ones() {
    let (process, folder) = start("too-large");
    let mut computer = Computer::new(&process, &folder, "first");
    let mut observer = Observer::new(&process);
    drop(process);
    let accounts_folder = folder.join("server");
    let there = size(&accounts_folder);
    let same = accounts_folder.clone();
    // Ten MB, and what is stored there makes it less, as on a real disk.
    let space = Space::measured(1, move || {
        Ok((there + 10_000_000).saturating_sub(size(&same)))
    });
    let accounts = Accounts::open(&accounts_folder).unwrap();
    let address = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    let address = address.unwrap().to_string();
    computer.url = format!("http://{address}");
    observer.server = Remote::new(&computer.url, &observer.token);
    thread::spawn(move || server::serve(accounts.with_space(space), &address, None));
    let start = Instant::now();
    while observer.server.devices().is_err() {
        assert!(start.elapsed() < LONG, "the server does not start");
        thread::sleep(Duration::from_millis(10));
    }
    computer.start();

    let mut large = vec![0; 30_000_000];
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"large");
    hasher.finalize_xof().fill(&mut large);
    fs::write(computer.path("large"), large).unwrap();
    let result = computer.device.as_mut().unwrap().sync();
    assert!(
        matches!(result, Err(Error::Refused(Refusal::Full))),
        "{result:?}"
    );
    let taken = size(&accounts_folder) - there;
    // Half of what was free, and more than what is left between two chunks.
    let small = "small ".repeat(800_000);
    computer.write("small", &small);
    let _ = computer.device.as_mut().unwrap().sync();
    let problems = computer.device.as_ref().unwrap().problems();
    assert!(
        observer.has(&small),
        "{taken} bytes are taken by a file that is not there: {problems:?}"
    );
}

/// Whether `d/large` is sent although `change` happens to the synced folder meanwhile.
#[cfg(target_os = "macos")]
fn is_sent_despite(
    change: fn(&Path),
    process: &Process,
    folder: &Path,
    first: &mut Computer,
) -> bool {
    let mut rng = Rand64::new(1);
    let numbers = iter::repeat_with(|| rng.rand_u64().to_le_bytes());
    let bytes: Vec<u8> = numbers.take(4 << 20).flatten().collect();
    fs::write(first.path("d/large"), bytes).unwrap();
    let synced = first.path("");
    let entries = |path: &Path| fs::read_dir(path).unwrap().map(|it| it.unwrap().path());
    let account = entries(&folder.join("server")).find(|path| path.is_dir());
    let account = account.unwrap();
    let count = || {
        let folders = entries(&account).filter(|path| path.file_name().unwrap().len() == 2);
        folders
            .map(|folder| entries(&folder).count())
            .sum::<usize>()
    };
    let before = count();
    thread::scope(|scope| {
        scope.spawn(|| {
            while count() == before {
                thread::yield_now();
            }
            change(&synced);
        });
        first.sync();
    });
    let journal = Observer::new(process).journal();
    let is_large = |op: &Op| matches!(op, Op::Create { name, .. } if name == "large");
    journal.iter().any(is_large)
}

#[cfg(target_os = "macos")]
fn write_rule(synced: &Path) {
    fs::write(synced.join("d/.laguneignore"), "large\n").unwrap();
}

/// All ways in which it can arrive, also after a flush of the events has failed.
#[cfg(target_os = "macos")]
#[test]
fn a_rule_during_an_upload_counts_however_it_arrives() {
    let cases: [(&str, bool, fn(&Path)); 6] = [
        ("nothing", true, |_| {}),
        ("written", false, write_rule),
        ("in a folder with an older date", false, |synced| {
            write_rule(synced);
            set_date(&synced.join("d"), 2000);
        }),
        ("in a folder that moves", false, |synced| {
            write_rule(synced);
            fs::rename(synced.join("d"), synced.join("e")).unwrap();
        }),
        ("in the folder above", false, |synced| {
            fs::write(synced.join("prepared"), "d/large\n").unwrap();
            fs::rename(synced.join("prepared"), synced.join(".gitignore")).unwrap();
        }),
        ("as long and as old as before", false, |synced| {
            let [rules, date] = ["d/.cloudignore", "date"].map(|name| synced.join(name));
            let [rules, date] = [&rules, &date].map(|path| path.to_str().unwrap());
            run("touch", &["-r", rules, date]);
            fs::write(rules, "large\n").unwrap();
            run("touch", &["-r", date, rules]);
        }),
    ];
    for has_events in [true, false] {
        for (case, expected, change) in cases {
            let (process, folder) = start("rule-during-upload");
            let mut first = Computer::new(&process, &folder, "first");
            fs::create_dir(first.path("d")).unwrap();
            first.write("d/.cloudignore", "other\n");
            first.sync();
            let unfinished = first.path(".cloud-unfinished");
            if !has_events {
                set_mode(&unfinished, 0o500);
            }
            let is_sent = is_sent_despite(change, &process, &folder, &mut first);
            set_mode(&unfinished, 0o700);
            assert_eq!(is_sent, expected, "{case}, with events: {has_events}");
        }
    }
}

/// The event about the rule comes later than the flush.
#[cfg(target_os = "macos")]
#[test]
fn a_rule_during_an_upload_counts_with_a_late_event() {
    const NAME: &str = "a_rule_during_an_upload_counts_with_a_late_event";
    if env::var_os("LAGUNE_SILENT").is_none() {
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", NAME])
            .env("LAGUNE_SILENT", ".laguneignore");
        let output = command.output().unwrap();
        let told = String::from_utf8_lossy(&output.stdout);
        assert!(told.contains("1 passed; 0 failed"), "{told}");
        return;
    }
    let (process, folder) = start("late-rule");
    let mut first = Computer::new(&process, &folder, "first");
    fs::create_dir(first.path("d")).unwrap();
    first.sync();
    let is_sent = is_sent_despite(write_rule, &process, &folder, &mut first);
    assert!(!is_sent, "it was sent although the rule was there before");
}

/// The disk goes back to an older state, for example from the image of a backup, but what the device knows is
/// on another disk. Its files get numbers that others had since.
#[cfg(target_os = "macos")]
#[test]
fn a_disk_that_went_back_sends_nothing_that_is_ignored() {
    let (process, folder) = start("old-disk");
    let synced = folder.join("first/synced");
    fs::create_dir_all(&synced).unwrap();
    let image = mountable(&folder);
    let backup = folder.join("backup.dmg");
    mount(&image, &synced);
    let mut first = Computer::new(&process, &folder, "first");
    first.write(".gitignore", ".env\n");
    first.sync();
    first.device = None;
    unmount(&synced);
    fs::copy(&image, &backup).unwrap();
    mount(&image, &synced);
    first.start();
    let date = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    for number in 0..100 {
        let name = format!("notes {number}");
        first.write(&name, "notes");
        set_created(&first.path(&name), date);
    }
    first.sync();
    first.device = None;
    unmount(&synced);
    fs::copy(&backup, &image).unwrap();
    mount(&image, &synced);
    first.start();
    for number in 0..30 {
        fs::create_dir_all(first.path(&number.to_string())).unwrap();
        let name = format!("{number}/.env");
        first.write(&name, "notes");
        match number % 3 {
            0 => {}
            1 => set_created(&first.path(&name), date + Duration::from_millis(1)),
            _ => set_created(&first.path(&name), date - Duration::from_secs(1)),
        }
    }
    first.sync();
    // Until now, what is in them would not have shown that they are taken for the old ones.
    for number in 0..30 {
        first.write(&format!("{number}/.env"), &format!("secret {number}"));
    }
    first.sync();
    first.device = None;
    unmount(&synced);
    let observer = Observer::new(&process);
    let sent = (0..30).filter(|number| observer.has(&format!("secret {number}")));
    assert_eq!(sent.count(), 0);
}

/// It was there before the rule, so it stays synced. That does not end if an old copy of its date moves with it.
#[test]
fn what_was_synced_before_its_rule_stays_on_the_others() {
    for bytes in ["secret", "edited"] {
        let (process, folder) = start("before-its-rule");
        let [mut first, mut second] =
            ["first", "second"].map(|name| Computer::new(&process, &folder, name));
        fs::create_dir(first.path("d")).unwrap();
        first.write("x.env", "secret");
        first.sync();
        first.write(".gitignore", "*.env\n");
        first.sync();
        set_date(&first.path("x.env"), 2000);
        fs::rename(first.path("x.env"), first.path("d/x.env")).unwrap();
        first.write("d/x.env", bytes);
        first.sync();
        second.sync();
        assert_eq!(second.files()["d/x.env"].as_deref(), Some(bytes));
    }
}

/// If that happened before a restart, the disk may also have gone back, so it counts as another file.
#[cfg(target_os = "macos")]
#[test]
fn what_was_synced_before_its_rule_is_still_on_the_server_after_a_restart() {
    let (process, folder) = start("before-its-rule-and-a-restart");
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(&process, &folder, name));
    fs::create_dir(first.path("d")).unwrap();
    first.write("x.env", "secret");
    first.sync();
    first.write(".gitignore", "*.env\n");
    first.sync();
    second.sync();
    first.device = None;
    set_date(&first.path("x.env"), 2000);
    fs::rename(first.path("x.env"), first.path("d/x.env")).unwrap();
    first.start();
    first.sync();
    second.sync();
    assert!(first.path("d/x.env").exists());
    assert!(second.files().keys().eq([".gitignore", "d"]));
    let server = Remote::new(&process.url(), &second.token);
    let deleted = server.deleted().unwrap();
    let [file] = &deleted[..] else {
        panic!("{deleted:?}");
    };
    server.restore(&file.path, file.version).unwrap();
    second.sync();
    assert_eq!(second.files()["x.env"].as_deref(), Some("secret"));
}

/// Programs do that when they unpack or copy something, and then the file was created earlier too.
#[cfg(target_os = "macos")]
#[test]
fn an_older_date_deletes_nothing_on_the_others() {
    let (process, folder) = start("older-date");
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(&process, &folder, name));
    fs::create_dir(first.path("d")).unwrap();
    for name in ["d/x", "a", "b"] {
        first.write(name, name);
    }
    first.sync();
    second.sync();
    let observer = Observer::new(&process);
    let journal = observer.journal();
    let touch = |computer: &Computer, year| {
        for name in ["d/x", "d", "a", "b"] {
            set_date(&computer.path(name), year);
        }
    };
    touch(&first, 2010);
    first.sync();
    first.device = None;
    touch(&first, 2009);
    first.start();
    first.sync();
    assert_eq!(observer.journal(), journal);

    // Older versions stay with a file only as long as it is the same one.
    first.write("a", "new");
    touch(&first, 2008);
    first.sync();
    let ops = observer.journal().split_off(journal.len());
    assert!(matches!(&ops[..], [Op::Edit { .. }]), "{ops:?}");

    // Also if it moves at the same time.
    touch(&first, 2007);
    fs::rename(first.path("d"), first.path("e")).unwrap();
    fs::rename(first.path("b"), first.path("e/c")).unwrap();
    first.sync();
    second.sync();
    let is_move = |op: &Op| matches!(op, Op::Move { .. });
    assert!(observer.journal()[journal.len() + 1..].iter().all(is_move));
    let files = [("a", "new"), ("e/c", "b"), ("e/x", "d/x")];
    let files = files.map(|(path, bytes)| (path.to_string(), Some(bytes.to_string())));
    let mut files = BTreeMap::from(files);
    files.insert("e".into(), None);
    assert_eq!([first.files(), second.files()], [files.clone(), files]);
}

/// The Finder writes one into every folder that its user opens.
#[cfg(target_os = "macos")]
#[test]
fn a_deleted_folder_goes_away_although_the_finder_was_there() {
    let (process, folder) = start("finder-folder");
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(&process, &folder, name));
    for name in ["d", "e"] {
        fs::create_dir(first.path(name)).unwrap();
        first.write(&format!("{name}/x"), "x");
    }
    first.sync();
    second.sync();
    second.write("d/.DS_Store", "finder");
    second.write("e/.DS_Store", "finder");
    second.write("e/.gitignore", "mine\n");
    second.write("e/mine", "mine");
    second.sync();
    for name in ["d", "e"] {
        fs::remove_dir_all(first.path(name)).unwrap();
    }
    first.sync();
    second.sync();
    assert!(!second.path("d").exists());
    assert!(second.path("e/mine").exists());
}

/// Such as Linux, where these are files like any other.
#[cfg(target_os = "macos")]
#[test]
fn what_the_finder_wrote_on_the_server_stays_there() {
    let (process, folder) = start("finder-server");
    let [mut first, mut second] =
        ["first", "second"].map(|name| Computer::new(&process, &folder, name));
    fs::create_dir(first.path("d")).unwrap();
    first.write("d/x", "x");
    first.sync();
    second.sync();
    let observer = Observer::new(&process);
    let journal = observer.journal();
    let is_folder = |op: &&Op| matches!(op, Op::Create { name, .. } if name == "d");
    let d = journal.iter().find(is_folder).unwrap().id();
    observer.create(1, d.0, ".DS_Store", Some("linux"));
    observer.create(2, 0, "new", None);
    observer.create(3, 2, ".DS_Store", Some("linux"));
    first.write("d/.DS_Store", "first");
    second.write("d/.DS_Store", "second");
    let journal = observer.journal();
    for _ in 0..2 {
        first.sync();
        second.sync();
        first.start();
    }
    first.sync();
    assert_eq!(observer.journal(), journal);
    let files = first.files();
    assert!(files.keys().eq(["d", "d/.DS_Store", "d/x", "new"]));
    assert_eq!(files["d/.DS_Store"].as_deref(), Some("first"));

    // It is nobody else's reason to keep the folder.
    fs::remove_dir_all(first.path("d")).unwrap();
    first.sync();
    second.sync();
    assert!(!second.path("d").exists());

    observer.send(vec![Op::Move {
        id: FileId(3),
        parent: FileId(2),
        name: "text".into(),
    }]);
    first.sync();
    assert_eq!(fs::read(first.path("new/text")).unwrap(), b"linux");
}

/// Whatever happens to the folder in which they are, and also if the server was restored from a backup.
#[cfg(target_os = "macos")]
#[test]
fn files_of_the_finder_on_the_server_are_never_deleted() {
    let (process, folder) = start("finder-restored");
    let mut server = Restorable::new(process, &folder);
    let mut computers =
        ["first", "second"].map(|name| Computer::new(server.process(), &folder, name));
    let sync = |computers: &mut [Computer; 2]| {
        for computer in computers {
            computer.sync_after_restart().unwrap();
            computer.start();
            computer.sync_after_restart().unwrap();
        }
    };
    let observer = Observer::new(server.process());
    observer.create(1, 0, "d", None);
    observer.create(2, 1, "x", Some("x"));
    observer.create(3, 1, ".DS_Store", Some("linux"));
    observer.create(4, 0, "Icon\r", Some("linux"));
    sync(&mut computers);
    server.back_up();
    let observer = Observer::new(server.process());
    observer.create(5, 0, ".DS_Store", Some("linux"));
    sync(&mut computers);
    fs::rename(computers[0].path("d"), computers[0].path("g")).unwrap();
    sync(&mut computers);
    let is_deletion = |op: &Op| matches!(op, Op::Delete { .. });
    assert!(!observer.journal().iter().any(is_deletion));
    server.restore();
    for _ in 0..2 {
        sync(&mut computers);
    }
    let journal = Observer::new(server.process()).journal();
    assert!(!journal.iter().any(is_deletion));
    for computer in &computers {
        let files = computer.files();
        assert!(files.keys().eq(["g", "g/x"]), "{files:?}");
    }
}

/// On Linux that is possible, and something else can get the old name there.
#[cfg(target_os = "macos")]
#[test]
fn what_others_name_like_a_file_of_the_finder_makes_room() {
    let (process, folder) = start("finder-name");
    let mut first = Computer::new(&process, &folder, "first");
    let observer = Observer::new(&process);
    observer.create(1, 0, "text", Some("old"));
    observer.create(2, 0, "edited", Some("old"));
    observer.create(3, 0, "d", None);
    observer.create(4, 3, "x", Some("x"));
    first.sync();
    first.write("edited", "mine");
    observer.create(5, 0, "e", None);
    let moves = [(1, 0, ".DS_Store"), (2, 5, ".DS_Store"), (3, 0, "Icon\r")];
    let moves = moves.map(|(id, parent, name)| Op::Move {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
    });
    observer.send(moves.into());
    observer.create(6, 0, "text", Some("new"));
    observer.create(7, 0, "edited", Some("new"));
    for _ in 0..2 {
        first.sync();
        first.start();
    }
    let mut files = first.files();
    assert_eq!(files.remove("text").flatten().as_deref(), Some("new"));
    let is_edited = |path: &String, _: &mut Option<String>| path.starts_with("edited");
    let edited = files.extract_if(.., is_edited);
    let edited: BTreeSet<_> = edited.filter_map(|(_, bytes)| bytes).collect();
    assert!(edited.iter().eq(["mine", "new"]), "{edited:?}");
    assert!(files.keys().eq(["Icon\r", "Icon\r/x", "e"]), "{files:?}");
    // The server still has what others gave these names, as they left it.
    let is_change = |op: &Op| matches!(op, Op::Delete { .. } | Op::Edit { .. });
    assert!(!observer.journal().iter().any(is_change));
}
