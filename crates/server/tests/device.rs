//! Real devices, each with its own folder, and the real server.

mod common;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

use client::{Device, Error, Remote};
use common::{PASSWORD, Process, STARTING, create_account, empty_folder, spawn};
use engine::Op;
use oorandom::Rand64;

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
        // Otherwise a new process may still have a copy of the lock from the last time.
        let _starting = STARTING.lock();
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

/// A server with an account for a test, and the folder for its devices.
fn start(test: &str) -> (Process, PathBuf) {
    let folder = empty_folder(test);
    let server = folder.join("server");
    fs::create_dir(&server).unwrap();
    create_account(&server, "ada");
    (Process::start(&server), folder)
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
    let status = spawn(Command::new(program).args(args)).wait();
    assert!(status.unwrap().success(), "{program} {args:?}");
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

/// Whether this is the process in which the test `name` should happen: one that may mount something,
/// which nobody else sees. If not, runs it in such a process.
fn may_mount(name: &str) -> bool {
    const INNER: &str = "DEVICE_TEST_INNER";
    if env::var_os(INNER).is_some() {
        return true;
    }
    // Only root needs no user namespace for that, and not every system allows one.
    let is_possible = |flags: &&str| {
        let mut command = Command::new("unshare");
        command.args([*flags, "true"]).stderr(Stdio::null());
        spawn(&mut command).wait().unwrap().success()
    };
    let Some(flags) = ["-m", "-Urm"].into_iter().find(is_possible) else {
        println!("{name} is skipped, because this user may not mount anything");
        return false;
    };
    let test = env::current_exe().unwrap();
    let mut command = Command::new("unshare");
    command.arg(flags).arg(test);
    command.args(["--exact", name, "--nocapture"]);
    let status = spawn(command.env(INNER, "1")).wait();
    assert!(status.unwrap().success());
    false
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
    let [photos, elsewhere] = [first.path("photos"), folder.join("elsewhere")];
    fs::create_dir(&photos).unwrap();
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("x"), "x").unwrap();
    let [photos, elsewhere] = [&photos, &elsewhere].map(|path| path.to_str().unwrap());
    run("mount", &["--bind", elsewhere, photos]);
    first.sync();

    first.device = None;
    run("umount", &[photos]);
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
    let [photos, elsewhere] = [first.path("photos"), folder.join("elsewhere")];
    fs::create_dir(&photos).unwrap();
    fs::create_dir(&elsewhere).unwrap();
    first.write("photos/x", "x");
    fs::write(elsewhere.join("y"), "y").unwrap();
    first.sync();
    let observer = Observer::new(&process);
    let journal = observer.journal();

    first.device = None;
    let [photos, elsewhere] = [&photos, &elsewhere].map(|path| path.to_str().unwrap());
    run("mount", &["--bind", elsewhere, photos]);
    for _ in 0..2 {
        first.start();
        sync_all_but("photos", &mut first);
    }
    assert_eq!(observer.journal(), journal);
    run("umount", &[photos]);
    first.sync();
    assert_eq!(observer.journal(), journal);
}

/// The same folder is mounted in two places, for example for two containers, and only one of these was
/// synced before. The scan sees the other one first.
#[test]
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

/// The disk of the computer is restored from a backup, or what the device stored is lost. The server
/// still has what this device did since. Its user never deleted that.
#[test]
fn a_device_that_forgot_what_it_did_deletes_nothing() {
    let (process, folder) = start("forgotten");
    let mut second = Computer::new(&process, &folder, "second");
    for has_backup in [true, false] {
        let mut first = Computer::new(&process, &folder, &format!("first {has_backup}"));
        let [state, backup] = ["state", "backup"].map(|name| first.folder.join(name));
        first.write("old", "old");
        first.sync();
        first.device = None;
        fs::copy(&state, &backup).unwrap();
        first.start();
        first.write("new", "new");
        first.sync();
        second.sync();
        let files = second.files();

        first.device = None;
        fs::remove_file(first.path("new")).unwrap();
        if has_backup {
            fs::copy(&backup, &state).unwrap();
        } else {
            fs::remove_file(&state).unwrap();
            fs::remove_file(first.path("old")).unwrap();
        }
        // However often it tries.
        for _ in 0..10 {
            first.start();
            let result = first.device.as_mut().unwrap().sync();
            assert!(matches!(result, Err(Error::Disk(_))), "{result:?}");
        }
        second.sync();
        assert_eq!(second.files(), files);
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

/// Its name in the tree looks like that of the other folder, but on the disk both have a place.
#[test]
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
    let [photos, elsewhere] = [first.path("photos"), folder.join("elsewhere")];
    for path in [&photos, &elsewhere, &second.path("photos")] {
        fs::create_dir(path).unwrap();
    }
    let photos = photos.to_str().unwrap();
    run("mount", &["--bind", elsewhere.to_str().unwrap(), photos]);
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
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    run("umount", &[photos]);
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
    let path = disk.to_str().unwrap();
    let mount = || run("mount", &["-t", "tmpfs", "none", path]);
    mount();
    first.write("moved", "1");
    first.sync();
    run("umount", &[path]);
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
    run("umount", &[path]);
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
