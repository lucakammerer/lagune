use blake3::Hash;
use engine::{Content, FileId, Kind, Op};
use protocol::{Cursor, Deleted, RESTORED, Refusal, SignedIn, Version, decode, encode};

/// Devices and the server are not updated at the same time. If somebody only changes the order of
/// the operations, an old device could read a deletion where a new one wrote something else.
#[test]
fn what_is_sent_never_changes() {
    let [id, parent] = [FileId(200), FileId::ROOT];
    let name = || String::from("ä");
    let create = |kind| Op::Create {
        id,
        parent,
        name: name(),
        kind,
    };
    let ops = [
        create(Kind::Folder),
        create(Kind::File(Content([7; 32]))),
        Op::Edit {
            id,
            content: Content([8; 32]),
        },
        Op::Move {
            id,
            parent,
            name: name(),
        },
        Op::Delete { id },
    ];
    let encoded = [
        &[5][..],
        &[0, 200, 1, 0, 2, 0xc3, 0xa4, 0],
        &[0, 200, 1, 0, 2, 0xc3, 0xa4, 1],
        &[7; 32],
        &[1, 200, 1],
        &[8; 32],
        &[2, 200, 1, 0, 2, 0xc3, 0xa4],
        &[3, 200, 1],
    ]
    .concat();
    assert_eq!(encode(&Vec::from(&ops)), encoded);
    assert_eq!(decode::<Vec<Op>>(&encoded).unwrap(), ops);

    // A device stores the checks, so another way to make them would look like another journal.
    let cursor = Cursor::START.after(&(5, ops[4].clone()));
    let hash = blake3::hash(&[&[0; 32][..], &[10, 3, 200, 1]].concat());
    assert_eq!(encode(&cursor), [&[2][..], hash.as_bytes()].concat());
    let next = cursor.after(&(5, ops[4].clone()));
    let hash = blake3::hash(&[hash.as_bytes(), &[10, 3, 200, 1][..]].concat());
    assert_eq!(encode(&next), [&[4][..], hash.as_bytes()].concat());

    let version = Version {
        number: 1,
        device: RESTORED,
        age: Some(5),
        is_current: true,
    };
    assert_eq!(encode(&version), [2, 0, 1, 5, 1]);
    let deleted = Deleted {
        path: name(),
        version: 1,
        device: 2,
        age: None,
    };
    assert_eq!(encode(&deleted), [2, 0xc3, 0xa4, 2, 4, 0]);

    let refused = |error| encode(&Err::<(), _>(Refusal::Op(error)));
    let errors = [
        engine::Error::NotFound,
        engine::Error::IdTaken,
        engine::Error::InvalidName,
        engine::Error::NameTaken,
        engine::Error::ParentNotFound,
        engine::Error::ParentNotAFolder,
        engine::Error::NotAFile,
        engine::Error::NotEmpty,
        engine::Error::MoveIntoItself,
    ];
    for (number, error) in (0..).zip(errors) {
        assert_eq!(refused(error), [1, 2, number]);
    }
    let missing = Refusal::Missing(vec![Hash::from_bytes([9; 32])]);
    assert_eq!(encode(&missing), [&[0, 1][..], &[9; 32]].concat());
    assert_eq!(encode(&Refusal::WrongContent), [1]);
    assert_eq!(encode(&Refusal::Ahead), [3]);
    assert_eq!(encode(&Refusal::Denied), [4]);
}

#[test]
fn signing_out_never_changes() {
    let device = SignedIn {
        device: 2,
        name: "ä".into(),
        age: Some(5),
    };
    assert_eq!(encode(&device), [4, 2, 0xc3, 0xa4, 1, 5]);
    // The password, and the device or `None` for all others.
    assert_eq!(encode(&("ä", Some(2_i64))), [2, 0xc3, 0xa4, 1, 4]);
}
