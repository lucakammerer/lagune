//! In a file of its own, because the system can drop the events of other tests at the same time.
#![cfg(target_os = "macos")]

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use fsevents::{Kind, Stream, now};

/// On GitHub the system drops events in most of the rounds, and that of the marker with them.
#[test]
fn a_flush_works_although_the_system_drops_events() {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("too-much");
    for round in 0..6 {
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        let stream = Stream::start(&path, Path::new("marker"), now()).unwrap();
        thread::scope(|scope| {
            for writer in 0..4 {
                let path = &path;
                scope.spawn(move || {
                    for number in 0..500 {
                        let name = path.join(format!("{writer}-{number}"));
                        fs::write(&name, "").unwrap();
                        fs::rename(&name, name.with_extension("moved")).unwrap();
                    }
                });
            }
        });
        stream.flush().unwrap();
        let events = stream.wait(Duration::ZERO);
        let is_everything = events
            .iter()
            .any(|event| event.kind == Kind::Rescan && event.path == Path::new(""));
        let paths: BTreeSet<_> = events.iter().map(|event| &event.path).collect();
        for entry in fs::read_dir(&path).unwrap() {
            let name = PathBuf::from(entry.unwrap().file_name());
            assert!(is_everything || paths.contains(&name), "{round}");
        }
        assert_eq!(fs::read_dir(&path).unwrap().count(), 2000);
    }
}
