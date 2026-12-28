use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};

use argon2::{
    Algorithm, Argon2, Params, Version,
    password_hash::{PasswordHasher, phc::PasswordHash},
};
use engine::{Content, FileId, Kind, Op};
use protocol::{Cursor, Refusal, Token};
use rusqlite::Connection;
use server::{Accounts, Error, Request, Server};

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
    upload_as(1, accounts, token, name, bytes)
}

fn upload_as(
    number: i64,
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
        number,
        cursor: Cursor::START,
        batch: vec![(op, vec![hash])],
    })
}

/// Of the journal.
fn end(server: &Server) -> Cursor {
    let look = Request {
        device: 1,
        number: 0,
        cursor: Cursor::START,
        batch: Vec::new(),
    };
    let entries = server.handle(&look).unwrap();
    let after = |cursor: Cursor, entry| cursor.after(entry);
    entries.iter().fold(Cursor::START, after)
}

fn is_denied<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::Refused(Refusal::Denied)))
}

/// Signs out `device` with the right password.
fn sign_out(accounts: &Accounts, token: &Token, device: i64) -> Result<bool, Error> {
    accounts.sign_out(token, "password", None, Some(device), ())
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

    // Each time with a new number: the chunks of an overtaken request are not even looked at.
    for number in 1..=2 {
        let (_, server) = accounts.enter(&bob).unwrap();
        let error = server.store.get(&hash).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert_eq!(server.chunks(Content(hash.into())).unwrap(), None);
        match upload_as(number, &mut accounts, &bob, "b", secret) {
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
    assert!(is_denied(accounts.revoke(&bob, device)));
    for one in [Some(device), None] {
        accounts.sign_out(&bob, "password", None, one, ()).unwrap();
    }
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
        assert!(sign_out(&accounts, &phone, device).unwrap());
        assert!(is_denied(accounts.enter(&stolen)));
        assert!(is_denied(accounts.devices(&stolen)));
        assert!(is_denied(accounts.revoke(&stolen, device)));
        assert!(is_denied(sign_out(&accounts, &stolen, device)));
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
        cursor: end(&server),
        batch: vec![(folder.clone(), Vec::new())],
    });
    assert_eq!(entries.unwrap(), [(new_device, folder)]);
}

/// The server may still be reading the chunks of a large file from the stolen device.
#[test]
fn a_request_under_way_changes_nothing_after_the_device_was_revoked() {
    let mut accounts = Accounts::open(&empty_folder("under-way")).unwrap();
    accounts.create("ada", "password").unwrap();
    let [phone, stolen] =
        ["phone", "laptop"].map(|name| accounts.login("ada", "password", name).unwrap());
    let (device, server) = accounts.enter(&stolen).unwrap();
    assert!(sign_out(&accounts, &phone, device).unwrap());
    let folder = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "a".into(),
        kind: Kind::Folder,
    };
    let entries = server.handle(&Request {
        device,
        number: 1,
        cursor: Cursor::START,
        batch: vec![(folder, Vec::new())],
    });
    assert_eq!(entries.unwrap(), []);

    // Nor does it restore anything.
    let (phone_device, _) = accounts.enter(&phone).unwrap();
    server.store.put(b"bytes").unwrap();
    let mut entries = upload(&mut accounts, &phone, "a", b"bytes").unwrap();
    let deletion = Op::Delete {
        id: entries.remove(0).1.id(),
    };
    let deletion = Request {
        device: phone_device,
        number: 2,
        cursor: end(&server),
        batch: vec![(deletion, Vec::new())],
    };
    server.handle(&deletion).unwrap();
    assert!(is_denied(server.restore(device, "a", 1)));
    assert!(!server.versions("a").unwrap()[0].is_current);
    server.restore(phone_device, "a", 1).unwrap();
    assert_eq!(server.versions("a").unwrap().len(), 2);
}

/// Two devices sign out each other at the same moment. Whoever was first wins, and the other one is denied
/// like any revoked device.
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
            sign_out(&accounts, token, device)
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

/// The owner sets a new password while somebody who knows only the old one signs out all others.
#[test]
fn a_password_that_was_just_replaced_signs_out_nobody() {
    let path = empty_folder("just-replaced");
    let accounts = Accounts::open(&path).unwrap();
    accounts.create("ada", "password").unwrap();
    let [phone, laptop] =
        ["phone", "laptop"].map(|name| accounts.login("ada", "password", name).unwrap());
    let other = Connection::open(path.join("accounts.sqlite")).unwrap();
    let replace = "BEGIN IMMEDIATE; UPDATE accounts SET password = 'new'";
    other.execute_batch(replace).unwrap();
    let is_out = thread::scope(|scope| {
        let is_out = scope.spawn(|| accounts.sign_out(&phone, "password", None, None, ()));
        // Until the password was right, and only the deletion waits.
        thread::sleep(Duration::from_secs(2));
        other.execute_batch("COMMIT").unwrap();
        is_out.join().unwrap()
    });
    assert!(!is_out.unwrap());
    accounts.enter(&laptop).unwrap();
}

