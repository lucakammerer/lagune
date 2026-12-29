use std::{env, fs, path::PathBuf, process};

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

/// Neither another file or a device, nor another account on the same disk.
#[test]
fn what_was_left_behind_keeps_nobody_out() {
    let folder = empty_folder("room-for-uploads");
    let [ours, theirs] = ["ours", "theirs"].map(|name| folder.join(name));
    let chunk = first_chunk(1).to_string();
    let chunk = ours.join(&chunk[..2]).join(&chunk);
    let free = move || Ok(if chunk.exists() { 0 } else { u64::MAX });
    let space = Arc::new(Space::measured(1, free));
    let [ours, theirs] = [ours, theirs].map(|folder| {
        fs::create_dir(&folder).unwrap();
        let server = Server::open_with(&folder, space.clone(), None);
        let server = Arc::new(server.unwrap());
        space.share(&server);
        server
    });
    type Way = fn(&Server) -> Result<(), Error>;
    let ways: [(&Server, Way); 5] = [
        (&ours, |server| begin(server, 1, 2)),
        (&theirs, |server| begin(server, 1, 2)),
        (&theirs, |server| server.begin(Some(5)).map(drop)),
        (&ours, |server| server.make_room(2, 5)),
        (&theirs, |server| server.put_one(2, b"bytes").map(drop)),
    ];
    for (server, send) in ways {
        begin(&ours, 1, 1).unwrap();
        let full = send(server).unwrap_err();
        assert!(matches!(full, Error::Refused(Refusal::Full)), "{full:?}");
        assert!(is_there(&ours, 1));
        pass(&ours, ROOM);
        send(server).unwrap();
        assert!(!is_there(&ours, 1));
    }
    fs::remove_dir_all(folder).unwrap();
}
