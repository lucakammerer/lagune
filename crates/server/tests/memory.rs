//! How much memory a device needs for each file. It has to be so little that 700,000 of them stay below
//! the 300 MB of SPEC.md, see `benches/many_files.rs`. This is the only test here, because everything in
//! the process counts.

mod common;
#[path = "common/many_files.rs"]
mod many_files;

use std::fs;

use client::{Device, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use many_files::{drop_events, everything, path};
use peak_alloc::PeakAlloc;
use protocol::Cursor;

const FILES: usize = 5_000;

/// The allocator needs about 70 more for each file, which do not count here.
const BYTES_PER_FILE: usize = 340;
/// `lagune check` looks at everything for the first time, and a device needs more for that too.
const BYTES_PER_FILE_AT_FIRST: usize = 400;
/// What does not depend on the number of files, for example for the connection.
const BYTES: usize = 300_000;

#[global_allocator]
static MEMORY: PeakAlloc = PeakAlloc;

#[test]
fn a_device_needs_little_memory_for_each_file() {
    let folder = empty_folder("memory");
    let [server, synced] = ["server", "synced"].map(|name| folder.join(name));
    fs::create_dir(&server).unwrap();
    fs::create_dir(&synced).unwrap();
    create_account(&server, "ada");
    let server = Process::start(&server);
    let login = |name| client::login(&server.url(), "ada", PASSWORD, name).unwrap();
    let ((_, token), (number, own_token)) = (login("another"), login("this"));
    let another = Remote::new(&server.url(), &token);
    let sent = another.sync(1, Cursor::START, &everything(FILES));
    drop(sent.unwrap());

    let before = MEMORY.current_usage();
    let sync = |device: &mut Device, what: &str| {
        MEMORY.reset_peak_usage();
        device.sync().unwrap();
        let most = MEMORY.peak_usage() - before;
        let limit = FILES * BYTES_PER_FILE + BYTES;
        assert!(most < limit, "{what}: {most} bytes, not {limit}");
    };
    let open = || {
        let server = Remote::new(&server.url(), &own_token);
        Device::open(&folder.join("state"), &synced, server, number).unwrap()
    };
    let mut device = open();
    // This needs more, but only once.
    device.sync().unwrap();
    sync(&mut device, "after the first sync");
    drop(device);

    let mut device = open();
    sync(&mut device, "start");
    sync(&mut device, "no changes");
    drop_events(&synced);
    sync(&mut device, "the same if events were dropped");
    // To send a new version, there is a large buffer in addition, but only one.
    let [old, new] = [path(FILES / 2), "moved".into()].map(|path| synced.join(path));
    fs::rename(old, new).unwrap();
    sync(&mut device, "one moved file");
    drop(device);

    MEMORY.reset_peak_usage();
    client::check(&synced, true).unwrap();
    let most = MEMORY.peak_usage() - before;
    let limit = FILES * BYTES_PER_FILE_AT_FIRST + BYTES;
    assert!(most < limit, "check: {most} bytes, not {limit}");
}
