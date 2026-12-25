use std::{
    fs,
    path::{Path, PathBuf},
};

use blake3::Hash;
use engine::{Content, FileId, Kind, Op};
use server::{Error, Request, Server};

fn empty_folder(test: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    if folder.exists() {
        fs::remove_dir_all(&folder).unwrap();
    }
    fs::create_dir(&folder).unwrap();
    folder
}

fn request(device: i64, number: i64, seen: i64, ops: &[Op]) -> Request {
    let batch = ops.iter().map(|op| (op.clone(), Vec::new())).collect();
    Request {
        device,
        number,
        seen,
        batch,
    }
}

fn folder(id: u128, name: &str) -> Op {
    Op::Create {
        id: FileId(id),
        parent: FileId::ROOT,
        name: name.into(),
        kind: Kind::Folder,
    }
}

fn file(id: u128, name: &str, bytes: &[u8]) -> Op {
    Op::Create {
        id: FileId(id),
        parent: FileId::ROOT,
        name: name.into(),
        kind: Kind::File(content(bytes)),
    }
}

fn content(bytes: &[u8]) -> Content {
    Content(blake3::hash(bytes).into())
}

#[test]
fn a_device_learns_what_happened_since_its_cursor() {
    let path = empty_folder("cursor");
    let mut server = Server::open(&path).unwrap();
    let halves = [&b"some "[..], b"bytes"].map(|half| server.store.put(half).unwrap());
    let ops = [
        folder(u128::MAX, "Fotos"),
        file(1, "Ä 📷 '\";", b"some bytes"),
        file(2, "empty", b""),
        Op::Edit {
            id: FileId(2),
            content: content(b"bytes"),
        },
        Op::Move {
            id: FileId(1),
            parent: FileId(u128::MAX),
            name: "a".into(),
        },
        Op::Delete { id: FileId(2) },
    ];
    let mut first = request(1, 1, 0, &ops[..3]);
    first.batch[1].1 = halves.to_vec();
    let mut second = request(2, 1, 3, &ops[3..]);
    second.batch[0].1 = vec![halves[1]];
    let by = |device, ops: &[Op]| -> Vec<_> { ops.iter().map(|op| (device, op.clone())).collect() };
    assert_eq!(server.handle(&first).unwrap(), by(1, &ops[..3]));
    assert_eq!(server.handle(&second).unwrap(), by(2, &ops[3..]));

    for number in 2..4 {
        let all = [by(1, &ops[..3]), by(2, &ops[3..])].concat();
        for seen in 0..=all.len() {
            let entries = server.handle(&request(3, number, seen as i64, &[]));
            assert_eq!(entries.unwrap(), all[seen..]);
        }
        let chunks = |bytes: &[u8]| server.chunks(content(bytes)).unwrap();
        assert_eq!(chunks(b"some bytes"), Some(halves.to_vec()));
        assert_eq!(chunks(b""), Some(Vec::new()));
        assert_eq!(chunks(b"other bytes"), None);
        drop(server);
        server = Server::open(&path).unwrap();
    }
}

/// Otherwise others would see half of two swapped names. The tree in memory must not keep the first
/// half either.
#[test]
fn a_batch_is_applied_as_a_whole_or_not_at_all() {
    let mut server = Server::open(&empty_folder("batch")).unwrap();
    let bad = request(1, 1, 0, &[folder(1, "a"), folder(2, "a")]);
    let error = server.handle(&bad).unwrap_err();
    assert!(matches!(error, Error::Refused(engine::Error::NameTaken)));
    assert_eq!(server.handle(&request(2, 1, 0, &[])).unwrap(), []);

    let good = [folder(2, "a"), folder(1, "b")];
    let entries = server.handle(&request(1, 2, 0, &good)).unwrap();
    assert_eq!(entries, good.map(|op| (1, op)));
}

#[test]
fn a_device_changes_nothing_before_it_has_seen_everything() {
    let mut server = Server::open(&empty_folder("seen")).unwrap();
    let [a, b] = [[folder(1, "a")], [folder(2, "b")]];
    server.handle(&request(1, 1, 0, &a)).unwrap();
    let entries = server.handle(&request(2, 1, 0, &b)).unwrap();
    assert_eq!(entries, a.map(|op| (1, op)));
    let entries = server.handle(&request(2, 2, 1, &b)).unwrap();
    assert_eq!(entries, b.map(|op| (2, op)));
}

