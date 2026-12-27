//! Which versions of a file there are, and what restoring one does.

#[allow(dead_code, reason = "the program is not needed here")]
mod common;

use std::{fs, path::Path};

use common::empty_folder;
use engine::{Content, FileId, Kind, Op, Tree};
use protocol::{Cursor, RESTORED, Refusal};
use rusqlite::Connection;
use server::{Error, Request, Server};

const DEVICE: i64 = 7;
const D: FileId = FileId(1);
const A: FileId = FileId(2);
const B: FileId = FileId(3);
const C: FileId = FileId(4);

fn content(bytes: &str) -> Content {
    Content(blake3::hash(bytes.as_bytes()).into())
}

fn create(id: FileId, parent: FileId, name: &str, kind: Kind) -> Op {
    let name = name.into();
    Op::Create {
        id,
        parent,
        name,
        kind,
    }
}

fn folder(id: FileId, parent: FileId, name: &str) -> (Op, &'static str) {
    (create(id, parent, name, Kind::Folder), "")
}

fn file<'a>(id: FileId, parent: FileId, name: &str, bytes: &'a str) -> (Op, &'a str) {
    let kind = Kind::File(content(bytes));
    (create(id, parent, name, kind), bytes)
}

fn edit(id: FileId, bytes: &str) -> (Op, &str) {
    let content = content(bytes);
    (Op::Edit { id, content }, bytes)
}

fn rename(id: FileId, parent: FileId, name: &str) -> (Op, &'static str) {
    let name = name.into();
    (Op::Move { id, parent, name }, "")
}

fn delete(id: FileId) -> (Op, &'static str) {
    (Op::Delete { id }, "")
}

/// Every operation is one entry of the journal, so the first one is number 1.
fn send(server: &Server, ops: &[(Op, &str)]) {
    let mut batch = Vec::new();
    for (op, bytes) in ops {
        let chunks = match op.content() {
            Some(_) => vec![server.store.put(bytes.as_bytes()).unwrap()],
            None => Vec::new(),
        };
        batch.push((op.clone(), chunks));
    }
    let entries = journal(server);
    let cursor = (entries.iter()).fold(Cursor::START, |cursor, entry| cursor.after(entry));
    let request = Request {
        device: DEVICE,
        number: cursor.seen + 1,
        cursor,
        batch,
    };
    assert_eq!(server.handle(&request).unwrap().len(), ops.len());
}

fn journal(server: &Server) -> Vec<(i64, Op)> {
    let look = Request {
        device: 1,
        number: 0,
        cursor: Cursor::START,
        batch: Vec::new(),
    };
    server.handle(&look).unwrap()
}

