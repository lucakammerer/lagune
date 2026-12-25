//! Kills the server at each of its writes, or lets the write fail, and starts it again. `strace`
//! does that, so SQLite's own writes are included.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File},
    io::{self, Write},
    panic,
    path::Path,
    process::{Command, ExitStatus},
    thread,
};

use blake3::Hash;
use engine::{Content, FileId, Kind, Op, Tree};
use protocol::Refusal;
use server::{Error, Request, Server};

/// Everything that changes something on the disk. Opening a file can create it too, but what that
/// leaves is there at the next one of these.
const WRITES: &str = "?write,?writev,?pwrite64,?pwritev,?pwritev2,?fsync,?fdatasync,?sync_file_range,\
    ?ftruncate,?fallocate,?rename,?renameat,?renameat2,?link,?linkat,?unlink,?unlinkat,?mkdir,\
    ?mkdirat,?rmdir";

/// Set in the process that is killed: the folder of the server.
const FOLDER: &str = "KILLED_SERVER";

const DEVICE: i64 = 1;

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

/// Sends what the server does not have yet, as a device does that got no answer. Calls `told` with
/// the length of the journal and the number of the request after every answer.
fn sync(
    server: &mut Server,
    number: &mut i64,
    mut told: impl FnMut(usize, i64) -> io::Result<()>,
) -> Result<(), Error> {
    let mut send = |server: &mut Server, seen: usize, batch| {
        *number += 1;
        let request = Request {
            device: DEVICE,
            number: *number,
            seen: seen as i64,
            batch,
        };
        let entries = server.handle(&request)?;
        told(seen + entries.len(), *number)?;
        Ok::<_, Error>(entries.len())
    };
    let known = send(server, 0, Vec::new())?;
    let mut end = 0;
    for batch in batches() {
        let start = end;
        end += batch.len();
        if known >= end {
            continue;
        }
        assert_eq!(known.max(start), start, "half of a batch");
        // First without the chunks, because the server may have them.
        let named = batch.iter().map(|(op, chunks)| {
            let hashes = chunks.iter().map(|chunk| blake3::hash(chunk));
            (op.clone(), hashes.collect())
        });
        let named: protocol::Batch = named.collect();
        let mut result = send(server, start, named.clone());
        if let Err(Error::Refused(Refusal::Missing(missing))) = &result {
            for chunk in batch.iter().flat_map(|(_, chunks)| chunks) {
                if missing.contains(&blake3::hash(chunk)) {
                    server.store.put(chunk)?;
                }
            }
            result = send(server, start, named);
        }
        assert_eq!(result?, end - start);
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
}

/// Starts this program again as the process that is killed, with an empty folder.
fn strace(folder: &Path, args: &[&str]) -> ExitStatus {
    let _ = fs::remove_dir_all(folder);
    let _ = fs::remove_file(folder.with_extension("told"));
    fs::create_dir(folder).unwrap();
    strace_again(folder, args)
}

/// Like [`strace`], but with what is in the folder already.
fn strace_again(folder: &Path, args: &[&str]) -> ExitStatus {
    let output = Command::new("strace")
        .args(["-qq", "-y", "-o"])
        .arg(folder.with_extension("trace"))
        .args(["-e", &format!("trace={WRITES}")])
        .args(args)
        .arg(env::current_exe().unwrap())
        .env(FOLDER, folder)
        .output()
        .expect("this test needs strace");
    output.status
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
            seen: entries.len() as i64,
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
        seen: 0,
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
    assert!(!strace(folder, &["-e", &fault]).success());

    assert!(strace_again(folder, &[]).success());
    let told = fs::read_to_string(folder.with_extension("told")).unwrap();
    assert_eq!(told, format!("{} 1\n", batches().concat().len()));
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
    assert!(!strace(folder, &["-e", &fault]).success());

    let name = blake3::hash(b"one").to_string();
    let chunks = folder.join(&name[..2]);
    assert!(chunks.join(&name).exists());
    assert!(strace_again(folder, &[]).success());
    let trace = fs::read_to_string(folder.with_extension("trace")).unwrap();
    assert!(!trace.contains(&name), "sent again: {trace}");
    // The first answer is to a request that names nothing.
    let until_told = trace.split(".told>").nth(1).unwrap();
    let until_commit = until_told.rsplit_once("pwrite64(").unwrap().0;
    let sync = format!("<{}>", chunks.display());
    assert!(until_commit.contains(&sync), "no sync of {sync}: {trace}");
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
    assert!(strace(&folder, &[]).success());
    check(&folder);

    // strace counts every system call for itself.
    let trace = fs::read_to_string(folder.with_extension("trace")).unwrap();
    let mut counts = BTreeMap::new();
    for line in trace.lines() {
        *counts.entry(line.split_once('(').unwrap().0).or_insert(0) += 1;
    }
    for call in ["pwrite64", "fsync", "rename"] {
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

    let steps = counts
        .iter()
        .flat_map(|(call, &count)| (1..=count).map(move |step| (call, step)));
    let faults: Vec<_> = steps
        .flat_map(|(call, step)| {
            ["signal=KILL", "error=ENOSPC"]
                .map(|fault| format!("inject={call}:{fault}:when={step}"))
        })
        .collect();

    let threads = 4;
    thread::scope(|scope| {
        for thread in 0..threads {
            let faults = faults.iter().skip(thread).step_by(threads);
            let folder = folder.with_file_name(format!("kills-{thread}"));
            scope.spawn(move || {
                for fault in faults {
                    let result = panic::catch_unwind(|| {
                        let is_done = strace(&folder, &["-e", fault]).success();
                        let has_answered = check(&folder);
                        if fault.contains("KILL") {
                            assert!(!is_done, "not killed");
                        } else {
                            assert!(is_done || !has_answered, "does not go on after an error");
                        }
                    });
                    assert!(result.is_ok(), "failed with strace -e {fault}");
                }
            });
        }
    });
}
