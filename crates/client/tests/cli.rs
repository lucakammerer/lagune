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

#[test]
fn two_computers_have_the_same_files_while_the_program_runs() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli");
    let _ = fs::remove_dir_all(&folder);
    let server = folder.join("server");
    fs::create_dir_all(&server).unwrap();
    let accounts = Accounts::open(&server).unwrap();
    accounts.create("ada", PASSWORD).unwrap();
    drop(accounts);
    let (process, address) = start_server(&server, "127.0.0.1:0");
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
    let _process = start_server(&server, &address);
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

/// A server and a computer that is logged in.
fn start(test: &str) -> (Process, String, Computer) {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&folder);
    let server = folder.join("server");
    fs::create_dir_all(&server).unwrap();
    let accounts = Accounts::open(&server).unwrap();
    accounts.create("ada", PASSWORD).unwrap();
    drop(accounts);
    let (process, address) = start_server(&server, "127.0.0.1:0");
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
    let (_process, url, computer) = start("cli-full-log");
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
    let (_process, url, computer) = start("cli-twice");
    let _running = computer.sync();
    computer.write("a", "first");
    wait_for_upload(&url, "first");
    let mut command = computer.command();
    let output = command.arg("sync").arg(computer.path("")).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.contains("another process"), "{message}");
}

#[test]
#[ignore = "the program says only \"synced\", until it has a status"]
fn whoever_reads_the_messages_learns_what_is_left_out() {
    let (_process, url, computer) = start("cli-left-out");
    symlink("a", computer.path("a link")).unwrap();
    computer.write("a", "first");
    let _running = computer.sync();
    wait_for_upload(&url, "first");
    let said = || fs::read_to_string(computer.folder.join("said")).unwrap();
    wait_until("it says nothing", || !said().is_empty());
    assert!(said().contains("a link"), "{}", said());
}

/// The limit for the size of a file stands for a full disk.
#[test]
#[ignore = "it downloads the file again every 10 seconds"]
fn what_does_not_fit_is_not_downloaded_again_and_again() {
    let (_process, url, computer) = start("cli-does-not-fit");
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
