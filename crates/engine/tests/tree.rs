//! The model applies every operation blindly and then asks whether the outcome is still a tree.
//! The engine must accept exactly the operations whose outcome is one, and end up in that state.

use std::collections::{BTreeMap, BTreeSet};

use engine::{
    Aside, Content, FileId, Held, IgnoreFiles, Kind, Map, Node, Op, Record, Rules, Scan, Synced,
    Tree, batch_len, merge, plan, with_ignored,
};
use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;

/// Nothing is ignored.
const NONE: BTreeSet<FileId> = BTreeSet::new();

type Model = BTreeMap<FileId, Node>;

/// The state after `op`, valid or not. `None` if the operation has no meaning at all.
fn apply_blindly(model: &Model, op: &Op) -> Option<Model> {
    let mut next = model.clone();
    match op.clone() {
        Op::Create {
            id,
            parent,
            name,
            kind,
        } => {
            let node = Node { parent, name, kind };
            if id == FileId::ROOT || next.insert(id, node).is_some() {
                return None;
            }
        }
        Op::Edit { id, content } => match &mut next.get_mut(&id)?.kind {
            Kind::File(old) => *old = content,
            Kind::Folder => return None,
        },
        Op::Move { id, parent, name } => {
            let node = next.get_mut(&id)?;
            node.parent = parent;
            node.name = name;
        }
        Op::Delete { id } => {
            next.remove(&id)?;
        }
    }
    Some(next)
}

fn is_tree(model: &Model) -> bool {
    let mut places = BTreeSet::new();
    model.values().all(|node| {
        let name_is_legal =
            !matches!(node.name.as_str(), "" | "." | "..") && !node.name.contains(['/', '\0']);
        name_is_legal && places.insert((node.parent, &node.name)) && reaches_root(model, node)
    })
}

/// Fails for an orphan, for a parent that is a file and for a cycle.
fn reaches_root(model: &Model, node: &Node) -> bool {
    let mut parent = node.parent;
    for _ in 0..model.len() {
        if parent == FileId::ROOT {
            return true;
        }
        match model.get(&parent) {
            Some(node) if node.kind == Kind::Folder => parent = node.parent,
            _ => return false,
        }
    }
    false
}

fn nodes(tree: &Tree) -> Model {
    tree.iter().map(|(id, node)| (id, node.clone())).collect()
}

/// The legal ones of `ops`, applied to `tree`.
fn changed(tree: &Tree, ops: &[Op]) -> Tree {
    let mut tree = tree.clone();
    for op in ops {
        let _ = tree.apply(op);
    }
    tree
}

/// The value that one of both sides changed, or both to the same. `None` for a conflict.
fn changed_value<T: PartialEq>(old: T, one: T, other: T) -> Option<T> {
    match (one == old, other == old) {
        (true, _) => Some(other),
        (_, true) => Some(one),
        _ => (one == other).then_some(one),
    }
}

/// Every change of both sides, or `None` if they contradict each other. Existence, place and
/// content are looked up one by one, and whether the outcome is a tree is asked at the end.
fn merge_blindly(old: &Model, one: &Model, other: &Model) -> Option<Model> {
    let mut merged = Model::new();
    for id in (0..7).map(FileId) {
        let [old, one, other] = [old, one, other].map(|model| model.get(&id));
        let exists = changed_value(old.is_some(), one.is_some(), other.is_some())?;
        let node = match (old, one, other) {
            (Some(old), Some(one), Some(other)) => {
                let [a, b, c] = [old, one, other].map(|node| (node.parent, node.name.clone()));
                let (parent, name) = changed_value(a, b, c)?;
                let kind = changed_value(old.kind, one.kind, other.kind)?;
                Node { parent, name, kind }
            }
            (None, Some(one), Some(other)) if one != other => return None,
            (_, Some(node), _) | (_, _, Some(node)) if exists => node.clone(),
            // Deleted by one side. The other one must not have changed it.
            (Some(old), Some(node), None) | (Some(old), None, Some(node)) if old != node => {
                return None;
            }
            _ => continue,
        };
        merged.insert(id, node);
    }
    is_tree(&merged).then_some(merged)
}

/// Merges, and does in `local` what this needs first.
fn merge_after_asides(synced: &mut Synced, remote: &Tree, local: &mut Tree) -> Tree {
    // First the copies, then new names, which the copies can need too.
    for _ in 0..3 {
        let asides = match merge(synced, remote, local, &NONE, &Held::default()) {
            Ok(merged) => return merged,
            Err(asides) => asides,
        };
        // If it stops here, nothing has changed.
        let again = merge(&mut synced.clone(), remote, local, &NONE, &Held::default());
        assert_eq!(again.as_ref(), Err(&asides));
        for aside in &asides {
            assert_eq!(local.apply(&aside.op), Ok(()), "{aside:?}");
            let kind = |id| local.get(id).map(|node| node.kind);
            if let Op::Create { id, .. } = aside.op {
                assert_eq!(kind(id), kind(aside.id), "{aside:?}");
            }
        }
    }
    panic!("no end");
}

/// An id that changes its kind is replaced in two steps, and in between it is missing.
fn ids_keep_their_kind(models: [&Model; 3]) -> bool {
    (1..7).map(FileId).all(|id| {
        let nodes = models.into_iter().filter_map(|model| model.get(&id));
        let mut is_folder = nodes.map(|node| node.kind == Kind::Folder);
        let first = is_folder.next();
        is_folder.all(|other| Some(other) == first)
    })
}

/// Whether there is a file in the place of `node`, no matter which one.
fn has_file(tree: &Tree, node: &Node) -> bool {
    let place = |node: &Node| (node.parent, node.name.clone());
    let mut files = tree.iter().filter(|(_, it)| it.kind != Kind::Folder);
    files.any(|(_, file)| place(file) == place(node))
}

/// Both sides become `merged`, each at its own pace. If `is_checked`, merging anew after every step
/// has to lead there too.
fn exchange(
    synced: &mut Synced,
    remote: &mut Tree,
    local: &mut Tree,
    merged: &Tree,
    turns: &[bool],
    is_checked: bool,
) {
    let mut downloads = plan(local, merged).into_iter();
    let mut uploads = plan(remote, merged);
    // Long enough for both to finish.
    let longest = downloads.len().max(uploads.len());
    let rest = [true, false].into_iter().cycle().take(2 * longest);
    for is_download in turns.iter().copied().chain(rest) {
        let (side, ops): (_, Vec<Op>) = if is_download {
            (&mut *local, downloads.next().into_iter().collect())
        } else {
            // The server has the whole detour or nothing of it.
            let len = batch_len(remote, &uploads);
            (&mut *remote, uploads.drain(..len).collect())
        };
        for op in ops {
            assert_eq!(side.apply(&op), Ok(()), "{op:?}");
            synced.apply(&op);
        }
        if is_checked {
            assert_eq!(
                merge(&mut synced.clone(), remote, local, &NONE, &Held::default()).as_ref(),
                Ok(merged)
            );
        }
    }
    assert_eq!((&*remote, &*local), (merged, merged));
}

