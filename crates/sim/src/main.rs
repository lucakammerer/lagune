//! `sim` runs one random history. `--seed N` chooses it, `--seconds N` continues with the seeds
//! that follow for that long.

use std::{
    env,
    hash::{BuildHasher, RandomState},
    process::ExitCode,
    time::{Duration, Instant},
};

fn main() -> ExitCode {
    let mut seed = RandomState::new().hash_one(());
    let mut seconds = 0;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next().and_then(|value| value.parse().ok());
        match (arg.as_str(), value) {
            ("--seed", Some(value)) => seed = value,
            ("--seconds", Some(value)) => seconds = value,
            _ => {
                eprintln!("usage: sim [--seed N] [--seconds N]");
                return ExitCode::FAILURE;
            }
        }
    }
    let start = Instant::now();
    let mut histories = 0u64;
    loop {
        if let Err(failure) = sim::check(seed, sim::Engine::default()) {
            eprintln!("{failure}\nreplay: cargo run --release -p sim -- --seed {seed}");
            return ExitCode::FAILURE;
        }
        histories += 1;
        seed = seed.wrapping_add(1);
        if start.elapsed() >= Duration::from_secs(seconds) {
            println!("{histories} histories passed");
            return ExitCode::SUCCESS;
        }
    }
}
