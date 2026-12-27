//! The real program on two computers, and the real server in a process of its own.

use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    mem,
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

use client::Remote;
use engine::Content;
use protocol::Batch;
use server::Accounts;

const PASSWORD: &str = "Ä password";
/// Set in the process that is the server: its folder and its address.
const FOLDER: &str = "CLI_TEST_FOLDER";
const ADDRESS: &str = "CLI_TEST_ADDRESS";

/// Not a test, but what [`start_server`] runs. The program of the server is in another crate, so nobody
/// says where it is.
#[test]
fn server() {
    if let Some(folder) = env::var_os(FOLDER) {
        let accounts = Accounts::open(folder.as_ref()).unwrap();
        server::serve(accounts, &env::var(ADDRESS).unwrap()).unwrap();
    }
}

/// Ends with `kill -9`.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        self.0.wait().unwrap();
    }
}

/// Returns the address too, because with port 0 the system chooses one.
fn start_server(folder: &Path, address: &str) -> (Process, String) {
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "server", "--nocapture"])
        .env(FOLDER, folder)
        .env(ADDRESS, address)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let process = Process(child);
    let mut lines = lines.map(Result::unwrap);
    let address = lines.find_map(|line| Some(line.split_once("listening on ")?.1.to_owned()));
    // After a minute the test program says that this test is slow, and ends if nobody reads that.
    thread::spawn(move || lines.for_each(drop));
    (process, address.expect("the server started"))
}

/// The way to the server.
struct Line {
    address: String,
    /// How many bytes went through it, in both directions.
    passed: Arc<AtomicUsize>,
    /// It stops when so many have.
    limit: Arc<AtomicUsize>,
}

impl Line {
    fn new(server: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let line = Self {
            address: listener.local_addr().unwrap().to_string(),
            passed: Arc::new(AtomicUsize::new(0)),
            limit: Arc::new(AtomicUsize::new(usize::MAX)),
        };
        let (passed, limit) = (line.passed.clone(), line.limit.clone());
        let server = server.to_owned();
        thread::spawn(move || {
            for device in listener.incoming().map(Result::unwrap) {
                let server = TcpStream::connect(&server).unwrap();
                let back = (server.try_clone().unwrap(), device.try_clone().unwrap());
                for (from, to) in [(device, server), back] {
                    let (passed, limit) = (passed.clone(), limit.clone());
                    thread::spawn(move || carry(from, to, &passed, &limit));
                }
            }
        });
        line
    }

    fn passed(&self) -> usize {
        self.passed.load(Relaxed)
    }

    /// Waits until nothing is on its way any more, and says how much has passed.
    fn wait_for_silence(&self) -> usize {
        wait_until_still("the line is never silent", || self.passed())
    }
}

fn carry(mut from: TcpStream, mut to: TcpStream, passed: &AtomicUsize, limit: &AtomicUsize) {
    let mut buffer = [0; 10_000];
    while let Ok(len @ 1..) = from.read(&mut buffer) {
        passed.fetch_add(len, Relaxed);
        while passed.load(Relaxed) > limit.load(Relaxed) {
            thread::sleep(Duration::from_millis(5));
        }
        if to.write_all(&buffer[..len]).is_err() {
            break;
        }
    }
    let _ = to.shutdown(Shutdown::Both);
}

struct Computer {
    folder: PathBuf,
}

impl Computer {
    fn new(folder: &Path, name: &str) -> Self {
        let folder = folder.join(name);
        fs::create_dir_all(folder.join("synced")).unwrap();
        Self { folder }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_client"));
        command.env("XDG_STATE_HOME", self.folder.join("state"));
        command
    }

    fn login(&self, url: &str, password: &str) -> Output {
        let mut command = self.command();
        command.args(["login", url, "ada", "a computer"]);
        let mut child = command
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // It may refuse before it reads this.
        let _ = writeln!(child.stdin.take().unwrap(), "{password}");
        child.wait_with_output().unwrap()
    }

    /// What it says goes to a file, so that it never waits for somebody who reads it.
    fn sync(&self) -> Process {
        let said = fs::File::options()
            .create(true)
            .append(true)
            .open(self.folder.join("said"))
            .unwrap();
        let mut command = self.command();
        command.arg("sync").arg(self.path(""));
        Process(command.stderr(said).spawn().unwrap())
    }

