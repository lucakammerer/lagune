//! What a device has seen of the journal.

use engine::Op;
use protocol::Cursor;

/// `entries` are those after `cursor`.
pub fn cursor_after(cursor: Cursor, entries: &[(i64, Op)]) -> Cursor {
    let after = |cursor: Cursor, entry| cursor.after(entry);
    entries.iter().fold(cursor, after)
}