/// Both sides changed the same tree, and then nothing that `fails` is possible for a while when
/// something has to get out of the way. The others go on until they stop anywhere. Later everything has
/// to be there as if nothing had failed.
fn sync_while_something_is_held(
    [before, remote_ops, local_ops]: [Vec<Op>; 3],
    stop: [prop::sample::Index; 2],
    turns: &[bool],
    fails: impl Fn(&Op) -> bool,
) -> Result<(), TestCaseError> {
    let old = changed(&Tree::default(), &before);
    let mut synced = synced_with(&old);
    let (mut remote, mut local) = (changed(&old, &remote_ops), changed(&old, &local_ops));
    let [old, one, other] = [&old, &remote, &local].map(nodes);

    let mut held = Held::default();
    let mut waiting = BTreeMap::new();
    let merged = loop {
        let asides = match merge(&mut synced, &remote, &local, &NONE, &held) {
            Ok(merged) => break merged,
            Err(asides) => asides,
        };
        for aside in asides {
            if fails(&aside.op) {
                let is_copy = matches!(aside.op, Op::Create { .. });
                let node = local.get(aside.id).unwrap().clone();
                let is_new = waiting.insert((aside.id, is_copy), node).is_none();
                prop_assert!(is_new, "{:?} again", aside);
                held.insert(&aside);
            } else {
                prop_assert_eq!(local.apply(&aside.op), Ok(()), "{:?}", aside);
            }
        }
    };
    let (downloads, mut uploads) = (plan(&local, &merged), plan(&remote, &merged));
    // An id that changes its kind is missing in between. If it stops there, a rename by the other side
    // is forgotten, also if nothing is held, see `ids_keep_their_kind`. What is held must not be deleted
    // at all, so `Held` has to say that.
    let is_held = |id| {
        [true, false]
            .iter()
            .any(|&is_copy| waiting.contains_key(&(id, is_copy)))
    };
    let is_replaced =
        |op: &Op| matches!(op, Op::Delete { id } if merged.get(*id).is_some() && !is_held(*id));
    let mut left_out = false;
    for op in &downloads[..stop[0].index(downloads.len() + 1)] {
        if !held.allows_local(op) || is_replaced(op) {
            left_out = true;
            continue;
        }
        match local.apply(op) {
            Ok(()) => synced.apply(op),
            Err(error) => prop_assert!(left_out, "{:?} gave {:?}", op, error),
        }
    }
    let stop = stop[1].index(uploads.len() + 1);
    let mut sent = 0;
    let mut left_out = false;
    while sent < stop {
        let len = batch_len(&remote, &uploads);
        let ops: Vec<_> = uploads.drain(..len).collect();
        sent += len;
        let mut after = remote.clone();
        let error = ops.iter().find_map(|op| after.apply(op).err());
        let is_allowed = |op: &Op| held.allows_remote(op) && !is_replaced(op);
        if error.is_some() || !ops.iter().all(is_allowed) {
            prop_assert!(error.is_none() || left_out, "{:?} gave {:?}", ops, error);
            left_out = true;
            continue;
        }
        remote = after;
        ops.iter().for_each(|op| synced.apply(op));
    }
    for ((id, is_copy), node) in waiting {
        let now = local.get(id);
        if is_copy {
            prop_assert_eq!(now.map(|now| now.kind), Some(node.kind));
        } else {
            let place = |node: &Node| (node.parent, node.name.clone());
            prop_assert_eq!(now.map(place), Some(place(&node)));
        }
    }

    let merged = merge_after_asides(&mut synced, &remote, &mut local);
    check_conflict(&old, &one, &other, &nodes(&merged));
    check_conflict(&old, &other, &one, &nodes(&merged));
    let is_checked = ids_keep_their_kind([&old, &one, &other]);
    exchange(
        &mut synced,
        &mut remote,
        &mut local,
        &merged,
        turns,
        is_checked,
    );
    Ok(())
}

/// What must hold after a conflict, where `one` and `other` changed `old`.
fn check_conflict(old: &Model, one: &Model, other: &Model, merged: &Model) {
    let changed_or_new = |id: &FileId, node: &Node| old.get(id) != Some(node);
    for (id, node) in one.iter().filter(|(id, node)| changed_or_new(id, node)) {
        assert!(
            merged.contains_key(id),
            "{id:?} is gone, but one side changed it"
        );
        let is_kept = |kept: &Node| kept.kind == node.kind;
        if matches!(node.kind, Kind::File(_)) && old.get(id).map(|old| old.kind) != Some(node.kind)
        {
            assert!(merged.values().any(is_kept), "{node:?} is lost");
        }
    }
    // The id of a copy shortly follows that of the file and its content. These are so small here that
    // it can be that of something deleted.
    let is_copy = |id: &FileId| {
        merged.get(id).is_some_and(|copy| {
            let Kind::File(Content(hash)) = copy.kind else {
                return false;
            };
            let [half, _] = *hash.as_chunks::<16>().0 else {
                return false;
            };
            let mut both = one
                .iter()
                .filter_map(|(file, one)| Some((file, one.kind, other.get(file)?.kind)));
            let is_from = |(file, one, other): (&FileId, Kind, Kind)| {
                let first = file.0.wrapping_add(u128::from_le_bytes(half));
                let is_version = one != other && [one, other].contains(&copy.kind);
                is_version && id.0.wrapping_sub(first) < 1 << 32
            };
            copy.name.contains("(conflict") && both.any(is_from)
        })
    };
    // Only what is still needed comes back.
    for (id, node) in one.iter().filter(|(id, _)| !other.contains_key(id)) {
        let is_unchanged = |id: &FileId| {
            let place = |node: &Node| (node.parent, node.name.clone());
            old.get(id).map(place) == one.get(id).map(place)
        };
        let mut above = std::iter::successors(Some(*id), |id| Some(one.get(id)?.parent));
        // What was put into it may be elsewhere after all, if two moves formed a circle.
        let was_put_in = |(child, node): (&FileId, &Node)| {
            node.parent == *id && old.get(child).map(|old| old.parent) != Some(*id)
        };
        let has_content = merged.values().any(|child| child.parent == *id);
        if old.get(id) == Some(node)
            && above.all(|id| is_unchanged(&id))
            && !has_content
            && !one.iter().any(was_put_in)
        {
            assert!(!merged.contains_key(id) || is_copy(id), "{id:?} came back");
        }
    }
}

fn id() -> impl Strategy<Value = FileId> {
    prop_oneof![1 => Just(FileId::ROOT), 6 => (1..7u128).prop_map(FileId)]
}

/// Mostly legal names. The last two legal ones look the same but differ in Unicode form.
fn name() -> impl Strategy<Value = String> {
    let legal = prop::sample::select(vec!["a", "A", "b", "...", "\u{e9}", "e\u{301}"]);
    let illegal = prop::sample::select(vec!["", ".", "..", "a/b", "a\0"]);
    prop_oneof![12 => legal, 1 => illegal].prop_map(String::from)
}

fn content() -> impl Strategy<Value = Content> {
    any::<u8>().prop_map(|byte| Content([byte; 32]))
}

fn op() -> impl Strategy<Value = Op> {
    let kind = prop_oneof![2 => Just(Kind::Folder), 1 => content().prop_map(Kind::File)];
    prop_oneof![
        3 => (id(), id(), name(), kind).prop_map(|(id, parent, name, kind)| Op::Create { id, parent, name, kind }),
        1 => (id(), content()).prop_map(|(id, content)| Op::Edit { id, content }),
        3 => (id(), id(), name()).prop_map(|(id, parent, name)| Op::Move { id, parent, name }),
        1 => id().prop_map(|id| Op::Delete { id }),
    ]
}

/// What the users of a large tree do at once.
#[derive(Clone, Debug)]
enum Step {
    One(Op),
    /// Each takes the place of the next one, which no list of legal operations does by chance.
    Rotate(Vec<FileId>),
}

/// More files than names, and names that the engine gives itself.
fn step() -> impl Strategy<Value = Step> {
    let id = || (0..LARGE).prop_map(FileId);
    let name = prop::sample::select(vec![
        "a".to_string(),
        "b.x".into(),
        "a (conflict)".into(),
        "a (conflict 2)".into(),
        "b (conflict).x".into(),
        ".a".into(),
        "a.".into(),
        format!(".cloud-{:032x}", 1),
    ]);
    let kind = prop_oneof![2 => Just(Kind::Folder), 1 => content().prop_map(Kind::File)];
    let op = prop_oneof![
        3 => (id(), id(), name.clone(), kind).prop_map(|(id, parent, name, kind)| Op::Create { id, parent, name, kind }),
        1 => (id(), content()).prop_map(|(id, content)| Op::Edit { id, content }),
        3 => (id(), id(), name).prop_map(|(id, parent, name)| Op::Move { id, parent, name }),
        1 => id().prop_map(|id| Op::Delete { id }),
    ];
    prop_oneof![
        6 => op.prop_map(Step::One),
        2 => prop::collection::vec(id(), 2..5).prop_map(Step::Rotate),
    ]
}
const LARGE: u128 = 24;

