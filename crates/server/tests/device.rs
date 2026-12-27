//! Real devices, each with its own folder, and the real server.

mod common;

use std::{
    cell::Cell,
    collections::BTreeMap,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use blake3::Hash;
use client::{Device, Error, Pace, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{Content, Op};
use oorandom::Rand64;
use protocol::{Cursor, Refusal};
use server::Server;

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
        let mut device = self.device.take().unwrap();
        let (sender, syncs) = mpsc::channel();
        let running = thread::spawn(move || {
            device.keep_synced(&pace, &mut |_, result| {
                if result.is_some() {
                    let _ = sender.send(());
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
        let ask = || {
            self.requests.update(|number| number + 1);
            let number = self.requests.get();
            self.server.sync(number, Cursor::START, &Vec::new())
        };
        // See `Computer::sync_after_restart`.
        let entries = ask().or_else(|_| ask());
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
    let mut device = Device::open(&state, &synced, server, second.number).unwrap();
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
