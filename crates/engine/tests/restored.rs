//! A server that was restored from a backup has lost its last changes.

use std::collections::BTreeSet;

use engine::{Content, FileId, Held, IgnoreFiles, Kind, Op, Rules, Scan, Synced, Tree, merge};

/// The names of two files were being swapped when the server lost them. A rule matches everything, but
/// does not apply to what was synced before it, so neither to the temporary name of such a file.
#[test]
fn what_was_synced_against_a_rule_stays_synced_on_a_detour() {
    let id = FileId(1);
    let file = Op::Create {
        id,
        parent: FileId::ROOT,
        name: "a".into(),
        kind: Kind::File(Content([1; 32])),
    };
    let detour = Op::Move {
        id,
        parent: FileId::ROOT,
        name: format!(".cloud-{:032x}", id.0),
    };
    let (mut synced, mut local) = (Synced::default(), Tree::default());
    local.apply(&file).unwrap();
    let remote = local.clone();
    let (nothing, held) = (BTreeSet::new(), Held::default());
    merge(&mut synced, &remote, &local, &nothing, &held).unwrap();
    local.apply(&detour).unwrap();
    synced.apply(&detour);

    let restored = Tree::default();
    synced.rewind(&remote, &local, &nothing, &restored, []);
    let rules = Rules::new(IgnoreFiles {
        gitignore: b"*",
        ..IgnoreFiles::default()
    });
    let is_ignored = |synced: &Synced, local: &Tree| {
        let node = local.get(id).unwrap();
        let scan = Scan::new(synced, &restored);
        scan.is_ignored(&rules, id, node.parent, &node.name, false)
    };
    assert!(!is_ignored(&synced, &local));
    let asides = merge(&mut synced, &restored, &local, &nothing, &held).unwrap_err();
    assert_eq!(asides.len(), 1);
    local.apply(&asides[0].op).unwrap();
    assert_eq!(local.get(id).unwrap().name, "a");
    assert!(!is_ignored(&synced, &local));
    let merged = merge(&mut synced, &restored, &local, &nothing, &held);
    assert!(merged.unwrap() == remote);
}