/// Those of `steps` that are possible, done to `tree`. No id changes its kind, and only the file
/// itself has the name of its detour.
fn stepped(tree: &Tree, steps: &[Step], kinds: &mut BTreeMap<FileId, bool>) -> Tree {
    let mut tree = tree.clone();
    for step in steps {
        let mut next = tree.clone();
        let is_possible = match step {
            Step::One(Op::Create { id, name, kind, .. }) => {
                let is_folder = *kind == Kind::Folder;
                let is_same_kind = *kinds.get(id).unwrap_or(&is_folder) == is_folder;
                is_same_kind && !(*id == FileId(1) && name.starts_with(".cloud-")) && {
                    let Step::One(op) = step else { unreachable!() };
                    let is_ok = next.apply(op).is_ok();
                    if is_ok {
                        kinds.insert(*id, is_folder);
                    }
                    is_ok
                }
            }
            Step::One(Op::Move { id, name, .. })
                if *id == FileId(1) && name.starts_with(".cloud-") =>
            {
                false
            }
            Step::One(op) => next.apply(op).is_ok(),
            Step::Rotate(ids) => {
                let places: Option<Vec<_>> = ids.iter().map(|&id| tree.get(id).cloned()).collect();
                places.is_some_and(|places| {
                    let away = ids.iter().zip(0..).map(|(&id, n)| Op::Move {
                        id,
                        parent: FileId::ROOT,
                        name: format!("away {n}"),
                    });
                    let to = ids.iter().zip(places.iter().cycle().skip(1));
                    let to = to.map(|(&id, node)| Op::Move {
                        id,
                        parent: node.parent,
                        name: node.name.clone(),
                    });
                    let ops: Vec<_> = away.chain(to).collect();
                    let is_detour = |(id, node): (FileId, &Node)| {
                        id == FileId(1) && node.name.starts_with(".cloud-")
                    };
                    ops.iter().all(|op| next.apply(op).is_ok()) && !next.iter().any(is_detour)
                })
            }
        };
        if is_possible {
            tree = next;
        }
    }
    tree
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 2000,
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("regressions"))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn accepts_exactly_the_operations_that_keep_it_a_tree(
        ops in prop::collection::vec(op(), 1..80),
    ) {
        let mut tree = Tree::default();
        let mut model = Model::new();
        for op in ops {
            let result = tree.apply(&op);
            let next = apply_blindly(&model, &op);
            let built = next.as_ref().and_then(|model| {
                let mut nodes = Map::default();
                model.iter().for_each(|(id, node)| nodes.insert(*id, node.clone()));
                Tree::new(nodes)
            });
            let next = next.filter(is_tree);
            prop_assert_eq!(result.is_ok(), next.is_some(), "{:?} gave {:?}", op, result);
            prop_assert_eq!(built.as_ref(), next.as_ref().map(|_| &tree), "after {:?}", op);
            model = next.unwrap_or(model);
            prop_assert_eq!(&nodes(&tree), &model, "after {:?}", op);
        }
    }
    /// Any two trees, so also swapped names, swapped folders and an id that changes its kind.
    #[test]
    fn plan_turns_one_tree_into_the_other(
        before in prop::collection::vec(op(), 1..80),
        after in prop::collection::vec(op(), 1..80),
    ) {
        let empty = Tree::default();
        let (mut tree, target) = (changed(&empty, &before), changed(&empty, &after));
        for op in plan(&tree, &target) {
            prop_assert_eq!(tree.apply(&op), Ok(()), "{:?}", op);
        }
        prop_assert_eq!(tree, target);
    }

    /// Many programs save a file as a new one. If the server has a file before and after the plan, it
    /// has one between any two batches too.
    #[test]
    fn no_file_is_missing_between_two_batches(
        before in prop::collection::vec(op(), 20..60),
        after in prop::collection::vec(op(), 1..25),
    ) {
        let mut tree = changed(&Tree::default(), &before);
        let target = changed(&tree, &after);
        let (old, new) = (nodes(&tree), nodes(&target));
        if !ids_keep_their_kind([&old, &new, &new]) {
            return Ok(());
        }
        let mut always: Vec<&Node> = old.values().collect();
        always.retain(|node| has_file(&tree, node) && has_file(&target, node));
        let mut ops = plan(&tree, &target);
        while !ops.is_empty() {
            let len = batch_len(&tree, &ops);
            for op in ops.drain(..len) {
                prop_assert_eq!(tree.apply(&op), Ok(()), "{:?}", op);
            }
            for node in &always {
                prop_assert!(has_file(&tree, node), "{:?} is away", node);
            }
        }
        prop_assert_eq!(tree, target);
    }

    /// Both sides change the same tree and exchange their changes in any order. Wherever that
    /// stops, planning anew leads to the same outcome, so nothing that was only half done looks
    /// like a change by the user.
    #[test]
    fn merge_keeps_every_change_of_both_sides(
        before in prop::collection::vec(op(), 20..60),
        remote_ops in prop::collection::vec(op(), 0..25),
        local_ops in prop::collection::vec(op(), 0..25),
        turns in prop::collection::vec(any::<bool>(), 0..40),
        later in prop::collection::vec(op(), 0..25),
    ) {
        let old = changed(&Tree::default(), &before);
        let mut synced = Synced::default();
        plan(&Tree::default(), &old).iter().for_each(|op| synced.apply(op));
        let (mut remote, mut local) = (changed(&old, &remote_ops), changed(&old, &local_ops));

        let [old, one, other] = [&old, &remote, &local].map(nodes);
        let merged = merge_after_asides(&mut synced, &remote, &mut local);
        if let Some(expected) = merge_blindly(&old, &one, &other) {
            prop_assert_eq!(nodes(&merged), expected);
        } else {
            prop_assert!(is_tree(&nodes(&merged)));
            check_conflict(&old, &one, &other, &nodes(&merged));
            check_conflict(&old, &other, &one, &nodes(&merged));
        }

        exchange(&mut synced, &mut remote, &mut local, &merged, &turns, ids_keep_their_kind([&old, &one, &other]));
        // What was taken over is settled: changing it again is no conflict.
        let local = changed(&local, &later);
        prop_assert_eq!(merge(&mut synced, &remote, &local, &NONE, &Held::default()), Ok(local));
    }

    /// Many circles of names and folders at once, deep folders and names like those of the engine.
    #[test]
    fn large_trees_become_alike(
        before in prop::collection::vec(step(), 20..150),
        remote_steps in prop::collection::vec(step(), 0..40),
        local_steps in prop::collection::vec(step(), 0..40),
        turns in prop::collection::vec(any::<bool>(), 0..60),
    ) {
        let kinds = &mut BTreeMap::new();
        let old = stepped(&Tree::default(), &before, kinds);
        let mut remote = stepped(&old, &remote_steps, kinds);
        let mut local = stepped(&old, &local_steps, kinds);
        for target in [&remote, &local] {
            let mut tree = old.clone();
            let ops = plan(&tree, target);
            prop_assert!(ops.len() <= 3 * LARGE as usize, "{} operations", ops.len());
            for op in ops {
                prop_assert_eq!(tree.apply(&op), Ok(()), "{:?}", op);
            }
            prop_assert_eq!(&tree, target);
        }
        let mut synced = synced_with(&old);
        let [old, one, other] = [&old, &remote, &local].map(nodes);
        let merged = merge_after_asides(&mut synced, &remote, &mut local);
        prop_assert!(is_tree(&nodes(&merged)));
        check_conflict(&old, &one, &other, &nodes(&merged));
        check_conflict(&old, &other, &one, &nodes(&merged));
        // Only if there is something new called like the detour of file 1, and that goes on it, see
        // `what_is_called_like_a_detour_gets_the_name_of_the_file`. No other file has such a name here. What
        // others have deleted is as new as that.
        let is_like_detour = |(id, node): (FileId, &Node)| {
            let is_new = !old.contains_key(&id) || remote.get(id).is_none();
            id != FileId(1) && is_new && node.name == format!(".cloud-{:032x}", 1)
        };
        let is_unclear = local.iter().any(is_like_detour)
            && plan(&local, &merged).iter().any(|op| takes_detour(op, FileId(1)));
        exchange(&mut synced, &mut remote, &mut local, &merged, &turns, !is_unclear);
    }

    /// The local side stops while something is on a detour, and both change more. That counts as if
    /// the file still had its old name, and the temporary one is never seen again.
    #[test]
    fn a_detour_leaves_no_trace(
        before in prop::collection::vec(op(), 20..60),
        remote_ops in prop::collection::vec(op(), 5..40),
        stop in any::<prop::sample::Index>(),
        remote_later in prop::collection::vec(op(), 0..10),
        local_later in prop::collection::vec(op(), 0..10),
        turns in prop::collection::vec(any::<bool>(), 0..40),
    ) {
        let mut local = changed(&Tree::default(), &before);
        let mut synced = synced_with(&local);
        let remote = changed(&local, &remote_ops);
        let is_detour = |name: &str| name.starts_with(".cloud-");
        // Everything that moves takes one, so that there are enough of them.
        let mut downloads = Vec::new();
        for (id, old) in nodes(&local) {
            let is_moved = |new: &Node| (new.parent, &new.name) != (old.parent, &old.name);
            if remote.get(id).is_some_and(is_moved) {
                let name = format!(".cloud-{:032x}", id.0);
                downloads.push(Op::Move { id, parent: old.parent, name });
            }
        }
        downloads.extend(plan(&changed(&local, &downloads), &remote));
        for op in &downloads[..stop.index(downloads.len() + 1)] {
            prop_assert_eq!(local.apply(op), Ok(()), "{:?}", op);
            synced.apply(op);
        }

        let mut remote = changed(&remote, &remote_later);
        let mut local = changed(&local, &local_later);
        let old: Model = (1..7).map(FileId).filter_map(|id| Some((id, synced.get(id)?.clone()))).collect();
        let one = nodes(&remote);
        let mut other = nodes(&local);
        for (id, node) in other.iter_mut().filter(|(_, node)| is_detour(&node.name)) {
            node.name = old[id].name.clone();
        }
        let merged = merge_after_asides(&mut synced, &remote, &mut local);
        if let Some(expected) = merge_blindly(&old, &one, &other) {
            prop_assert_eq!(nodes(&merged), expected);
        } else {
            check_conflict(&old, &one, &other, &nodes(&merged));
            check_conflict(&old, &other, &one, &nodes(&merged));
        }
        prop_assert!(!merged.iter().any(|(_, node)| is_detour(&node.name)), "{:?}", merged);
        exchange(&mut synced, &mut remote, &mut local, &merged, &turns, ids_keep_their_kind([&old, &one, &other]));
    }

    /// No copy fits on the disk for a while. Everything else goes on until it stops anywhere, the
    /// files without a copy keep their content, and later both versions are still there.
    #[test]
    fn a_copy_that_does_not_fit_holds_up_only_its_file(
        before in prop::collection::vec(op(), 20..60),
        remote_ops in prop::collection::vec(op(), 5..25),
        local_ops in prop::collection::vec(op(), 5..25),
        stop in any::<[prop::sample::Index; 2]>(),
        turns in prop::collection::vec(any::<bool>(), 0..40),
    ) {
        sync_while_something_is_held([before, remote_ops, local_ops], stop, &turns, |op| matches!(op, Op::Create { .. }))?;
    }

    /// No name is free for a while either, or some are. What needs one is not synced, and nothing
    /// that relies on it is done on either side.
    #[test]
    fn a_new_name_that_fails_holds_up_only_its_own_place(
        before in prop::collection::vec(op(), 20..60),
        remote_ops in prop::collection::vec(op(), 5..25),
        local_ops in prop::collection::vec(op(), 5..25),
        stop in any::<[prop::sample::Index; 2]>(),
        turns in prop::collection::vec(any::<bool>(), 0..40),
        failing in prop::collection::btree_set((1..7u128).prop_map(FileId), 1..7),
    ) {
        sync_while_something_is_held([before, remote_ops, local_ops], stop, &turns, |op| {
            matches!(op, Op::Move { id, .. } if failing.contains(id))
        })?;
    }

    /// Some of what is only on the local side is ignored. The remote side never hears of it, the
    /// local one keeps it, and everything else ends as it would without it.
    #[test]
    fn ignored_files_stay_and_are_not_sent(
        before in prop::collection::vec(op(), 20..60),
        remote_ops in prop::collection::vec(op(), 0..25),
        local_ops in prop::collection::vec(op(), 0..25),
        // New ids, so that most of it is not on the remote side.
        new in prop::collection::vec((7..12u128, 0..12u128, name(), any::<bool>()), 1..12),
    ) {
        let old = changed(&Tree::default(), &before);
        let mut synced = synced_with(&old);
        let (remote, mut local) = (changed(&old, &remote_ops), changed(&old, &local_ops));
        let mut ignored = BTreeSet::new();
        for (id, parent, name, is_folder) in new {
            let kind = if is_folder { Kind::Folder } else { Kind::File(Content([id as u8; 32])) };
            let (id, parent) = (FileId(id), FileId(parent));
            // Nobody looks into something ignored.
            if !ignored.contains(&parent) && local.apply(&Op::Create { id, parent, name, kind }).is_ok() {
                ignored.insert(id);
            }
        }
        let before = local.clone();
        let mut adopted = BTreeMap::new();
        let mut rounds = 0;
        let mut stored = Stored::default();
        let merged = loop {
            stored.update(&synced);
            let result = merge(&mut synced, &remote, &local, &ignored, &Held::default());
            stored.update(&synced);
            let asides = match result {
                Ok(merged) => break merged,
                Err(asides) => asides,
            };
            rounds += 1;
            prop_assert!(rounds < 10, "no end: {:?}", asides);
            for Aside { id, op } in asides {
                if let Op::Create { id: new, kind: Kind::Folder, .. } = op {
                    synced.apply(&op);
                    // Or a deleted folder that has to stay because something in it is ignored.
                    ignored.remove(&id);
                    prop_assert_eq!(remote.get(new).map(|node| node.kind), Some(Kind::Folder));
                    adopted.insert(id, new);
                    local = with_other_id(&local, id, new);
                    synced.change_id(id, new);
                } else {
                    prop_assert_eq!(local.apply(&op), Ok(()), "{:?}", op);
                }
            }
        };
        prop_assert!(!ignored.iter().any(|id| merged.get(*id).is_some()));
        let target = with_ignored(&synced, &merged, &local, &ignored);
        for (tree, target) in [(&remote, &merged), (&local, &target)] {
            let mut tree = tree.clone();
            for op in plan(&tree, target) {
                prop_assert_eq!(tree.apply(&op), Ok(()), "{:?}", op);
            }
            prop_assert_eq!(&tree, target);
        }
        for (id, node) in before.iter().filter(|(id, _)| id.0 >= 7) {
            let id = adopted.get(&id).copied().unwrap_or(id);
            prop_assert_eq!(target.get(id).map(|node| node.kind), Some(node.kind));
        }
        let [old, one, other] = [&old, &remote, &before].map(nodes);
        let other: Model = other.into_iter().filter(|(id, _)| id.0 < 7).collect();
        if let Some(expected) = merge_blindly(&old, &one, &other) {
            prop_assert_eq!(nodes(&merged), expected);
        } else {
            check_conflict(&old, &one, &other, &nodes(&merged));
            check_conflict(&old, &other, &one, &nodes(&merged));
        }
    }

    /// What both sides did alike is settled, so a later change of one side is no conflict.
    #[test]
    fn merge_remembers_what_both_sides_agree_on(
        before in prop::collection::vec(op(), 20..60),
        both in prop::collection::vec(op(), 0..25),
        later in prop::collection::vec(op(), 0..25),
    ) {
        let old = changed(&Tree::default(), &before);
        let mut synced = Synced::default();
        plan(&Tree::default(), &old).iter().for_each(|op| synced.apply(op));
        let remote = changed(&old, &both);
        prop_assert_eq!(merge(&mut synced, &remote, &remote, &NONE, &Held::default()), Ok(remote.clone()));
        let local = changed(&remote, &later);
        prop_assert_eq!(merge(&mut synced, &remote, &local, &NONE, &Held::default()), Ok(local));
    }
}

