# Decisions

## The gate is `./gate.sh`
The plan asks for a green gate without defining one. It is formatting, clippy with warnings as errors, and all tests, with `--locked` so a stale lockfile fails.

## The engine is `no_std`
SPEC.md demands no IO, no clock, no threads and the same result for the same input. All of the forbidden APIs, and the randomly seeded `HashMap`, live in `std`, so the engine uses only `core` and `alloc`. `#![no_std]` does not stop a dependency from using `std`, so a test builds the engine for `x86_64-unknown-none`, which has none. Consequence: engine dependencies must support `no_std`; engine tests may use `std`.
