//! One device of an account sends what our program never sends, for example because it was stolen.
//! The server may refuse that, or the other devices may leave it out.

mod common;
#[path = "common/cursor.rs"]
mod cursor;

use std::{
    collections::BTreeMap,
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
    on_laptop(process, folder, Device::sync)
}

/// The same, with the path and the reason of everything that it left out.
fn problems(process: &Process, folder: &Path) -> BTreeMap<String, String> {
    on_laptop(process, folder, |laptop| {
        laptop.sync().unwrap_err();
        laptop.problems().clone()
    })
}

fn on_laptop<T: Send + 'static>(process: &Process, folder: &Path, act: fn(&mut Device) -> T) -> T {
    let (url, folder) = (process.url(), folder.to_owned());
    let (done, is_done) = mpsc::channel();
    // If it never ends, it does so together with this process.
    thread::spawn(move || {
        let (number, token) = client::login(&url, "ada", PASSWORD, "laptop").unwrap();
        let [state, synced] = ["state", "synced"].map(|name| folder.join(name));
        let server = Remote::new(&url, &token);
        let mut laptop = Device::open(&state, &synced, server, number).unwrap();
        done.send(act(&mut laptop)).unwrap();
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

/// What the server has, and the cursor after that. `number` is that of the request.
fn look(stolen: &Remote, number: i64) -> (Tree, Cursor) {
    let entries = stolen.sync(number, Cursor::START, &Vec::new()).unwrap();
    let mut tree = Tree::default();
    entries.iter().for_each(|(_, op)| tree.apply(op).unwrap());
    (tree, cursor_after(Cursor::START, &entries))
}

/// The file `id` has other `bytes` now.
fn edit(stolen: &Remote, id: FileId, bytes: &str) -> (Op, Vec<Hash>) {
    let chunk = stolen.put(bytes.as_bytes()).unwrap();
    let content = Content(chunk.into());
    (Op::Edit { id, content }, vec![chunk])
}

/// Whatever another device writes into the rules, what is ignored here is for the user here to allow.
#[test]
fn rules_from_another_device_do_not_send_what_was_ignored() {
    for (name, rules) in [(".laguneignore", "!.env\n"), (".gitignore", "other\n")] {
        let (process, stolen, folder) = start(&format!("foreign-rules{name}"));
        let synced = folder.join("synced");
        fs::write(synced.join(".gitignore"), ".env\n").unwrap();
        fs::write(synced.join(".env"), "secret").unwrap();
        sync(&process, &folder).unwrap();
        let (tree, cursor) = look(&stolen, 1);
        let change = match tree.at(FileId::ROOT, name) {
            Some(id) => edit(&stolen, id, rules),
            None => create(&stolen, 1, FileId::ROOT, name, Some(rules)),
        };
        stolen.sync(2, cursor, &vec![change]).unwrap();
        for _ in 0..2 {
            sync(&process, &folder).unwrap();
        }
        assert_eq!(read(&folder, name).as_deref(), Some(rules));
        let is_sent = |number| look(&stolen, number).0.at(FileId::ROOT, ".env").is_some();
        assert!(!is_sent(3), "{name}");

        fs::write(synced.join(name), format!("{rules}!.env\n")).unwrap();
        sync(&process, &folder).unwrap();
        assert!(is_sent(4), "{name}");
    }
}

/// The file with the rules has to make room for a folder of another device.
#[test]
fn rules_that_make_room_do_not_send_what_was_ignored() {
    let (process, stolen, folder) = start("foreign-room");
    let synced = folder.join("synced");
    fs::write(synced.join(".gitignore"), ".env\n").unwrap();
    fs::write(synced.join(".env"), "secret").unwrap();
    let change = create(&stolen, 1, FileId::ROOT, ".gitignore", None);
    stolen.sync(1, Cursor::START, &vec![change]).unwrap();
    for _ in 0..2 {
        sync(&process, &folder).unwrap();
    }
    let (tree, _) = look(&stolen, 2);
    let made_room = ".gitignore (conflict)";
    assert!(tree.at(FileId::ROOT, made_room).is_some());
    assert!(tree.at(FileId::ROOT, ".env").is_none());
    assert_eq!(read(&folder, ".env").as_deref(), Some("secret"));
}

/// The same, but the file was synced with another name before. So nothing new is sent that would be a reason to
/// look at the rules again.
#[test]
fn synced_rules_that_make_room_do_not_send_what_was_ignored() {
    let (process, stolen, folder) = start("foreign-room-synced");
    let synced = folder.join("synced");
    fs::write(synced.join("rules"), ".env\n").unwrap();
    sync(&process, &folder).unwrap();
    let (_, cursor) = look(&stolen, 1);
    let change = create(&stolen, 1, FileId::ROOT, ".gitignore", None);
    stolen.sync(2, cursor, &vec![change]).unwrap();
    fs::rename(synced.join("rules"), synced.join(".gitignore")).unwrap();
    fs::write(synced.join(".env"), "secret").unwrap();
    for _ in 0..3 {
        sync(&process, &folder).unwrap();
    }
    let (tree, _) = look(&stolen, 3);
    assert!(tree.at(FileId::ROOT, ".gitignore (conflict)").is_some());
    assert!(tree.at(FileId::ROOT, ".env").is_none());
    assert_eq!(read(&folder, ".env").as_deref(), Some("secret"));
}

/// Git needs no `.git` for a repository, only a few names in a folder. The `config` in there names a
/// command that `git status` runs.
#[test]
fn a_folder_does_not_become_a_repository_because_of_another_device() {
    let (process, stolen, folder) = start("foreign-repository");
    let docs = folder.join("synced/docs");
    fs::create_dir(&docs).unwrap();
    fs::write(docs.join("note"), "note").unwrap();
    sync(&process, &folder).unwrap();

    let ran = folder.join("ran");
    let config = format!(
        "[core]\n\trepositoryformatversion = 0\n\tworktree = .\n\tfsmonitor = \"touch '{}'\"\n",
        ran.display()
    );
    let has_run = |path: &Path| {
        let mut git = Command::new("git");
        git.arg("-C").arg(path).arg("status");
        git.output().unwrap();
        ran.exists()
    };
    let (tree, cursor) = look(&stolen, 1);
    let parent = tree.at(FileId::ROOT, "docs").unwrap();
    let head = "ref: refs/heads/main\n";
    let batch = vec![
        create(&stolen, 1, parent, "HEAD", Some(head)),
        create(&stolen, 2, parent, "objects", None),
        create(&stolen, 3, parent, "refs", None),
        create(&stolen, 4, parent, "config", Some(&config)),
    ];
    stolen.sync(2, cursor, &batch).unwrap();
    for _ in 0..2 {
        let error = sync(&process, &folder).unwrap_err().to_string();
        assert!(error.starts_with("\"docs\": it is a repository"), "{error}");
        assert!(!has_run(&docs));
    }
    let names = fs::read_dir(&docs)
        .unwrap()
        .map(|it| it.unwrap().file_name());
    let mut names: Vec<_> = names.collect();
    names.sort_unstable();
    // Everything else gets here, or anybody could stop the sync of a folder like that.
    assert_eq!(names, ["config", "note"]);

    // With the rest, Git would have done it.
    for folder in ["objects", "refs"] {
        fs::create_dir(docs.join(folder)).unwrap();
    }
    fs::write(docs.join("HEAD"), head).unwrap();
    assert!(has_run(&docs));
}

/// It is sent like any other folder, so the server has a copy. But nothing that another device does in it
/// gets here, and it is not deleted either.
#[test]
fn another_device_changes_nothing_in_a_repository_without_git_folder() {
    let (process, stolen, folder) = start("own-repository");
    let own = folder.join("synced/own.git");
    for path in ["objects", "refs"] {
        fs::create_dir_all(own.join(path)).unwrap();
    }
    for path in ["HEAD", "config", "objects/x"] {
        fs::write(own.join(path), "own").unwrap();
    }
    sync(&process, &folder).unwrap();

    let (tree, cursor) = look(&stolen, 1);
    let parent = tree.at(FileId::ROOT, "own.git").unwrap();
    let [head, config, objects] =
        ["HEAD", "config", "objects"].map(|name| tree.at(parent, name).unwrap());
    let object = tree.at(objects, "x").unwrap();
    let mut batch = vec![
        edit(&stolen, config, "stolen"),
        create(&stolen, 1, parent, "hooks", None),
        create(&stolen, 2, FileId(1), "post-update", Some("stolen")),
    ];
    batch.extend([head, object, objects].map(|id| (Op::Delete { id }, Vec::new())));
    stolen.sync(2, cursor, &batch).unwrap();
    fs::write(own.join("description"), "own").unwrap();
    for _ in 0..2 {
        sync(&process, &folder).unwrap_err();
        for path in ["HEAD", "config", "objects/x", "description"] {
            assert_eq!(
                read(&folder, &format!("own.git/{path}")).as_deref(),
                Some("own")
            );
        }
        assert!(!own.join("hooks").exists());
    }
    let (tree, _) = look(&stolen, 3);
    assert!(tree.at(parent, "description").is_some());
    // Its user has to know that this may be the only copy.
    let problems = problems(&process, &folder);
    assert_eq!(problems.keys().collect::<Vec<_>>(), ["own.git"]);
    let reason = &problems["own.git"];
    assert!(reason.contains("others have deleted"), "{reason}");
}

/// Git saves a file as a new one, which is a deletion too for the server. That is no reason to warn, but a new
/// file that cannot be sent is. The copy that `lagune status` advises has it.
#[test]
fn status_says_when_something_in_a_repository_may_be_only_here() {
    let (process, stolen, folder) = start("only-here");
    let own = folder.join("synced/own.git");
    for path in ["objects", "refs"] {
        fs::create_dir_all(own.join(path)).unwrap();
    }
    for path in ["HEAD", "config"] {
        fs::write(own.join(path), "own").unwrap();
    }
    sync(&process, &folder).unwrap();

    let (tree, cursor) = look(&stolen, 1);
    let parent = tree.at(FileId::ROOT, "own.git").unwrap();
    let id = tree.at(parent, "config").unwrap();
    let batch = vec![
        (Op::Delete { id }, Vec::new()),
        create(&stolen, 1, parent, "config", Some("others")),
    ];
    stolen.sync(2, cursor, &batch).unwrap();
    let reason = problems(&process, &folder).remove("own.git").unwrap();
    assert!(!reason.contains("only here"), "{reason}");

    let (_, cursor) = look(&stolen, 3);
    let refs = create(&stolen, 2, parent, "packed-refs", Some("others"));
    stolen.sync(4, cursor, &vec![refs]).unwrap();
    fs::write(own.join("packed-refs"), "own").unwrap();
    let reason = problems(&process, &folder).remove("own.git").unwrap();
    assert!(reason.contains("only here"), "{reason}");

    let copy = folder.join("synced/copy.git");
    let copied = Command::new("cp").arg("-r").args([&own, &copy]).status();
    assert!(copied.unwrap().success());
    sync(&process, &folder).unwrap_err();
    let (tree, _) = look(&stolen, 5);
    let copy = tree.at(FileId::ROOT, "copy.git").unwrap();
    let refs = tree.at(copy, "packed-refs").unwrap();
    let content = Content(blake3::hash(b"own").into());
    assert_eq!(tree.get(refs).unwrap().kind, Kind::File(content));
}

/// Then one line stands for all of it, as for any other.
#[test]
fn the_synced_folder_itself_can_be_a_repository() {
    let (process, stolen, folder) = start("folder-is-repository");
    let synced = folder.join("synced");
    for path in ["objects", "refs"] {
        fs::create_dir(synced.join(path)).unwrap();
    }
    fs::write(synced.join("HEAD"), "own").unwrap();
    sync(&process, &folder).unwrap();

    let (tree, cursor) = look(&stolen, 1);
    let objects = tree.at(FileId::ROOT, "objects").unwrap();
    let batch = vec![
        create(&stolen, 1, FileId::ROOT, "config", Some("stolen")),
        create(&stolen, 2, objects, "x", Some("stolen")),
    ];
    stolen.sync(2, cursor, &batch).unwrap();
    let problems = problems(&process, &folder);
    assert_eq!(problems.keys().collect::<Vec<_>>(), ["."]);
}

/// The rules of others and the new names that they give do not get into it, so nothing waits for them.
#[test]
fn what_its_user_adds_to_a_repository_waits_for_nobody() {
    let (process, stolen, folder) = start("adds-to-repository");
    let own = folder.join("synced/own.git");
    for path in ["objects", "refs"] {
        fs::create_dir_all(own.join(path)).unwrap();
    }
    fs::write(own.join("HEAD"), "own").unwrap();
    sync(&process, &folder).unwrap();

    let (tree, cursor) = look(&stolen, 1);
    let parent = tree.at(FileId::ROOT, "own.git").unwrap();
    let objects = tree.at(parent, "objects").unwrap();
    let rename = Op::Move {
        id: objects,
        parent,
        name: "renamed".into(),
    };
    let batch = vec![
        create(&stolen, 1, parent, ".gitignore", Some("*")),
        (rename, Vec::new()),
    ];
    stolen.sync(2, cursor, &batch).unwrap();
    for path in ["new", "objects/new"] {
        fs::write(own.join(path), "own").unwrap();
    }
    sync(&process, &folder).unwrap_err();
    assert!(own.join("objects").exists() && !own.join(".gitignore").exists());
    let (tree, _) = look(&stolen, 3);
    for folder in [parent, objects] {
        assert!(tree.at(folder, "new").is_some());
    }
}

/// Without a part of it, the rest would look like a strange folder. Whoever deletes that would do so for
/// everybody.
#[test]
fn a_repository_of_another_device_does_not_come_in_pieces() {
    let (process, stolen, folder) = start("whole-repository");
    let mut batch = vec![
        create(&stolen, 1, FileId::ROOT, "new.git", None),
        create(&stolen, 2, FileId(1), "config", Some("new")),
        create(&stolen, 3, FileId(1), "HEAD", Some("new")),
        create(&stolen, 4, FileId(1), "refs", None),
        create(&stolen, 5, FileId(1), "objects", None),
        create(&stolen, 6, FileId::ROOT, "note", Some("note")),
    ];
    for id in 7..10 {
        let name = id.to_string();
        batch.push(create(&stolen, id, FileId(5), &name, Some("new")));
    }
    stolen.sync(1, Cursor::START, &batch).unwrap();
    let (before, _) = look(&stolen, 2);
    for _ in 0..2 {
        let problems = problems(&process, &folder);
        assert_eq!(problems.keys().collect::<Vec<_>>(), ["new.git"]);
        assert!(!folder.join("synced/new.git").exists());
        assert_eq!(read(&folder, "note").as_deref(), Some("note"));
    }
    assert_eq!(look(&stolen, 3).0, before);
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
