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
- **Existence, place and content are merged one by one.** One user can move a file while another edits it. Folder and name together are one place: moving a file and renaming it elsewhere at the same time is a conflict, see below.
- **The last synced state is not a tree, only a list of entries.** Each finished operation is recorded in it at once, otherwise a half-finished sync would look like changes by the user. If two users moved different folders, that list can even contain a circle for a moment, which `Tree` would rightly refuse.

## Conflicts
The first one to sync wins, because others may have that version already. The version of the second one is kept beside it. The test `conflicts_keep_both_versions` has at least one case for every row.

| One user | The other one | Outcome |
|---|---|---|
| edits a file | edits it too | The first version stays, the second becomes `name (conflict).ext` |
| edits or moves something | deletes it | It stays, with the change |
| moves something | moves it elsewhere | The first place |
| moves and edits a file | edits it | Moved, and both versions as for two edits |
| moves folder `a` into `b` | moves `b` into `a` | The first move, the second one is undone |
| creates something, or moves it to a name | does so with the same name | The first keeps the name, the second becomes `name (conflict)` |
| deletes a folder | creates or edits something in it | The folder comes back with only that in it |
| deletes a folder | moves it, or a folder in it, elsewhere | What was moved stays, with everything in it |

- **Room is made on the local disk first.** Before anything is synced, `merge` returns the copies and new names that are needed, and gives a tree only when they are done, except for copies that do not fit on the disk, see below. They count as changes by the user, so a restart in between finds nothing special. When the new name was part of the merged tree instead, a sync that stopped halfway forgot why the file had it.
- **The id of a copy comes from the file's id and the content.** So a copy is found again instead of made twice, and two devices with the same version make the same copy. If the user changed the copy meanwhile, the next free id is used. If the changed copy is then deleted, the one after it is still found, because every id shortly after the first is looked at.
- **A download replaces a file only if its old content is on the server or in another file on the disk.** The user may delete the fresh copy while the original still looks untouched. The simulator found this.
- **A deletion that loses is forgotten**, so the file counts as new on the side that deleted it. Otherwise the content of a moved folder would look deleted again as soon as the folder is back.
- **A move that is undone is forgotten too.** Its local place counts as the old one from then on. Otherwise, when two moves were undone and only one was back when the sync stopped, the other one counted again and the outcome was another one. Only while it is still there: if the user moves or deletes it before the sync goes on, that is a new change, so `Synced` keeps the real old place for this. Without it, the unchanged place on the server looked like a move by the other user, which won against the new change and brought deleted files back.
- **Two new folders with the same name are not combined**, and neither are two new files with the same content. Both stay, one with a new name. Nothing is lost, but devices that start with the same files get everything twice.
- **Conflict names can be longer than a file system allows.** The adapter has to report such a file as not synced.

## Planner
- **A plan is used until one of the trees changes**, then made anew from the trees alone. It is never stored, so nothing else has to survive a restart. Making it anew after every operation was simpler, but the time for a first sync grew with the square of the number of files.
- **Whatever blocks an operation is done first.** Trying everything blocked again and again also took quadratic time. Only operations on folders nested thousands of levels deep still cost more, because every move checks all folders above.
- **Swapped names take a detour.** If names block each other in a circle, one file is called `.cloud-<id>` until its place is free. It stays in its folder, so only its name is ever wrong, and its next move comes as early as possible.
- **Only the disk ever shows a detour.** A server that showed it could pass the temporary name on to others for as long as the device is offline. So `batch_len` says which operations the server has to apply at once, with all or none of them in its journal. Everything else is still sent one by one. A disk cannot swap names at once on every platform, so there it stays visible for a moment.
- **A file on a detour counts as if it had its old name.** Nobody chose the temporary one, so `merge` never takes it for a change by the user. `Synced` keeps the old name even if the other side deletes the file meanwhile, so it has to be stored with the rest of `Synced`. If the file stays although the server has no place for it, it gets the old name back, or `name (conflict)` if that is taken by now.
- **Only the file's own id makes a name temporary.** If a user calls something else `.cloud-…`, it is a name like any other.
- **An id keeps its kind.** If one changes between file and folder anyway, the planner deletes and creates it, and what is still in a folder that became a file moves to the root. The adapter should give a new id instead, because file systems reuse inode numbers.

## Crashes, lost messages and full disks
The simulated device and server do this already. The real ones have to do the same.