fn takes_detour(op: &Op, file: FileId) -> bool {
    let detour = format!(".cloud-{:032x}", file.0);
    matches!(op, Op::Move { id, name, .. } if *id == file && name.starts_with(&detour))
}

/// A user gives something new the name that another file has on its detour later. A program that saves the
/// file while it is there leaves the same, so nobody can tell them apart, and the new one gets the old name
/// of the file. Merging anew leads elsewhere then, but only to another name. An input of
/// `large_trees_become_alike` that was found by chance.
#[test]
fn what_is_called_like_a_detour_gets_the_name_of_the_file() {
    let file = FileId(1);
    let before = [
        folder(1, 0, "a (conflict)"),
        folder(14, 0, "a"),
        folder(13, 14, "a"),
    ];
    let old = changed(&Tree::default(), &before);
    let to = |id, parent, name: &str| Op::Move {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
    };
    let swap = [to(1, 0, "away"), to(13, 0, "a (conflict)"), to(1, 14, "a")];
    let mut remote = changed(&old, &swap);
    let mut local = changed(&old, &[folder(2, 13, &format!(".cloud-{:032x}", 1))]);
    let mut synced = synced_with(&old);
    let merged = merge(&mut synced, &remote, &local, &NONE, &Held::default()).unwrap();

    let downloads = plan(&local, &merged);
    let detour = downloads.iter().position(|op| takes_detour(op, file));
    let (mut stopped, mut there) = (synced.clone(), local.clone());
    for op in &downloads[..=detour.expect("one of them needs a detour")] {
        assert_eq!(there.apply(op), Ok(()));
        stopped.apply(op);
    }
    let id = FileId(2);
    let op = to(2, 13, "a (conflict)");
    let again = merge(&mut stopped, &remote, &there, &NONE, &Held::default());
    assert_eq!(again, Err(vec![Aside { id, op }]));

    exchange(&mut synced, &mut remote, &mut local, &merged, &[], false);
}

