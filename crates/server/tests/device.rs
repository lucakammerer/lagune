//! Real devices, each with its own folder, and the real server.

mod common;

use std::{
    cell::Cell,
    collections::BTreeMap,
    fs::{self, File},
    io::{self, ErrorKind, Write},
    os::unix::fs::PermissionsExt,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use blake3::Hash;
use client::{Device, Error, Pace, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{Content, Op};
use oorandom::Rand64;
use protocol::Refusal;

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
        Device::open(&state, &synced, server, self.number)
    }

    fn sync(&mut self) {
        self.device.as_mut().unwrap().sync().unwrap();
    }

    /// Calls `check` while the device runs, with a message for every sync. Then the device is
    /// revoked, which has to stop it.
    fn while_running(&mut self, pace: Pace, check: impl FnOnce(&Self, &Receiver<()>)) {
        let mut device = self.device.take().unwrap();
        let (sender, syncs) = mpsc::channel();
        let running = thread::spawn(move || {
            device.keep_synced(&pace, &mut |_| {
                let _ = sender.send(());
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
    let list = Command::new("find").arg(folder.join("server")).output();
    let list = String::from_utf8(list.unwrap().stdout).unwrap();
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

/// It only changes the index, and nobody watches the folder `.git`.
#[test]
fn a_running_device_notices_what_git_tracks_from_now_on() {
    let (process, folder) = start("git-add");
    let observer = Observer::new(&process);
    let mut first = Computer::new(&process, &folder, "first");
    let path = first.path("");
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        let status = command.arg("-C").arg(&path).args(args).status();
        assert!(status.unwrap().success());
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
