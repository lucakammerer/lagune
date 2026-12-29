use std::{
    env, fs,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
    thread,
};

use super::*;
use crate::Space;

/// Longer than the first part of it.
const SIZE: u64 = 100_000_000;

/// In seconds. Then the collection removes everything that nobody needs or holds.
const LATER: i64 = 100 * 24 * 60 * 60;

fn empty_folder(test: &str) -> PathBuf {
    let folder = env::temp_dir().join(format!("cloud-{test}-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir(&folder).unwrap();
    folder
}

/// How long the first chunk of [`first_part`] is.
const CHUNK: u64 = 4 * 1024 * 1024;

/// Another one for every name.
fn first_part(name: u8) -> Vec<u8> {
    vec![name; 5_000_000]
}

fn first_chunk(name: u8) -> Hash {
    let chunk = storage::chunks(&*first_part(name)).next();
    blake3::hash(&chunk.unwrap().unwrap())
}

fn begin(server: &Server, device: i64, name: u8) -> Result<(), Error> {
    server.upload(device, Some(name.into()), |file| {
        server.make_room_for(file, Some(SIZE))?;
        let part = first_part(name);
        server.receive(file, &*part, Some(SIZE), || Ok(()))??;
        assert_eq!(file.chunks[0], first_chunk(name));
        Ok(())
    })
}

fn is_there(server: &Server, name: u8) -> bool {
    server.store.get(&first_chunk(name)).is_ok()
}

/// As if so much time had passed.
fn pass(server: &Server, time: Duration) {
    for upload in lock(&server.unfinished.0).values_mut() {
        upload.last -= time;
    }
}

#[test]
fn what_nobody_goes_on_with_is_gone_after_a_day() {
    let folder = empty_folder("old-uploads");
    let server = Server::open(&folder).unwrap();
    begin(&server, 1, 1).unwrap();
    begin(&server, 1, 2).unwrap();
    pass(&server, LIFE / 2);
    server.collect(0, None).unwrap();
    assert!(is_there(&server, 1) && is_there(&server, 2));
    let slow_part = server.upload(1, Some(2), |file| {
        pass(&server, LIFE);
        server.collect(LATER, None)?;
        Ok(file.arrived)
    });
    assert!(slow_part.unwrap() > 0);
    assert!(!is_there(&server, 1) && is_there(&server, 2));
    pass(&server, LIFE);
    server.collect(0, None).unwrap();
    assert!(!is_there(&server, 2));
    assert!(lock(&server.unfinished.0).is_empty());
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn the_oldest_has_to_go_if_there_are_too_many() {
    let folder = empty_folder("many-uploads");
    let server = Server::open(&folder).unwrap();
    begin(&server, 1, 1).unwrap();
    let done = server.upload(1, Some(2), |file| {
        file.finish();
        Ok(())
    });
    done.unwrap();
    let add = |name| server.upload(1, Some(name), |_| Ok(())).unwrap();
    let most = u128::try_from(MOST).unwrap();
    (3..=most).for_each(add);
    // This one takes the place of the one that is done.
    add(most + 1);
    assert!(is_there(&server, 1));
    add(most + 2);
    assert!(!is_there(&server, 1));
    assert_eq!(lock(&server.unfinished.0).len(), MOST);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_part_on_its_way_cannot_save_what_was_stopped() {
    let folder = empty_folder("stopped-uploads");
    let server = Server::open(&folder).unwrap();
    for name in [1, 2] {
        begin(&server, 1, name).unwrap();
    }
    begin(&server, 2, 3).unwrap();
    let part = server.upload(1, Some(1), |_| {
        server.forget_uploads(1, Some(1));
        // It may need the chunks at any moment.
        assert!(is_there(&server, 1));
        Ok(())
    });
    part.unwrap();
    assert!(!is_there(&server, 1) && is_there(&server, 2));
    server.retire(1).unwrap();
    assert!(!is_there(&server, 2) && is_there(&server, 3));
    fs::remove_dir_all(folder).unwrap();
}

/// A disk with so many bytes free as the result says, and those that the first chunks of `names` do not take
/// from it, which would be in `folder`.
fn disk(folder: &Path, names: &[u8]) -> (Arc<AtomicU64>, Arc<Space>) {
    let least = Arc::new(AtomicU64::new(u64::MAX / 2));
    let chunks = names.iter().map(|name| first_chunk(*name).to_string());
    let chunks: Vec<_> = chunks
        .map(|chunk| folder.join(&chunk[..2]).join(&chunk))
        .collect();
    let same = least.clone();
    let space = Space::measured(1, move || {
        let free = chunks.iter().filter(|chunk| !chunk.exists()).count();
        Ok(same.load(Ordering::SeqCst) + CHUNK * u64::try_from(free).unwrap())
    });
    (least, space.into())
}

/// Neither another file or a device, nor another account on the same disk.
#[test]
fn what_was_left_behind_keeps_nobody_out() {
    let folder = empty_folder("room-for-uploads");
    let [ours, theirs] = ["ours", "theirs"].map(|name| folder.join(name));
    let (least, space) = disk(&ours, &[1]);
    let [ours, theirs] = [ours, theirs].map(|folder| {
        fs::create_dir(&folder).unwrap();
        let server = Server::open_with(&folder, space.clone(), None);
        let server = Arc::new(server.unwrap());
        space.share(&server);
        server
    });
    type Way = fn(&Server) -> Result<(), Error>;
    // Each time a little less is free than it needs, as long as the other one is there.
    let ways: [(&Server, u64, Way); 5] = [
        (&ours, SIZE, |server| begin(server, 1, 2)),
        (&theirs, SIZE, |server| begin(server, 1, 2)),
        (&theirs, 0, |server| server.begin(Some(5)).map(drop)),
        (&ours, 0, |server| server.make_room(2, 5)),
        (&theirs, 0, |server| server.put_one(2, b"bytes").map(drop)),
    ];
    for (server, free, send) in ways {
        least.store(u64::MAX / 2, Ordering::SeqCst);
        begin(&ours, 1, 1).unwrap();
        least.store(free, Ordering::SeqCst);
        let full = send(server).unwrap_err();
        assert!(matches!(full, Error::Refused(Refusal::Full)), "{full:?}");
        assert!(is_there(&ours, 1));
        pass(&ours, ROOM);
        space.pass(ROOM);
        send(server).unwrap();
        assert!(!is_there(&ours, 1));
        server.forget_uploads(1, None);
    }
    fs::remove_dir_all(folder).unwrap();
}

/// Three uploads that nobody has gone on with for long, and a full disk.
fn three_left(test: &str, names: &[u8]) -> (PathBuf, Arc<AtomicU64>, Arc<Server>) {
    let folder = empty_folder(test);
    let (least, space) = disk(&folder, names);
    let server = Server::open_with(&folder, space.clone(), None);
    let server = Arc::new(server.unwrap());
    space.share(&server);
    for name in [1, 2, 3] {
        begin(&server, 1, name).unwrap();
    }
    pass(&server, ROOM);
    space.pass(ROOM);
    least.store(0, Ordering::SeqCst);
    (folder, least, server)
}

fn are_left(server: &Server) -> [bool; 3] {
    [1, 2, 3].map(|name| is_there(server, name))
}

fn is_full(result: Result<(), Error>) -> bool {
    matches!(result, Err(Error::Refused(Refusal::Full)))
}

/// Otherwise a file that never fits would cost everybody what they have sent so far, with every try.
#[test]
fn only_so_much_goes_as_somebody_needs() {
    let (folder, _, server) = three_left("just-enough-room", &[1, 2, 3]);
    assert!(is_full(server.make_room(2, 3 * CHUNK)));
    assert_eq!(are_left(&server), [true; 3]);
    server.make_room(2, 3 * CHUNK / 2).unwrap();
    assert_eq!(are_left(&server), [false, false, true]);
    fs::remove_dir_all(folder).unwrap();
}

/// As XFS, Btrfs and ZFS do it.
#[test]
fn not_all_goes_if_the_disk_says_only_later_what_is_free() {
    let (folder, least, server) = three_left("late-room", &[]);
    for _ in 0..3 {
        assert!(is_full(server.make_room(2, CHUNK / 2)));
        assert_eq!(are_left(&server), [false, true, true]);
    }
    least.store(CHUNK, Ordering::SeqCst);
    server.make_room(2, CHUNK / 2).unwrap();
    assert_eq!(are_left(&server), [false, true, true]);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn what_goes_for_one_is_there_for_the_next() {
    let (folder, least, server) = three_left("room-for-two", &[]);
    let clearing = lock(&server.space.cleared);
    let same = server.clone();
    // Not in a scope, which would wait for ever if this test failed.
    let next = thread::spawn(move || same.make_room(2, CHUNK / 2));
    thread::sleep(Duration::from_millis(100));
    least.store(CHUNK, Ordering::SeqCst);
    drop(clearing);
    next.join().unwrap().unwrap();
    assert_eq!(are_left(&server), [true; 3]);
    fs::remove_dir_all(folder).unwrap();
}