/// The same name, but the user has swapped two folders, so only the server gets that detour. Nothing on this
/// disk was ever on it, so the new folder keeps its name.
#[test]
fn a_detour_that_is_only_sent_changes_no_name() {
    let old = changed(&Tree::default(), &[folder(1, 0, "a"), folder(3, 0, "b")]);
    let swap = [
        move_into(1, 0, "c"),
        move_into(3, 0, "a"),
        move_into(1, 0, "b"),
    ];
    let swapped = changed(&old, &swap);
    let uploads = plan(&old, &swapped).into_iter();
    let mut detours = uploads.filter_map(|op| match op {
        Op::Move { name, .. } if name.starts_with(".cloud-") => Some(name),
        _ => None,
    });
    let detour = detours.next().expect("one of them needs a detour");
    let mut local = changed(&swapped, &[folder(2, 3, &detour)]);
    let mut remote = old.clone();
    let mut synced = synced_with(&old);
    let merged = merge(&mut synced, &remote, &local, &NONE, &Held::default()).unwrap();
    exchange(&mut synced, &mut remote, &mut local, &merged, &[], true);
}

/// What a device stores of [`Synced`], one record for each file.
#[derive(Default)]
struct Stored {
    synced: Synced,
    records: BTreeMap<FileId, Record>,
}

impl Stored {
    /// Stores only what changed, as a device does. Nothing may be missing after a restart.
    fn update(&mut self, synced: &Synced) {
        for id in synced.changes_since(&self.synced) {
            match synced.record(id) {
                Some(record) => self.records.insert(id, record),
                None => self.records.remove(&id),
            };
        }
        self.synced = Synced::default();
        for (id, record) in &self.records {
            self.synced.load(*id, record.clone());
        }
        assert_eq!(self.synced, *synced);
    }
}

/// The same tree, but the folder `old` has the id `new`.
fn with_other_id(tree: &Tree, old: FileId, new: FileId) -> Tree {
    let other = |id| if id == old { new } else { id };
    let mut renamed = Tree::default();
    for op in plan(&Tree::default(), tree) {
        if let Op::Create {
            id,
            parent,
            name,
            kind,
        } = op
        {
            let (id, parent) = (other(id), other(parent));
            let op = Op::Create {
                id,
                parent,
                name,
                kind,
            };
            assert_eq!(renamed.apply(&op), Ok(()));
        }
    }
    renamed
}

fn folder(id: u128, parent: u128, name: &str) -> Op {
    let (id, parent, name) = (FileId(id), FileId(parent), name.into());
    let kind = Kind::Folder;
    Op::Create {
        id,
        parent,
        name,
        kind,
    }
}

fn synced_with(tree: &Tree) -> Synced {
    let mut synced = Synced::default();
    let ops = plan(&Tree::default(), tree);
    ops.iter().for_each(|op| synced.apply(op));
    synced
}

fn move_into(id: u128, parent: u128, name: &str) -> Op {
    Op::Move {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
    }
}

/// Two local moves close a circle with a remote one. The old place of the folder 1 is in that circle, so
/// only the move of the other one has to be undone.
#[test]
fn no_more_moves_are_undone_than_needed() {
    let start = [folder(6, 0, "6"), folder(5, 0, "5"), folder(1, 6, "1")];
    let old = changed(&Tree::default(), &start);
    let remote = changed(&old, &[move_into(5, 6, "5")]);
    let local = changed(&old, &[move_into(1, 5, "1"), move_into(6, 1, "6")]);
    let mut synced = synced_with(&old);
    let merged = merge(&mut synced, &remote, &local, &NONE, &Held::default());
    assert_eq!(merged, Ok(changed(&remote, &[move_into(1, 5, "1")])));
}

/// Two local moves are undone because they close a circle with a remote one. If only one of them is
/// back in its old place when the sync stops, the other one must not count again.
#[test]
fn moves_that_were_undone_stay_undone() {
    let start = [folder(6, 0, "6"), folder(5, 0, "5"), folder(1, 6, "1")];
    let old = changed(&Tree::default(), &start);
    let remote = changed(&old, &[move_into(5, 1, "5")]);
    let mut local = changed(&old, &[move_into(1, 5, "1"), move_into(6, 5, "6")]);
    let mut synced = synced_with(&old);
    let merged = merge(&mut synced, &remote, &local, &NONE, &Held::default()).unwrap();
    for op in plan(&local, &merged) {
        assert_eq!(local.apply(&op), Ok(()), "{op:?}");
        synced.apply(&op);
        assert_eq!(
            merge(&mut synced, &remote, &local, &NONE, &Held::default()).as_ref(),
            Ok(&merged)
        );
    }
    assert_eq!(local, remote);
}

