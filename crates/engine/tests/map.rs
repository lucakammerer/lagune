//! Whatever a map shares with its clones, each has to behave like a `BTreeMap` of its own.

use std::collections::{BTreeMap, BTreeSet};

use engine::Map;
use proptest::{collection::vec, prelude::*};

const MAPS: usize = 3;
/// Enough for the map to consist of several parts.
const KEYS: u8 = 100;

#[derive(Clone, Debug)]
enum Step {
    Insert(u8, u8),
    Remove(u8),
    Change(u8, u8),
    /// This one becomes a clone of another one.
    Clone(usize),
    /// This one shares with another one what is the same.
    Share(usize),
}

fn step() -> impl Strategy<Value = (usize, Step)> {
    let step = prop_oneof![
        4 => (0..KEYS, 0..3u8).prop_map(|(key, value)| Step::Insert(key, value)),
        2 => (0..KEYS).prop_map(Step::Remove),
        2 => (0..KEYS, 0..3u8).prop_map(|(key, value)| Step::Change(key, value)),
        1 => (0..MAPS).prop_map(Step::Clone),
        1 => (0..MAPS).prop_map(Step::Share),
    ];
    (0..MAPS, step)
}

proptest! {
    #[test]
    fn a_clone_changes_nothing_in_the_original(steps in vec(step(), 1..200)) {
        let mut maps: [Map<u8, u8>; MAPS] = Default::default();
        let mut expected: [BTreeMap<u8, u8>; MAPS] = Default::default();
        for (index, step) in steps {
            let (map, model) = (&mut maps[index], &mut expected[index]);
            match step {
                Step::Insert(key, value) => {
                    map.insert(key, value);
                    model.insert(key, value);
                }
                Step::Remove(key) => prop_assert_eq!(map.remove(&key), model.remove(&key)),
                Step::Change(key, new) => {
                    let (value, other) = (map.get_mut(&key), model.get_mut(&key));
                    prop_assert_eq!(&value, &other);
                    for value in [value, other].into_iter().flatten() {
                        *value = new;
                    }
                }
                Step::Clone(other) => {
                    maps[index] = maps[other].clone();
                    expected[index] = expected[other].clone();
                }
                Step::Share(other) => {
                    let other = maps[other].clone();
                    maps[index].share(&other);
                }
            }
            for (map, model) in maps.iter().zip(&expected) {
                prop_assert!(map.iter().eq(model));
                prop_assert!((0..KEYS).all(|key| map.get(&key) == model.get(&key)));
                prop_assert!((0..KEYS).all(|key| map.iter_from(&key).eq(model.range(key..))));
                for (other, model_of_other) in maps.iter().zip(&expected) {
                    let differs = |key: &u8| model.get(key) != model_of_other.get(key);
                    let keys: BTreeSet<u8> = (0..KEYS).filter(differs).collect();
                    prop_assert!(map.differences(other).iter().eq(&keys));
                }
            }
        }
    }
}
