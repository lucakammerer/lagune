//! The collection of chunks as a whole. Its single steps are simulated in `src/garbage/tests.rs`.

mod common;

use std::{
    fs::{self, File},
    io::Write,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use blake3::Hash;
use client::Remote;
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{Content, FileId, Kind, Op};
use protocol::{Batch, Cursor};
use rusqlite::Connection;
use server::{Request, Server};

/// Longer than any garbage stays.
const LATER: i64 = 100 * 24 * 60 * 60;

fn create(chunks: &[&[u8]]) -> Batch {
    let op = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "a".into(),
        kind: Kind::File(Content(blake3::hash(&chunks.concat()).into())),
    };
    let hashes = chunks.iter().map(|chunk| blake3::hash(chunk)).collect();
    vec![(op, hashes)]
}

/// The first chunk is old garbage from an upload that was given up, and the server has just seen that
/// it is there. It takes minutes to read the others, and then it accepts the file.
#[test]
fn what_a_request_under_way_needs_is_not_removed() {
    let folder = empty_folder("needed");
    let server = Server::open(&folder).unwrap();
    server.store.put(b"some ").unwrap();
    server.store.put(b"garbage").unwrap();
    server.collect(0, None).unwrap();

    // The server waits for its bytes until somebody writes them.
    let name = blake3::hash(b"bytes").to_string();
    let slow = folder.join(&name[..2]).join(&name);
    assert!(
        Command::new("mkfifo")
            .arg(&slow)
            .status()
            .unwrap()
            .success()
    );
    let request = Request {
        device: 1,
        number: 1,
        cursor: Cursor::START,
        batch: create(&[b"some ", b"bytes"]),
    };
    thread::scope(|scope| {
        let answer = scope.spawn(|| server.handle(&request));
        // Waits until the server reads it.
        let mut slow = File::options().write(true).open(&slow).unwrap();
        server.collect(LATER, None).unwrap();
        slow.write_all(b"bytes").unwrap();
        drop(slow);
        assert_eq!(answer.join().unwrap().unwrap().len(), 1);
    });
    assert_eq!(server.store.get(&blake3::hash(b"some ")).unwrap(), b"some ");
    server.store.get(&blake3::hash(b"garbage")).unwrap_err();
}

/// As if everything in the journal had happened long ago.
fn make_old(account: &Path) {
    let database = Connection::open(account.join("journal.sqlite")).unwrap();
    database.execute("UPDATE journal SET time = 1", ()).unwrap();
}

fn note_garbage(account: &Path, chunk: &Hash) {
    let database = Connection::open(account.join("journal.sqlite")).unwrap();
    let noted = database.execute("INSERT INTO garbage VALUES (?1, 0)", [chunk.as_bytes()]);
    assert_eq!(noted.unwrap(), 1);
}

/// Nobody asks for it, so nobody would notice if it never happened. Nor that versions go which nobody
/// allowed to.
#[test]
fn the_program_collects_on_its_own() {
    let folder = empty_folder("on-its-own");
    create_account(&folder, "ada");
    let entries = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().path());
    let account = entries.into_iter().find(|path| path.is_dir()).unwrap();
    let server = Server::open(&account).unwrap();
    let [needed, garbage, replaced] =
        [b"needed", b"unused", b"before"].map(|chunk| server.store.put(chunk).unwrap());
    let mut batch = create(&[b"before"]);
    let content = Content(needed.into());
    let id = FileId(1);
    batch.push((Op::Edit { id, content }, vec![needed]));
    let request = Request {
        device: 1,
        number: 1,
        cursor: Cursor::START,
        batch,
    };
    assert_eq!(server.handle(&request).unwrap().len(), 2);
    drop(server);
    make_old(&account);

    for (gone, options) in [(garbage, &[][..]), (replaced, &["30"])] {
        note_garbage(&account, &gone);
        // Every pause ends at once.
        let mut command = Command::new("strace");
        command.args(["-D", "-f", "-qq", "-o", "/dev/null", "-e", "signal=none"]);
        command.args(["-e", "trace=clock_nanosleep"]);
        command.args(["-e", "inject=clock_nanosleep:retval=0"]);
        let process = Process::start_with(command, &folder, "127.0.0.1:0", options);
        let (_, token) = client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
        let device = Remote::new(&process.url(), &token);
        let start = Instant::now();
        while device.get(&gone).is_ok() {
            assert!(start.elapsed() < Duration::from_secs(60), "still there");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(device.get(&needed).unwrap(), b"needed");
        let is_kept = options.is_empty();
        assert_eq!(device.get(&replaced).is_ok(), is_kept);
        assert_eq!(
            device.versions("a").unwrap().len(),
            1 + usize::from(is_kept)
        );
    }
}
