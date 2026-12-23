//! The model applies every operation blindly and then asks whether the outcome is still a tree.
//! The engine must accept exactly the operations whose outcome is one, and end up in that state.

use std::collections::{BTreeMap, BTreeSet};

use engine::{Content, FileId, Kind, Node, Op, Tree, plan};
use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;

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
            let next = apply_blindly(&model, &op).filter(is_tree);
            prop_assert_eq!(result.is_ok(), next.is_some(), "{:?} gave {:?}", op, result);
            model = next.unwrap_or(model);
            let nodes: Model = tree.iter().map(|(id, node)| (id, node.clone())).collect();
            prop_assert_eq!(&nodes, &model, "after {:?}", op);
        }
    }
    /// Any two trees, so also swapped names, swapped folders and an id that changes its kind.
    #[test]
    fn plan_turns_one_tree_into_the_other(
        before in prop::collection::vec(op(), 1..80),
        after in prop::collection::vec(op(), 1..80),
    ) {
        let build = |ops: &[Op]| {
            let mut tree = Tree::default();
            for op in ops {
                let _ = tree.apply(op);
            }
            tree
        };
        let (mut tree, target) = (build(&before), build(&after));
        for op in plan(&tree, &target) {
            prop_assert_eq!(tree.apply(&op), Ok(()), "{:?}", op);
        }
        prop_assert_eq!(tree, target);
    }
}
