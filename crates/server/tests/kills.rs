//! Kills the server at each of its writes, or lets the write fail, and starts it again.

#[path = "common/strace.rs"]
mod strace;

use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

use blake3::Hash;
use engine::{Content, FileId, Kind, Op, Tree};
use protocol::Cursor;
use server::{Error, Request, Server};

/// Set in the process that is killed: the folder of the server.
const FOLDER: &str = "KILLED_SERVER";

const DEVICE: i64 = 1;

/// In seconds. Longer than any garbage stays.
const LATER: i64 = 100 * 24 * 60 * 60;

type Batch = Vec<(Op, Vec<&'static [u8]>)>;

fn content(chunks: &[&[u8]]) -> Content {
    Content(blake3::hash(&chunks.concat()).into())
}

/// What the device sends, one batch after the other.
fn batches() -> Vec<Batch> {
    let create = |id, parent, name: &str, chunks: Vec<&'static [u8]>| {
        let op = Op::Create {
            id: FileId(id),
            parent: FileId(parent),
            name: name.into(),
            kind: Kind::File(content(&chunks)),
        };
        (op, chunks)
    };
    let rename = |id, name: &str| {
        let op = Op::Move {
            id: FileId(id),
            parent: FileId(1),
            name: name.into(),
        };
        (op, Vec::new())
    };
    let folder = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "folder".into(),
        kind: Kind::Folder,
    };
    let edited: Vec<&[u8]> = vec![b"one", b"three"];
    let edit = Op::Edit {
        id: FileId(2),
        content: content(&edited),
    };
    vec![
        vec![
            (folder, Vec::new()),
            create(2, 1, "a", vec![b"one", b"two"]),
        ],
        vec![create(3, 1, "b", vec![b"two"])],
        // Nobody may ever see the name in the middle.
        vec![rename(2, ".cloud-2"), rename(3, "a"), rename(2, "b")],
        vec![(edit, edited)],
        vec![(Op::Delete { id: FileId(3) }, Vec::new())],
    ]
}

fn cursor_after(cursor: Cursor, entries: &[(i64, Op)]) -> Cursor {
    entries
        .iter()
        .fold(cursor, |cursor, entry| cursor.after(entry))
}

/// Sends what the server does not have yet, as a device does that got no answer. Calls `told` with
/// the length of the journal and the number of the request after every answer.
fn sync(
    server: &mut Server,
    number: &mut i64,
    mut told: impl FnMut(usize, i64) -> io::Result<()>,
) -> Result<(), Error> {
    let mut cursor = Cursor::START;
    let mut send = |server: &mut Server, batch| {
        *number += 1;
        let request = Request {
            device: DEVICE,
            number: *number,
            cursor,
            batch,
        };
        let entries = server.handle(&request)?;
        cursor = cursor_after(cursor, &entries);
        told(cursor.seen as usize, *number)?;
        Ok::<_, Error>(entries.len())
    };
    let known = send(server, Vec::new())?;
    let mut end = 0;
    for batch in batches() {
        let start = end;
        end += batch.len();
        if known >= end {
            continue;
        }
        assert_eq!(known.max(start), start, "half of a batch");
        let mut sent = Vec::new();
        for (op, chunks) in batch {
            let hashes = chunks.iter().map(|chunk| server.store.put(chunk));
            sent.push((op, hashes.collect::<Result<_, _>>()?));
        }
        assert_eq!(send(server, sent)?, end - start);
    }
    Ok(())
}

/// The process that is killed. It notes everything that a device was told.
fn run(folder: &Path) {
    let mut told = File::create(folder.with_extension("told")).unwrap();
    let mut server = Server::open(folder).unwrap();
    let mut number = 0;
    let mut try_once = || {
        sync(&mut server, &mut number, |len, number| {
            told.write_all(format!("{len} {number}\n").as_bytes())
        })
    };
    // The same process goes on after an error, for example when the disk is no longer full.
    try_once().or_else(|_| try_once()).unwrap();

    // Garbage goes at the second of these times. What the files need has to stay, see `check`.
    let try_once = || {
        let garbage = [b"four", b"five"].map(|chunk| server.store.put(chunk));
        server.collect(0, None)?;
        server.collect(LATER, None)?;
        for chunk in garbage {
            assert!(server.store.get(&chunk?).is_err(), "still there");
        }
        Ok::<_, Error>(())
    };
    try_once().or_else(|_| try_once()).unwrap();
}

/// Starts this program again as the process that is killed, with an empty folder.
fn start(folder: &Path, args: &[&str]) -> bool {
    let _ = fs::remove_dir_all(folder);
    let _ = fs::remove_file(folder.with_extension("told"));
    fs::create_dir(folder).unwrap();
    start_again(folder, args)
}

/// Like [`start`], but with what is in the folder already.
fn start_again(folder: &Path, args: &[&str]) -> bool {
    let trace = folder.with_extension("trace");
    strace::strace(&trace, strace::WRITES, args, FOLDER, folder.as_ref())
}