- **The journal says which device did what, and a device learns from it what the server accepted.** An upload counts as synced when its entry comes back, no matter in which answer. If the answer is lost, or the device is killed before it records it, the entry is simply in the next one. Otherwise the user's next edit would become a conflict with their own version, and a file they delete would come back.
- **Every request has a number, and the server ignores what is older than the last one it got from that device.** A request can arrive after the device gave up on it. If the user took the change back meanwhile, others would see a file that nobody has. The number has to be stored before the request is sent.
- **An answer counts only if it starts where the device is now.** An overtaken one would apply entries twice.
- **First the disk, then the record.** `Synced`, the remote tree with its cursor and the request number are stored. If `Synced` were ahead of the disk, a download that never happened would look like a deletion by the user. The other way round, both sides are alike after the restart and `merge` notices that.
- **After a restart, scan and merge before anything else.** Without the scan everything looks deleted. Without the merge, an edit by the user would look like a conflict with the download that was not recorded.
- **If the user changes just that file while the device is down, it counts as a conflict.** The device cannot know that the user had seen the new version. Both versions are kept, a deleted file comes back.
- **A full disk leaves out only what needs space**, and what relies on it. Moves, deletions and uploads go on, because a deletion further back in the plan may be what makes room. What was left out is in the next plan again.
- **A conflict copy that does not fit holds up only its own file.** The device tells `merge` which files these are and gets a tree without the copies. Until there is a copy, it may move such a file but not replace or delete it, even if there is space again a moment later or another file has the same bytes. A list, not a switch: `merge` never passes over a conflict that the device does not know about. With every new plan the copy is tried again.

## Ignore rules
- **Real Git is the judge.** `crates/engine/tests/ignore.rs` compares with `git ls-files` for random rules, so the tests need Git.
- **The rules are our own code.** `ignore` 0.4 and `gix-ignore` 0.25 need `std`, so the engine cannot use them, and `gix-ignore` and `gix-index` bring 39 and 82 crates along.
- **What Git tracks is never left out by `.gitignore`**, even if a rule matches it. Otherwise such a file would be missing on the other devices without a word. So the index of the repository has to be read. If that is not possible (damaged, or split into two files), `Tracked::parse` says so, and the adapter has to report the repository as not synced instead of guessing.
- **A `.git` folder is not synced at all**, nor is a `.git` file, which only has a path on this device. SPEC.md allows this or a consistent snapshot. Commits that were not pushed are therefore only on the device that made them, and the client has to say so.
- **`.gitignore` also counts outside of repositories.** Other devices get the project without `.git`, so they could not know that it is one, and would send their `node_modules`.
- **`.cloudignore` decides before `.gitignore` and Git do**, in both directions: `!.env` there syncs a file that Git ignores, and `*.iso` leaves out a tracked one. As in Git, nothing in an ignored folder can be brought back. If Git tracks something in one, `.cloudignore` can still leave that out.
- **In a folder that a sparse checkout leaves out, everything counts as tracked.** The index may name only the folder, so if a file in it is on the disk anyway, nobody knows whether Git tracks it.
- **`.git/info/exclude`, the user's global rules and `core.ignoreCase` do not count**, because other devices do not have them. The worst that can happen is that more is synced than needed.

