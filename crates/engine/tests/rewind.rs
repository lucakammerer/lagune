//! What is ignored without a rule stays so when the server is restored from a backup.

use std::collections::BTreeSet;

use engine::{Content, FileId, Held, IgnoreFiles, Kind, Op, Rules, Scan, Synced, Tree, merge};

fn create(id: u128, name: &str) -> Op {
    Op::Create {
        id: FileId(id),
        parent: FileId::ROOT,
        name: name.into(),
        kind: Kind::File(Content([id as u8; 32])),
    }
}

/// Another device replaced the rules, and this one was interrupted after it had deleted the old ones.
/// Then the new ones were deleted too, and a scan failed, so it noticed the restore before it had planned
/// anything after that. The backup still has the new ones, but they were never on this disk.
#[test]
fn rules_that_never_arrived_are_not_back_after_a_restore() {
    let [old, new, env] = [1, 2, 3].map(FileId);
    let journal = [
        create(1, ".gitignore"),
        Op::Delete { id: old },
        create(2, ".gitignore"),
    ];
    let mut synced = Synced::default();
    let (mut remote, mut local) = (Tree::default(), Tree::default());
    remote.apply(&journal[0]).unwrap();
    local.apply(&journal[0]).unwrap();
    local.apply(&create(3, ".env")).unwrap();
    let ignored = BTreeSet::from([env]);
    let sync = |synced: &mut Synced, remote: &Tree, local: &Tree| {
        merge(synced, remote, local, &ignored, &Held::default()).unwrap()
    };
    sync(&mut synced, &remote, &local);

    remote.apply(&journal[1]).unwrap();
    remote.apply(&journal[2]).unwrap();
    let backup = remote.clone();
    sync(&mut synced, &remote, &local);
    local.apply(&journal[1]).unwrap();
    synced.apply(&journal[1]);

    remote.apply(&Op::Delete { id: new }).unwrap();
    let no_rules = Rules::new(IgnoreFiles::default());
    let is_ignored = |synced: &Synced, remote: &Tree| {
        Scan::new(synced, remote).is_ignored(&no_rules, env, FileId::ROOT, ".env", false)
    };
    assert!(is_ignored(&synced, &remote));

    synced.rewind(&remote, &local, &ignored, &backup, &journal);
    assert!(is_ignored(&synced, &backup), "before the next merge");
    let merged = sync(&mut synced, &backup, &local);
    assert_eq!(merged, Tree::default());
    assert!(is_ignored(&synced, &backup), "after it");
}