/// The path of every file, and its content.
fn files(server: &Server) -> Vec<(String, Content)> {
    let mut tree = Tree::default();
    for (_, op) in journal(server) {
        tree.apply(&op).unwrap();
    }
    let mut files = Vec::new();
    for (_, node) in tree.iter() {
        if let Kind::File(content) = node.kind {
            let mut path = node.name.clone();
            let mut parent = node.parent;
            while let Some(above) = tree.get(parent) {
                path = format!("{}/{path}", above.name);
                parent = above.parent;
            }
            files.push((path, content));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

/// The numbers, and which of them is the current version.
fn versions(server: &Server, path: &str) -> (Vec<i64>, Option<i64>) {
    let versions = server.versions(path).unwrap();
    let mut current = versions.iter().filter(|it| it.is_current);
    let only = current.next().map(|it| it.number);
    assert_eq!(current.next(), None);
    (versions.iter().map(|it| it.number).collect(), only)
}

/// The path of every deleted file, and its last version.
fn deleted(server: &Server) -> Vec<(String, i64)> {
    let deleted = server.deleted().unwrap().into_iter();
    deleted.map(|it| (it.path, it.version)).collect()
}

fn refusal(result: Result<(), Error>) -> Refusal {
    match result {
        Err(Error::Refused(refusal)) => refusal,
        result => panic!("{result:?}"),
    }
}

/// Users know files by their paths, but these change, and one path can belong to several files.
#[test]
fn a_path_has_the_versions_of_every_file_until_it_left() {
    let server = Server::open(&empty_folder("history")).unwrap();
    send(
        &server,
        &[
            folder(D, FileId::ROOT, "d"),
            file(A, D, "a", "1"),
            file(B, FileId::ROOT, "b", "2"),
            edit(A, "3"),
            // Now it is somewhere else, and what happens there is not about `d/a`.
            rename(A, FileId::ROOT, "elsewhere"),
            edit(A, "4"),
            // What gets its place was called `b` before.
            rename(B, D, "a"),
            edit(B, "5"),
            // The files in a folder move with it.
            rename(D, FileId::ROOT, "e"),
            edit(B, "6"),
        ],
    );
    assert_eq!(versions(&server, "d/a"), (vec![8, 4, 3, 2], None));
    assert_eq!(versions(&server, "e/a"), (vec![10, 8, 3], Some(10)));
    assert_eq!(versions(&server, "elsewhere"), (vec![6, 4, 2], Some(6)));
    assert_eq!(versions(&server, "b"), (vec![3], None));
    for never in ["", "d", "e", "e/", "/b", "e/a/x", "a"] {
        assert_eq!(versions(&server, never), (vec![], None), "{never:?}");
    }

    // The newest version is not always the current one.
    send(
        &server,
        &[
            file(C, FileId::ROOT, "c", "7"),
            edit(A, "8"),
            delete(A),
            rename(C, FileId::ROOT, "elsewhere"),
        ],
    );
    let expected = (vec![12, 11, 6, 4, 2], Some(11));
    assert_eq!(versions(&server, "elsewhere"), expected);
}

/// Whoever looks for a file does not know where it was, so it has to be in the list, at a path from
/// which it can be restored. What is still there would only be in the way.
#[test]
fn every_file_that_is_gone_is_listed_where_it_was_last() {
    let server = Server::open(&empty_folder("deleted")).unwrap();
    send(
        &server,
        &[
            folder(D, FileId::ROOT, "d"),
            file(A, D, "a", "1"),
            file(B, D, "b", "2"),
            edit(A, "3"),
            rename(D, FileId::ROOT, "e"),
            rename(A, D, "last"),
        ],
    );
    assert_eq!(deleted(&server), []);
    send(&server, &[delete(A), delete(B), delete(D)]);
    let (a, b) = (("e/last".into(), 4), ("e/b".into(), 3));
    assert_eq!(deleted(&server), [b, a.clone()]);
    let only_a = [a];

    // Another user had moved it, so it is not gone: the conflict brought it back with its id.
    send(&server, &[file(B, FileId::ROOT, "moved", "2")]);
    assert_eq!(deleted(&server), only_a);
    // But a folder with its id is not the file, and is none when it goes.
    send(&server, &[folder(A, FileId::ROOT, "x")]);
    assert_eq!(deleted(&server), only_a);
    send(&server, &[delete(A)]);
    assert_eq!(deleted(&server), only_a);

    server.restore(DEVICE, "e/last", 4).unwrap();
    let last = [
        ("e/last".into(), content("3")),
        ("moved".into(), content("2")),
    ];
    assert_eq!(files(&server), last);
    assert_eq!(deleted(&server), []);

    // Of several files with the same path, the last one. The others are among its versions.
    let other = FileId(5);
    let twice = [
        file(C, FileId::ROOT, "c", "5"),
        delete(C),
        file(other, FileId::ROOT, "c", "6"),
    ];
    let before = i64::try_from(journal(&server).len()).unwrap();
    send(&server, &twice);
    assert_eq!(deleted(&server), []);
    send(&server, &[delete(other)]);
    assert_eq!(deleted(&server), [("c".into(), before + 3)]);
    assert_eq!(versions(&server, "c"), (vec![before + 3, before + 1], None));
}

#[test]
fn a_restored_version_replaces_only_what_is_at_its_path() {
    let path = empty_folder("restored");
    let server = Server::open(&path).unwrap();
    send(
        &server,
        &[
            folder(D, FileId::ROOT, "d"),
            file(A, D, "a", "1"),
            edit(A, "2"),
            rename(A, FileId::ROOT, "moved"),
            delete(D),
        ],
    );
    let moved = ("moved".into(), content("2"));

    // The file is still there under another name, and stays as it is.
    server.restore(DEVICE, "d/a", 2).unwrap();
    let both = [("d/a".into(), content("1")), moved.clone()];
    assert_eq!(files(&server), both);
    // The device must not take this for something that it did itself.
    let entries = journal(&server);
    assert_eq!(entries.len(), 7);
    assert!(entries[5..].iter().all(|(by, _)| *by == RESTORED));
    assert_eq!(versions(&server, "d/a"), (vec![7, 3, 2], Some(7)));
    // It is so already.
    server.restore(DEVICE, "d/a", 2).unwrap();
    assert_eq!(journal(&server), entries);

    // Nothing gives way to it, unless it is a file at the same path.
    let not_there = refusal(server.restore(DEVICE, "d/a", 1));
    assert!(matches!(not_there, Refusal::Op(engine::Error::NotFound)));
    let (Op::Create { id, .. }, Op::Create { id: d, .. }) = (&entries[6].1, &entries[5].1) else {
        panic!("{entries:?}");
    };
    let folders = [folder(B, FileId::ROOT, "d"), folder(C, B, "a")];
    send(&server, &[delete(*id), delete(*d)]);
    send(&server, &folders);
    let folder_there = refusal(server.restore(DEVICE, "d/a", 2));
    assert!(matches!(
        folder_there,
        Refusal::Op(engine::Error::NameTaken)
    ));
    let not_a_folder = [delete(C), delete(B), file(B, FileId::ROOT, "d", "3")];
    send(&server, &not_a_folder);
    let file_there = refusal(server.restore(DEVICE, "d/a", 2));
    let expected = engine::Error::ParentNotAFolder;
    assert!(matches!(file_there, Refusal::Op(error) if error == expected));

    // What the disk has lost must not replace what is still fine.
    let name = blake3::hash(b"1").to_string();
    fs::write(path.join(&name[..2]).join(&name), b"x").unwrap();
    let before = journal(&server);
    let lost = refusal(server.restore(DEVICE, "moved", 2));
    assert!(matches!(lost, Refusal::Missing(_)));
    assert_eq!(journal(&server), before);

    // And all of it is still so after a restart.
    let all = files(&server);
    drop(server);
    let server = Server::open(&path).unwrap();
    assert_eq!(journal(&server), before);
    assert_eq!(files(&server), all);
}

/// A journal from before the server refused such names can have them. No device sends them any more, and
/// none may get them back this way.
#[test]
fn what_is_never_synced_is_not_restored() {
    let path = empty_folder("restored-git");
    let server = Server::open(&path).unwrap();
    let ops = [
        folder(D, FileId::ROOT, "xgit"),
        file(A, D, "config", "1"),
        delete(A),
        delete(D),
    ];
    send(&server, &ops);
    drop(server);
    let journal = Connection::open(path.join("journal.sqlite")).unwrap();
    let rename = "UPDATE journal SET name = '.git' WHERE name = 'xgit'";
    assert_eq!(journal.execute(rename, ()).unwrap(), 1);
    drop(journal);

    let server = Server::open(&path).unwrap();
    let refused = refusal(server.restore(DEVICE, ".git/config", 2));
    assert!(matches!(refused, Refusal::Op(engine::Error::InvalidName)));
    assert_eq!(files(&server), []);
}

/// An update of the server must not make it refuse its journal.
#[test]
fn a_journal_from_before_it_had_dates_still_works() {
    let path = empty_folder("without-dates");
    let server = Server::open(&path).unwrap();
    send(&server, &[file(A, FileId::ROOT, "a", "1")]);
    drop(server);
    remove_dates(&path);

    for _ in 0..2 {
        let server = Server::open(&path).unwrap();
        let ages: Vec<_> = server.versions("a").unwrap();
        assert_eq!(ages.last().unwrap().age, None);
        drop(server);
    }
    let server = Server::open(&path).unwrap();
    send(&server, &[edit(A, "2")]);
    server.restore(DEVICE, "a", 1).unwrap();
    let ages = server.versions("a").unwrap();
    let ages: Vec<_> = ages.iter().map(|it| it.age.map(|age| age < 60)).collect();
    assert_eq!(ages, [Some(true), Some(true), None]);
}

fn remove_dates(server: &Path) {
    let database = Connection::open(server.join("journal.sqlite")).unwrap();
    let removed = database.execute_batch("ALTER TABLE journal DROP COLUMN time");
    removed.unwrap();
}
