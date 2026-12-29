//! Only here while rare seeds are looked into. Repeats a history without some of its steps and says what happens.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Mutex, MutexGuard, atomic::Ordering::Relaxed},
};

use engine::Content;
use oorandom::Rand64;

#[derive(Default)]
struct Script {
    /// The generators at the beginning of every step, so that the others still do the same without it.
    saved: Vec<Vec<Rand64>>,
    skipped: BTreeSet<usize>,
    is_replay: bool,
    is_logging: bool,
    names: Vec<String>,
    contents: BTreeMap<String, String>,
    shown: BTreeMap<String, String>,
}

static SCRIPT: Mutex<Option<Script>> = Mutex::new(None);

fn script() -> MutexGuard<'static, Option<Script>> {
    SCRIPT.lock().unwrap_or_else(|error| error.into_inner())
}

/// Whether to leave out this step.
pub fn skips(step: usize, generators: &mut [&mut Rand64]) -> bool {
    let mut script = script();
    let Some(script) = script.as_mut() else {
        return false;
    };
    if !script.is_replay {
        script
            .saved
            .push(generators.iter().map(|it| **it).collect());
        return false;
    }
    // The whole history failed before this one.
    let Some(saved) = script.saved.get(step) else {
        return true;
    };
    for (generator, saved) in generators.iter_mut().zip(saved) {
        **generator = *saved;
    }
    script.skipped.contains(&step)
}

fn is_logging() -> bool {
    script().as_ref().is_some_and(|script| script.is_logging)
}

pub fn log(text: impl FnOnce() -> String) {
    if is_logging() {
        let text = text();
        if let Some(script) = script().as_mut() {
            println!("{}", script.short(&text));
        }
    }
}

/// Only if it is not the same as the last time.
pub fn state(key: String, text: impl FnOnce() -> String) {
    if is_logging() {
        let text = text();
        if let Some(script) = script().as_mut()
            && script.shown.insert(key.clone(), text.clone()).as_ref() != Some(&text)
        {
            println!("        {key}: {}", script.short(&text));
        }
    }
}

pub fn hashed(bytes: &[u8], content: Content) {
    if is_logging()
        && let Some(script) = script().as_mut()
    {
        let key = format!("{:?}", content.0);
        let text = format!("{:?}", String::from_utf8_lossy(bytes));
        script.contents.insert(key, text);
    }
}

impl Script {
    /// Ids get numbers, and contents are shown as their bytes.
    fn short(&mut self, text: &str) -> String {
        let mut short = String::new();
        let mut rest = text;
        loop {
            let starts = [("FileId(", ")"), ("Content([", "])")];
            let found = starts.into_iter();
            let found = found.filter_map(|(start, end)| Some((rest.find(start)?, start, end)));
            let Some((at, start, end)) = found.min() else {
                return short + rest;
            };
            short += &rest[..at];
            let Some((inside, after)) = rest[at + start.len()..].split_once(end) else {
                return short + &rest[at..];
            };
            rest = after;
            if start != "FileId(" {
                let content = self.contents.get(&format!("[{inside}]"));
                short += content.map_or("unknown", |it| it);
            } else if inside == "0" {
                short += "root";
            } else {
                let known = self.names.iter().position(|it| it == inside);
                let number = known.unwrap_or_else(|| {
                    self.names.push(inside.into());
                    self.names.len() - 1
                });
                short += &format!("#{number}");
            }
        }
    }
}

/// Without the seed and all numbers, or only without how it looks now.
fn kind(violation: &str) -> String {
    if std::env::var_os("EXACT").is_some() {
        let same = violation.split(": disks have").next();
        return same.unwrap_or_default().into();
    }
    let (_, text) = violation.split_once(": ").unwrap_or(("", violation));
    let letters = text.chars().filter(|it| it.is_ascii_alphabetic());
    letters.take(14).collect()
}

/// Leaves out as many steps as possible of the history of `seed`, then says what happens in the rest.
pub fn shrink(seed: u64) {
    let number = |name| std::env::var(name).map_or(0, |it| it.parse().unwrap());
    engine::MISTAKE.store(number("MISTAKE"), Relaxed);
    let without: u32 = number("WITHOUT") | number("OLD") << 8;
    crate::WITHOUT.store(without & 255, Relaxed);
        crate::OLD.store(without >> 8, Relaxed);
    *script() = Some(Script::default());
    let Err(violation) = crate::check(seed, crate::Engine::default()) else {
        println!("{seed} passes");
        return;
    };
    let wanted = kind(&violation);
    println!("{violation}");
    let steps = script().as_ref().map_or(0, |script| script.saved.len() - 1);
    let run_with = |skipped: &BTreeSet<usize>, is_logging, without| {
        crate::WITHOUT.store(without & 255, Relaxed);
        crate::OLD.store(without >> 8, Relaxed);
        if let Some(script) = script().as_mut() {
            script.is_replay = true;
            script.is_logging = is_logging;
            script.skipped.clone_from(skipped);
            script.shown.clear();
        }
        crate::check(seed, crate::Engine::default()).err()
    };
    let run = |skipped: &BTreeSet<usize>, is_logging| run_with(skipped, is_logging, without);
    let fails = |skipped: &BTreeSet<usize>| {
        run(skipped, false).is_some_and(|it| kind(&it) == wanted)
            && (without == 0 || run_with(skipped, false, 0).is_none())
    };
    let mut skipped = BTreeSet::new();
    let is_same = fails(&skipped);
    println!("the replay is the same: {is_same}");
    assert!(is_same || std::env::var_os("FULL").is_some());
    let mut size = steps.div_ceil(2);
    while std::env::var_os("FULL").is_none() {
        let left: Vec<_> = (0..steps).filter(|it| !skipped.contains(it)).collect();
        let mut has_changed = false;
        for part in left.chunks(size) {
            let mut more = skipped.clone();
            more.extend(part);
            if fails(&more) {
                skipped = more;
                has_changed = true;
            }
        }
        if size > 1 {
            size = size.div_ceil(2);
        } else if !has_changed {
            break;
        }
    }
    // One step may only be possible to leave out together with another one.
    while std::env::var_os("FULL").is_none() {
        let left: Vec<_> = (0..steps).filter(|it| !skipped.contains(it)).collect();
        let pairs = left
            .iter()
            .flat_map(|one| left.iter().map(move |other| (*one, *other)));
        let with = |(one, other)| {
            let mut more = skipped.clone();
            more.extend([one, other]);
            more
        };
        let Some(more) = pairs.map(with).find(|more| fails(more)) else {
            break;
        };
        skipped = more;
    }
    if std::env::var_os("FULL").is_some() {
        skipped.clear();
    }
    println!("{} of {steps} steps are left", steps - skipped.len());
    println!("{:?}", run(&skipped, true));
    if without != 0 {
        println!("======== with the exception");
        println!("{:?}", run_with(&skipped, true, 0));
    }
}
