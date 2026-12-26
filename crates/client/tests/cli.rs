//! The real program on two computers, and the real server in a process of its own.

use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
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
