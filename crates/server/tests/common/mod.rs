//! The real program in a process of its own.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Mutex,
};

/// Held while a process starts. Until it runs its own program, it has a copy of every file that is
/// open in this one, and with that the lock of every store. So nobody may open one again meanwhile.
pub static STARTING: Mutex<()> = Mutex::new(());

pub fn spawn(command: &mut Command) -> Child {
    let _starting = STARTING.lock();
    command.spawn().unwrap()
}

pub fn empty_folder(test: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    if folder.exists() {
        fs::remove_dir_all(&folder).unwrap();
    }
    fs::create_dir(&folder).unwrap();
    folder
}

pub const PASSWORD: &str = "Ä password";

pub fn create_account(folder: &Path, name: &str) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
    command.arg("create").args([folder, name.as_ref()]);
    let mut process = spawn(command.stdin(Stdio::piped()));
    let mut stdin = process.stdin.take().unwrap();
    writeln!(stdin, "{PASSWORD}").unwrap();
    drop(stdin);
    assert!(process.wait().unwrap().success());
}

pub struct Process {
    pub child: Child,
    /// For example `127.0.0.1:12345`.
    pub address: String,
}

impl Process {
    pub fn start(folder: &Path) -> Self {
        Self::start_with(folder, Stdio::inherit())
    }

    /// `errors` is where the server says what went wrong.
    pub fn start_with(folder: &Path, errors: Stdio) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
        command.arg("serve").args([folder, "127.0.0.1:0".as_ref()]);
        let mut child = spawn(command.stdout(Stdio::piped()).stderr(errors));
        let mut line = String::new();
        let stdout = child.stdout.take().unwrap();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let address = line.trim_end().strip_prefix("listening on ").unwrap();
        Self {
            child,
            address: address.into(),
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }
}

/// With `kill -9`.
impl Drop for Process {
    fn drop(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}