/// Each user moved one of two folders into the other one, and the sync stopped right after the local
/// move was undone. What the user does with that folder next contradicts nobody, so it counts.
#[test]
fn a_change_after_an_undone_move_counts() {
    let file = Op::Create {
        id: FileId(3),
        parent: FileId(2),
        name: "file".into(),
        kind: Kind::File(Content([0; 32])),
    };
    let start = [folder(1, 0, "a"), folder(2, 0, "b"), file];
    let old = changed(&Tree::default(), &start);
    let move_to = |id, parent, name: &str| Op::Move {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
    };
    let delete = |id| Op::Delete { id: FileId(id) };
    let first_move = [move_to(1, 2, "a")];
    let second_move = [move_to(2, 1, "b")];
    // The changes of the first user before and after the sync stopped, those of the second user
    // after that, and the outcome as changes of what both started with.
    let cases: [[&[Op]; 4]; 6] = [
        // The folder gets a third place.
        [
            &first_move,
            &[],
            &[move_to(2, 0, "c")],
            &[move_to(1, 2, "a"), move_to(2, 0, "c")],
        ],
        // It is deleted, but the first user put something in it. Only that stays.
        [
            &first_move,
            &[],
            &[delete(3), delete(2)],
            &[move_to(1, 2, "a"), delete(3)],
        ],
        // The first user moves both folders to where the second one has them. So nothing is undone
        // any more, and the next move is an ordinary one.
        [
            &first_move,
            &[move_to(1, 0, "a"), move_to(2, 1, "b")],
            &[],
            &second_move,
        ],
        // The first user moves the folder too, which comes before the move of the second user.
        [
            &first_move,
            &[move_to(2, 0, "d")],
            &[move_to(2, 0, "c")],
            &[move_to(1, 2, "a"), move_to(2, 0, "d")],
        ],
        // The same, but the second user leaves it where it is.
        [
            &first_move,
            &[move_to(2, 0, "d")],
            &[],
            &[move_to(1, 2, "a"), move_to(2, 0, "d")],
        ],
        // The first user deletes the folder, but the second one put something in it.
        [
            &first_move,
            &[move_to(1, 0, "a"), delete(3), delete(2)],
            &[folder(4, 2, "new")],
            &[move_to(2, 1, "b"), delete(3), folder(4, 2, "new")],
        ],
    ];
    for [first, first_later, second_later, outcome] in cases {
        let mut synced = synced_with(&old);
        let (remote, local) = (changed(&old, first), changed(&old, &second_move));
        assert_eq!(
            merge(&mut synced, &remote, &local, &NONE, &Held::default()),
            Ok(remote.clone())
        );
        let (remote, local) = (changed(&remote, first_later), changed(&local, second_later));
        let merged = merge(&mut synced, &remote, &local, &NONE, &Held::default());
        assert_eq!(merged, Ok(changed(&old, outcome)));
        // Only once: from the next sync on, moving it is an ordinary change again.
        let merged = merged.unwrap();
        plan(&local, &merged)
            .iter()
            .chain(&plan(&remote, &merged))
            .for_each(|op| synced.apply(op));
        let local = changed(&merged, &[move_to(2, 0, "e")]);
        assert_eq!(
            merge(&mut synced, &merged, &local, &NONE, &Held::default()),
            Ok(local)
        );
    }
}

/// The other user deletes a file while it is on a detour, and this one edits it, so it stays. If the
/// sync stops before it has its name back, nothing else knows that name any more.
#[test]
fn a_detour_is_still_known_after_a_deletion_that_lost() {
    let id = FileId(1);
    let content = |byte| Content([byte; 32]);
    let create = Op::Create {
        id,
        parent: FileId::ROOT,
        name: "a".into(),
        kind: Kind::File(content(0)),
    };
    let move_to = |name: &str| Op::Move {
        id,
        parent: FileId::ROOT,
        name: name.into(),
    };
    let old = changed(&Tree::default(), &[create]);
    let edit = Op::Edit {
        id,
        content: content(1),
    };
    let detour = move_to(&format!(".cloud-{:032x}", id.0));
    let local = changed(&old, &[detour, edit]);
    let mut synced = synced_with(&old);
    let back = Aside {
        id,
        op: move_to("a"),
    };
    for _ in 0..2 {
        let result = merge(
            &mut synced,
            &Tree::default(),
            &local,
            &NONE,
            &Held::default(),
        );
        assert_eq!(result, Err(vec![back.clone()]));
    }
}

/// The rules leave out everything but `a`. The user saves it by replacing it while it is on a detour.
/// If the new file was ignored, the others would lose `a`, and nobody would say why.
#[test]
fn what_replaces_a_file_on_a_detour_is_not_ignored() {
    let [old_id, new_id] = [FileId(1), FileId(3)];
    let file = |id, name: &str, byte| Op::Create {
        id,
        parent: FileId::ROOT,
        name: name.into(),
        kind: Kind::File(Content([byte; 32])),
    };
    let detour = format!(".cloud-{:032x}", old_id.0);
    let move_to = |name: &str| Op::Move {
        id: old_id,
        parent: FileId::ROOT,
        name: name.into(),
    };
    let old = changed(&Tree::default(), &[file(old_id, "a", 1)]);
    let remote = changed(&old, &[move_to("b")]);
    let rules = Rules::new(IgnoreFiles {
        gitignore: b"*\n!a\n",
        ..IgnoreFiles::default()
    });
    let mut synced = synced_with(&old);
    synced.apply(&move_to(&detour));
    let is_ignored = |synced: &Synced, id, name: &str| {
        let scan = Scan::new(synced, &remote);
        scan.is_ignored(&rules, id, FileId::ROOT, name, false)
    };
    assert!(!is_ignored(&synced, new_id, &detour));
    assert!(is_ignored(&synced, new_id, ".cloud-x"));
    let mut local = changed(&Tree::default(), &[file(new_id, &detour, 2)]);
    let asides = merge(&mut synced, &remote, &local, &NONE, &Held::default()).unwrap_err();
    // Also if the device is killed before it has its name back, and after that.
    assert!(!is_ignored(&synced, new_id, &detour));
    for aside in asides {
        assert_eq!(local.apply(&aside.op), Ok(()));
    }
    let name = &local.get(new_id).unwrap().name;
    assert_eq!(name, "a");
    assert!(!is_ignored(&synced, new_id, name));
}

/// A user takes a file out of the sync while it is on a detour. When it is back, all devices would get it with
/// that name, because nobody else knows its own. Until then the rules decide as for anything new.
#[test]
fn what_was_out_of_the_sync_on_a_detour_gets_its_name_back() {
    let [old_id, new_id] = [FileId(1), FileId(3)];
    let file = |id, name: &str| Op::Create {
        id,
        parent: FileId::ROOT,
        name: name.into(),
        kind: Kind::File(Content([1; 32])),
    };
    let tree = |ops: &[Op]| changed(&Tree::default(), ops);
    let merge = |synced: &mut Synced, remote: &Tree, local: &Tree| {
        merge(synced, remote, local, &NONE, &Held::default())
    };
    let detour = format!(".cloud-{:032x}", old_id.0);
    let remote = tree(&[file(old_id, "a")]);
    let mut synced = synced_with(&remote);
    synced.apply(&move_into(old_id.0, 0, &detour));
    let merged = merge(&mut synced, &remote, &tree(&[]));
    assert_eq!(merged, Ok(tree(&[])));
    synced.separate(old_id, new_id);
    synced.apply(&Op::Delete { id: old_id });
    merge(&mut synced, &tree(&[]), &tree(&[])).unwrap();

    let rules = Rules::new(IgnoreFiles {
        gitignore: b"*",
        ..IgnoreFiles::default()
    });
    let nothing = tree(&[]);
    let scan = Scan::new(&synced, &nothing);
    assert!(scan.is_ignored(&rules, new_id, FileId::ROOT, &detour, false));
    let result = merge(&mut synced, &nothing, &tree(&[file(new_id, &detour)]));
    let op = Op::Move {
        id: new_id,
        parent: FileId::ROOT,
        name: "a".into(),
    };
    assert_eq!(result, Err(vec![Aside { id: new_id, op }]));
}

/// Something ignored has to make room, but its user deletes the folder before that. When the folder is back
/// because of what others did in it, nothing there ever had the new name, so no file with it is left out.
#[test]
fn a_name_that_was_only_planned_is_not_ignored_when_its_folder_is_back() {
    let [folder_id, ignored_id, new_id] = [FileId(1), FileId(2), FileId(3)];
    let file = |id: FileId| Op::Create {
        id,
        parent: folder_id,
        name: "a".into(),
        kind: Kind::File(Content([id.0 as u8; 32])),
    };
    let before = changed(&Tree::default(), &[folder(1, 0, "f")]);
    let mut synced = synced_with(&before);
    let remote = changed(&before, &[file(new_id)]);
    let local = changed(&before, &[file(ignored_id)]);
    let ignored = BTreeSet::from([ignored_id]);
    let asides = merge(&mut synced, &remote, &local, &ignored, &Held::default()).unwrap_err();
    let name = "a (conflict)";
    let aside = Aside {
        id: ignored_id,
        op: move_into(ignored_id.0, folder_id.0, name),
    };
    assert_eq!(asides, [aside]);
    for local in [&Tree::default(), &remote] {
        let merged = merge(&mut synced, &remote, local, &NONE, &Held::default());
        assert_eq!(merged, Ok(remote.clone()));
    }
    let scan = Scan::new(&synced, &remote);
    let rules = Rules::new(IgnoreFiles::default());
    assert!(!scan.is_ignored(&rules, FileId(4), folder_id, name, false));
}

