use blake3::Hash;
use engine::{Content, FileId, Kind, Op};
use protocol::{RESTORED, Refusal, Version, decode, encode};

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

    let version = Version {
        number: 1,
        device: RESTORED,
        age: Some(5),
        is_current: true,
    };
    assert_eq!(encode(&version), [2, 0, 1, 5, 1]);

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
