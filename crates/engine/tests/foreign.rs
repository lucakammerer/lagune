//! What the server has although no device of ours ever sends it.

use std::{collections::BTreeSet, slice};

use engine::{
    Content, FileId, Held, IgnoreFiles, Kind, Op, Repositories, Rules, Scan, Synced, Tree,
    is_never_synced, merge, plan, with_ignored,
};

const NONE: BTreeSet<FileId> = BTreeSet::new();

fn create(id: u128, parent: u128, name: &str, kind: Kind) -> Op {
    Op::Create {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
        kind,
    }
}

fn file(byte: u8) -> Kind {
    Kind::File(Content([byte; 32]))
}

fn changed(tree: &Tree, ops: &[Op]) -> Tree {
    let mut tree = tree.clone();
    ops.iter().for_each(|op| tree.apply(op).unwrap());
    tree
}

/// A repository is there already. It keeps its name and its id, and nothing has to get out of the way.
#[test]
fn a_repository_from_the_server_does_not_touch_the_one_on_the_disk() {
    let local = changed(&Tree::default(), &[create(9, 0, ".git", Kind::Folder)]);
    let ignored = BTreeSet::from([FileId(9)]);
    let folder = [
        create(1, 0, ".git", Kind::Folder),
        create(2, 1, "config", file(1)),
        create(3, 1, ".git", Kind::Folder),
    ];
    let one_file = [create(1, 0, ".git", file(1))];
    let other_case = [create(1, 0, ".GIT", file(1))];
    for foreign in [&folder[..], &one_file, &other_case] {
        let note = create(8, 0, "note", file(8));
        let expected = changed(&Tree::default(), slice::from_ref(&note));
        let remote = changed(&expected, foreign);
        let mut synced = Synced::default();
        let merged = merge(&mut synced, &remote, &local, &ignored, &Held::default()).unwrap();
        assert_eq!(merged, expected);
        let on_disk = with_ignored(&synced, &merged, &local, &ignored);
        assert_eq!(plan(&local, &on_disk), [note]);
        assert_eq!(changed(&remote, &plan(&remote, &merged)), expected);
    }
}

/// As if a user had done that, see "Ignored files in the sync" in DECISIONS.md: for the others the
/// folder is deleted, and what one of them changed in it comes back in its old place.
#[test]
fn a_folder_that_is_called_git_is_deleted_for_the_others() {
    let start = [
        create(1, 0, "a", Kind::Folder),
        create(2, 1, "changed", file(1)),
        create(3, 1, "same", file(1)),
    ];
    let old = changed(&Tree::default(), &start);
    let mut synced = Synced::default();
    start.iter().for_each(|op| synced.apply(op));
    let rename = Op::Move {
        id: FileId(1),
        parent: FileId::ROOT,
        name: ".Git".into(),
    };
    let remote = changed(&old, &[rename]);
    let edit = Op::Edit {
        id: FileId(2),
        content: Content([2; 32]),
    };
    let local = changed(&old, &[edit]);
    // The one who did it still has all of it on the disk, but it is not synced any more.
    let rules = Rules::new(IgnoreFiles::default());
    let scan = Scan::new(&synced, &remote);
    assert!(scan.is_ignored(&rules, FileId(1), FileId::ROOT, ".Git", true));

    let merged = merge(&mut synced, &remote, &local, &NONE, &Held::default()).unwrap();
    let delete = Op::Delete { id: FileId(3) };
    assert_eq!(plan(&local, &merged), [delete]);
    assert_eq!(changed(&remote, &plan(&remote, &merged)), merged);
    assert_eq!(merged.iter().count(), 2);
}

