//! Only for a review.

use super::*;
use crate::ignored::on_server;

/// Three or four users move folders at once, and each folder has a file in it that has to stay there.
#[test]
fn circles_of_several_devices() {
    for mistake in [0, 10, 11, 12, 13] {
        engine::MISTAKE.store(mistake, Relaxed);
        let (mut before, mut after, mut hidden, mut new) = (0, 0, Vec::new(), Vec::new());
        for seed in 0..15_000u128 {
            OLD.store(4, Relaxed);
            let old = circles(seed);
            OLD.store(0, Relaxed);
            let result = circles(seed);
            before += u32::from(old.is_err());
            after += u32::from(result.is_err());
            match (old, result) {
                (Err(message), Ok(())) => hidden.push((seed, message)),
                (Ok(()), Err(message)) => new.push((seed, message)),
                _ => {}
            }
        }
        println!("REVIEW circles, mistake {mistake}: caught {before} before, {after} after");
        println!("REVIEW hidden {}: {:?}", hidden.len(), hidden.iter().take(5).collect::<Vec<_>>());
        println!("REVIEW new {}: {:?}", new.len(), new.iter().take(5).collect::<Vec<_>>());
    }
}

fn circles(seed: u128) -> Result<(), String> {
    {
        let devices = 3 + (seed % 2) as usize;
        let mut world = World::new(Engine::default(), devices, Rand64::new(seed));
        world.users.may_contradict = true;
        let mut changed = world.disks[0].clone();
        let count = 4 + (seed / 2 % 6) as usize;
        for number in 0..count {
            changed.create(format!("f{number}"), None, &mut world.rng);
            let bytes = format!("content {number}").into_bytes();
            changed.create(format!("f{number}/x{number}"), Some(bytes), &mut world.rng);
        }
        world.change_to(0, changed).unwrap();
        world.settle().unwrap();
        let mut run = || -> Result<(), String> {
            for _ in 0..10 + world.rng.rand_range(0..30) {
                let device = world.rng.rand_range(0..devices as u64) as usize;
                match world.rng.rand_range(0..8) {
                    0 => world.devices[device].scan(&world.disks[device])?,
                    1 => world.pull(device, None)?,
                    2 | 3 => drop(world.step(device, None)?),
                    _ => {
                        let mut changed = world.disks[device].clone();
                        let folders = changed.iter().filter(|(_, entry)| entry.bytes.is_none());
                        let folders: Vec<_> = folders.map(|(path, _)| path.to_string()).collect();
                        let mut any = || world.rng.rand_range(0..folders.len() as u64) as usize;
                        let from = &folders[any()];
                        let into = &folders[any()];
                        let name = from.rsplit('/').next().unwrap();
                        let to = format!("{into}/{name}");
                        let is_within = format!("{into}/").starts_with(&format!("{from}/"));
                        if !is_within && changed.get(&to).is_none() {
                            changed.relocate(from, &to);
                            world.change_to(device, changed)?;
                        }
                    }
                }
            }
            world.settle()?;
            for number in 0..count {
                let end = format!("f{number}/x{number}=content {number}");
                if !on_server(&world).iter().any(|path| path.ends_with(&end)) {
                    return Err(format!("not in its folder: {end}"));
                }
            }
            Ok(())
        };
        run()
    }
}
