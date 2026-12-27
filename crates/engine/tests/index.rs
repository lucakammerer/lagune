//! The index of a repository that somebody made to harm whoever has it in the synced folder.

use engine::Tracked;

/// An index with 1,000 paths that only differ in the last 8 of more than `len` bytes. In version 4, an
/// entry only says how its path differs from the one before.
fn index(len: usize) -> Vec<u8> {
    let count: u32 = 1000;
    let mut index = b"DIRC\0\0\0\x04".to_vec();
    index.extend(count.to_be_bytes());
    for number in 0..count {
        // Times, owner, size and hash, and then the length, or that it is longer than fits here.
        index.extend([0_u8; 40 + 20]);
        index.extend((len as u16 + 8).min(0x0fff).to_be_bytes());
        if number == 0 {
            index.push(0);
            index.extend("a".repeat(len).bytes());
        } else {
            // Without the last number.
            index.push(8);
        }
        index.extend(format!("{number:08}\0").bytes());
    }
    index.extend([0_u8; 20]);
    index
}

/// So a few bytes can stand for a path of any length.
#[test]
fn a_small_index_does_not_need_a_lot_of_memory() {
    let index = index(50_000);
    assert!(index.len() < 1 << 17);
    // With all paths it would be 50 MB.
    assert!(Tracked::parse(&index).is_none());
}

/// Longer than those in any project.
#[test]
fn an_index_with_long_paths_is_read() {
    assert!(Tracked::parse(&index(900)).is_some());
}
