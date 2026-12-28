//! Names that somebody made to harm whoever unpacks them in the synced folder. APFS takes none of them,
//! because they are not Unicode.
#![cfg(target_os = "linux")]

use std::{
    ffi::OsStr,
    fs,
    os::unix::ffi::OsStrExt,
    path::Path,
    time::{Duration, Instant},
};

use client::Folder;
use engine::{FileId, Synced, Tree};

/// They are no text, so all of them are shown with the same two replacement characters. The next
/// one must not take longer the more there are.
#[test]
fn many_names_that_look_alike_do_not_hold_up_a_scan() {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("look-alike");
    let _ = fs::remove_dir_all(&path);
    fs::create_dir(&path).unwrap();
    for first in 0x80..0xb0 {
        for second in 0x80..0xc0 {
            fs::write(path.join(OsStr::from_bytes(&[first, second])), "").unwrap();
        }
    }
    let mut folder = Folder::open(&path).unwrap();
    let mut last_id = 0;
    let mut new_id = |_: &str| {
        last_id += 1;
        FileId(last_id)
    };
    let start = Instant::now();
    let result = folder.scan(&Synced::default(), &Tree::default(), &mut new_id);
    let elapsed = start.elapsed();
    result.unwrap();
    assert_eq!(folder.left_out().len(), 3072);
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}