/// The device gave up on the first request, and its user took the change back. A restart must not
/// make the server forget that.
#[test]
fn an_overtaken_request_changes_nothing_even_after_a_restart() {
    let path = empty_folder("overtaken");
    let mut server = Server::open(&path).unwrap();
    server.handle(&request(1, 2, 0, &[])).unwrap();
    for _ in 0..2 {
        for number in 1..=2 {
            let late = request(1, number, 0, &[folder(1, "a")]);
            assert_eq!(server.handle(&late).unwrap(), []);
        }
        drop(server);
        server = Server::open(&path).unwrap();
    }
    // The numbers of another device have nothing to do with it.
    let entries = server.handle(&request(2, 1, 0, &[folder(1, "a")]));
    assert_eq!(entries.unwrap().len(), 1);
}

/// The device had an answer to the later request, so it gave up on the first one, whatever that answer
/// was. That chunks are missing is the usual one, and sending them takes time.
#[test]
fn a_refused_request_overtakes_too() {
    let path = empty_folder("refused");
    let mut server = Server::open(&path).unwrap();
    let mut missing = request(1, 2, 0, &[file(2, "b", b"some bytes")]);
    missing.batch[0].1 = vec![blake3::hash(b"some bytes")];
    let refused = [
        missing,
        request(1, 4, 0, &[file(2, "b", b"some bytes")]),
        request(1, 6, 0, &[Op::Delete { id: FileId(2) }]),
        request(1, 8, 1, &[]),
    ];
    for later in refused {
        server.handle(&later).unwrap_err();
        drop(server);
        server = Server::open(&path).unwrap();
        let late = request(1, later.number - 1, 0, &[folder(1, "a")]);
        assert_eq!(server.handle(&late).unwrap(), [], "{}", later.number);
    }
}

#[test]
fn a_file_counts_only_when_all_its_chunks_are_verified() {
    let path = empty_folder("verified");
    let mut server = Server::open(&path).unwrap();
    let [first, second] = [b"some ", b"bytes"].map(|half| blake3::hash(half));
    let mut number = 0;
    let mut upload = |server: &mut Server, chunks: &[Hash]| {
        number += 1;
        let mut request = request(1, number, 0, &[file(1, "a", b"some bytes")]);
        request.batch[0].1 = chunks.to_vec();
        server.handle(&request)
    };
    let missing = |result| match result {
        Err(Error::Missing(chunks)) => chunks,
        _ => panic!("{result:?}"),
    };

    let both = [first, second];
    assert_eq!(missing(upload(&mut server, &both)), both);
    server.store.put(b"some ").unwrap();
    assert_eq!(missing(upload(&mut server, &both)), [second]);
    server.store.put(b"bytes").unwrap();
    let name = first.to_string();
    fs::write(path.join(&name[..2]).join(&name), b"same ").unwrap();
    assert_eq!(missing(upload(&mut server, &both)), [first]);
    server.store.put(b"some ").unwrap();

    for wrong in [&[][..], &[first], &[second, first]] {
        let result = upload(&mut server, wrong);
        assert!(matches!(result, Err(Error::WrongContent)), "{result:?}");
    }
    assert_eq!(server.handle(&request(2, 1, 0, &[])).unwrap(), []);
    assert_eq!(server.chunks(content(b"some bytes")).unwrap(), None);
    assert_eq!(upload(&mut server, &both).unwrap().len(), 1);
}

/// The server may have been restored from an old backup. An empty answer would tell the device that
/// all is well.
#[test]
fn a_device_that_has_seen_more_than_there_is_gets_an_error() {
    let mut server = Server::open(&empty_folder("ahead")).unwrap();
    let error = server.handle(&request(1, 1, 1, &[folder(1, "a")]));
    assert!(matches!(error, Err(Error::Ahead)));
    assert_eq!(server.handle(&request(1, 1, 0, &[])).unwrap(), []);
}
