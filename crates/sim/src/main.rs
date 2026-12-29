//! `sim` runs one random history. `--seed N` chooses it, `--seconds N` continues with the seeds
//! that follow for that long. With `--folder PATH` every device also has a real folder in there, and
//! both must always have the same.

use std::{
    env,
    hash::{BuildHasher, RandomState},
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};

fn main() -> ExitCode {
    let mut seed = RandomState::new().hash_one(());
    let mut seconds = 0;
    let mut folder = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next();
        let number = value.as_ref().and_then(|value| value.parse().ok());
        match (arg.as_str(), number, value) {
            ("--seed", Some(number), _) => seed = number,
            ("--seconds", Some(number), _) => seconds = number,
            ("--folder", _, Some(path)) => folder = Some(PathBuf::from(path)),
            _ => {
                eprintln!("usage: sim [--seed N] [--seconds N] [--folder PATH]");
                return ExitCode::FAILURE;
            }
        }
    }
    if env::var_os("SHRINK").is_some() {
        sim::trace::shrink(seed);
        return ExitCode::SUCCESS;
    }
    let start = Instant::now();
    let mut histories = 0u64;
    loop {
        let result = match &folder {
            Some(folder) => sim::check_on_disk(seed, folder),
            None => sim::check(seed, sim::Engine::default()),
        };
        if let Err(failure) = result {
            let folder = folder.map(|folder| format!(" --folder {}", folder.display()));
            let folder = folder.unwrap_or_default();
            eprintln!("{failure}\nreplay: cargo run --release -p sim -- --seed {seed}{folder}");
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
