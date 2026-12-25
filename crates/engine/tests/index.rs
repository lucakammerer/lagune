//! The index of a repository that somebody made to harm whoever has it in the synced folder.

use engine::Tracked;

/// In version 4, an entry only says how its path differs from the one before, so a few bytes stand
/// for a path of any length. No disk has paths this long, so nothing is lost without them.
#[test]
fn a_small_index_does_not_need_a_lot_of_memory() {
    let count: u32 = 1000;
    let mut index = b"DIRC\0\0\0\x04".to_vec();
    index.extend(count.to_be_bytes());
    for number in 0..count {
        // Times, owner, size and hash, and then that the path is longer than fits here.
        index.extend([0_u8; 40 + 20]);
        index.extend([0x0f, 0xff_u8]);
        if number == 0 {
            index.push(0);
            index.extend("a".repeat(1 << 16).bytes());
        } else {
            // Without the last number.
            index.push(8);
        }
        index.extend(format!("{number:08}\0").bytes());
    }
    index.extend([0_u8; 20]);
    assert!(index.len() < 1 << 18);
    // With all paths it would be 64 MB.
    assert!(Tracked::parse(&index).is_none());
}
