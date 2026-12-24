# Decisions

## The gate is `./gate.sh`
The plan asks for a green gate without defining one. It is formatting, clippy with warnings as errors, all tests and a minute of simulation with fresh seeds, with `--locked` so a stale lockfile fails.

## The engine is `no_std`
SPEC.md demands no IO, no clock, no threads and the same result for the same input. All of the forbidden APIs, and the randomly seeded `HashMap`, live in `std`, so the engine uses only `core` and `alloc`. `#![no_std]` does not stop a dependency from using `std`, so a test builds the engine for `x86_64-unknown-none`, which has none. Consequence: engine dependencies must support `no_std`; engine tests may use `std`.

## Tree model
- **Ids are 128 bits and come from the caller.** Devices create files offline, so ids must be unique without a server, and the engine has no randomness.
- **Only empty folders can be deleted.** Deleting a folder is one operation per entry, so a file the planner does not know about blocks the deletion instead of vanishing with it.
- **Names are compared exactly.** `a` and `A`, or two Unicode forms of `é`, are different names, as on Linux. Platforms that cannot store both have to handle that in their adapter, where it can be shown to the user.
- **Names are Unicode.** Linux allows names that are not valid UTF-8, the other platforms cannot show them. The adapter has to report such files as not synced, never rename them.
- **`proptest` (engine tests only)** generates the operations and shrinks a failure to a short list. It saves failing seeds to `crates/engine/tests/tree.regressions`; commit that file with the fix.

## Merge
- **First the outcome, then the way there.** `merge` puts the changes of both sides since the last sync into one tree. `plan` then says how the remote tree becomes that tree, and how the local one does. So there is one planner for both directions, and neither waits for the other.
- **Existence, place and content are merged one by one.** One user can move a file while another edits it. Folder and name together are one place: moving a file and renaming it elsewhere at the same time is a conflict.
- **With any conflict nothing is synced at all**, so nothing gets lost. That includes changes that are fine alone but not together, such as two new files with one name. What to do instead is the next task.
- **The last synced state is not a tree, only a list of entries.** Each finished operation is recorded in it at once, otherwise a half-finished sync would look like changes by the user. If two users moved different folders, that list can even contain a circle for a moment, which `Tree` would rightly refuse.

## Planner
- **A plan is used until one of the trees changes**, then made anew from the trees alone. It is never stored, so nothing else has to survive a restart. Making it anew after every operation was simpler, but the time for a first sync grew with the square of the number of files.
- **Whatever blocks an operation is done first.** Trying everything blocked again and again also took quadratic time. Only operations on folders nested thousands of levels deep still cost more, because every move checks all folders above.
- **Swapped names take a detour.** If names block each other in a circle, one file moves to the root as `.cloud-<id>` and then to its place. Until the last step, others can see that name. The alternative, applying several operations as one, needs atomic batches in the server, which do not exist yet.
- **An id keeps its kind.** If one changes between file and folder anyway, the planner deletes and creates it. The adapter should give a new id instead, because file systems reuse inode numbers.

## Simulator
- **The disk does not use the engine's tree.** It is a map from path to bytes, and the server is compared with it by path, so a mistake in the tree cannot hide itself. The server does share the tree with the engine, and disks share its ids; `tests/tree.rs` checks that one against its own model.
- **Bytes count as written once the server accepted them**, whether or not there was a pause before they were replaced. What the user replaces or deletes before that was never sent, so no engine could keep it.
- **Checks after every pause, not only at the end:** every disk has what the users want, the server has the same paths and bytes, every byte is still in the tree or the history, no operation refused, no endless plan, and no deletion on one side of a file the other side still has. The last one is what makes a move done as delete plus upload fail.
- **One to three devices, whose users never contradict each other.** The simulator notes what each change writes and relies on, and drops a change that would clash with one that has not arrived yet. About one in eight is dropped. An engine that reports a conflict is therefore wrong.
- **The users' changes alone say how everything must end.** Comparing only the devices with each other would let an engine pass that brings deleted files back everywhere.
- **A download checks the disk first.** If the user changed the file or took the place since the last scan, the device scans again. Bytes that a download replaces must have been sent before.
- **The server refuses an operation from a device that has not seen the whole journal.** This is the simplest rule that never undoes an unknown change. The price: while several devices send at once, each plans anew after every operation of another one. The real server has to accept several operations at once, or refuse only what touches the same files.
- **The device reads a file where the last scan saw it**, as a real one would, instead of searching the disk for it. If the file moved since, the bytes there are missing or wrong and it scans again.
- **"No end" means more than three operations per file** for one device, on its disk and the server together: an edit, a detour and the move. It also means that something is left to do after every device has synced twice. The fixed limit of 1,000 was looser for the small histories and too low for a first sync of 100,000 files.
- **The speed tests use the limits for the release build in debug builds too.** Quadratic time misses them by far in both, so the gate needs no second build. For the first sync the limit is per device, because a second one now downloads everything, and it no longer includes the comparison of the whole outcome afterwards.
- **Every history runs in its own thread**, so a panic or a hang is reported with its seed too.
- **`--seed N` runs one history, `--seconds N` continues with N+1, N+2 and so on.** Wrong arguments fail, so that a typo in a gate cannot turn into a run that checks nothing.
- **`oorandom`** is a small generator with one fixed algorithm. `rand` documents that `StdRng` and `SmallRng` may change with any release, which would make old seeds worthless. **`blake3`** is the hash from SPEC.md; its `pure` feature avoids a C compiler.