## Ignored files in the sync
- **What is synced stays synced, whatever new rules say**, as with tracked files in Git. Otherwise it would look deleted. It is recognised by its id, so it can be renamed, and by its place, because many programs save by replacing a file with a new one. When that happens, `Synced` notes the new id, because the old place is forgotten as soon as the deletion is recorded. A file in the place of a folder, or the other way round, is something else.
- **Only a place where something was really synced counts for that.** The place of a deleted folder that had to stay does not, nor does one where only this device had a file: its move was undone, or another device brought the same file back elsewhere. Otherwise a new `.env` there would be sent.
- **To stop syncing a file, move it into an ignored folder or delete it.** Nobody looks into ignored folders, so on the other devices it is then deleted. The same goes for a folder that gets the name `.git`.
- **Ignored files are in the local tree, but marked.** So their names are taken, for example for conflict copies, and they never count as a change. `merge` gives the tree for the server, and `with_ignored` adds what stays on this disk.
- **A deleted folder stays on a disk as long as something ignored is in it.** The server does not have it any more. If the user puts a new file in it, the folder comes back with only that file.
- **What loses its rules because of another device stays ignored.** Operations arrive one by one, so a device can see that `.gitignore` is gone before it sees that the whole project is. It would send all of `node_modules`. The price: if somebody deletes only the `.gitignore`, what others had ignored until then is still not synced there. The client has to show this. Editing the rules, or deleting them on the device itself, works as expected. A folder that is moved to where no rule matches it is not covered: what was ignored in it is sent. If the rules are replaced by a new file, as many programs save, what they matched stays ignored until the new file is there, and then that one decides.
- **Whatever is ignored or synced against the rules is so only in its place.** If its user moves it, the rules decide again. Otherwise a file could stay ignored forever, and nobody would see why.
- **An ignored folder and a new one from the server with the same name become one**, unlike two new folders. It gets the id of the new one, and nothing on the disk changes. Otherwise a single tracked file in `node_modules` would move all packages of the others out of their place, and their projects would no longer run.
- **Any other ignored file in the way gets a conflict name and stays ignored**, although no rule may match that name. Otherwise a `.env` with passwords would be sent.
- **What a conflict keeps is synced, even if a rule matches it.** Otherwise the copy would be on one device only, and would be made again and again.
- **An id is on a disk only once.** If the user moves a synced file to where it is ignored while somebody else edits it, the file comes back with its id, and the ignored one becomes a new file with a new id. The same goes for anything that gets the name `.git`. The adapter has to do this: before it creates something with an id, it takes the id away from whatever has it. Otherwise the scan fails as soon as both are visible, and `merge` takes the one for the other.
- **What was sent is synced, even if the answer comes after a new rule.** So the device scans again if something ignored turns out to be on the server. Otherwise it would delete the file for everybody.
- **The new name of a deleted folder that has to stay counts when the disk has it.** `Synced` noted it when `merge` asked for it. If the device was killed or scanned again before the renaming, the old name looked like a move by the user, and the folder came back everywhere.
- **A new rule counts at once.** After a download that changes a `.gitignore` or `.cloudignore`, the device scans again before it sends anything else. What it sent before that stays synced.

