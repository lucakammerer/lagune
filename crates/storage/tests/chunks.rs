use std::collections::BTreeSet;

use oorandom::Rand64;
use storage::chunks;

const KIB: usize = 1024;

fn random(len: usize) -> Vec<u8> {
    let mut rng = Rand64::new(1);
    (0..len).map(|_| rng.rand_u64() as u8).collect()
}

fn cut(bytes: &[u8]) -> Vec<Vec<u8>> {
    chunks(bytes).map(Result::unwrap).collect()
}

#[test]
fn chunks_are_the_whole_file_in_order() {
    let random = random(9_000 * KIB + 1);
    // Zeros have no place to cut, so they reach the largest size.
    let zeros = vec![0; 9_000 * KIB + 1];
    for bytes in [&random[..], &random[..1], &zeros, &[]] {
        let chunks = cut(bytes);
        assert!(chunks.concat() == bytes);
        let (last, others) = chunks.split_last().map_or((0, &[][..]), |(last, others)| {
            assert!(!last.is_empty());
            (last.len(), others)
        });
        assert!(last <= 4096 * KIB);
        let mut sizes = others.iter().map(Vec::len);
        assert!(sizes.all(|size| (256 * KIB..=4096 * KIB).contains(&size)));
    }
}

/// With chunks of a fixed size, everything after the new byte would travel again.
#[test]
fn a_new_byte_changes_only_the_chunks_around_it() {
    let old = random(16_000 * KIB);
    let known: BTreeSet<_> = cut(&old).into_iter().collect();
    assert!(known.len() > 8);
    for place in [0, old.len() / 2, old.len()] {
        let mut new = old.clone();
        new.insert(place, 7);
        let chunks = cut(&new);
        let changed = chunks.iter().filter(|chunk| !known.contains(*chunk));
        assert!((1..=2).contains(&changed.count()), "at {place}");
    }
}

/// If an update of `fastcdc` cuts elsewhere, all devices send all their files again.
#[test]
fn the_places_to_cut_never_change() {
    let sizes: Vec<_> = cut(&random(6_000 * KIB)).iter().map(Vec::len).collect();
    assert_eq!(sizes, [1_931_098, 1_981_807, 661_913, 1_253_070, 316_112]);
}
