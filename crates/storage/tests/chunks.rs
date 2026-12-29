use std::{collections::BTreeSet, io::Read};

use oorandom::Rand64;
use storage::{chunks, chunks_of_part};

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

/// Around the limits, and if the file arrives in small pieces.
#[test]
fn every_length_is_cut_the_same_way_however_it_is_read() {
    let random = random(4096 * KIB + 1);
    let zeros = vec![0; 4096 * KIB + 1];
    for limit in [256 * KIB, 1024 * KIB, 4096 * KIB] {
        for len in [limit - 1, limit, limit + 1] {
            for bytes in [&random[..len], &zeros[..len]] {
                let expected = cut(bytes);
                assert!(expected.concat() == bytes, "{len}");
                assert!(len > 256 * KIB || expected.len() == 1, "{len}");
                let pieces = SmallPieces(bytes);
                let pieces: Vec<_> = chunks(pieces).map(Result::unwrap).collect();
                assert!(pieces == expected, "{len}");
            }
        }
    }
}

struct SmallPieces<'a>(&'a [u8]);

impl Read for SmallPieces<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let len = buffer.len().min(4099);
        self.0.read(&mut buffer[..len])
    }
}

/// Wherever a part ends, whoever goes on after the last chunk that is certain gets those of the whole file.
#[test]
fn a_file_in_parts_is_cut_like_the_whole_one() {
    let mut mixed = random(9_000 * KIB + 1);
    mixed.extend(vec![0; 9_000 * KIB]);
    let expected = cut(&mixed);
    // Twice the largest one, one byte more than it, and where a chunk of the file ends.
    for len in [
        8192 * KIB,
        4096 * KIB + 1,
        expected[0].len() + expected[1].len(),
    ] {
        let (mut parts, mut start) = (Vec::new(), 0);
        while start < mixed.len() {
            let end = mixed.len().min(start + len.max(4096 * KIB + 1));
            let before = start;
            for chunk in chunks_of_part(&mixed[start..end]) {
                let (chunk, is_whole) = chunk.unwrap();
                if is_whole || start + chunk.len() == mixed.len() {
                    start += chunk.len();
                    parts.push(chunk);
                }
            }
            assert!(start > before, "{len}");
        }
        assert!(parts == expected, "{len}");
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
    // None of these is near the smallest or the largest size. This pattern has a place to cut every
    // three bytes, and zeros have none.
    let pattern = [54, 126, 59].repeat(200 * KIB);
    let sizes: Vec<_> = cut(&pattern).iter().map(Vec::len).collect();
    assert_eq!(sizes, [262_190, 262_191, 90_019]);
    let sizes: Vec<_> = cut(&vec![0; 5000 * KIB]).iter().map(Vec::len).collect();
    assert_eq!(sizes, [4096 * KIB, 904 * KIB]);
}