/// The second list are names that people use. `git update-index` says the same about all of them, with
/// `core.protectHFS` and `core.protectNTFS`, except for the last two of the first list.
#[test]
fn a_name_by_which_a_disk_opens_git_is_never_synced() {
    let never = [
        ".git",
        ".GIT",
        ".git.",
        ".Git . .",
        "git~1",
        "GIT~1 ",
        ".git:x",
        ".git::$INDEX_ALLOCATION",
        ".git\\x",
        ".g\u{200c}it",
        "\u{feff}.git",
        ".g\u{ad}it",
        ".git\u{fe0f}",
    ];
    let fine = [
        ".gitignore",
        ".git.x",
        ".git x",
        ".git~1",
        ".gitä",
        "..git",
        " .git",
        "git",
        "git~2",
        "git~10",
        "a.git",
        "日本.git",
    ];
    let is_never = |name: &&str| is_never_synced(FileId(1), name);
    assert_eq!(never.into_iter().find(|name| !is_never(name)), None);
    assert_eq!(fine.into_iter().find(|name| is_never(name)), None);
}

/// The folder `a` has the first of these names here, and others have the rest in it. Then the rest may
/// not get here. If all of them are here, nothing else that others do in it may either.
#[test]
fn others_make_no_folder_a_repository() {
    let start = [
        create(1, 0, "a", Kind::Folder),
        create(2, 0, "b", Kind::Folder),
        create(3, 2, "x", file(3)),
    ];
    let start = changed(&Tree::default(), &start);
    let cases: [(&[&str], bool); 7] = [
        (&["HEAD", "objects", "refs"], true),
        (&["head", "Objects", "refs. "], true),
        (&["HEAD", "object\u{17f}", "Ref\u{17f}"], true),
        (&["HEAD", "commondir"], true),
        (&["HEAD", "objects"], false),
        (&["objects", "refs", "commondir"], false),
        (&["HEAD.md", "objects", "refs"], false),
    ];
    for (names, is_repository) in cases {
        for here in 0..=names.len() {
            let parts = names.iter().zip(4..).enumerate();
            let parts = parts.map(|(at, (name, id))| (at < here, create(id, 1, name, file(4))));
            let (own, others): (Vec<_>, Vec<_>) = parts.partition(|(is_here, _)| *is_here);
            let [own, others] = [own, others].map(|parts| parts.into_iter().map(|(_, op)| op));
            let local = changed(&start, &own.collect::<Vec<_>>());
            let mut remote = changed(&local, &others.collect::<Vec<_>>());
            let repositories = Repositories::new(&remote, &local);
            let move_to = |id, parent, name: &str| Op::Move {
                id: FileId(id),
                parent: FileId(parent),
                name: name.into(),
            };
            let edit = Op::Edit {
                id: FileId(4),
                content: Content([5; 32]),
            };
            let is_here = is_repository && here == names.len();
            let changes = [
                create(9, 1, "config", file(9)),
                move_to(3, 1, "config"),
                move_to(4, 2, "x too"),
                edit,
                Op::Delete { id: FileId(4) },
                Op::Delete { id: FileId(1) },
            ];
            for op in changes {
                let found = repositories.changed_by(&op, &remote, &local);
                assert_eq!(found, is_here.then_some(FileId(1)), "{names:?}, {op:?}");
            }
            for op in [create(9, 1, "Refs", file(9)), move_to(3, 1, "HEAD.")] {
                let found = repositories.changed_by(&op, &remote, &local);
                assert_eq!(found, is_repository.then_some(FileId(1)), "{names:?}, {op:?}");
            }
            // Also deep in it. But the folder as a whole can move, and what is beside it can change.
            remote = changed(&remote, &[create(10, 1, "info", Kind::Folder)]);
            let deep = create(11, 10, "exclude", file(9));
            let found = repositories.changed_by(&deep, &remote, &local);
            assert_eq!(found, is_here.then_some(FileId(1)), "{names:?}");
            for op in [move_to(1, 2, "c"), create(12, 2, "config", file(9))] {
                assert_eq!(repositories.changed_by(&op, &remote, &local), None);
            }
        }
    }
}