## Simulator
- **The disk does not use the engine's tree.** It is a map from path to bytes, and the server is compared with it by path, so a mistake in the tree cannot hide itself. The server does share the tree with the engine, and disks share its ids; `tests/tree.rs` checks that one against its own model.
- **Half of the histories have rules**, those where the seed divided by two is odd. Their users also use the names `.gitignore`, `.cloudignore` and `.git`, and write a few random lines into the first two. There is no index of Git in them; what is tracked is left to `ignored.rs` and to the comparison with real Git.
- **The simulator asks the rules itself what is ignored**, without `Scan` and `merge`. It uses the engine's `Rules`, because these are compared with real Git. What they match must not be sent, unless it, or something in its place, was synced before or a conflict keeps it. After every pause each file must be on the server or be ignored for one of the reasons above, so an engine cannot pass by leaving files out.
- **What is ignored has to be where its user wants it as well**, with a conflict name only if something else had the same place. Whether a file is synced can depend on whether a rule or the upload was faster, so the simulator looks at the server for that and does not predict it. Moving something to where it is ignored counts as deleting it for the others.
- **A deleted folder may come back if something in it is not ignored any more**, and it may be left on a disk with what is ignored. All other deleted folders must stay away.
- **To make something not ignored any more is a change like creating it**, as ignoring it is one like deleting it. For the others it is new, so a user who changes it at the same time contradicts that.
- **A folder that came back may stay when the reason is gone.** Its user can delete the file that brought it back, and nobody else knows that this was the reason.
- **If two ignored files on two devices still have the same id, one gets a new one after a pause**, because they have nothing to do with each other any more. What stays ignored without a rule keeps its id, because the engine knows it by that. No real device has to do this.
- **With rules, a pause may take six rounds instead of two.** If new rules arrive in the second round, other files are synced after that, and these can be rules again.
- **Bytes count as written once the server accepted them**, whether or not there was a pause before they were replaced. What the user replaces or deletes before that was never sent, so no engine could keep it.
- **Checks after every pause, not only at the end:** every disk has what the users want, the server has the same paths and bytes, every byte is still in the tree or the history, no operation refused, no endless plan, and no deletion on one side of a file the other side still has. The last one is what makes a move done as delete plus upload fail.
- **One to three devices, whose users contradict each other in half of the histories.** The simulator notes what each change writes and relies on. In the other half it drops a change that would clash with one that has not arrived yet, about one in eight. An engine that sees a conflict there is wrong.
- **The users' changes alone say how everything must end.** Comparing only the devices with each other would let an engine pass that brings deleted files back everywhere. After a conflict there are many good outcomes. Then all devices must have the same one, and every version that no user replaced or deleted must be in a file, not only in the history. From the next pause on, the strict check holds again.
- **A download checks the disk first.** If the user changed the file or took the place since the last scan, the device scans again. Bytes that a download replaces must have been sent before.
- **No path may contain `.cloud-` after a pause.** After a conflict all devices can agree on such a name without losing a byte, so no other check sees it. The exception is a name that a user kept by moving something on a detour to where it is ignored. It has that name from then on, also if it is moved out again.
- **The server refuses an operation from a device that has not seen the whole journal.** This is the simplest rule that never undoes an unknown change. The price: while several devices send at once, each plans anew after every operation of another one. The real server has to accept several operations at once, or refuse only what touches the same files.
- **The device reads a file where the last scan saw it**, as a real one would, instead of searching the disk for it. If the file moved since, the bytes there are missing or wrong and it scans again.
- **"No end" means more than three operations per file** for one device, on its disk and the server together: an edit, a detour and the move. It also means that something is left to do after every device has synced twice. The fixed limit of 1,000 was looser for the small histories and too low for a first sync of 100,000 files.
- **The speed tests use the limits for the release build in debug builds too.** Quadratic time misses them by far in both, so the gate needs no second build. For the first sync the limit is per device, because a second one now downloads everything, and it no longer includes the comparison of the whole outcome afterwards.
- **Odd seeds have faults, even ones have none.** In half of the steps a request or answer is lost or late, the disk is full, or the process is killed between a change and its record, after which the user may go on before it starts again. The faults have their own generator, so even seeds still have the histories they had before.
- **The checks are the same with faults.** Before each one, every device syncs without faults, and then all late messages arrive. The users' changes alone still say how everything must end, so a needless conflict after a lost answer is a failure too.
- **Every write is whole or not there.** The adapter has to write to a temporary file and rename it, and to have it safely on the disk before the record. A server that is killed looks like a lost request or a lost answer, because it commits all or nothing. Whether the real ones do that is for their own tests in phase 2.
- **Clock jumps are not simulated**, because neither the engine nor the protocol uses a clock.
- **Every history runs in its own thread**, so a panic or a hang is reported with its seed too.
- **`--seed N` runs one history, `--seconds N` continues with N+1, N+2 and so on.** Wrong arguments fail, so that a typo in a gate cannot turn into a run that checks nothing.
- **`oorandom`** is a small generator with one fixed algorithm. `rand` documents that `StdRng` and `SmallRng` may change with any release, which would make old seeds worthless. **`blake3`** is the hash from SPEC.md; its `pure` feature avoids a C compiler.

## Changed tests
- **`merge_keeps_every_change_of_both_sides`** used to stop at a conflict and now checks its outcome too. The check that planning anew halfway leads to the same outcome now leaves out ids that change their kind. It was wrong for them: between deleting the file and creating the folder, the id is on one side only, so a rename by the other side is forgotten. The version before this task fails it too, with 60,000 instead of 2,000 cases. The final outcome is still checked for them.
- **`a_download_does_not_touch_what_is_new_on_the_disk`** expected the sync to stop when two users take the same name. Now the second file gets another name, so the test looks for it under any name, with the same id and bytes.
- **Two engines in `tests/simulator.rs`** fail with another message. The one that does not combine a move and an edit is caught earlier, because a version is missing. The one that gives up stops with devices that differ, because `merge` can no longer say that it found no solution.
- **The simulated user no longer swaps the names of a file on a detour and another file.** The other one would then really be called `.cloud-<id>`, with the id of the first. That is the user's choice and not a leftover, but the new check could not tell the two apart. Editing, moving and deleting a file on a detour is still simulated.
- **`merge_keeps_every_change_of_both_sides`** now sends a detour to the server as one step, as the device does. On the local side it still stops after every single operation.
- **The simulator was wrong in seven rare histories with ignored files**, and the engine did what is written here. It took a new conflict copy for the ignored file that had its id before. It forgot that names can clash when two folders become one, why a folder came back, and that a user had chosen the name of a detour or had moved what stays ignored. It did not see that ending the ignoring of a file can contradict another user, and gave a new id to a file that is known by it. Each correction has a seed in `rare_histories_with_ignored_files_pass` that fails without it.