/// The disk can fail when the tokens are gone and the journal does not know it yet. Then a request that is
/// under way could still change something, and whoever tries again has to be sure that it does not.
#[test]
fn a_sign_out_that_failed_halfway_is_finished_by_the_next_one() {
    let path = empty_folder("halfway");
    let accounts = Accounts::open(&path).unwrap();
    accounts.create("ada", "password").unwrap();
    let phone = accounts.login("ada", "password", "phone").unwrap();
    let mut inside = fs::read_dir(&path).unwrap().map(|it| it.unwrap().path());
    let account = inside.find(|it| it.is_dir()).unwrap();
    for is_one in [true, false] {
        let stolen = accounts.login("ada", "password", "laptop").unwrap();
        let (device, server) = accounts.enter(&stolen).unwrap();
        let one = is_one.then_some(device);
        let sign_out = || accounts.sign_out(&phone, "password", None, one, ());
        let journal = Connection::open(account.join("journal.sqlite")).unwrap();
        journal.execute_batch("BEGIN IMMEDIATE").unwrap();
        sign_out().unwrap_err();
        journal.execute_batch("COMMIT").unwrap();
        assert!(is_denied(accounts.enter(&stolen)));

        assert!(sign_out().unwrap());
        let folder = Op::Create {
            id: FileId(1),
            parent: FileId::ROOT,
            name: "a".into(),
            kind: Kind::Folder,
        };
        let entries = server.handle(&Request {
            device,
            number: 1,
            cursor: Cursor::START,
            batch: vec![(folder, Vec::new())],
        });
        assert_eq!(entries.unwrap(), [], "{one:?}");
    }
}

/// The new account must not get the files of one that the backup does not know, and the new device not
/// the number of one, which would make the server ignore its first requests.
#[test]
fn a_restored_list_of_accounts_gives_nobody_what_others_had() {
    let path = empty_folder("restored");
    let list = path.join("accounts.sqlite");
    let mut accounts = Accounts::open(&path).unwrap();
    accounts.create("ada", "password").unwrap();
    drop(accounts);
    let backup = fs::read(&list).unwrap();

    accounts = Accounts::open(&path).unwrap();
    accounts.create("bob", "password").unwrap();
    let mut forgotten = Vec::new();
    let mut tokens = Vec::new();
    for name in ["ada", "bob"] {
        let token = accounts.login(name, "password", "laptop").unwrap();
        let (device, server) = accounts.enter(&token).unwrap();
        server.store.put(b"bytes").unwrap();
        upload(&mut accounts, &token, "a", b"bytes").unwrap();
        forgotten.push(device);
        tokens.push(token);
    }
    drop(accounts);
    fs::write(&list, backup).unwrap();

    accounts = Accounts::open(&path).unwrap();
    accounts.create("eve", "password").unwrap();
    for name in ["eve", "ada"] {
        let token = accounts.login(name, "password", "laptop").unwrap();
        let (device, server) = accounts.enter(&token).unwrap();
        assert!(!forgotten.contains(&device));
        tokens.push(token);
        let folder = Op::Create {
            id: FileId(1),
            parent: FileId::ROOT,
            name: "b".into(),
            kind: Kind::Folder,
        };
        let entries = server.handle(&Request {
            device,
            number: 1,
            cursor: end(&server),
            batch: vec![(folder.clone(), Vec::new())],
        });
        assert_eq!(entries.unwrap(), [(device, folder)], "{name}");
        let chunks = server.chunks(Content(blake3::hash(b"bytes").into()));
        assert_eq!(chunks.unwrap().is_some(), name == "ada");
    }
    assert!(is_denied(accounts.enter(&tokens[0])));
    // Every part of a token is random.
    let parts: HashSet<&[u8]> = tokens.iter().flat_map(|token| token.chunks(8)).collect();
    assert_eq!(parts.len(), 4 * tokens.len());
}