/// The device was killed when a file was back from its detour, but before it had noted that. Both sides have
/// it as they had it at the last sync, so it has its old place again. Otherwise a new version that a program
/// saves instead of it would count as something new, and a rule could leave it out.
#[test]
fn a_file_that_is_back_from_its_detour_has_its_place_again() {
    let old = FileId(1);
    let file = Op::Create {
        id: old,
        parent: FileId::ROOT,
        name: "a".into(),
        kind: Kind::File(Content([1; 32])),
    };
    let tree = changed(&Tree::default(), &[file]);
    let mut synced = synced_with(&tree);
    synced.apply(&Op::Move {
        id: old,
        parent: FileId::ROOT,
        name: format!(".cloud-{:032x}", old.0),
    });
    let rules = Rules::new(IgnoreFiles {
        gitignore: b"*",
        ..IgnoreFiles::default()
    });
    let is_new_version_ignored = |synced: &Synced| {
        let scan = Scan::new(synced, &tree);
        scan.is_ignored(&rules, FileId(2), FileId::ROOT, "a", false)
    };
    assert!(is_new_version_ignored(&synced));
    let merged = merge(&mut synced, &tree, &tree, &NONE, &Held::default());
    assert_eq!(merged, Ok(tree.clone()));
    assert!(!is_new_version_ignored(&synced));
}

/// The user changes the copy of a conflict, so there is a second one, and then deletes the first.
/// The version is still in the second copy, so it does not need a third.
#[test]
fn a_copy_is_found_again_after_an_earlier_one_was_deleted() {
    let id = FileId(1 << 100);
    let content = |byte| Content([byte; 32]);
    let create = Op::Create {
        id,
        parent: FileId::ROOT,
        name: "a".into(),
        kind: Kind::File(content(1)),
    };
    let old = changed(&Tree::default(), &[create]);
    let edit = |id, byte| Op::Edit {
        id,
        content: content(byte),
    };
    let mut remote = changed(&old, &[edit(id, 2)]);
    let mut local = changed(&old, &[edit(id, 3)]);
    let mut synced = synced_with(&old);
    let make_copy = |synced: &mut Synced, remote: &Tree, local: &mut Tree| {
        let asides = merge(synced, remote, local, &NONE, &Held::default()).unwrap_err();
        let [aside] = &asides[..] else {
            panic!("{asides:?}")
        };
        assert_eq!(local.apply(&aside.op), Ok(()));
        match aside.op {
            Op::Create { id, .. } => id,
            _ => panic!("{aside:?}"),
        }
    };
    let first = make_copy(&mut synced, &remote, &mut local);
    // It is sent, changed, and deleted on both sides after the second one was made.
    let kind = local.get(first).unwrap().kind;
    let sent = Op::Create {
        id: first,
        parent: FileId::ROOT,
        name: "a (conflict)".into(),
        kind,
    };
    assert_eq!(remote.apply(&sent), Ok(()));
    synced.apply(&sent);
    assert_eq!(local.apply(&edit(first, 4)), Ok(()));
    let second = make_copy(&mut synced, &remote, &mut local);
    assert_ne!(first, second);
    for side in [&mut remote, &mut local] {
        assert_eq!(side.apply(&Op::Delete { id: first }), Ok(()));
    }
    let merged = merge(&mut synced, &remote, &local, &NONE, &Held::default()).unwrap();
    assert_eq!(merged.get(second), local.get(second));
}

/// Everybody has the copy of a conflict, and two users delete it, one of them offline. Then the first
/// user saves the same version again, in a new conflict. That copy has the id of the first one, so the
/// deletion that arrives late takes the only place of that version away.
#[ignore = "a copy can have the id of one that was deleted, and how a device tells them apart is not decided"]
#[test]
fn a_late_deletion_does_not_reach_a_new_copy() {
    let id = FileId(1 << 100);
    let kind = |byte| Kind::File(Content([byte; 32]));
    let create = Op::Create {
        id,
        parent: FileId::ROOT,
        name: "a".into(),
        kind: kind(1),
    };
    let edit = |byte| Op::Edit {
        id,
        content: Content([byte; 32]),
    };
    // What the server has after a conflict about `old`.
    let with_copy = |old: &Tree, remote, local| {
        let (remote, local) = (changed(old, &[edit(remote)]), changed(old, &[edit(local)]));
        let asides = merge(
            &mut synced_with(old),
            &remote,
            &local,
            &NONE,
            &Held::default(),
        )
        .unwrap_err();
        let [aside] = &asides[..] else {
            panic!("{asides:?}")
        };
        (
            aside.op.id(),
            changed(&remote, std::slice::from_ref(&aside.op)),
        )
    };
    let (first, everybody) = with_copy(&changed(&Tree::default(), &[create]), 2, 3);
    let without_copy = changed(&everybody, &[Op::Delete { id: first }]);
    let (_, remote) = with_copy(&without_copy, 4, 3);
    let synced = &mut synced_with(&everybody);
    let merged = merge(synced, &remote, &without_copy, &NONE, &Held::default()).unwrap();
    assert!(merged.iter().any(|(_, node)| node.kind == kind(3)));
}

/// The device replaces every file that is not held. If `merge` passed over the conflict of another
/// one, that version would be gone.
#[test]
fn a_held_file_does_not_hide_the_conflict_of_another_one() {
    let ids = [FileId(1 << 100), FileId(2 << 100)];
    let content = |byte| Content([byte; 32]);
    let create = |id: FileId| Op::Create {
        id,
        parent: FileId::ROOT,
        name: id.0.to_string(),
        kind: Kind::File(content(1)),
    };
    let edits = |byte| {
        ids.map(|id| Op::Edit {
            id,
            content: content(byte),
        })
    };
    let old = changed(&Tree::default(), &ids.map(create));
    let (remote, local) = (changed(&old, &edits(2)), changed(&old, &edits(3)));
    let mut held = Held::default();
    let asides = merge(&mut synced_with(&old), &remote, &local, &NONE, &held).unwrap_err();
    held.insert(&asides[0]);
    assert_eq!(asides[0].id, ids[0]);
    let asides = merge(&mut synced_with(&old), &remote, &local, &NONE, &held).unwrap_err();
    let copied: Vec<_> = asides.iter().map(|aside| aside.id).collect();
    assert_eq!(copied, [ids[1]]);
}

/// 255 bytes are the most that Linux allows. Otherwise the device could not rename the file as `merge`
/// wants, and without that it is never synced.
#[test]
fn a_conflict_name_is_no_longer_than_a_disk_allows() {
    let old_names = [
        format!("{}.txt", "a".repeat(251)),
        // The extension does not fit either, and no cut may split a character.
        format!("a.{}", "ä".repeat(126)),
        format!(".{}", "€".repeat(84)),
    ];
    for old_name in old_names {
        // The second one has to be told apart although the end of the name is cut.
        let file = |id: u8, name: &str| Op::Create {
            id: FileId(id.into()),
            parent: FileId::ROOT,
            name: name.into(),
            kind: Kind::File(Content([id; 32])),
        };
        let mut remote = changed(&Tree::default(), &[file(1, &old_name)]);
        for id in 2..5 {
            let mut local = Tree::default();
            assert_eq!(local.apply(&file(id, &old_name)), Ok(()));
            let asides = merge(
                &mut Synced::default(),
                &remote,
                &local,
                &NONE,
                &Held::default(),
            )
            .unwrap_err();
            let [
                Aside {
                    op: Op::Move { name, .. },
                    ..
                },
            ] = &asides[..]
            else {
                panic!("{asides:?}")
            };
            assert!(name.len() <= 255, "{} bytes", name.len());
            assert!(name.contains("(conflict"), "{name}");
            assert_eq!(remote.apply(&file(id, name)), Ok(()));
        }
    }
}