    fn status(&self) -> String {
        let output = self.command().arg("status").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn run(&self, what: &str) {
        let output = self.command().arg(what).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    /// Waits until `status` has a line with all of `parts`.
    fn wait_for_status(&self, parts: &[&str]) {
        let is_it = |line: &str| parts.iter().all(|part| line.contains(part));
        let start = Instant::now();
        loop {
            let status = self.status();
            if status.lines().any(is_it) {
                return;
            }
            let is_late = start.elapsed() > Duration::from_secs(60);
            assert!(!is_late, "nothing says {parts:?}: {status}");
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.folder.join("synced").join(path)
    }

    fn write(&self, path: &str, bytes: &str) {
        fs::write(self.path(path), bytes).unwrap();
    }

    /// The files in the folder itself.
    fn files(&self) -> BTreeMap<String, String> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(self.path("")).unwrap().map(Result::unwrap) {
            // It may be gone by now, or be a folder.
            if let Ok(bytes) = fs::read_to_string(entry.path()) {
                files.insert(entry.file_name().into_string().unwrap(), bytes);
            }
        }
        files
    }
}

fn wait_until(problem: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < Duration::from_secs(60), "{problem}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// Until it stays the same for a second.
fn wait_until_still(problem: &str, mut count: impl FnMut() -> usize) -> usize {
    let mut before = count();
    wait_until(problem, || {
        thread::sleep(Duration::from_secs(1));
        let now = count();
        now == mem::replace(&mut before, now)
    });
    before
}

fn wait_for(computers: [&Computer; 2], expected: &[(&str, &str)]) {
    let expected = expected
        .iter()
        .map(|&(name, bytes)| (name.into(), bytes.into()));
    let expected: BTreeMap<String, String> = expected.collect();
    let problem = format!("not both have {expected:?}");
    wait_until(&problem, || {
        computers
            .iter()
            .all(|computer| computer.files() == expected)
    });
}

/// The folder of a test, and a server with an account and its address.
fn start(test: &str) -> (PathBuf, Process, String) {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&folder);
    let server = folder.join("server");
    fs::create_dir_all(&server).unwrap();
    let accounts = Accounts::open(&server).unwrap();
    accounts.create("ada", PASSWORD).unwrap();
    drop(accounts);
    let (process, address) = start_server(&server, "127.0.0.1:0");
    (folder, process, address)
}

#[test]
fn two_computers_have_the_same_files_while_the_program_runs() {
    let (folder, process, address) = start("cli");
    // As a user copies it from the browser.
    let url = format!("http://{address}/");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));

    // Without a login there is nothing to sync with.
    assert!(!laptop.sync().0.wait().unwrap().success());
    let output = laptop.login(&url, "wrong");
    assert!(!output.status.success());
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.contains("password"), "{message}");
    for computer in [&laptop, &desktop] {
        let output = computer.login(&url, PASSWORD);
        assert!(output.status.success(), "{output:?}");
        // Whoever has the token can read and delete all files.
        for entry in fs::read_dir(computer.folder.join("state")).unwrap() {
            let mode = entry.unwrap().metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
    }

    laptop.write("a", "from the laptop");
    desktop.write("b", "from the desktop");
    let synced_by_laptop = laptop.sync();
    let synced_by_desktop = desktop.sync();
    let both = [&laptop, &desktop];
    wait_for(both, &[("a", "from the laptop"), ("b", "from the desktop")]);
    // A second login would forget what is synced, and then every file would look new.
    assert!(!laptop.login(&url, PASSWORD).status.success());

    // Both users change something at the same time, and then the server is away for a while.
    laptop.write("b", "edited");
    fs::rename(desktop.path("a"), desktop.path("moved")).unwrap();
    wait_for(both, &[("b", "edited"), ("moved", "from the laptop")]);
    drop(process);
    laptop.write("c", "without a server");
    let said = laptop.folder.join("said");
    wait_until("the laptop does not say why", || {
        fs::read_to_string(&said)
            .unwrap()
            .contains("no valid answer")
    });
    let _process = start_server(&folder.join("server"), &address);
    let c = ("c", "without a server");
    wait_for(both, &[("b", "edited"), c, ("moved", "from the laptop")]);

    // One is killed. Its user and the other one go on.
    drop(synced_by_desktop);
    desktop.write("b", "on the desktop");
    fs::remove_file(desktop.path("moved")).unwrap();
    laptop.write("b", "on the laptop");
    let content = Content(blake3::hash(b"on the laptop").into());
    let (_, token) = client::login(url.trim_end_matches('/'), "ada", PASSWORD, "observer").unwrap();
    let observer = Remote::new(url.trim_end_matches('/'), &token);
    let mut requests = 1..;
    let mut journal = || {
        let number = requests.next().unwrap();
        observer.sync(number, 0, &Batch::new()).unwrap()
    };
    wait_until("the laptop sends nothing", || {
        journal()
            .iter()
            .any(|(_, op)| op.content() == Some(content))
    });
    let _synced_by_desktop = desktop.sync();
    let conflict = ("b (conflict)", "on the desktop");
    wait_for(both, &[("b", "on the laptop"), conflict, c]);
    drop(synced_by_laptop);
}

