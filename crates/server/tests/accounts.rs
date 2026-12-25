use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Barrier,
    thread,
};

use engine::{Content, FileId, Kind, Op};
use protocol::{Refusal, Token};
use server::{Accounts, Error, Request};

fn empty_folder(test: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    if folder.exists() {
        fs::remove_dir_all(&folder).unwrap();
    }
    fs::create_dir(&folder).unwrap();
    folder
}

/// The first request of the device with this token: it wants to create `name` with these bytes.
fn upload(
    accounts: &mut Accounts,
    token: &Token,
    name: &str,
    bytes: &[u8],
) -> Result<Vec<(i64, Op)>, Error> {
    let (device, server) = accounts.enter(token)?;
    let hash = blake3::hash(bytes);
    let op = Op::Create {
        id: FileId(device as u128),
        parent: FileId::ROOT,
        name: name.into(),
        kind: Kind::File(Content(hash.into())),
    };
    server.handle(&Request {
        device,
        number: 1,
        seen: 0,
        batch: vec![(op, vec![hash])],
    })
}

fn is_denied<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::Refused(Refusal::Denied)))
}

/// Not by asking for it, and not by claiming to have a file with it. That the server already has it
/// is a secret too: it would tell whether somebody has a certain file.
#[test]
fn no_account_gets_a_chunk_of_another_by_its_hash() {
    let path = empty_folder("isolated");
    let mut accounts = Accounts::open(&path).unwrap();
    let [ada, bob] = ["ada", "./ada"].map(|name| {
        accounts.create(name, "password").unwrap();
        accounts.login(name, "password", "laptop").unwrap()
    });
    let secret = b"secret of ada";
    let hash = blake3::hash(secret);
    accounts.enter(&ada).unwrap().1.store.put(secret).unwrap();
    assert_eq!(upload(&mut accounts, &ada, "a", secret).unwrap().len(), 1);

    for _ in 0..2 {
        let (_, server) = accounts.enter(&bob).unwrap();
        let error = server.store.get(&hash).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert_eq!(server.chunks(Content(hash.into())).unwrap(), None);
        match upload(&mut accounts, &bob, "b", secret) {
            Err(Error::Refused(Refusal::Missing(chunks))) => assert_eq!(chunks, [hash]),
            result => panic!("{result:?}"),
        }
        drop(accounts);
        accounts = Accounts::open(&path).unwrap();
        let (_, server) = accounts.enter(&ada).unwrap();
        assert_eq!(server.store.get(&hash).unwrap(), secret);
    }

    // Nor can it lock out the devices of the other one.
    let (device, _) = accounts.enter(&ada).unwrap();
    accounts.revoke(&bob, device).unwrap();
    assert_eq!(accounts.devices(&ada).unwrap(), [(device, "laptop".into())]);
    assert!(
        !accounts
            .devices(&bob)
            .unwrap()
            .iter()
            .any(|d| d.0 == device)
    );
}

/// A laptop was stolen. If the next device got its number, the server would ignore the first requests
/// of that one as overtaken, and it would take the entries of the stolen one for its own.
#[test]
fn a_revoked_token_is_worth_nothing_and_its_number_never_comes_back() {
    let path = empty_folder("revoked");
    let mut accounts = Accounts::open(&path).unwrap();
    accounts.create("ada", "password").unwrap();
    let phone = accounts.login("ada", "password", "phone").unwrap();
    let stolen = accounts.login("ada", "password", "laptop").unwrap();
    let (device, server) = accounts.enter(&stolen).unwrap();
    server.store.put(b"bytes").unwrap();
    upload(&mut accounts, &stolen, "a", b"bytes").unwrap();
    // The next server cannot open the folder before this.
    drop(server);

    // The second time is that of a device that got no answer.
    for _ in 0..2 {
        accounts.revoke(&phone, device).unwrap();
        assert!(is_denied(accounts.enter(&stolen)));
        assert!(is_denied(accounts.devices(&stolen)));
        assert!(is_denied(accounts.revoke(&stolen, device)));
        accounts.enter(&phone).unwrap();
        drop(accounts);
        accounts = Accounts::open(&path).unwrap();
    }

    let new = accounts.login("ada", "password", "laptop").unwrap();
    let (new_device, server) = accounts.enter(&new).unwrap();
    assert_ne!(new_device, device);
    let folder = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "b".into(),
        kind: Kind::Folder,
    };
    let entries = server.handle(&Request {
        device: new_device,
        number: 1,
        seen: 1,
        batch: vec![(folder.clone(), Vec::new())],
    });
    assert_eq!(entries.unwrap(), [(new_device, folder)]);
}

