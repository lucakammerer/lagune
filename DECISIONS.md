# Decisions

## The gate is `./gate.sh`
The plan asks for a green gate without defining one. It is formatting, clippy with warnings as errors, and all tests, with `--locked` so a stale lockfile fails.

## The engine is `no_std`
SPEC.md demands no IO, no clock, no threads and the same result for the same input. All of the forbidden APIs, and the randomly seeded `HashMap`, live in `std`, so the engine uses only `core` and `alloc`. `#![no_std]` does not stop a dependency from using `std`, so a test builds the engine for `x86_64-unknown-none`, which has none. Consequence: engine dependencies must support `no_std`; engine tests may use `std`.

## Tree model
- **Ids are 128 bits and come from the caller.** Devices create files offline, so ids must be unique without a server, and the engine has no randomness.
- **Only empty folders can be deleted.** Deleting a folder is one operation per entry, so a file the planner does not know about blocks the deletion instead of vanishing with it.
- **Names are compared exactly.** `a` and `A`, or two Unicode forms of `é`, are different names, as on Linux. Platforms that cannot store both have to handle that in their adapter, where it can be shown to the user.
- **Names are Unicode.** Linux allows names that are not valid UTF-8, the other platforms cannot show them. The adapter has to report such files as not synced, never rename them.
- **`proptest` (engine tests only)** generates the operations and shrinks a failure to a short list. It saves failing seeds to `crates/engine/tests/tree.regressions`; commit that file with the fix.