/// Whatever is on one computer only, its user finds out there, with the reason.
#[test]
fn status_names_what_is_not_synced_and_why() {
    let (folder, _process, address) = start("cli-status");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for computer in [&laptop, &desktop] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    laptop.wait_for_status(&["not running"]);
    for name in ["project", "logs", "locked"] {
        fs::create_dir(laptop.path(name)).unwrap();
    }
    let mut git = Command::new("git");
    git.args(["init", "--quiet"]).arg(laptop.path("project"));
    assert!(git.status().unwrap().success());
    laptop.write("project/.gitignore", ".env\n");
    laptop.write("project/.env", "secret");
    laptop.write("logs/.gitignore", "*.log\n");
    symlink("project", laptop.path("link")).unwrap();
    laptop.write("private", "private");
    let allow = |path: PathBuf, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    allow(laptop.path("private"), 0);
    let on_laptop = laptop.sync();
    laptop.wait_for_status(&["is running"]);
    laptop.wait_for_status(&["Everything is synced", "except"]);
    laptop.wait_for_status(&["\"project/.git\"", "commits"]);
    laptop.wait_for_status(&["\"project/.env\"", "rule"]);
    laptop.wait_for_status(&["\"link\"", "symbolic link"]);
    laptop.wait_for_status(&["\"private\"", "permission denied"]);
    let lines = laptop.status().lines().count();
    assert_eq!(lines, 6, "{}", laptop.status());

    // On the other one, nothing is left out until its user has something of their own.
    let on_desktop = desktop.sync();
    desktop.wait_for_status(&["Everything is synced."]);
    desktop.write("logs/x.log", "x");
    desktop.wait_for_status(&["\"logs/x.log\"", "a rule"]);
    fs::remove_file(laptop.path("logs/.gitignore")).unwrap();
    desktop.wait_for_status(&["\"logs/x.log\"", "no rule"]);
    // Also when nothing has happened in that folder for a while.
    for bytes in ["1", "2"] {
        desktop.write("logs too", bytes);
        let is_there = || fs::read_to_string(laptop.path("logs too")).is_ok_and(|it| it == bytes);
        wait_until("it is not synced", is_there);
    }
    desktop.wait_for_status(&["\"logs/x.log\"", "no rule"]);
    // Does what it says there.
    fs::rename(desktop.path("logs/x.log"), desktop.path("logs/y.log")).unwrap();
    wait_until("it is not synced", || laptop.path("logs/y.log").exists());
    desktop.wait_for_status(&["Everything is synced."]);

    // Everything that is not possible, not only the first.
    allow(desktop.path("locked"), 0o500);
    fs::create_dir(laptop.path("locked/new")).unwrap();
    laptop.write("locked/new/within", "1");
    laptop.write("locked/other", "2");
    desktop.wait_for_status(&["Not everything is synced"]);
    desktop.wait_for_status(&["\"locked/new\"", "Permission denied"]);
    desktop.wait_for_status(&["\"locked/new/within\"", "waits"]);
    desktop.wait_for_status(&["\"locked/other\"", "Permission denied"]);
    allow(desktop.path("locked"), 0o700);
    desktop.wait_for_status(&["Everything is synced."]);

    // What it says is about one process, and that may have ended.
    assert!(!desktop.sync().0.wait().unwrap().success());
    drop(on_desktop);
    desktop.wait_for_status(&["not running"]);
    drop(on_laptop);
    laptop.wait_for_status(&["\"project/.env\"", "a rule"]);
}

/// The first sync can take hours.
#[test]
fn status_never_says_that_all_is_synced_too_early() {
    let (folder, _process, address) = start("cli-progress");
    let laptop = Computer::new(&folder, "laptop");
    let login = laptop.login(&format!("http://{address}"), PASSWORD);
    assert!(login.status.success());
    for number in 0..500 {
        laptop.write(&number.to_string(), &number.to_string());
    }
    let running = laptop.sync();
    laptop.wait_for_status(&["Changes left: "]);
    drop(running);
    let status = laptop.status();
    assert!(!status.contains("Everything"), "{status}");
    let _running = laptop.sync();
    laptop.wait_for_status(&["Everything is synced."]);
}

