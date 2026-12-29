//! The real program in a process of its own.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

pub fn empty_folder(test: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    if folder.exists() {
        fs::remove_dir_all(&folder).unwrap();
    }
    fs::create_dir(&folder).unwrap();
    folder
}

pub const PASSWORD: &str = "Ä long password";

/// How many MB no upload may take.
pub const KEEP_FREE: &str = "LAGUNE_KEEP_FREE_MB";

pub fn create_account(folder: &Path, name: &str) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg("create").args([folder, name.as_ref()]);
    let mut process = command.stdin(Stdio::piped()).spawn().unwrap();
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
    #[allow(dead_code, reason = "some tests start it in another way")]
    pub fn start(folder: &Path) -> Self {
        Self::start_at(folder, "127.0.0.1:0")
    }

    #[allow(dead_code, reason = "some tests start it in another way")]
    pub fn start_at(folder: &Path, address: &str) -> Self {
        Self::start_with(Command::new("env"), folder, address, &[])
    }

    /// With a program that starts the server in its own place.
    pub fn start_with(
        mut command: Command,
        folder: &Path,
        address: &str,
        options: &[&str],
    ) -> Self {
        command.args([env!("CARGO_BIN_EXE_lagune-server"), "serve"]);
        command.args([folder, address.as_ref()]).args(options);
        Self::spawn(command)
    }

    /// `command` starts the server.
    pub fn spawn(command: Command) -> Self {
        Self::try_spawn(command).expect("the server listens")
    }

    /// `None` if it ends before it listens.
    pub fn try_spawn(mut command: Command) -> Option<Self> {
        // The disk of the tests is a small one.
        if command.get_envs().all(|(name, _)| name != KEEP_FREE) {
            command.env(KEEP_FREE, "0");
        }
        let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        let stdout = child.stdout.take().unwrap();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let address = line.trim_end().strip_prefix("listening on ");
        let process = Self {
            child,
            address: address.unwrap_or_default().into(),
        };
        address.is_some().then_some(process)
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