/// Starts the server again. Returns whether a device had an answer from it before.
fn check(folder: &Path) -> bool {
    let told = fs::read_to_string(folder.with_extension("told")).unwrap_or_default();
    let mut last = told.lines().last().unwrap_or("0 0").split(' ');
    let mut next = || last.next().unwrap().parse::<i64>().unwrap();
    let (told, number) = (next() as usize, next());

    let mut server = Server::open(folder).unwrap();
    let mut ends = batches().into_iter().scan(0, |end, batch| {
        *end += batch.len();
        Some(*end)
    });
    let next_end = ends.find(|&end| end > told).unwrap_or(told);
    let all: Vec<_> = batches().into_iter().flatten().collect();
    let entries = pull(&mut server);
    assert!(
        [told, next_end].contains(&entries.len()),
        "{} entries, but the device knows {told}",
        entries.len()
    );
    assert_consistent(&server, &entries, &all);

    if number > 0 {
        // The device had an answer to a request with this number, so this one is overtaken.
        let op = Op::Create {
            id: FileId(9),
            parent: FileId::ROOT,
            name: "late".into(),
            kind: Kind::Folder,
        };
        let late = Request {
            device: DEVICE,
            number,
            cursor: cursor_after(Cursor::START, &entries),
            batch: vec![(op, Vec::new())],
        };
        assert_eq!(server.handle(&late).unwrap(), []);
    }

    // More than the killed process can have used.
    sync(&mut server, &mut 1000, |_, _| Ok(())).unwrap();
    let entries = pull(&mut server);
    assert_eq!(entries.len(), all.len());
    assert_consistent(&server, &entries, &all);
    number > 0
}

/// As a device that knows nothing yet.
fn pull(server: &mut Server) -> Vec<(i64, Op)> {
    let request = Request {
        device: DEVICE + 1,
        number: 1,
        cursor: Cursor::START,
        batch: Vec::new(),
    };
    server.handle(&request).unwrap()
}

/// The entries are the first ones of `all`, and every version of every file can be read.
fn assert_consistent(server: &Server, entries: &[(i64, Op)], all: &[(Op, Vec<&[u8]>)]) {
    let mut tree = Tree::default();
    for ((device, op), (expected, _)) in entries.iter().zip(all) {
        assert_eq!((*device, op), (DEVICE, expected));
        tree.apply(op).unwrap();
        if let Some(content) = op.content() {
            let chunks: Vec<Hash> = server.chunks(content).unwrap().unwrap();
            let chunks = chunks.iter().map(|hash| server.store.get(hash).unwrap());
            let bytes = chunks.collect::<Vec<_>>().concat();
            assert_eq!(blake3::hash(&bytes), content.0);
        }
    }
}

/// Kills the server after it wrote its last commit, but before that was safe. The next process finds
/// it and must not tell anyone before it is. Its first request is one that the server had already, so
/// answering that writes nothing.
fn check_restart_before_sync(folder: &Path, trace: &str) {
    let is_sync = |line: &&str| line.starts_with("fsync(") && line.contains(".sqlite-wal>");
    let until_told = trace.rsplit_once(".told>").unwrap().0;
    let syncs = until_told.lines().filter(|line| line.starts_with("fsync("));
    let fault = format!("inject=fsync:signal=KILL:when={}", syncs.count());
    assert!(!start(folder, &["-e", &fault]));

    assert!(start_again(folder, &[]));
    let told = fs::read_to_string(folder.with_extension("told")).unwrap();
    assert_eq!(told, format!("{} 1\n", batches().concat().len()));
    let trace = fs::read_to_string(folder.with_extension("trace")).unwrap();
    let until_told = trace.split_once(".told>").unwrap().0;
    assert!(until_told.lines().any(|line| is_sync(&line)), "{trace}");
}

fn main() {
    if !cfg!(target_os = "linux") {
        println!("skipped, because there is no strace");
        return;
    }
    if let Some(folder) = env::var_os(FOLDER) {
        return run(Path::new(&folder));
    }
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("kills");
    assert!(start(&folder, &[]));
    check(&folder);

    let trace = folder.with_extension("trace");
    let counts = strace::count(&trace);
    let trace = fs::read_to_string(trace).unwrap();
    for call in ["pwrite64", "fsync", "rename", "unlink"] {
        assert!(counts.contains_key(call), "no {call} in {counts:?}");
    }
    // Being killed does not show this, only a power failure would.
    for (before, line) in trace.lines().zip(trace.lines().skip(1)) {
        let is_safe = before.starts_with("fsync(") && before.contains(".sqlite-wal>");
        assert!(!line.contains(".told>") || is_safe, "told after {before}");
    }

    check_restart_before_sync(&folder, &trace);

    strace::try_all(&counts, |thread, fault| {
        let folder = folder.with_file_name(format!("kills-{thread}"));
        let is_done = start(&folder, &["-e", fault]);
        let has_answered = check(&folder);
        if fault.contains("KILL") {
            assert!(!is_done, "not killed");
        } else {
            assert!(is_done || !has_answered, "does not go on after an error");
        }
    });
}