/// The same for new names. An ignored file that `merge` passed over would get its new name from the
/// plan. Then nothing would say that it stays ignored, and it would be sent.
#[test]
fn what_is_held_does_not_hide_that_something_ignored_is_in_the_way() {
    let file = |id: u128, name: &str| Op::Create {
        id: FileId(id),
        parent: FileId::ROOT,
        name: name.into(),
        kind: Kind::File(Content([id as u8; 32])),
    };
    let remote = changed(&Tree::default(), &[file(1, "a"), file(2, ".env")]);
    let local = changed(&Tree::default(), &[file(3, "a"), file(4, ".env")]);
    let ignored = BTreeSet::from([FileId(4)]);
    let mut synced = Synced::default();
    let mut held = Held::default();
    for id in [3, 4].map(FileId) {
        let asides = merge(&mut synced, &remote, &local, &ignored, &held).unwrap_err();
        let in_the_way: Vec<_> = asides.iter().map(|aside| aside.id).collect();
        assert_eq!(in_the_way, [id]);
        held.insert(&asides[0]);
    }
    let merged = merge(&mut synced, &remote, &local, &ignored, &held).unwrap();
    assert_eq!(merged.get(FileId(4)), None);
}

/// If one side puts a folder in place of a file with the same id, the plan deletes the file. While it is
/// held, neither side may do that. The random tests meet this too rarely.
#[test]
fn what_is_held_is_never_deleted() {
    let id = FileId(1);
    let create = |id: u128, name: &str, kind| Op::Create {
        id: FileId(id),
        parent: FileId::ROOT,
        name: name.into(),
        kind,
    };
    let content = |byte| Content([byte; 32]);
    let becomes_folder = [Op::Delete { id }, create(1, "a", Kind::Folder)];
    let edited = [Op::Edit {
        id,
        content: content(3),
    }];
    let moved = [Op::Move {
        id,
        parent: FileId::ROOT,
        name: "b".into(),
    }];
    let other = [create(2, "b", Kind::File(content(2)))];
    let old = changed(&Tree::default(), &[create(1, "a", Kind::File(content(1)))]);
    // Without a copy, and then without a new name, where either side can have the folder.
    for (remote, local) in [
        (becomes_folder.to_vec(), edited.to_vec()),
        ([&becomes_folder[..], &other].concat(), moved.to_vec()),
        (other.to_vec(), [&becomes_folder[..], &moved].concat()),
    ] {
        let (remote, local) = (changed(&old, &remote), changed(&old, &local));
        let mut synced = synced_with(&old);
        let mut held = Held::default();
        let asides = merge(&mut synced, &remote, &local, &NONE, &held).unwrap_err();
        assert_eq!(asides.iter().map(|it| it.id).collect::<Vec<_>>(), [id]);
        held.insert(&asides[0]);
        let merged = merge(&mut synced, &remote, &local, &NONE, &held).unwrap();
        let (mut downloads, mut uploads) = (plan(&local, &merged), plan(&remote, &merged));
        let is_deletion = |op: &Op| *op == Op::Delete { id };
        assert!(downloads.iter().chain(&uploads).any(is_deletion));
        downloads.retain(|op| is_deletion(op) && held.allows_local(op));
        uploads.retain(|op| is_deletion(op) && held.allows_remote(op));
        assert!(
            downloads.is_empty() && uploads.is_empty(),
            "{downloads:?}, {uploads:?}"
        );
    }
}

/// Two files with rules ignored `.env`. One of them made room, but what takes its place is not there yet.
/// The other one cannot make room, so nothing will take its place. As soon as the first new one is there,
/// its user can change what the rules say about it. Others cannot, and neither can another rule.
#[test]
fn what_is_ignored_stays_so_until_its_user_changes_the_rules_for_it() {
    let d = FileId(1);
    let file = |id: u128, parent, name: &str| Op::Create {
        id: FileId(id),
        parent,
        name: name.into(),
        kind: Kind::File(Content([id as u8; 32])),
    };
    let old = changed(&Tree::default(), &[folder(1, 0, "d")]);
    let new_rules = file(2, FileId::ROOT, ".gitignore");
    let remote = changed(&old, &[new_rules.clone(), file(3, d, ".gitignore")]);
    let own_rules = [
        file(4, FileId::ROOT, ".gitignore"),
        file(5, d, ".gitignore"),
    ];
    let mut local = changed(&old, &own_rules);
    let env = file(6, d, ".env");
    assert_eq!(local.apply(&env), Ok(()));
    let ignored = BTreeSet::from([env.id()]);
    let mut by_rules = BTreeMap::from([(env.id(), None)]);
    let mut synced = synced_with(&old);
    let mut held = Held::default();
    let asides = merge(&mut synced, &remote, &local, &ignored, &held).unwrap_err();
    synced.keep_ignored(&remote, &local, &by_rules, &held);
    let [first, second] = &asides[..] else {
        panic!("{asides:?}")
    };
    assert_eq!([first.id, second.id], [4, 5].map(FileId));
    assert_eq!(local.apply(&first.op), Ok(()));
    held.insert(second);
    merge(&mut synced, &remote, &local, &ignored, &held).unwrap();
    synced.keep_ignored(&remote, &local, &by_rules, &held);
    let rules = |gitignore: &'static [u8]| {
        Rules::new(IgnoreFiles {
            gitignore,
            ..IgnoreFiles::default()
        })
    };
    let is_ignored = |synced: &Synced, gitignore: &'static [u8]| {
        Scan::new(synced, &remote).is_ignored(&rules(gitignore), env.id(), d, ".env", false)
    };
    // The one that made room was the only one that matched it. Nobody knows yet what the new one says.
    for gitignore in [&b""[..], b"!.env"] {
        assert!(is_ignored(&synced, gitignore), "it would be sent");
    }
    synced.apply(&new_rules);
    assert_eq!(local.apply(&new_rules), Ok(()));
    by_rules.insert(env.id(), rules(b"*.log\n!.env").said(".env", false));
    merge(&mut synced, &remote, &local, &ignored, &held).unwrap();
    synced.keep_ignored(&remote, &local, &by_rules, &held);
    let cases: [(&[u8], bool); 5] = [
        (b"*.log\n!.env", true),
        (b"!.env", true),
        (b"!.env\n!*.log", true),
        (b"", true),
        (b"!.env\n!.env*", false),
    ];
    for (gitignore, is_kept) in cases {
        assert_eq!(is_ignored(&synced, gitignore), is_kept, "{gitignore:?}");
    }
}

/// Others changed the rules so that they allow `.env`, and then they delete them. The user here edits them
/// before that arrives, which wins, but says nothing about `.env`. It does not matter whether the device had
/// recorded the first change before it was killed.
#[test]
fn edited_rules_that_others_had_changed_allow_nothing() {
    let [rules, env] = [1, 2].map(FileId);
    let file = |id, name: &str| Op::Create {
        id,
        parent: FileId::ROOT,
        name: name.into(),
        kind: Kind::File(Content([0; 32])),
    };
    let edit = |byte| Op::Edit {
        id: rules,
        content: Content([byte; 32]),
    };
    let old = changed(&Tree::default(), &[file(rules, ".gitignore")]);
    let no_rule = Rules::new(IgnoreFiles::default());
    let said = no_rule.said(".env", false);
    let sync = |synced: &mut Synced, remote: &Tree, local: &Tree, said| {
        let (ignored, held) = (BTreeSet::from([env]), Held::default());
        merge(synced, remote, local, &ignored, &held).unwrap();
        synced.keep_ignored(remote, local, &BTreeMap::from([(env, said)]), &held);
    };
    for is_recorded in [true, false] {
        let mut local = changed(&old, &[file(env, ".env")]);
        let mut synced = synced_with(&old);
        let mut remote = changed(&old, &[edit(1)]);
        sync(&mut synced, &remote, &local, None);
        local = changed(&local, &[edit(1)]);
        if is_recorded {
            synced.apply(&edit(1));
            sync(&mut synced, &remote, &local, said);
        }

        remote = changed(&remote, &[Op::Delete { id: rules }]);
        if is_recorded {
            sync(&mut synced, &remote, &local, said);
        }
        local = changed(&local, &[edit(2)]);
        sync(&mut synced, &remote, &local, said);
        let scan = Scan::new(&synced, &remote);
        let is_ignored = scan.is_ignored(&no_rule, env, FileId::ROOT, ".env", false);
        assert!(is_ignored, "recorded: {is_recorded}");
    }
}
