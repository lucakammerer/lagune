//! Lets a process be killed at each of its writes, or lets the write fail. SQLite's own writes are
//! included.

use std::{
    collections::BTreeMap, env, ffi::OsStr, fs, panic, path::Path, process::Command, thread,
};

/// Everything that changes something on the disk. Opening a file can create it too, but what that
/// leaves is there at the next one of these.
pub const WRITES: &str = "?write,?writev,?pwrite64,?pwritev,?pwritev2,?fsync,?fdatasync,?syncfs,\
    ?sync_file_range,?ftruncate,?fallocate,?rename,?renameat,?renameat2,?link,?linkat,?unlink,\
    ?unlinkat,?mkdir,?mkdirat,?rmdir";

/// Starts this program again with the variable `name` set to `value`. Every system call of `calls` goes
/// to the file `trace`. Whether it succeeded.
#[allow(dead_code, reason = "some tests start another program")]
pub fn strace(trace: &Path, calls: &str, args: &[&str], name: &str, value: &OsStr) -> bool {
    let output = command(trace, calls, args, name, value).output();
    output.expect("this test needs strace").status.success()
}

/// The same, but does not start it yet.
pub fn command(trace: &Path, calls: &str, args: &[&str], name: &str, value: &OsStr) -> Command {
    let mut command = Command::new("strace");
    command
        .args(["-qq", "-y", "-o"])
        .arg(trace)
        .args(["-e", &format!("trace={calls}")])
        .args(args)
        .arg(env::current_exe().unwrap())
        .env(name, value);
    command
}

/// How often each system call is in a trace. strace counts every one for itself.
pub fn count(trace: &Path) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for line in fs::read_to_string(trace).unwrap().lines() {
        let call = line.split_once('(').unwrap().0;
        *counts.entry(call.to_string()).or_insert(0) += 1;
    }
    counts
}

/// The arguments for strace for every fault that is possible at one of `counts`.
pub fn faults(counts: &BTreeMap<String, usize>) -> Vec<String> {
    let steps = counts
        .iter()
        .flat_map(|(call, &count)| (1..=count).map(move |step| (call, step)));
    steps
        .flat_map(|(call, step)| {
            ["signal=KILL", "error=ENOSPC"]
                .map(|fault| format!("inject={call}:{fault}:when={step}"))
        })
        .collect()
}

/// Calls `check` with each of `faults`. The number is that of the thread, so that each can have a folder
/// of its own.
pub fn try_all(faults: &[String], check: impl Fn(usize, &str) + Sync) {
    let threads = 4;
    let check = &check;
    thread::scope(|scope| {
        for thread in 0..threads {
            let faults = faults.iter().skip(thread).step_by(threads);
            scope.spawn(move || {
                for fault in faults {
                    let run = panic::AssertUnwindSafe(|| check(thread, fault));
                    let result = panic::catch_unwind(run);
                    assert!(result.is_ok(), "failed with strace -e {fault}");
                }
            });
        }
    });
}