/// Whoever is on a slow or expensive line, or needs the folder to stay as it is for a while.
#[test]
fn a_paused_device_sends_and_changes_nothing_until_it_goes_on() {
    let (folder, _process, address) = start("cli-pause");
    let line = Line::new(&address);
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    let to_laptop = format!("http://{}", line.address);
    for (computer, url) in [
        (&laptop, to_laptop),
        (&desktop, format!("http://{address}")),
    ] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    let both = [&laptop, &desktop];
    laptop.write("a", "1");
    let _on_desktop = desktop.sync();
    let on_laptop = laptop.sync();
    wait_for(both, &[("a", "1")]);
    laptop.wait_for_status(&["Everything is synced."]);

    // Nothing is on its way.
    laptop.run("pause");
    laptop.wait_for_status(&["is running", "paused"]);
    let passed = line.wait_for_silence();
    desktop.write("b", "from the desktop");
    fs::remove_file(desktop.path("a")).unwrap();
    laptop.write("c", "from the laptop");
    // The desktop asks at least every 10 seconds, so whatever arrives does so by then.
    thread::sleep(Duration::from_secs(12));
    assert_eq!(line.passed(), passed);
    // It still says what it knew.
    laptop.wait_for_status(&["Everything is synced."]);
    drop(on_laptop);
    laptop.wait_for_status(&["not running", "paused"]);
    let on_laptop = laptop.sync();
    laptop.wait_for_status(&["is running", "paused"]);
    assert_eq!(line.wait_for_silence(), passed);
    let c = ("c", "from the laptop");
    wait_for([&laptop; 2], &[("a", "1"), c]);
    wait_for([&desktop; 2], &[("b", "from the desktop")]);
    laptop.run("resume");
    wait_for(both, &[("b", "from the desktop"), c]);
    assert!(!laptop.status().contains("paused"));

    // In the middle of a large file, and in its only chunk if it is small.
    let mut on_laptop = Some(on_laptop);
    let ways = [(&laptop, &desktop), (&desktop, &laptop)];
    let cases = [16_000_000, 200_000].map(|size| ways.map(|way| (size, way)));
    for (number, (size, (from, to))) in cases.into_iter().flatten().enumerate() {
        let name = &format!("{number}.bin");
        let mut bytes = vec![0xff; size];
        blake3::Hasher::new()
            .update(name.as_bytes())
            .finalize_xof()
            .fill(&mut bytes);
        let limit = line.passed() + size / 4;
        line.limit.store(limit, Relaxed);
        fs::write(from.path(name), &bytes).unwrap();
        wait_until("it is not on its way", || line.passed() > limit);
        laptop.run("pause");
        line.limit.store(usize::MAX, Relaxed);
        let passed = line.wait_for_silence();
        // A chunk has 4 MiB at most.
        assert!(passed < limit + 5_000_000, "the rest was sent too");
        laptop.wait_for_status(&["Not everything is synced"]);
        laptop.write("c", name);
        // Only one can run.
        drop(on_laptop.take());
        on_laptop = Some(laptop.sync());
        assert_eq!(line.wait_for_silence(), passed);
        assert!(!to.path(name).exists());
        laptop.run("resume");
        let is_there = || fs::read(to.path(name)).is_ok_and(|there| there == bytes);
        wait_until("it is not synced", is_there);
        wait_until("the small file is not synced", || {
            fs::read(desktop.path("c")).is_ok_and(|there| there == name.as_bytes())
        });
    }
    laptop.wait_for_status(&["Everything is synced."]);
}

/// Not all changes need the server.
#[test]
fn a_pause_begins_between_two_changes_in_the_folder() {
    const FOLDERS: usize = 300;
    let (folder, _process, address) = start("cli-pause-folders");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for computer in [&laptop, &desktop] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    for number in 0..FOLDERS {
        fs::create_dir(desktop.path(&number.to_string())).unwrap();
    }
    let _on_desktop = desktop.sync();
    desktop.wait_for_status(&["Everything is synced."]);

    let count = || fs::read_dir(laptop.path("")).unwrap().count();
    let _on_laptop = laptop.sync();
    wait_until("it gets nothing", || count() > 10);
    laptop.run("pause");
    let paused = wait_until_still("it goes on", count);
    assert!(paused < FOLDERS, "it got everything");
    laptop.wait_for_status(&["Not everything is synced", "Changes left"]);
    laptop.run("resume");
    laptop.wait_for_status(&["Everything is synced."]);
    // One more for what is not finished.
    assert_eq!(count(), FOLDERS + 1);
}

