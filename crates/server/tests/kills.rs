//! Kills the server at each of its writes, or lets the write fail, and starts it again. Also cuts the
//! power, but only on a copy: [`Disk`] makes one from what `strace` saw, without what was not synced.

#[path = "common/disk.rs"]
mod disk;
#[path = "common/strace.rs"]
mod strace;

use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    io::{self, Write},
    panic,
    path::Path,
    thread,
};

use blake3::{Hash, Hasher};
use disk::Disk;
use engine::{Content, FileId, Kind, Op, Tree};
use protocol::{Cursor, Refusal};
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
        // A program saved a file as a new one, and nobody may ever see that there is none.
        vec![
            (Op::Delete { id: FileId(3) }, Vec::new()),
            create(4, 1, "a", vec![b"four", b"two"]),
        ],
    ]
}

fn cursor_after(cursor: Cursor, entries: &[(i64, Op)]) -> Cursor {
    entries
        .iter()
        .fold(cursor, |cursor, entry| cursor.after(entry))
}

/// Sends what the server does not have yet, as a device does that got no answer. It sends only the
/// chunks that the server asks for, so some can be from a process that was killed. Calls `told` with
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
        let hashes = |chunks: &[&[u8]]| chunks.iter().map(|chunk| blake3::hash(chunk)).collect();
        let ops = batch
            .iter()
            .map(|(op, chunks)| (op.clone(), hashes(chunks)));
        let ops: protocol::Batch = ops.collect();
        let mut result = send(server, ops.clone());
        if let Err(Error::Refused(Refusal::Missing(missing))) = &result {
            for chunk in batch.iter().flat_map(|(_, chunks)| chunks) {
                if missing.contains(&blake3::hash(chunk)) {
                    server.store.put(chunk)?;
                }
            }
            result = send(server, ops);
        }
        assert_eq!(result?, end - start);
    }
    Ok(())
}