/// The files of everyone and the hashes of the passwords are in there.
#[test]
fn other_users_of_the_computer_can_read_nothing() {
    let path = empty_folder("permissions");
    let accounts = Accounts::open(&path).unwrap();
    accounts.create("ada", "password").unwrap();
    let token = accounts.login("ada", "password", "laptop").unwrap();
    accounts.enter(&token).unwrap();
    let modes = || {
        let entries = fs::read_dir(&path).unwrap().map(|entry| {
            let entry = entry.unwrap();
            let mode = entry.metadata().unwrap().permissions().mode();
            (entry.path(), mode & 0o777)
        });
        entries.collect::<BTreeMap<_, _>>()
    };
    let private = modes();
    // The folder of the account, and the list with the two files that SQLite puts beside it.
    assert_eq!(private.len(), 4, "{private:?}");
    assert!(
        private.values().all(|mode| mode & 0o077 == 0),
        "{private:?}"
    );

    // As after a backup was copied back, or from a version that did not care. The first server has
    // the files still open, so all of them are there.
    for (path, mode) in &private {
        let open = fs::Permissions::from_mode(mode | mode >> 3 | mode >> 6);
        fs::set_permissions(path, open).unwrap();
    }
    assert_ne!(modes(), private);
    let _again = Accounts::open(&path).unwrap();
    assert_eq!(modes(), private);
}

#[test]
fn a_password_that_was_hashed_with_other_parameters_still_works() {
    let path = empty_folder("parameters");
    let accounts = Accounts::open(&path).unwrap();
    accounts.create("ada", "other password").unwrap();
    let params = Params::new(1024, 1, 1, None).unwrap();
    let old = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let hash: PasswordHash = old.hash_password(b"password").unwrap();
    let database = rusqlite::Connection::open(path.join("accounts.sqlite")).unwrap();
    let changed = database.execute("UPDATE accounts SET password = ?1", [hash.to_string()]);
    assert_eq!(changed.unwrap(), 1);
    accounts.login("ada", "password", "laptop").unwrap();
    assert!(is_denied(accounts.login("ada", "other password", "laptop")));
}

#[test]
fn an_unknown_name_takes_as_long_as_a_wrong_password() {
    let accounts = Accounts::open(&empty_folder("time")).unwrap();
    accounts.create("ada", "password").unwrap();
    // The shortest time is the one that other tests disturbed least.
    let time = |name| -> Duration {
        let times = (0..5).map(|_| {
            let start = Instant::now();
            assert!(is_denied(accounts.login(name, "wrong", "laptop")));
            start.elapsed()
        });
        times.min().unwrap()
    };
    let [unknown, wrong] = ["bob", "ada"].map(time);
    assert!(unknown > wrong / 2, "{unknown:?} and {wrong:?}");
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
        ("Ada", "right password"),
        ("ada ", "right password"),
        ("", "right password"),
        ("ada", "right password "),
    ] {
        assert!(is_denied(accounts.login(name, password, "laptop")));
    }
    let token = accounts.login("ada", "right password", "laptop").unwrap();
    assert_eq!(accounts.devices(&token).unwrap().len(), 1);
    assert!(is_denied(accounts.enter(&[0; 32])));

    // Whoever finds a backup of the server cannot log in with it.
    let mut hashes = 0;
    for entry in fs::read_dir(&path).unwrap() {
        let file = entry.unwrap().path();
        if file.is_file() {
            let bytes = fs::read(&file).unwrap();
            let count = |part: &[u8]| bytes.windows(part.len()).filter(|&p| p == part).count();
            for secret in [&token[..], b"right password"] {
                assert_eq!(count(secret), 0, "{}", file.display());
            }
            // Slow enough that nobody finds the password by trying.
            hashes += count(b"$argon2id$v=19$m=19456,t=2,p=1$");
        }
    }
    assert!(hashes > 0);
}

/// Somebody creates an account while the server runs, and that one does a checkpoint at this moment.
/// Then SQLite says as little about the WAL as if there was none.
#[test]
fn a_checkpoint_of_another_process_stops_nobody() {
    let path = empty_folder("checkpoint");
    drop(Accounts::open(&path).unwrap());
    let open = || {
        let database = Connection::open(path.join("accounts.sqlite")).unwrap();
        database.busy_timeout(Duration::from_secs(60)).unwrap();
        database
    };
    let [writer, other, asks] = [open(), open(), open()];
    // As long as somebody writes, this checkpoint waits, and nobody else can do one.
    writer
        .execute_batch("BEGIN IMMEDIATE; CREATE TABLE more (id INTEGER)")
        .unwrap();
    let checkpoint = |database: &Connection, kind: &str| -> i64 {
        let pragma = format!("PRAGMA wal_checkpoint({kind})");
        database.query_row(&pragma, (), |row| row.get(0)).unwrap()
    };
    // It does not wait for `asks`, so it has to try again then.
    let waiting = thread::spawn(move || while checkpoint(&other, "FULL") != 0 {});
    while checkpoint(&asks, "PASSIVE") == 0 {
        thread::sleep(Duration::from_millis(1));
    }
    let opened = Accounts::open(&path).map(drop);
    writer.execute_batch("COMMIT").unwrap();
    waiting.join().unwrap();
    assert!(opened.is_ok(), "{opened:?}");
}