/// A server and a computer that is logged in.
fn start_one(test: &str) -> (Process, String, Computer) {
    let (folder, process, address) = start(test);
    let url = format!("http://{address}");
    let computer = Computer::new(&folder, "computer");
    assert!(computer.login(&url, PASSWORD).status.success());
    (process, url, computer)
}

/// Asks the server until a file has these bytes.
fn wait_for_upload(url: &str, bytes: &str) {
    let content = Content(blake3::hash(bytes.as_bytes()).into());
    let (_, token) = client::login(url, "ada", PASSWORD, "observer").unwrap();
    let observer = Remote::new(url, &token);
    let mut requests = 1..;
    wait_until(&format!("nobody sends {bytes:?}"), || {
        let number = requests.next().unwrap();
        let journal = observer.sync(number, 0, &Batch::new()).unwrap();
        journal.iter().any(|(_, op)| op.content() == Some(content))
    });
}

/// The disk with its log is full, or the terminal in which it was started is closed.
#[test]
fn the_program_goes_on_if_it_cannot_say_anything() {
    let (_process, url, computer) = start_one("cli-full-log");
    let full = fs::File::options().write(true).open("/dev/full").unwrap();
    let mut command = computer.command();
    command.arg("sync").arg(computer.path("")).stderr(full);
    let mut running = Process(command.spawn().unwrap());
    computer.write("a", "first");
    wait_for_upload(&url, "first");
    // It says that everything is synced after that.
    computer.write("a", "second");
    wait_for_upload(&url, "second");
    thread::sleep(Duration::from_secs(1));
    assert_eq!(running.0.try_wait().unwrap(), None);
}

#[test]
fn a_second_program_says_that_one_is_running() {
    let (_process, url, computer) = start_one("cli-twice");
    let _running = computer.sync();
    computer.write("a", "first");
    wait_for_upload(&url, "first");
    let mut command = computer.command();
    let output = command.arg("sync").arg(computer.path("")).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.contains("running already"), "{message}");
}

/// The limit for the size of a file stands for a full disk.
#[test]
#[ignore = "it downloads the file again every 10 seconds"]
fn what_does_not_fit_is_not_downloaded_again_and_again() {
    let (_process, url, computer) = start_one("cli-does-not-fit");
    let other = Computer::new(&computer.folder, "other");
    assert!(other.login(&url, PASSWORD).status.success());
    let mut bytes = vec![0; 16 << 20];
    blake3::Hasher::new().finalize_xof().fill(&mut bytes);
    fs::write(other.path("large"), &bytes).unwrap();
    other.write("a", "sent after it");
    let _other = other.sync();
    let content = Content(blake3::hash(&bytes).into());
    let (_, token) = client::login(&url, "ada", PASSWORD, "observer").unwrap();
    let observer = Remote::new(&url, &token);
    wait_until("nobody sends the large file", || {
        observer.chunks(content).unwrap().is_some()
    });

    let program = computer.command();
    let mut command = Command::new("bash");
    // In KiB. The other files of the device are smaller.
    let script = "trap '' XFSZ; ulimit -f 12288; exec \"$@\"";
    command
        .args(["-c", script, "bash"])
        .arg(program.get_program());
    command.envs(
        program
            .get_envs()
            .filter_map(|(key, value)| Some((key, value?))),
    );
    command.arg("sync").arg(computer.path(""));
    let said = fs::File::create(computer.folder.join("said")).unwrap();
    let running = Process(command.stderr(said).spawn().unwrap());
    let said = || fs::read_to_string(computer.folder.join("said")).unwrap();
    wait_until("it fits", || said().contains("large"));
    // The system counts what it writes to files, but not what it gets from the server.
    let written = || {
        let io = fs::read_to_string(format!("/proc/{}/io", running.0.id())).unwrap();
        let count = io.lines().find_map(|line| line.strip_prefix("wchar: "));
        count.unwrap().parse::<u64>().unwrap()
    };
    let before = written();
    thread::sleep(Duration::from_secs(35));
    let again = written() - before;
    assert!(again < 12 << 20, "{} MiB more, {}", again >> 20, said());
}
