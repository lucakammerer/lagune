//! One device of an account sends what our program never sends, for example because it was stolen.
//! The server may refuse that, or the other devices may leave it out.

mod common;
#[path = "common/cursor.rs"]
mod cursor;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

use blake3::Hash;
use client::{Device, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use cursor::cursor_after;
use engine::{Content, FileId, Kind, Op, Tree};
use protocol::Cursor;
use rusqlite::Connection;

/// A server, the stolen device, and the folder of another one with a repository in it.
fn start(test: &str) -> (Process, Remote, PathBuf) {
    let folder = empty_folder(test);
    let server = folder.join("server");
    fs::create_dir(&server).unwrap();
    create_account(&server, "ada");
    let process = Process::start(&server);
    let (_, token) = client::login(&process.url(), "ada", PASSWORD, "stolen").unwrap();
    let stolen = Remote::new(&process.url(), &token);
    fs::create_dir_all(folder.join("synced/.git")).unwrap();
    fs::write(folder.join("synced/.git/config"), "own").unwrap();
    (process, stolen, folder)
}

/// A new file with `bytes`, or a folder if there are none.
fn create(
    stolen: &Remote,
    id: u128,
    parent: FileId,
    name: &str,
    bytes: Option<&str>,
) -> (Op, Vec<Hash>) {
    let chunk = bytes.map(|bytes| stolen.put(bytes.as_bytes()).unwrap());
    let op = Op::Create {
        id: FileId(id),
        parent,
        name: name.into(),
        kind: chunk.map_or(Kind::Folder, |chunk| Kind::File(Content(chunk.into()))),
    };
    (op, chunk.into_iter().collect())
}

/// Syncs the folder of the other device. The result may say what it left out.
fn sync(process: &Process, folder: &Path) -> Result<(), client::Error> {
    let (url, folder) = (process.url(), folder.to_owned());
    let (done, is_done) = mpsc::channel();
    // If it never ends, it does so together with this process.
    thread::spawn(move || {
        let (number, token) = client::login(&url, "ada", PASSWORD, "laptop").unwrap();
        let [state, synced] = ["state", "synced"].map(|name| folder.join(name));
        let server = Remote::new(&url, &token);
        let mut laptop = Device::open(&state, &synced, server, number).unwrap();
        done.send(laptop.sync()).unwrap();
    });
    let result = is_done.recv_timeout(Duration::from_secs(60));
    result.expect("the sync ends")
}

fn read(folder: &Path, path: &str) -> Option<String> {
    fs::read_to_string(folder.join("synced").join(path)).ok()
}

/// The other device has one there already, which is never synced.
#[test]
fn a_git_folder_from_another_device_does_not_hold_up_the_sync() {
    let (process, stolen, folder) = start("git-folder");
    let note = create(&stolen, 1, FileId::ROOT, "note", Some("note"));
    let entries = stolen.sync(1, Cursor::START, &vec![note]).unwrap();
    let cursor = cursor_after(Cursor::START, &entries);
    let git = create(&stolen, 2, FileId::ROOT, ".git", None);
    let config = create(&stolen, 3, FileId(2), "config", Some("stolen"));
    let _ = stolen.sync(2, cursor, &vec![git, config]);

    let _ = sync(&process, &folder);
    assert_eq!(read(&folder, ".git/config").as_deref(), Some("own"));
    assert_eq!(read(&folder, "note").as_deref(), Some("note"));
}

/// A file called `.git` says where the repository is. This one could lead to a synced folder, with
/// commands in its `config`.
#[test]
fn a_git_file_from_another_device_does_not_replace_the_repository() {
    let (process, stolen, folder) = start("git-file-in-the-way");
    let git = create(&stolen, 1, FileId::ROOT, ".git", Some("gitdir: stolen"));
    let _ = stolen.sync(1, Cursor::START, &vec![git]);

    let _ = sync(&process, &folder);
    assert_eq!(read(&folder, ".git/config").as_deref(), Some("own"));
}

/// The server can have both from before it refused them, or it is not ours. The device does not rely on
/// it, whether it has a repository there or not, and nobody has to clear that up.
#[test]
fn a_repository_that_is_on_the_server_already_gets_to_no_disk() {
    for has_repository in [true, false] {
        let (process, stolen, folder) = start(&format!("git-in-journal-{has_repository}"));
        if !has_repository {
            fs::remove_dir_all(folder.join("synced/.git")).unwrap();
        }
        let batch = vec![
            create(&stolen, 1, FileId::ROOT, "sub", None),
            create(&stolen, 2, FileId(1), "note", Some("note")),
            create(&stolen, 3, FileId::ROOT, "old.git", None),
            create(&stolen, 4, FileId(3), "config", Some("stolen")),
            create(&stolen, 5, FileId(1), "old.Git", Some("gitdir: stolen")),
            create(&stolen, 6, FileId::ROOT, "old.cloud-unfinished", None),
        ];
        stolen.sync(1, Cursor::START, &batch).unwrap();
        drop(process);
        let server = folder.join("server");
        let mut paths = fs::read_dir(&server).unwrap().map(|it| it.unwrap().path());
        let account = paths.find(|path| path.is_dir()).unwrap();
        let journal = Connection::open(account.join("journal.sqlite")).unwrap();
        let rename = "UPDATE journal SET name = substr(name, 4) WHERE name LIKE 'old.%'";
        assert_eq!(journal.execute(rename, ()).unwrap(), 3);
        drop(journal);

        let process = Process::start(&server);
        sync(&process, &folder).unwrap();
        let own = has_repository.then_some("own");
        assert_eq!(read(&folder, ".git/config").as_deref(), own);
        assert_eq!(read(&folder, "sub/note").as_deref(), Some("note"));
        assert!(!folder.join("synced/sub/.Git").exists());
        assert_eq!(folder.join("synced/.git").exists(), has_repository);

        let (_, token) = client::login(&process.url(), "ada", PASSWORD, "observer").unwrap();
        let observer = Remote::new(&process.url(), &token);
        let mut tree = Tree::default();
        for (_, op) in observer.sync(1, Cursor::START, &Vec::new()).unwrap() {
            tree.apply(&op).unwrap();
        }
        let names: Vec<_> = tree.iter().map(|(_, node)| &*node.name).collect();
        assert_eq!(names, ["sub", "note"]);
    }
}

/// The program of a thief can look for new devices all the time. It does not know the password, so
/// whoever does must still be able to lock it out.
#[test]
fn a_thief_does_not_keep_the_owner_out() {
    let (process, stolen, _) = start("thief");
    let (thief, _) = stolen.devices().unwrap().remove(0);

    let (_, token) = client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
    for (device, _) in stolen.devices().unwrap() {
        if device != thief {
            let _ = stolen.revoke(device);
            let _ = stolen.sign_out("a guess", Some(device));
        }
    }
    let _ = stolen.sign_out("a guess", None);
    let laptop = Remote::new(&process.url(), &token);
    laptop.sign_out(PASSWORD, Some(thief)).unwrap();
    stolen.devices().unwrap_err();
}

/// A device may send as much as it wants. If it is a stolen one, its owner has to be able to lock it out
/// all the same, or it fills again whatever somebody frees. Here only the WAL of the accounts finds no
/// space, because that is where a revocation is written first.
#[test]
#[ignore = "how to keep space for the databases is still open"]
fn a_device_can_be_revoked_on_a_full_disk() {
    let folder = empty_folder("full-disk");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let [(_, phone), (stolen, token)] = ["phone", "laptop"]
        .map(|device| client::login(&process.url(), "ada", PASSWORD, device).unwrap());
    drop(process);

    let mut command = Command::new("strace");
    // With `-D` the server is our child, so it is what gets killed at the end.
    command.args(["-D", "-f", "-qq", "-o"]);
    command.arg(folder.join("trace"));
    command.arg("-P").arg(folder.join("accounts.sqlite-wal"));
    command.args(["-e", "trace=write,pwrite64"]);
    command.args(["-e", "inject=write,pwrite64:error=ENOSPC"]);
    command.args([env!("CARGO_BIN_EXE_lagune-server"), "serve"]);
    command.arg(&folder).arg("127.0.0.1:0");
    let process = Process::spawn(command);
    let [phone, laptop] = [phone, token].map(|token| Remote::new(&process.url(), &token));
    laptop.devices().unwrap();
    let revoked = phone.sign_out(PASSWORD, Some(stolen));
    let is_locked_out = laptop.devices().is_err();
    assert!(
        is_locked_out,
        "the thief goes on, and the owner got {revoked:?}"
    );
}
