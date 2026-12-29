#![cfg(target_os = "macos")]
//! Temporary: are events that a flush misses late, or lost?

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use fsevents::{Event, Stream, now};

fn missing(names: &[String], events: &[Event]) -> Vec<String> {
    let is_missing = |name: &&String| !events.iter().any(|event| event.path == Path::new(name));
    names.iter().filter(is_missing).cloned().collect()
}

fn check(what: &str, stream: &Stream, names: &[String], before: u64, counts: &mut [usize; 4]) {
    let start = Instant::now();
    stream.flush().unwrap();
    let mut events = stream.wait(Duration::ZERO);
    counts[0] += 1;
    let first = missing(names, &events);
    if first.is_empty() {
        return;
    }
    counts[1] += 1;
    let ids = |events: &[Event]| -> Vec<(PathBuf, u64)> {
        let id = |event: &Event| event.id.unwrap_or(0) - before.min(event.id.unwrap_or(0));
        events.iter().map(|event| (event.path.clone(), id(event))).collect()
    };
    println!("{what}: missing {first:?} after {:?}, has {:?}", start.elapsed(), ids(&events));
    let more = stream.wait(Duration::from_millis(5));
    println!("  without a flush after {:?}: {:?}", start.elapsed(), ids(&more));
    events.extend(more);
    stream.flush().unwrap();
    let more = stream.wait(Duration::ZERO);
    println!("  second flush after {:?}: {:?}", start.elapsed(), ids(&more));
    events.extend(more);
    if missing(names, &events).is_empty() {
        return;
    }
    counts[2] += 1;
    while start.elapsed() < Duration::from_secs(5) {
        let more = stream.wait(Duration::from_millis(500));
        if !more.is_empty() {
            println!("  later after {:?}: {:?}", start.elapsed(), ids(&more));
        }
        events.extend(more);
        if missing(names, &events).is_empty() {
            return;
        }
    }
    counts[3] += 1;
    println!("  lost: {:?}", missing(names, &events));
}

#[test]
fn late_or_lost() {
    let run = |thread: usize| {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("measure-{thread}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        let stream = Stream::start(&path, Path::new("marker"), now()).unwrap();
        let (mut created, mut moved) = ([0; 4], [0; 4]);
        let start = Instant::now();
        let mut round = 0;
        while start.elapsed() < Duration::from_secs(480) {
            round += 1;
            let old: Vec<_> = (0..round % 20).map(|n| format!("{round}-{n}")).collect();
            let new: Vec<_> = old.iter().map(|name| format!("{name}-new")).collect();
            let before = now();
            for name in &old {
                fs::write(path.join(name), "").unwrap();
            }
            check("created", &stream, &old, before, &mut created);
            let before = now();
            for (old, new) in old.iter().zip(&new) {
                fs::rename(path.join(old), path.join(new)).unwrap();
            }
            check("moved", &stream, &new, before, &mut moved);
            for name in &new {
                fs::remove_file(path.join(name)).unwrap();
            }
            stream.flush().unwrap();
            stream.wait(Duration::ZERO);
        }
        println!("{thread}: flushes, missing, also after a second flush, lost: created {created:?}, moved {moved:?}");
    };
    thread::scope(|scope| {
        for thread in 0..4 {
            scope.spawn(move || run(thread));
        }
    });
}