/// The process that is killed. It notes everything that a device was told.
fn run(folder: &Path) {
    let is_restarted = folder.join("journal.sqlite").exists();
    let mut told = File::create(folder.with_extension("told")).unwrap();
    let mut server = Server::open(folder).unwrap();
    let mut number = 0;
    let mut told = |len, number| told.write_all(format!("{len} {number}\n").as_bytes());
    if is_restarted {
        // The server had this request already, so answering it writes nothing.
        told(pull(&mut server, DEVICE).len(), 1).unwrap();
        // More than the killed process can have used.
        number = 1000;
    }
    let mut try_once = || sync(&mut server, &mut number, &mut told);
    // The same process goes on after an error, for example when the disk is no longer full.
    try_once().or_else(|_| try_once()).unwrap();

    // Garbage goes at the second of these times. What the files need has to stay, see `check`.
    let try_once = || {
        let garbage = [b"five", b"nine"].map(|chunk| server.store.put(chunk));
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
    let entries = pull(&mut server, DEVICE + 1);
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

    // More than the killed processes can have used.
    sync(&mut server, &mut 2000, |_, _| Ok(())).unwrap();
    let entries = pull(&mut server, DEVICE + 1);
    assert_eq!(entries.len(), all.len());
    assert_consistent(&server, &entries, &all);
    number > 0
}

/// As a device that knows nothing yet.
fn pull(server: &mut Server, device: i64) -> Vec<(i64, Op)> {
    let request = Request {
        device,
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
    let len = batches().concat().len();
    assert_eq!(told, format!("{len} 1\n{len} 1001\n"));
    let trace = fs::read_to_string(folder.with_extension("trace")).unwrap();
    let until_told = trace.split_once(".told>").unwrap().0;
    assert!(until_told.lines().any(|line| is_sync(&line)), "{trace}");
}

/// Being killed does not show this, only a power failure would: a file gets its name when its bytes
/// are safe, and nothing is written to the journal before all names in the folders are.
fn check_order(trace: &str) {
    let (mut synced, mut unsafe_folders) = (BTreeSet::new(), BTreeSet::new());
    let folder_of = |path: &str| path.rsplit_once('/').unwrap().0.to_owned();
    for line in trace.lines() {
        let open_file = line.split(['<', '>']).nth(1).unwrap_or_default();
        let mut names = line.split('"').skip(1).step_by(2);
        match line.split_once('(').unwrap().0 {
            "fsync" | "fdatasync" => {
                synced.insert(open_file);
                unsafe_folders.remove(open_file);
            }
            "mkdir" => {
                unsafe_folders.insert(folder_of(names.next().unwrap()));
            }
            "rename" => {
                assert!(synced.contains(names.next().unwrap()), "{line}");
                unsafe_folders.insert(folder_of(names.next().unwrap()));
            }
            _ => {
                synced.remove(open_file);
                let is_safe = unsafe_folders.is_empty() || !open_file.ends_with(".sqlite-wal");
                assert!(is_safe, "{unsafe_folders:?} before {line}");
            }
        }
    }
}

/// Kills the server after a chunk got its name, but before that was safe. The next process has the
/// chunk, so the device does not send it again. The journal must not name it before it is safe.
fn check_restart_before_name_is_safe(folder: &Path, trace: &str) {
    let until_name = trace.split_once("rename(").unwrap().0;
    let syncs = until_name.lines().filter(|line| line.starts_with("fsync("));
    let fault = format!("inject=fsync:signal=KILL:when={}", syncs.count() + 1);
    assert!(!start(folder, &["-e", &fault]));

    let name = blake3::hash(b"one").to_string();
    let chunks = folder.join(&name[..2]);
    assert!(chunks.join(&name).exists());
    assert!(start_again(folder, &[]));
    let trace = fs::read_to_string(folder.with_extension("trace")).unwrap();
    let is_name = |line: &str| line.starts_with("rename(") && line.contains(&name);
    assert!(!trace.lines().any(is_name), "sent again: {trace}");
    // The first two answers are to requests that name nothing.
    let until_told = trace.split(".told>").nth(2).unwrap();
    let until_commit = until_told.rsplit_once("pwrite64(").unwrap().0;
    let sync = format!("<{}>", chunks.display());
    assert!(until_commit.contains(&sync), "no sync of {sync}: {trace}");
}

/// Like [`start_again`], but the trace is what [`Disk`] needs. Adds it to `trace`.
fn record(folder: &Path, args: &[&str], trace: &mut String) -> bool {
    let file = folder.with_extension("trace");
    let calls = format!("openat,{}", strace::WRITES);
    let args = [&["-xx", "-s", "1000000"], args].concat();
    let is_done = strace::strace(&file, &calls, &args, FOLDER, folder.as_ref());
    *trace += &fs::read_to_string(file).unwrap();
    is_done
}

/// The power fails after any step, and of what was not synced, nothing or any part is on the disk.
fn check_power_failures(folder: &Path, trace: &str, thread: usize, threads: usize) {
    let copy = folder.with_file_name(format!("power-{thread}"));
    let mut disk = Disk::default();
    for (step, line) in trace.lines().enumerate() {
        disk.follow(folder, line);
        // The first 256 folders are all alike.
        let is_same = line.starts_with("mkdir(") || line.starts_with("openat(");
        if is_same || step % threads != thread {
            continue;
        }
        for seed in 0..4 {
            let mut random = Hasher::new().update(&[seed]).finalize_xof();
            let mut byte = [0];
            disk.after_power_failure(&copy, || {
                random.fill(&mut byte);
                seed > 0 && byte[0] % 2 == 0
            });
            let result = panic::catch_unwind(|| check(&copy));
            assert!(
                result.is_ok(),
                "power failure {seed} at step {step}: {line}"
            );
        }
    }
}

/// A sync does not happen, because the process is killed or the disk has an error. If that ends the
/// process, it is started again and finds what is not safe. Then the power fails after an answer.
fn check_power_failure_after(folder: &Path, fault: &str) {
    let _ = fs::remove_dir_all(folder);
    fs::create_dir(folder).unwrap();
    let mut trace = String::new();
    if !record(folder, &["-e", fault], &mut trace) {
        assert!(record(folder, &[], &mut trace));
    }
    let copy = folder.with_extension("copy");
    let mut disk = Disk::default();
    for line in trace.lines() {
        if disk.follow(folder, line) {
            disk.after_power_failure(&copy, || false);
            assert!(check(&copy));
        }
    }
}

/// `syncs` is how often the process syncs something.
fn check_power(folder: &Path, syncs: usize) {
    let _ = fs::remove_dir_all(folder);
    fs::create_dir(folder).unwrap();
    let mut trace = String::new();
    assert!(record(folder, &[], &mut trace));
    let faults: Vec<_> = (1..=syncs)
        .flat_map(|step| {
            ["signal=KILL", "error=EIO"].map(|fault| format!("inject=fsync:{fault}:when={step}"))
        })
        .collect();

    let threads = 4;
    thread::scope(|scope| {
        for thread in 0..threads {
            let trace = &trace;
            let faults = faults.iter().skip(thread).step_by(threads);
            scope.spawn(move || {
                check_power_failures(folder, trace, thread, threads);
                let folder = folder.with_file_name(format!("kills-sync-{thread}"));
                for fault in faults {
                    let result = panic::catch_unwind(|| check_power_failure_after(&folder, fault));
                    assert!(result.is_ok(), "failed with a power failure after {fault}");
                }
            });
        }
    });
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

    check_order(&trace);

    check_restart_before_sync(&folder, &trace);
    check_restart_before_name_is_safe(&folder, &trace);

    check_power(&folder.with_file_name("kills-recorded"), counts["fsync"]);

    strace::try_all(&strace::faults(&counts), |thread, fault| {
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
