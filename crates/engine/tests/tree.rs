//! The model applies every operation blindly and then asks whether the outcome is still a tree.
//! The engine must accept exactly the operations whose outcome is one, and end up in that state.

use std::collections::{BTreeMap, BTreeSet};

use engine::{Content, FileId, Kind, Node, Tree};
use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;

#[derive(Clone, Debug)]
enum Op {
    Create(FileId, FileId, &'static str, Kind),
    Edit(FileId, Content),
    Move(FileId, FileId, &'static str),
    Delete(FileId),
}

type Model = BTreeMap<FileId, Node>;

/// The state after `op`, valid or not. `None` if the operation has no meaning at all.
fn apply_blindly(model: &Model, op: &Op) -> Option<Model> {
    let mut next = model.clone();
    match *op {
        Op::Create(id, parent, name, kind) => {
            let name = name.into();
            let node = Node { parent, name, kind };
            if id == FileId::ROOT || next.insert(id, node).is_some() {
                return None;
            }
        }
        Op::Edit(id, content) => match &mut next.get_mut(&id)?.kind {
            Kind::File(old) => *old = content,
            Kind::Folder => return None,
        },
        Op::Move(id, parent, name) => {
            let node = next.get_mut(&id)?;
            node.parent = parent;
            node.name = name.into();
        }
        Op::Delete(id) => {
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
fn name() -> impl Strategy<Value = &'static str> {
    let legal = prop::sample::select(vec!["a", "A", "b", "...", "\u{e9}", "e\u{301}"]);
    let illegal = prop::sample::select(vec!["", ".", "..", "a/b", "a\0"]);
    prop_oneof![12 => legal, 1 => illegal]
}

fn content() -> impl Strategy<Value = Content> {
    any::<u8>().prop_map(|byte| Content([byte; 32]))
}

fn op() -> impl Strategy<Value = Op> {
    let kind = prop_oneof![2 => Just(Kind::Folder), 1 => content().prop_map(Kind::File)];
    prop_oneof![
        3 => (id(), id(), name(), kind).prop_map(|(i, p, n, k)| Op::Create(i, p, n, k)),
        1 => (id(), content()).prop_map(|(i, c)| Op::Edit(i, c)),
        3 => (id(), id(), name()).prop_map(|(i, p, n)| Op::Move(i, p, n)),
        1 => id().prop_map(Op::Delete),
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
            let result = match op {
                Op::Create(id, parent, name, kind) => tree.create(id, parent, name, kind),
                Op::Edit(id, content) => tree.edit(id, content),
                Op::Move(id, parent, name) => tree.move_to(id, parent, name),
                Op::Delete(id) => tree.delete(id),
            };
            let next = apply_blindly(&model, &op).filter(is_tree);
            prop_assert_eq!(result.is_ok(), next.is_some(), "{:?} gave {:?}", op, result);
            model = next.unwrap_or(model);
            let nodes: Model = tree.iter().map(|(id, node)| (id, node.clone())).collect();
            prop_assert_eq!(&nodes, &model, "after {:?}", op);
        }
    }
}