/// The server may still be reading the chunks of a large file from the stolen device.
#[test]
fn a_request_under_way_changes_nothing_after_the_device_was_revoked() {
    let accounts = Accounts::open(&empty_folder("under-way")).unwrap();
    accounts.create("ada", "password").unwrap();
    let [phone, stolen] =
        ["phone", "laptop"].map(|name| accounts.login("ada", "password", name).unwrap());
    let (device, server) = accounts.enter(&stolen).unwrap();
    accounts.revoke(&phone, device).unwrap();
    let folder = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "a".into(),
        kind: Kind::Folder,
    };
    let entries = server.handle(&Request {
        device,
        number: 1,
        seen: 0,
        batch: vec![(folder, Vec::new())],
    });
    assert_eq!(entries.unwrap(), []);
}

/// The owner and the thief revoke each other at the same moment. Whoever was first wins, and the other
/// one is denied like any revoked device.
#[test]
fn a_device_that_was_just_revoked_revokes_nobody() {
    let path = empty_folder("each-other");
    let mut accounts = Accounts::open(&path).unwrap();
    accounts.create("ada", "password").unwrap();
    for _ in 0..3 {
        let tokens = ["phone", "laptop"].map(|name| {
            let token = accounts.login("ada", "password", name).unwrap();
            (accounts.enter(&token).unwrap().0, token)
        });
        // Now the first request has to open the files of the account, and both wait for that.
        drop(accounts);
        accounts = Accounts::open(&path).unwrap();
        let [(phone, by_phone), (laptop, by_laptop)] = tokens;
        let start = Barrier::new(2);
        let revoke = |token: &Token, device| {
            start.wait();
            accounts.revoke(token, device)
        };
        let results = thread::scope(|scope| {
            let other = scope.spawn(|| revoke(&by_laptop, phone));
            [revoke(&by_phone, laptop), other.join().unwrap()]
        });
        assert_eq!(
            results
                .map(is_denied)
                .iter()
                .filter(|&&denied| denied)
                .count(),
            1
        );
        let left = [by_phone, by_laptop].map(|token| accounts.enter(&token).is_ok());
        assert_eq!(left.iter().filter(|&&is_left| is_left).count(), 1);
    }
}

/// The files of everyone and the hashes of the passwords are in there.
#[test]
fn other_users_of_the_computer_can_read_nothing() {
    let path = empty_folder("permissions");
    let accounts = Accounts::open(&path).unwrap();
    accounts.create("ada", "password").unwrap();
    let token = accounts.login("ada", "password", "laptop").unwrap();
    accounts.enter(&token).unwrap();
    let mut names = Vec::new();
    for entry in fs::read_dir(&path).unwrap() {
        let entry = entry.unwrap();
        let mode = entry.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{:?} has {mode:o}", entry.file_name());
        names.push(entry.file_name());
    }
    // The folder of the account, and the list with the two files that SQLite puts beside it.
    assert_eq!(names.len(), 4, "{names:?}");
}

#[test]
fn only_the_password_gives_a_token() {
    let path = empty_folder("password");
    let accounts = Accounts::open(&path).unwrap();
    accounts.create("ada", "right password").unwrap();
    // Otherwise whoever creates an account could take over another one.
    accounts.create("ada", "other password").unwrap_err();
    for (name, password) in [
        ("ada", "other password"),
        ("ada", ""),
        ("bob", "right password"),
    ] {
        assert!(is_denied(accounts.login(name, password, "laptop")));
    }
    let token = accounts.login("ada", "right password", "laptop").unwrap();
    assert_eq!(accounts.devices(&token).unwrap().len(), 1);
    assert!(is_denied(accounts.enter(&[0; 32])));

    // Whoever finds a backup of the server cannot log in with it.
    let mut files = 0;
    for entry in fs::read_dir(&path).unwrap() {
        let file = entry.unwrap().path();
        if file.is_file() {
            files += 1;
            let bytes = fs::read(&file).unwrap();
            for secret in [&token[..], b"right password"] {
                let is_there = bytes.windows(secret.len()).any(|part| part == secret);
                assert!(!is_there, "{}", file.display());
            }
        }
    }
    assert!(files > 0);
}
