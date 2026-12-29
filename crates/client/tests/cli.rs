//! The real program on two computers, and the real server in a process of its own.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Read, Write},
    mem,
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc::{self, TryRecvError},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use client::Remote;
use engine::Content;
use protocol::{Batch, Cursor};
use rusqlite::Connection;
#[cfg(target_os = "macos")]
use rustix::fs::{XattrFlags, setxattr};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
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
        server::serve(accounts, &env::var(ADDRESS).unwrap(), None).unwrap();
    }
}

/// Ends with `kill -9`.
struct Process(Child);

impl Process {
    /// With [`Signal::STOP`] it does nothing until [`Signal::CONT`].
    fn signal(&self, signal: Signal) {
        kill_process(Pid::from_child(&self.0), signal).unwrap();
    }

    /// Lets it only work for a moment now and then until `work` is done, so that others come in between on
    /// any computer.
    fn slowed_during(&self, work: impl FnOnce()) {
        // This ends when `work` does, also if that panics.
        let (until_then, is_over) = mpsc::channel::<()>();
        thread::scope(|scope| {
            scope.spawn(move || {
                while is_over.try_recv() != Err(TryRecvError::Disconnected) {
                    self.signal(Signal::STOP);
                    thread::sleep(Duration::from_millis(10));
                    self.signal(Signal::CONT);
                    thread::sleep(Duration::from_millis(1));
                }
            });
            let _until_then = until_then;
            work();
        });
    }
}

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
        let mut command = Command::new(env!("CARGO_BIN_EXE_lagune"));
        command.env("XDG_STATE_HOME", self.folder.join("state"));
        // Only for macOS, and only builds for tests know it. `the_token_is_in_the_keychain` goes without it.
        command.env("LAGUNE_TOKEN_IN_FILE", "1");
        command
    }

    fn login(&self, url: &str, password: &str) -> Output {
        self.with_password(&["login", url, "ada", "a computer"], password)
    }

    fn with_password(&self, args: &[&str], password: &str) -> Output {
        let mut child = self
            .command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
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

    /// What it says to other programs.
    fn json(&self) -> Value {
        let mut command = self.command();
        let output = command.args(["status", "--json"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn status_file(&self) -> PathBuf {
        let state = fs::read_dir(self.folder.join("state/lagune")).unwrap();
        let mut files = state.map(|entry| entry.unwrap().path());
        let file = files.find(|path| path.extension().is_some_and(|it| it == "status"));
        file.unwrap()
    }

    fn wait_for_json(&self, problem: &str, is_it: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        wait_until(problem, || {
            last = self.json();
            is_it(&last)
        });
        last
    }

    fn plan(&self) -> String {
        let mut command = self.command();
        let output = command.arg("plan").arg(self.path("")).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn run(&self, what: &str) {
        let output = self.command().arg(what).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    /// The number of each version, the newest first, and what is said about it.
    fn versions(&self, path: &str) -> Vec<(String, String)> {
        let output = self.command().args(["versions", path]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let lines = String::from_utf8(output.stdout).unwrap();
        let parts = lines.lines().map(|line| line.split_once(": ").unwrap());
        parts
            .map(|(number, rest)| (number.trim().into(), rest.into()))
            .collect()
    }

    /// The path of each deleted file, its last version, and what is said about it.
    fn deleted(&self) -> Vec<(String, String, String)> {
        let output = self.command().arg("deleted").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let lines = String::from_utf8(output.stdout).unwrap();
        let parts = lines.lines().map(|line| {
            let (number, rest) = line.split_once(": \"").unwrap();
            let (path, about) = rest.split_once("\", ").unwrap();
            (path.into(), number.into(), about.into())
        });
        parts.collect()
    }

    /// Returns why it was refused.
    fn restore(&self, path: &str, version: &str) -> Result<(), String> {
        let mut command = self.command();
        let output = command.args(["restore", path, version]).output().unwrap();
        match output.status.success() {
            true => Ok(()),
            false => Err(String::from_utf8(output.stderr).unwrap()),
        }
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

/// Everything in `folder`, also what is never synced, with the time of its last change.
fn everything_in(folder: &Path) -> BTreeMap<PathBuf, (SystemTime, Option<Vec<u8>>)> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
        let (path, time) = (entry.path(), entry.metadata().unwrap().modified().unwrap());
        if entry.file_type().unwrap().is_dir() {
            found.append(&mut everything_in(&path));
            found.insert(path, (time, None));
        } else {
            let bytes = fs::read(&path).unwrap();
            found.insert(path, (time, Some(bytes)));
        }
    }
    found
}

fn wait_until(problem: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < Duration::from_secs(60), "{problem}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// Until nothing of a lot is left. On a busy computer that can take minutes, so only a minute in which it did
/// not get less is too long.
fn wait_until_none_is_left(problem: &str, mut left: impl FnMut() -> usize) {
    let (mut least, mut since) = (usize::MAX, Instant::now());
    loop {
        let now = left();
        if now == 0 {
            return;
        }
        if now < least {
            (least, since) = (now, Instant::now());
        }
        assert!(since.elapsed() < Duration::from_secs(60), "{problem}");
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

/// A computer that logged in before the program was called `lagune` has its login and its state there.
#[test]
fn the_state_folder_with_the_earlier_name_is_still_used() {
    let (folder, _process, address) = start("cli-earlier-name");
    let laptop = Computer::new(&folder, "laptop");
    let output = laptop.login(&format!("http://{address}"), PASSWORD);
    assert!(output.status.success(), "{output:?}");
    let state = laptop.folder.join("state");
    let [now, before] = ["lagune", "cloud"].map(|name| state.join(name));
    fs::rename(&now, &before).unwrap();
    laptop.write("a", "a");
    let running = laptop.sync();
    laptop.wait_for_status(&["Everything is synced."]);
    drop(running);
    assert_eq!(laptop.versions("a").len(), 1);
    assert!(!now.exists());

    // Without a login there, that folder belongs to somebody else.
    fs::remove_file(before.join("login")).unwrap();
    let output = laptop.login(&format!("http://{address}"), PASSWORD);
    assert!(output.status.success(), "{output:?}");
    assert!(now.join("login").exists());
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
        observer.sync(number, Cursor::START, &Batch::new()).unwrap()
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
    assert_eq!(desktop.json()["reason"]["code"], "some");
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

/// The app on a Mac shows this, in the words of its user.
#[test]
fn other_programs_get_codes_and_the_last_changes() {
    let (folder, process, address) = start("cli-json");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    assert_eq!(laptop.json()["state"], "signed_out");
    let output = laptop.with_password(&["login", &url, "ada", "laptop", "--json"], "wrong");
    assert!(!output.status.success());
    let why: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(why["code"], "wrong_password");
    let output = laptop.with_password(&["check", "nowhere", "--all", "--json"], "");
    let why: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(why["code"], "not_there");
    // From a website, too often, and from a proxy while the server is away.
    let answers = [
        ("200 OK", "no_lagune"),
        ("404 Not Found", "no_lagune"),
        ("429 Too Many Requests", "too_many_tries"),
        ("502 Bad Gateway", "no_answer"),
    ];
    for (answer, code) in answers {
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", other.local_addr().unwrap());
        let running = thread::spawn(move || {
            let mut stream = other.accept().unwrap().0;
            let _ = stream.read(&mut [0; 1000]);
            let answer = format!("HTTP/1.1 {answer}\r\nContent-Length: 5\r\n\r\nhello");
            stream.write_all(answer.as_bytes()).unwrap();
            // Until it has read that.
            let _ = stream.read(&mut [0]);
        });
        let output = laptop.with_password(&["login", &url, "ada", "laptop", "--json"], PASSWORD);
        let why: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(why["code"], code, "{answer}: {why}");
        running.join().unwrap();
    }
    for computer in [&laptop, &desktop] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    assert_eq!(laptop.json()["state"], "stopped");

    let is = |state: &'static str| move |json: &Value| json["state"] == state;
    let last = |path: &'static str, what: &'static str, is_sent: bool| {
        move |json: &Value| {
            let last = &json["recent"][0];
            last["path"] == path && last["what"] == what && last["is_sent"] == is_sent
        }
    };
    fs::create_dir(laptop.path("b")).unwrap();
    laptop.write("b/a", "1");
    symlink("b/a", laptop.path("link")).unwrap();
    let on_laptop = laptop.sync();
    let json = laptop.wait_for_json("it is not synced", is("synced"));
    assert!(last("b/a", "created", true)(&json), "{json}");
    assert_eq!(json["server"], *url);
    assert_eq!(json["folder"], *laptop.path("").to_str().unwrap());
    assert_eq!(json["not_synced"][0]["path"], "link");
    assert_eq!(json["not_synced"][0]["code"], "link");
    let _on_desktop = desktop.sync();
    wait_until("it does not arrive", || desktop.path("b/a").exists());
    fs::remove_file(desktop.path("b/a")).unwrap();
    laptop.wait_for_json("the deletion is unknown", last("b/a", "deleted", false));

    laptop.run("pause");
    assert_eq!(laptop.json()["state"], "paused");
    laptop.run("resume");
    assert_eq!(laptop.json()["running"], true);
    drop(on_laptop);
    assert_eq!(laptop.json()["state"], "stopped");
    assert_eq!(laptop.json()["running"], false);

    // It ends with whoever started it, and the next one still knows what the last one did. After a restart
    // that can have the number of the last one, as here.
    laptop.write("later", "1");
    let command = laptop.command();
    let envs = command.get_envs();
    let mut shell = Command::new("sh");
    shell.envs(envs.filter_map(|(name, value)| Some((name, value?))));
    shell.args(["-c", "read -r _ && exec \"$@\"", "sh"]);
    shell.arg(command.get_program());
    shell.arg("sync").arg(laptop.path(""));
    shell.arg("--until-closed").stdin(Stdio::piped());
    let mut running = Process(shell.spawn().unwrap());
    let file = laptop.status_file();
    let known = fs::read_to_string(&file).unwrap();
    let mut known: Value = serde_json::from_str(&known).unwrap();
    known["process"] = running.0.id().into();
    fs::write(&file, known.to_string()).unwrap();
    writeln!(running.0.stdin.as_mut().unwrap()).unwrap();
    let json = laptop.wait_for_json("it is not synced", is("synced"));
    assert!(last("later", "created", true)(&json), "{json}");
    assert_eq!(json["recent"][1]["path"], "b/a", "{json}");
    for number in 0..30 {
        laptop.write(&format!("many {number}"), "1");
    }
    let is_many = |json: &Value| {
        json["recent"][19]["path"]
            .as_str()?
            .strip_prefix("many ")
            .map(drop)
    };
    let json = laptop.wait_for_json("they are not sent", |json| is_many(json).is_some());
    assert!(json["silent"].as_u64().unwrap() < 60, "{json}");
    assert_eq!(json["recent"].as_array().unwrap().len(), 20);
    drop(process);
    let json = laptop.wait_for_json("the server is not missed", is("failed"));
    assert_eq!(json["reason"]["code"], "no_answer");
    drop(running.0.stdin.take());
    assert!(running.0.wait().unwrap().success());

    // Version 0.1.0 wrote it like this.
    fs::write(&file, "Everything is synced.\n").unwrap();
    laptop.wait_for_status(&["Everything is synced."]);
    assert_eq!(laptop.json()["state"], "stopped");

    // Nothing else helps then.
    fs::write(laptop.folder.join("state/lagune/login"), "?").unwrap();
    let output = laptop.with_password(&["status", "--json"], "");
    let why: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(why["code"], "damaged");
    laptop.run("sign-out");
    assert_eq!(laptop.json()["state"], "signed_out");
}

/// In the real one of whoever runs the tests, because macOS has none for tests.
#[cfg(target_os = "macos")]
#[test]
fn the_token_is_in_the_keychain() {
    let (_process, url, computer) = start_one("cli-keychain");
    let login = computer.folder.join("state/lagune/login");
    // The one from before is in the file, and still good.
    let token = |login: &str| login.lines().nth(2).unwrap().to_owned();
    let before = fs::read_to_string(&login).unwrap();
    assert_eq!(token(&before).len(), 64);
    let command = |args: &[&str]| {
        let mut command = computer.command();
        command.env_remove("LAGUNE_TOKEN_IN_FILE").args(args);
        command
    };

    // Without a keychain, nobody is left signed in, and the token is nowhere.
    let refused = Computer::new(&computer.folder, "refused");
    let rules =
        "(version 1) (allow default) (deny mach-lookup (global-name-regex #\"[Ss]ecurity\"))";
    let mut child = Command::new("sandbox-exec");
    child.args(["-p", rules, env!("CARGO_BIN_EXE_lagune")]);
    child.args(["login", &url, "ada", "refused", "--json"]);
    child.env("XDG_STATE_HOME", refused.folder.join("state"));
    let child = child.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = child.spawn().unwrap();
    writeln!(child.stdin.take().unwrap(), "{PASSWORD}").unwrap();
    let output = child.wait_with_output().unwrap();
    let why: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(why["code"], "keychain", "{why}");
    assert_eq!(refused.json()["state"], "signed_out");
    let devices = command(&["devices"]).output().unwrap();
    let devices = String::from_utf8(devices.stdout).unwrap();
    assert_eq!(devices.lines().count(), 1, "{devices}");
    assert!(command(&["sign-out"]).status().unwrap().success());

    for is_damaged in [false, true] {
        let mut child = command(&["login", &url, "ada", "a computer"]);
        let mut child = child.stdin(Stdio::piped()).spawn().unwrap();
        writeln!(child.stdin.take().unwrap(), "{PASSWORD}").unwrap();
        assert!(child.wait().unwrap().success());
        let now = token(&fs::read_to_string(&login).unwrap());
        let name = now.strip_prefix("keychain ").unwrap();
        assert!(command(&["devices"]).status().unwrap().success());
        let is_there = || {
            let mut security = Command::new("security");
            security.args(["find-generic-password", "-s", "Lagune", "-a", name]);
            security.output().unwrap().status.success()
        };
        assert!(is_there());
        if is_damaged {
            fs::write(&login, format!("?\n{now}\n")).unwrap();
        }
        assert!(command(&["sign-out"]).status().unwrap().success());
        assert!(!is_there(), "{is_damaged}");
    }
}

/// The paths at the start of these lines, as they are written there.
fn paths<'a>(lines: impl Iterator<Item = &'a str>) -> BTreeSet<String> {
    let path = |line: &'a str| Some(line.strip_prefix("  \"")?.split_once("\": ")?.0.to_owned());
    lines.filter_map(path).collect()
}

/// The size, the mode, when it was modified, and when anything about it changed.
type Look = (u64, u32, (i64, i64), (i64, i64));

fn looks_of(folder: &Path) -> BTreeMap<PathBuf, Look> {
    let mut looks = BTreeMap::new();
    let mut to_do = vec![folder.to_owned()];
    while let Some(path) = to_do.pop() {
        let it = fs::symlink_metadata(&path).unwrap();
        // One of them is closed.
        let entries = fs::read_dir(&path).into_iter().flatten().flatten();
        if it.is_dir() {
            to_do.extend(entries.map(|entry| entry.path()));
        }
        let modified = (it.mtime(), it.mtime_nsec());
        let changed = (it.ctime(), it.ctime_nsec());
        looks.insert(path, (it.size(), it.mode(), modified, changed));
    }
    looks
}

/// The bytes of every file in `folder` and `None` for every folder, but not what is in `left_out`.
fn contents(folder: &Path, left_out: &BTreeSet<String>) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut to_do = vec![String::new()];
    while let Some(above) = to_do.pop() {
        for entry in fs::read_dir(folder.join(&above)).unwrap() {
            let entry = entry.unwrap();
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let path = format!("{above}{name}");
            if left_out.contains(&path) || path == ".cloud-unfinished" {
                continue;
            }
            if entry.file_type().unwrap().is_dir() {
                to_do.push(format!("{path}/"));
                found.insert(path, None);
            } else {
                found.insert(path, Some(fs::read(entry.path()).unwrap()));
            }
        }
    }
    found
}

/// Whoever moves relies on it, so the same folder is really synced after that.
#[test]
fn check_promises_what_the_sync_does() {
    let (folder, _process, address) = start("cli-check");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for name in ["project", "project/build", "closed"] {
        fs::create_dir(laptop.path(name)).unwrap();
    }
    let mut git = Command::new("git");
    git.args(["init", "--quiet"]).arg(laptop.path("project"));
    assert!(git.status().unwrap().success());
    laptop.write("project/.gitignore", ".env\nbuild/\n");
    laptop.write("project/.env", "secret");
    laptop.write("project/build/out", &"x".repeat(1500));
    laptop.write("project/code", "code");
    laptop.write(".laguneignore", "*.iso\n");
    for len in 0..25 {
        laptop.write(&format!("{len}.iso"), &"x".repeat(len));
    }
    symlink("project", laptop.path("link")).unwrap();
    let pipe = Command::new("mkfifo").arg(laptop.path("pipe")).status();
    assert!(pipe.unwrap().success());
    let is_mac = cfg!(target_os = "macos");
    // APFS takes no such name.
    if !is_mac {
        let not_unicode = laptop.path("").join(OsStr::from_bytes(b"\xff.txt"));
        fs::write(not_unicode, "x").unwrap();
    }
    laptop.write("private", "private");
    laptop.write("one", "1");
    fs::hard_link(laptop.path("one"), laptop.path("one too")).unwrap();
    let alike = [["Photo.jpg", "photo.JPG"], ["caf\u{e9}", "cafe\u{301}"]];
    let forbidden = ["what?", "aux.txt", "end."];
    // Nextcloud and a Mac make something like that.
    let clouds = [".sync_1a2b.db", "film.mp4.nextcloud", ".photo.heic.icloud"];
    for name in alike.concat().iter().chain(&forbidden).chain(&clouds) {
        laptop.write(name, name);
    }
    // The disk of a Mac takes at least one of these pairs for a single name.
    let names = fs::read_dir(laptop.path("")).unwrap();
    let names: BTreeSet<_> = names.map(|entry| entry.unwrap().file_name()).collect();
    let is_there = |name: &&str| names.contains(OsStr::new(name));
    let pairs = alike.iter().filter(|pair| pair.iter().all(is_there));
    let pairs = pairs.count();
    assert!(if is_mac { pairs < 2 } else { pairs == 2 }, "{names:?}");
    let long = ["long"; 11].concat();
    let deep = [&*long; 4].join("/");
    fs::create_dir_all(laptop.path(&deep)).unwrap();
    laptop.write(&format!("{deep}/{long}"), "long");
    fs::write(laptop.folder.join(".dropbox"), "").unwrap();
    let allow = |name, mode| {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(laptop.path(name), mode).unwrap();
    };
    allow("private", 0);
    allow("closed", 0);

    let run_check = |options: &[&str]| {
        let mut command = laptop.command();
        command.arg("check").arg(laptop.path("")).args(options);
        command.output().unwrap()
    };
    if is_mac {
        // There the sync refuses such a folder, so `check` does too.
        let database = laptop.path(clouds[0]);
        let dropbox = laptop.folder.join(".dropbox");
        for (file, program) in [(database, "Nextcloud"), (dropbox, "Dropbox")] {
            let output = run_check(&[]);
            let said = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success() && said.contains(program), "{said}");
            fs::remove_file(file).unwrap();
        }
    }
    let before = looks_of(&laptop.folder.join("synced"));
    let check = |options: &[&str]| {
        let output = run_check(options);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let (short, text) = (check(&[]), check(&["--all"]));
    assert!(looks_of(&laptop.folder.join("synced")) == before);
    let left_out = if is_mac { 3 } else { 4 };
    let left_out = format!("Left out for another reason: {left_out}");
    let alike = match pairs {
        0 => String::new(),
        _ => format!("The same name for a Mac or Windows: {pairs}."),
    };
    let clouds = [
        "Nextcloud or ownCloud, because of \".sync_1a2b.db\"",
        "Dropbox, because of ",
    ];
    for expected in clouds {
        assert_eq!(text.contains(expected), !is_mac, "{expected:?} and {text}");
    }
    for expected in [
        &*left_out,
        &*alike,
        "Files that are not here: 2.",
        "leaves this out: 27, 1.8 KB, files: 27",
        "Git repositories: 1.",
        "Symbolic links: 1.",
        "(hard links): 2.",
        "Names that Windows does not allow: 3",
        "Paths with more than 200 characters: 1.",
        "\"link\": to \"project\"",
        "\"project/build\": 1.5 KB, files: 1\n  \"24.iso\": 24 B, files: 1\n",
    ] {
        assert!(text.contains(expected), "{expected:?} is not in {text}");
    }
    assert!(short.contains("\"16.iso\""), "{short}");
    assert!(!short.contains("\"15.iso\""), "{short}");
    assert!(short.contains("  and 17 more, "), "{short}");
    let left_out = text.split("\n\n").filter(|part| {
        let starts = ["A rule", "Git ", "Symbolic ", "Left out "];
        starts.iter().any(|start| part.starts_with(start))
    });
    let left_out = paths(left_out.flat_map(str::lines));

    for computer in [&laptop, &desktop] {
        let url = format!("http://{address}");
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    let _on_laptop = laptop.sync();
    laptop.wait_for_status(&["Everything is synced", "except"]);
    assert_eq!(paths(laptop.status().lines()), left_out);
    let _on_desktop = desktop.sync();
    desktop.wait_for_status(&["Everything is synced."]);
    let arrived = contents(&desktop.path(""), &BTreeSet::new());
    let promised = contents(&laptop.path(""), &left_out);
    assert!(arrived == promised, "{:?}", arrived.keys());
    let files: Vec<_> = arrived.values().flatten().collect();
    let bytes: usize = files.iter().map(|bytes| bytes.len()).sum();
    let folders = arrived.len() - files.len();
    let files = files.len();
    let first = format!("What a sync takes: {bytes} B, files: {files}, folders: {folders}\n");
    assert!(text.starts_with(&first), "{first:?} is not in {text}");
    // The next run has to be able to delete it.
    allow("closed", 0o700);
}

/// Also after a restart, when the files that are the same are read in another way.
#[cfg(target_os = "macos")]
#[test]
fn a_resource_fork_is_never_kept_quiet() {
    let (folder, _process, address) = start("cli-fork");
    let laptop = Computer::new(&folder, "laptop");
    laptop.write("a", "a");
    let flags = XattrFlags::empty();
    setxattr(laptop.path("a"), "com.apple.ResourceFork", b"fork", flags).unwrap();
    let mut command = laptop.command();
    let output = command.arg("check").arg(laptop.path("")).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let is_named = text.contains("resource fork") && text.contains("  \"a\"\n");
    assert!(is_named, "{text}");

    let login = laptop.login(&format!("http://{address}"), PASSWORD);
    assert!(login.status.success());
    let running = laptop.sync();
    laptop.wait_for_status(&["Everything is synced", "except"]);
    drop(running);
    // So that the next one has to say it itself.
    let state = laptop.folder.join("state/lagune");
    for entry in fs::read_dir(state).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|it| it == "status") {
            fs::remove_file(path).unwrap();
        }
    }
    let _running = laptop.sync();
    laptop.wait_for_status(&["\"a\": ", "resource fork"]);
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
    let on_laptop = laptop.sync();
    // In small steps, so that it is still in the middle when the pause begins, however fast it is.
    let start = Instant::now();
    while count() <= 10 {
        assert!(start.elapsed() < Duration::from_secs(60), "it gets nothing");
        on_laptop.signal(Signal::CONT);
        thread::sleep(Duration::from_millis(1));
        on_laptop.signal(Signal::STOP);
    }
    assert!(count() < FOLDERS, "a step was too large");
    laptop.run("pause");
    on_laptop.signal(Signal::CONT);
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
        let journal = observer.sync(number, Cursor::START, &Batch::new()).unwrap();
        journal.iter().any(|(_, op)| op.content() == Some(content))
    });
}

/// The disk with its log is full, or the terminal in which it was started is closed.
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS has no /dev/full")]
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

/// A pause can last for days, in which the user goes on and the computer is switched off.
#[test]
fn what_arrived_just_before_a_pause_is_known_after_a_restart() {
    const FILES: usize = 300;
    let (folder, _process, address) = start("cli-pause-restart");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for computer in [&laptop, &desktop] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    let write_all = |computer: &Computer, bytes: &str| {
        (0..FILES).for_each(|number| computer.write(&number.to_string(), bytes));
    };
    write_all(&desktop, "1");
    let _on_desktop = desktop.sync();
    let on_laptop = laptop.sync();
    let has_all = |computer: &Computer, bytes| {
        let files = computer.files();
        files.len() == FILES && files.values().all(|it| it == bytes)
    };
    wait_until("not everything arrives", || has_all(&laptop, "1"));
    laptop.wait_for_status(&["Everything is synced."]);
    laptop.run("pause");
    write_all(&desktop, "2");
    wait_until("not everything is sent", || desktop.plan() == NOTHING);

    laptop.run("resume");
    let count = || laptop.files().values().filter(|it| *it == "2").count();
    wait_until("it gets nothing", || count() > 10);
    laptop.run("pause");
    let arrived = wait_until_still("it goes on", count);
    assert!(arrived < FILES, "it got everything");
    for (name, _) in laptop.files().iter().filter(|(_, bytes)| *bytes == "2") {
        laptop.write(name, "3");
    }
    drop(on_laptop);
    let _on_laptop = laptop.sync();
    laptop.run("resume");
    wait_until("not everything is synced", || laptop.plan() == NOTHING);
    let files = laptop.files();
    assert_eq!(files.len(), FILES, "{files:?}");
    let edited = files.values().filter(|it| *it == "3").count();
    assert_eq!(edited, arrived, "{files:?}");
}

const NOTHING: &str = "Nothing is left to be done.\n";

#[test]
fn plan_names_what_would_happen_and_does_none_of_it() {
    let (folder, process, address) = start("cli-plan");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for computer in [&laptop, &desktop] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    let (_, token) = client::login(&url, "ada", PASSWORD, "observer").unwrap();
    let mut requests = 1..;
    let mut journal = || {
        let number = requests.next().unwrap();
        let observer = Remote::new(&url, &token);
        observer.sync(number, Cursor::START, &Batch::new()).unwrap()
    };

    // Before the first sync, when nobody knows yet what it will do.
    for name in ["both", "deleted", "edited", "gone", "moved", "old name"] {
        laptop.write(name, name);
    }
    fs::create_dir(laptop.path("d")).unwrap();
    laptop.write("d/x", "x");
    let before = everything_in(&laptop.path(""));
    let plan = "On the server:
  \"both\": new
  \"d\": new
  \"d/x\": new
  \"deleted\": new
  \"edited\": new
  \"gone\": new
  \"moved\": new
  \"old name\": new
";
    assert_eq!(laptop.plan(), plan);
    assert_eq!(everything_in(&laptop.path("")), before);
    assert_eq!(journal(), []);
    assert_eq!(desktop.plan(), NOTHING);

    let on_laptop = laptop.sync();
    wait_until("not everything is sent", || laptop.plan() == NOTHING);
    let on_desktop = desktop.sync();
    wait_until("not everything arrives", || desktop.plan() == NOTHING);
    drop((on_laptop, on_desktop));
    assert_eq!(desktop.files(), laptop.files());

    // Of every kind on both sides.
    for (name, bytes) in [("both", "on the desktop"), ("theirs", "theirs")] {
        desktop.write(name, bytes);
    }
    fs::remove_file(desktop.path("gone")).unwrap();
    fs::rename(desktop.path("old name"), desktop.path("new name")).unwrap();
    fs::create_dir(desktop.path("cache")).unwrap();
    desktop.write("cache/theirs", "theirs");
    let on_desktop = desktop.sync();
    wait_until("not everything is sent", || desktop.plan() == NOTHING);
    drop(on_desktop);
    for (name, bytes) in [("both", "on the laptop"), ("edited", "2"), ("new", "new")] {
        laptop.write(name, bytes);
    }
    fs::remove_file(laptop.path("deleted")).unwrap();
    fs::rename(laptop.path("moved"), laptop.path("moved too")).unwrap();
    fs::rename(laptop.path("d"), laptop.path("e")).unwrap();
    laptop.write("e/x", "2");
    // The other one does not know this rule yet.
    laptop.write(".laguneignore", "cache\n");
    fs::create_dir(laptop.path("cache")).unwrap();
    laptop.write("cache/own", "own");
    // As a killed process leaves it.
    laptop.write(".cloud-unfinished/partial", "th");
    laptop.write(".cloud-unfinished/complete/edited", "edited");

    let on_server = "On the server:
  \".laguneignore\": new
  \"both (conflict)\": new
  \"d\": moves to \"e\"
  \"d/x\": new version
  \"deleted\": is deleted
  \"edited\": new version
  \"moved\": moves to \"moved too\"
  \"new\": new
";
    let in_folder = "In the folder:
  \"both\": new version
  \"both (conflict)\": new
  \"cache/theirs\": new
  \"gone\": is deleted
  \"old name\": moves to \"new name\"
  \"theirs\": new
";
    let plan = format!("{on_server}{in_folder}");
    let (entries, before) = (journal(), everything_in(&laptop.path("")));
    assert_eq!(laptop.plan(), plan);
    laptop.run("pause");
    assert_eq!(laptop.plan(), plan);
    let on_laptop = laptop.sync();
    laptop.wait_for_status(&["is running", "paused"]);
    assert_eq!(laptop.plan(), plan);

    // Then the server is away, and nobody knows what others did.
    drop(process);
    let waiting = laptop.plan();
    let (reason, rest) = waiting.split_once('\n').unwrap();
    assert!(reason.contains("no valid answer"), "{reason}");
    assert!(reason.contains("waits"), "{reason}");
    let own = on_server.replace("  \"both (conflict)\": new\n", "");
    let own = own.replace(
        ".laguneignore\": new\n",
        ".laguneignore\": new\n  \"both\": new version\n",
    );
    assert_eq!(rest, own);
    let process = start_server(&folder.join("server"), &address).0;
    assert_eq!(everything_in(&laptop.path("")), before);
    assert_eq!(journal(), entries);

    // It was right.
    laptop.run("resume");
    wait_until("not everything is synced", || laptop.plan() == NOTHING);
    let on_desktop = desktop.sync();
    let files = [
        (".laguneignore", "cache\n"),
        ("both", "on the desktop"),
        ("both (conflict)", "on the laptop"),
        ("edited", "2"),
        ("moved too", "moved"),
        ("new", "new"),
        ("new name", "old name"),
        ("theirs", "theirs"),
    ];
    wait_for([&laptop, &desktop], &files);
    for (computer, path, bytes) in [
        (&laptop, "cache/theirs", "theirs"),
        (&laptop, "cache/own", "own"),
        (&desktop, "cache/theirs", "theirs"),
    ] {
        assert_eq!(fs::read_to_string(computer.path(path)).unwrap(), bytes);
    }
    assert!(!desktop.path("cache/own").exists());

    // While it runs, what waits for the server is what the user has done since.
    drop(process);
    laptop.write("later", "later");
    let plan = laptop.plan();
    let (_, rest) = plan.split_once('\n').unwrap();
    assert_eq!(rest, "On the server:\n  \"later\": new\n");
    drop((on_laptop, on_desktop));
}

/// The ignored folder needs another id then, and for that the plan scans once more. The copy that it has
/// planned before in another folder must not pass for one that is there.
#[test]
fn plan_names_a_copy_beside_a_folder_that_only_gets_another_id() {
    let (folder, _process, address) = start("cli-plan-copy");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for computer in [&laptop, &desktop] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    fs::create_dir(laptop.path("d")).unwrap();
    laptop.write("d/both", "both");
    let on_laptop = laptop.sync();
    wait_until("not everything is sent", || laptop.plan() == NOTHING);
    let on_desktop = desktop.sync();
    wait_until("not everything arrives", || desktop.path("d/both").exists());
    wait_until("not everything arrives", || desktop.plan() == NOTHING);
    drop(on_laptop);
    desktop.write("d/both", "on the desktop");
    fs::create_dir(desktop.path("cache")).unwrap();
    desktop.write("cache/theirs", "theirs");
    wait_until("not everything is sent", || desktop.plan() == NOTHING);
    drop(on_desktop);
    laptop.write("d/both", "on the laptop");
    laptop.write(".laguneignore", "cache\n");
    fs::create_dir(laptop.path("cache")).unwrap();
    laptop.write("cache/own", "own");
    let plan = "On the server:
  \".laguneignore\": new
  \"d/both (conflict)\": new
In the folder:
  \"cache/theirs\": new
  \"d/both\": new version
  \"d/both (conflict)\": new
";
    assert_eq!(laptop.plan(), plan);
}

/// Before that, such a plan was not possible at all, and the program ended.
#[test]
fn plan_does_not_name_what_has_no_place_in_the_folder() {
    let (folder, _process, address) = start("cli-plan-closed");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for (computer, name) in [(&laptop, "x"), (&desktop, "own")] {
        assert!(computer.login(&url, PASSWORD).status.success());
        fs::create_dir(computer.path("d")).unwrap();
        computer.write(&format!("d/{name}"), name);
    }
    let _on_laptop = laptop.sync();
    laptop.wait_for_status(&["Everything is synced."]);
    let allow = |mode| {
        fs::set_permissions(desktop.path("d"), fs::Permissions::from_mode(mode)).unwrap();
    };
    allow(0);
    assert_eq!(desktop.plan(), NOTHING);
    let _on_desktop = desktop.sync();
    desktop.wait_for_status(&["\"d\"", "has its place"]);
    assert_eq!(desktop.plan(), NOTHING);
    allow(0o700);
    // From then on it is a new folder like any other, and two of those do not become one.
    wait_until("not everything is synced", || {
        [&laptop, &desktop].iter().all(|computer| {
            let is_there = |path| computer.path(path).exists();
            is_there("d/x") && is_there("d (conflict)/own")
        })
    });
}

/// Nobody knows what they say before they are here.
#[test]
fn plan_says_what_waits_for_rules() {
    let (folder, _process, address) = start("cli-plan-rules");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for computer in [&laptop, &desktop] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    laptop.write(".laguneignore", "*.log\n");
    let _on_laptop = laptop.sync();
    laptop.wait_for_status(&["Everything is synced."]);
    desktop.write("a", "a");
    desktop.write("x.log", "x");
    let plan = "On the server:
  \"a\": new, unless a rule leaves it out then
  \"x.log\": new, unless a rule leaves it out then
In the folder:
  \".laguneignore\": new
";
    assert_eq!(desktop.plan(), plan);
    let _on_desktop = desktop.sync();
    wait_until("it is not synced", || laptop.path("a").exists());
    desktop.wait_for_status(&["\"x.log\"", "a rule"]);
    assert_eq!(desktop.plan(), NOTHING);
    assert!(!laptop.path("x.log").exists());
}

/// What arrives between a look at the folder and one at what the device knows would seem to be a new
/// file of its user, or one that they deleted.
#[test]
fn plan_takes_nothing_that_sync_does_for_a_change_by_the_user() {
    const FILES: usize = 1000;
    let (folder, _process, address) = start("cli-plan-meanwhile");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for computer in [&laptop, &desktop] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    let on_laptop = laptop.sync();
    let _on_desktop = desktop.sync();
    let create = |number: usize| desktop.write(&number.to_string(), &number.to_string());
    let rename = |number: usize| {
        let new = desktop.path(&format!("{number} moved"));
        fs::rename(desktop.path(&number.to_string()), new).unwrap();
    };
    let delete = |number: usize| {
        fs::remove_file(desktop.path(&format!("{number} moved"))).unwrap();
    };
    let kinds: [(&dyn Fn(usize), &str); 3] = [
        (&create, ": new"),
        (&rename, ": moves to "),
        (&delete, ": is deleted"),
    ];
    for (change, what) in kinds {
        laptop.run("pause");
        (0..FILES).for_each(change);
        let left = |plan: &str| match plan {
            NOTHING => 0,
            _ => plan.lines().count(),
        };
        wait_until_none_is_left("not everything is sent", || left(&desktop.plan()));
        let mut halfway = 0;
        let all_arrive = || {
            laptop.run("resume");
            wait_until_none_is_left("not everything arrives", || {
                let plan = laptop.plan();
                if plan == NOTHING {
                    return 0;
                }
                let mut lines = plan.lines();
                assert_eq!(lines.next(), Some("In the folder:"), "{plan}");
                assert!(lines.all(|line| line.contains(what)), "{plan}");
                halfway += usize::from(plan.lines().count() <= FILES);
                left(&plan)
            });
        };
        on_laptop.slowed_during(all_arrive);
        assert!(halfway > 0, "it was never in the way");
        assert_eq!(laptop.files(), desktop.files());
    }
    let said = fs::read_to_string(laptop.folder.join("said")).unwrap();
    assert!(!said.contains("not everything"), "{said}");
}

/// The user notices too late that a file is gone, or that its last version is worse than the one before.
#[test]
fn a_deleted_file_and_every_earlier_version_can_be_restored() {
    let (folder, _process, address) = start("cli-restore");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for computer in [&laptop, &desktop] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    let both = [&laptop, &desktop];
    let on_laptop = laptop.sync();
    let _on_desktop = desktop.sync();
    let is_there = |path: &str, bytes: &str| {
        wait_until(&format!("not both have {path}"), || {
            let has_it =
                |it: &Computer| fs::read_to_string(it.path(path)).is_ok_and(|it| it == bytes);
            both.into_iter().all(has_it)
        });
    };

    // An earlier version, and then the one that it replaced.
    laptop.write("a", "1");
    is_there("a", "1");
    desktop.write("a", "2");
    is_there("a", "2");
    let versions = laptop.versions("a");
    let [(second, about_second), (first, about_first)] = &versions[..] else {
        panic!("{versions:?}");
    };
    assert!(about_second.contains("as it is now"), "{about_second}");
    assert!(!about_first.contains("as it is now"), "{about_first}");
    for about in [about_first, about_second] {
        assert!(about.contains("s ago, from \"a computer\""), "{about}");
    }
    laptop.restore("a", first).unwrap();
    is_there("a", "1");
    let versions = desktop.versions("a");
    assert_eq!(versions.len(), 3, "{versions:?}");
    let about = &versions[0].1;
    assert!(
        about.contains("restored") && about.contains("as it is now"),
        "{about}"
    );
    desktop.restore("a", second).unwrap();
    is_there("a", "2");
    // Whoever got no answer tries again.
    desktop.restore("a", second).unwrap();
    assert_eq!(laptop.versions("a").len(), 4);

    // A deleted file, whose folder is gone too, and another file has its name by now.
    fs::create_dir(laptop.path("d")).unwrap();
    laptop.write("d/b", "old");
    is_there("d/b", "old");
    fs::remove_dir_all(desktop.path("d")).unwrap();
    wait_until("it is not deleted", || !laptop.path("d").exists());
    let versions = laptop.versions("d/b");
    assert_eq!(versions.len(), 1, "{versions:?}");
    assert!(!versions[0].1.contains("as it is now"), "{versions:?}");
    laptop.restore("d/b", &versions[0].0).unwrap();
    is_there("d/b", "old");
    fs::remove_file(laptop.path("d/b")).unwrap();
    wait_until("it is not deleted", || !desktop.path("d/b").exists());
    laptop.write("d/b", "new");
    is_there("d/b", "new");
    let new = laptop.versions("d/b")[0].0.clone();
    laptop.restore("d/b", &versions[0].0).unwrap();
    is_there("d/b", "old");
    laptop.restore("d/b", &new).unwrap();
    is_there("d/b", "new");

    // What is not possible says why, and changes nothing.
    let reason = laptop.restore("a", &new).unwrap_err();
    assert!(reason.contains("no such version"), "{reason}");
    let reason = laptop.restore("never", "1").unwrap_err();
    assert!(reason.contains("no such version"), "{reason}");
    let output = laptop.command().args(["versions", "never"]).output();
    assert!(!output.unwrap().status.success());
    laptop.run("pause");
    let reason = laptop.restore("a", first).unwrap_err();
    assert!(reason.contains("paused"), "{reason}");
    laptop.run("resume");
    laptop.wait_for_status(&["Everything is synced."]);
    is_there("a", "2");
    is_there("d/b", "new");

    // What the user has written meanwhile is on this computer only, so it must not be replaced.
    drop(on_laptop);
    laptop.write("a", "not sent yet");
    laptop.restore("a", first).unwrap();
    let _on_laptop = laptop.sync();
    wait_for(both, &[("a", "1"), ("a (conflict)", "not sent yet")]);
}

/// Whoever types it sees the question for the code. A script gives both at once, as here.
#[test]
fn an_account_with_a_second_factor_asks_for_a_code() {
    let (folder, _process, address) = start("cli-second-factor");
    let url = format!("http://{address}");
    let accounts = Connection::open(folder.join("server/accounts.sqlite")).unwrap();
    let turn_on = "INSERT INTO second_factors SELECT id, zeroblob(20), 0 FROM accounts";
    accounts.execute(turn_on, ()).unwrap();
    let code = blake3::hash(b"AAAABBBBCCCCDDDD");
    let add = "INSERT INTO emergency_codes SELECT id, ?1 FROM accounts";
    accounts.execute(add, [code.as_bytes()]).unwrap();

    let laptop = Computer::new(&folder, "laptop");
    let login = |code: &str| {
        let output = laptop.login(&url, &format!("{PASSWORD}{code}"));
        let said = String::from_utf8(output.stderr).unwrap();
        (output.status.success(), said)
    };
    for (code, reason) in [("", "in the line after"), ("\nwrong", "clock")] {
        let (is_done, said) = login(code);
        let lines: Vec<_> = said.lines().collect();
        assert!(!is_done && lines.len() == 2, "{said}");
        assert!(lines[0].starts_with("code from"), "{said}");
        assert!(lines[1].contains(reason), "{said}");
    }
    let add = "INSERT INTO wrong_codes SELECT id, unixepoch() FROM accounts";
    for _ in 0..20 {
        accounts.execute(add, ()).unwrap();
    }
    let (is_done, said) = login("\n123456");
    assert!(!is_done && said.contains("two in a row"), "{said}");
    let (is_done, said) = login("\naaaa-bbbb-cccc-dddd");
    assert!(is_done, "{said}");
}

/// A laptop is lost, and its owner has only the desktop.
#[test]
fn a_computer_signs_out_another_one_and_itself() {
    let (folder, _process, address) = start("cli-sign-out");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    let devices = || {
        let output = desktop.command().arg("devices").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let lines = String::from_utf8(output.stdout).unwrap();
        lines.lines().map(String::from).collect::<Vec<_>>()
    };
    let sign_out = |device: &str, password: &str| {
        let output = desktop.with_password(&["sign-out", device], password);
        let said = String::from_utf8(output.stderr).unwrap();
        output.status.success().then_some(()).ok_or(said)
    };
    let log_in = |computer: &Computer| {
        let output = computer.login(&url, PASSWORD);
        assert!(output.status.success(), "{output:?}");
    };
    log_in(&laptop);
    log_in(&desktop);
    laptop.write("a", "kept");
    let mut running = laptop.sync();
    wait_for_upload(&url, "kept");

    // Also the one that has just looked for the upload.
    let list = devices();
    assert_eq!(list.len(), 3, "{list:?}");
    let is_own = |line: &&String| line.ends_with(", this computer");
    assert_eq!(list.iter().filter(is_own).count(), 1, "{list:?}");
    let lost = list.iter().find(|line| {
        let is_here = line.ends_with(", this computer");
        line.contains(": \"a computer\", last used ") && !is_here
    });
    let (lost, _) = lost.unwrap().split_once(": ").unwrap();
    let reason = sign_out(lost, "a guess").unwrap_err();
    assert_eq!(reason, "the password is wrong\n");
    let reason = sign_out("7", PASSWORD).unwrap_err();
    assert!(reason.contains("no device 7"), "{reason}");
    assert_eq!(devices().len(), 3);
    assert_eq!(running.0.try_wait().unwrap(), None);

    sign_out(lost, PASSWORD).unwrap();
    assert_eq!(running.0.wait().unwrap().code(), Some(1));
    let said = fs::read_to_string(laptop.folder.join("said")).unwrap();
    assert!(said.contains("`lagune sign-out`"), "{said}");
    assert!(laptop.files().contains_key("a"));
    assert_eq!(devices().len(), 2);
    sign_out("others", PASSWORD).unwrap();
    assert_eq!(devices().len(), 1);

    // As it said, and also where nobody else has done it before.
    for computer in [&laptop, &desktop] {
        computer.run("sign-out");
        let output = computer.command().arg("devices").output().unwrap();
        assert!(!output.status.success());
        log_in(computer);
    }
    assert_eq!(devices().len(), 2);
}

/// Otherwise nobody could ever go to another one.
#[test]
fn a_server_that_is_gone_for_ever_keeps_no_computer() {
    let (process, _, laptop) = start_one("cli-gone");
    let (_folder, _process, address) = start("cli-gone-new");
    laptop.write("a", "1");
    let running = laptop.sync();
    laptop.wait_for_status(&["Everything is synced."]);
    drop(process);
    let sign_out = |args: &[&str]| laptop.with_password(args, "");
    assert!(!sign_out(&["sign-out"]).status.success());
    // That would go on if the server came back.
    let output = sign_out(&["sign-out", "--offline"]);
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(said.contains("still running"), "{said}");
    drop(running);
    let output = sign_out(&["sign-out", "--offline"]);
    assert!(output.status.success(), "{output:?}");
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(said.contains("still lists this computer"), "{said}");

    let url = format!("http://{address}");
    assert!(laptop.login(&url, PASSWORD).status.success());
    let _running = laptop.sync();
    wait_for_upload(&url, "1");
}

/// The user only knows that something is missing, not what it was called or in which folder it was.
#[test]
fn a_file_from_a_deleted_folder_can_be_found_and_restored() {
    let (folder, _process, address) = start("cli-deleted");
    let url = format!("http://{address}");
    let [laptop, desktop] = ["laptop", "desktop"].map(|name| Computer::new(&folder, name));
    for computer in [&laptop, &desktop] {
        assert!(computer.login(&url, PASSWORD).status.success());
    }
    let _running = [laptop.sync(), desktop.sync()];
    let has = |computer: &Computer, path: &str, bytes: &str| {
        fs::read_to_string(computer.path(path)).is_ok_and(|it| it == bytes)
    };

    fs::create_dir_all(laptop.path("trips/in 2019")).unwrap();
    laptop.write("trips/in 2019/plän", "first");
    laptop.write("kept", "kept");
    let path = "trips/in 2019/plän";
    wait_until("it does not arrive", || has(&desktop, path, "first"));
    desktop.write(path, "last");
    wait_until("the edit does not arrive", || has(&laptop, path, "last"));
    assert_eq!(laptop.deleted(), []);
    fs::remove_dir_all(desktop.path("trips")).unwrap();
    wait_until("it is not deleted", || !laptop.path("trips").exists());

    let deleted = laptop.deleted();
    let [(found, version, about)] = &deleted[..] else {
        panic!("{deleted:?}");
    };
    assert_eq!(found, path);
    assert!(about.starts_with("deleted "), "{about}");
    assert!(about.contains("s ago, from \"a computer\""), "{about}");
    laptop.restore(found, version).unwrap();
    for computer in [&laptop, &desktop] {
        wait_until("it is not restored", || has(computer, path, "last"));
    }
    assert_eq!(desktop.deleted(), []);
}
