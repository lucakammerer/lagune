//! One device of an account sends what our program never sends, for example because it was stolen.
//! The server may refuse that, or the other devices may leave it out.

mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use blake3::Hash;
use client::{Device, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{Content, FileId, Kind, Op};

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

/// Syncs the folder of the other device.
fn sync(process: &Process, folder: &Path) {
    let (url, folder) = (process.url(), folder.to_owned());
    let (done, is_done) = mpsc::channel();
    // If it never ends, it does so together with this process.
    thread::spawn(move || {
        let (number, token) = client::login(&url, "ada", PASSWORD, "laptop").unwrap();
        let [state, synced] = ["state", "synced"].map(|name| folder.join(name));
        let server = Remote::new(&url, &token);
        let mut laptop = Device::open(&state, &synced, server, number).unwrap();
        // It may say what it left out.
        let _ = laptop.sync();
        done.send(()).unwrap();
    });
    let result = is_done.recv_timeout(Duration::from_secs(60));
    result.expect("the sync ends");
}

fn read(folder: &Path, path: &str) -> Option<String> {
    fs::read_to_string(folder.join("synced").join(path)).ok()
}

/// The other device has one there already, which is never synced.
#[test]
fn a_git_folder_from_another_device_does_not_hold_up_the_sync() {
    let (process, stolen, folder) = start("git-folder");
    let note = create(&stolen, 1, FileId::ROOT, "note", Some("note"));
    stolen.sync(1, 0, &vec![note]).unwrap();
    let git = create(&stolen, 2, FileId::ROOT, ".git", None);
    let config = create(&stolen, 3, FileId(2), "config", Some("stolen"));
    let _ = stolen.sync(2, 1, &vec![git, config]);

    sync(&process, &folder);
    assert_eq!(read(&folder, ".git/config").as_deref(), Some("own"));
    assert_eq!(read(&folder, "note").as_deref(), Some("note"));
}

/// A file called `.git` says where the repository is. This one could lead to a synced folder, with
/// commands in its `config`.
#[test]
fn a_git_file_from_another_device_does_not_replace_the_repository() {
    let (process, stolen, folder) = start("git-file-in-the-way");
    let git = create(&stolen, 1, FileId::ROOT, ".git", Some("gitdir: stolen"));
    let _ = stolen.sync(1, 0, &vec![git]);

    sync(&process, &folder);
    assert_eq!(read(&folder, ".git/config").as_deref(), Some("own"));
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
        }
    }
    let laptop = Remote::new(&process.url(), &token);
    laptop.revoke(thief).unwrap();
}
