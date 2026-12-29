use blake3::Hash;
use engine::{Content, FileId, Kind, Op};
use protocol::{
    Batch, Cursor, Deleted, RESTORED, Refusal, SignedIn, Version, decode, encode, is_plausible,
};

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

/// If somebody renames each of 200,000 files to the name of the next one, a device sends all of that at
/// once. It must not be refused, or that device never syncs again.
#[test]
fn a_device_may_send_any_number_of_changes() {
    // The shortest change there is.
    fn question(ids: impl Iterator<Item = u128>) -> Vec<u8> {
        let batch: Batch = ids
            .map(|id| (Op::Delete { id: FileId(id) }, Vec::new()))
            .collect();
        encode(&(1i64, Cursor::START, batch))
    }
    let random = |number: u32| {
        let hash = blake3::hash(&number.to_le_bytes());
        u128::from_le_bytes(*hash.as_bytes().first_chunk().unwrap())
    };
    assert!(is_plausible(&question((0..200_000).map(random))));
    let made_up = |len: usize| question((0..len).map(|_| 1));
    assert!(is_plausible(&made_up(100_000)));
    assert!(!is_plausible(&made_up(100_001)));
    assert!(!is_plausible(b"nonsense"));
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

#[test]
fn signing_in_with_a_code_never_changes() {
    let login = ("a", "b", "c", Some("d"));
    assert_eq!(encode(&login), [1, b'a', 1, b'b', 1, b'c', 1, 1, b'd']);
    assert_eq!(encode(&Refusal::WrongCode), [6]);
    assert_eq!(encode(&Refusal::TwoCodes), [7]);
}
