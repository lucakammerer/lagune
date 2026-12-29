//! `survey SECONDS FIRST_SEED MISTAKE`: how many histories catch a mistake before and after the correction.

use std::{
    env,
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant},
};

use sim::{Engine, OLD, check};

fn main() {
    let args: Vec<u64> = env::args().skip(1).map(|it| it.parse().unwrap()).collect();
    let [seconds, first, mistake] = args[..] else {
        panic!("{args:?}");
    };
    engine::MISTAKE.store(mistake as u32, Relaxed);
    let start = Instant::now();
    let (mut histories, mut before, mut after) = (0u64, 0u64, 0u64);
    let mut ignored = [0; 2];
    for seed in first.. {
        if histories > 0 && start.elapsed() > Duration::from_secs(seconds) {
            break;
        }
        histories += 1;
        let run = |old| {
            OLD.store(old, Relaxed);
            check(seed, Engine::default())
        };
        let (old, new) = (run(2048 | 4096 | 8192), run(2048));
        before += u64::from(old.is_err());
        after += u64::from(new.is_err());
        for (index, result) in [&old, &new].into_iter().enumerate() {
            let is_ignored = |it: &String| it.ends_with("which is ignored");
            ignored[index] += u64::from(result.as_ref().is_err_and(is_ignored));
        }
        if old != new {
            println!("{mistake}: {old:?} before, {new:?} after");
        }
        if mistake == 0
            && let Err(failure) = new
        {
            println!("{mistake}: {failure}");
        }
    }
    println!("{mistake}: which is ignored, before and after: {ignored:?}");
    println!("== mistake {mistake}: {histories} histories, {before} caught before, {after} after");
}
