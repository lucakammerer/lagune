//! Who may use the server. Every account has a folder of its own with its journal and its chunks, so
//! no request can reach those of another one, whatever it names.

use std::{
    collections::{HashMap, hash_map::Entry},
    fs::{self, DirBuilder, OpenOptions},
    io::{self, ErrorKind},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use argon2::{
    Argon2,
    password_hash::{self, PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use protocol::{Cursor, Refusal, Token};
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::{Error, Server, history::seconds, lock, open_database, random};

pub struct Accounts {
    folder: PathBuf,
    database: Mutex<Connection>,
    /// The accounts that were used since the start.
    servers: Mutex<HashMap<String, Arc<Server>>>,
    /// What every device has said since the start.
    heard: Mutex<HashMap<i64, Heard>>,
}

/// From the last `sync` of a device.
struct Heard {
    time: i64,
    /// The last time that the database knows. A device can ask every second, and each time in there costs
    /// a write.
    noted: i64,
    cursor: Cursor,
}

/// How much later than in the database a device can have asked, in seconds.
const NOTED_EVERY: i64 = 10 * 60;

/// What the server knows of a device that syncs.
pub struct Known {
    pub name: String,
    /// When it last asked, in seconds since 1970.
    pub time: Option<i64>,
    /// How much of the journal it had seen then. `None` if that was before the last start of the server.
    pub cursor: Option<Cursor>,
}

const TABLES: &str = "
    BEGIN;
    -- The id is also the name of the folder.
    CREATE TABLE IF NOT EXISTS accounts (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        password TEXT NOT NULL
    ) STRICT;
    -- Only the hash of the token, so that a backup of the server lets nobody in.
    CREATE TABLE IF NOT EXISTS devices (
        device INTEGER PRIMARY KEY,
        account TEXT NOT NULL REFERENCES accounts,
        name TEXT NOT NULL,
        token BLOB NOT NULL UNIQUE,
        -- 1 if this is a browser, which syncs nothing.
        is_browser INTEGER NOT NULL DEFAULT 0,
        -- About when it last asked for changes, in seconds since 1970. NULL if it never did.
        heard INTEGER
    ) STRICT;
    COMMIT;
";

impl Accounts {
    /// The folder has to exist.
    pub fn open(folder: &Path) -> Result<Self, Error> {
        let database = folder.join("accounts.sqlite");
        // Only for the user who runs the server. SQLite does the same with the files beside it.
        let mut only_ours = OpenOptions::new();
        only_ours.write(true).create_new(true).mode(0o600);
        match only_ours.open(&database) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error.into()),
            _ => {}
        }
        // They may be from a backup that was copied back. A killed server leaves all three.
        for name in [
            "accounts.sqlite",
            "accounts.sqlite-wal",
            "accounts.sqlite-shm",
        ] {
            close_to_others(&folder.join(name))?;
        }
        let database = open_database(folder, "accounts.sqlite", TABLES)?;
        if database.prepare("SELECT heard FROM devices").is_err() {
            database.execute_batch(
                "BEGIN;
                 ALTER TABLE devices ADD COLUMN is_browser INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE devices ADD COLUMN heard INTEGER;
                 COMMIT;",
            )?;
        }
        for id in database
            .prepare("SELECT id FROM accounts")?
            .query_map((), |row| row.get::<_, String>(0))?
        {
            close_to_others(&folder.join(id?))?;
        }
        Ok(Self {
            folder: folder.into(),
            database: database.into(),
            servers: Mutex::default(),
            heard: Mutex::default(),
        })
    }

    /// Fails if nobody could sign in, because the disk has lost the list of accounts. With a new
    /// connection, or it would only show what the old one remembers.
    pub(crate) fn check(&self) -> Result<(), Error> {
        let path = self.folder.join("accounts.sqlite");
        let database = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(database.query_row("SELECT count(*) FROM accounts", (), |_| Ok(()))?)
    }

    /// Fails if there is an account with this name.
    pub fn create(&self, name: &str, password: &str) -> Result<(), Error> {
        let id = format!("{:032x}", u128::from_ne_bytes(random()?));
        let password = hash(password)?.to_string();
        let mut database = lock(&self.database);
        let transaction = database.transaction()?;
        transaction.execute(
            "INSERT INTO accounts VALUES (?1, ?2, ?3)",
            (&id, name, password),
        )?;
        // If this process is killed now, an empty folder stays, but never an account without one.
        // Nobody else on this computer can look into it, whatever is allowed for the files in it.
        DirBuilder::new().mode(0o700).create(self.folder.join(id))?;
        storage::sync_folder(&self.folder)?;
        Ok(transaction.commit()?)
    }

    /// Adds a device to the account. Its user knows it by the name `device`.
    pub fn login(&self, name: &str, password: &str, device: &str) -> Result<Token, Error> {
        self.add(name, password, device, false)
    }

    /// The same for a browser.
    pub(crate) fn login_browser(
        &self,
        name: &str,
        password: &str,
        device: &str,
    ) -> Result<Token, Error> {
        self.add(name, password, device, true)
    }

    fn add(
        &self,
        name: &str,
        password: &str,
        device: &str,
        is_browser: bool,
    ) -> Result<Token, Error> {
        let account: Option<(String, String)> = lock(&self.database)
            .query_row(
                "SELECT id, password FROM accounts WHERE name = ?1",
                [name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((account, expected)) = account else {
            // Takes as long as a wrong password, so that nobody learns which accounts there are.
            hash(password)?;
            return Err(Refusal::Denied.into());
        };
        let expected = PasswordHash::new(&expected).map_err(io::Error::other)?;
        match Argon2::default().verify_password(password.as_bytes(), &expected) {
            Err(password_hash::Error::PasswordInvalid) => return Err(Refusal::Denied.into()),
            result => result.map_err(io::Error::other)?,
        }

        let token = random()?;
        // Random and not the next one: the journal still knows the number of a revoked device, and
        // that of one that a restored backup of the accounts has forgotten.
        let number = i64::from_ne_bytes(random()?);
        lock(&self.database).execute(
            "INSERT INTO devices VALUES (?1, ?2, ?3, ?4, ?5, NULL)",
            (number, account, device, key(&token), is_browser),
        )?;
        Ok(token)
    }

    /// The number of the device with this token, and the files of its account.
    pub fn enter(&self, token: &Token) -> Result<(i64, Arc<Server>), Error> {
        let (device, account) = self.find(token)?;
        let server = match lock(&self.servers).entry(account) {
            Entry::Occupied(entry) => entry.get().clone(),
            Entry::Vacant(entry) => {
                let server = Server::open(&self.folder.join(entry.key()))?;
                entry.insert(server.into()).clone()
            }
        };
        Ok((device, server))
    }

    /// [`Server::collect`] for every account that was used since the start. The others do not grow.
    pub(crate) fn collect(&self, days: Option<u32>) {
        let servers: Vec<_> = lock(&self.servers).values().cloned().collect();
        for server in servers {
            if let Err(error) = server.collect(seconds(), days) {
                eprintln!("{error:?}");
            }
        }
    }

    /// The number and the name of every device of the account.
    pub fn devices(&self, token: &Token) -> Result<Vec<(i64, String)>, Error> {
        let (_, account) = self.find(token)?;
        let database = lock(&self.database);
        let mut devices = database
            .prepare_cached("SELECT device, name FROM devices WHERE account = ?1 ORDER BY name")?;
        let devices = devices.query_map([account], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(devices.collect::<Result<_, _>>()?)
    }

    /// Notes that a device has asked what happened after `cursor`.
    pub(crate) fn hear(&self, device: i64, cursor: Cursor) -> Result<(), Error> {
        let time = seconds();
        let mut heard = lock(&self.heard);
        let noted = heard.get(&device).map(|heard| heard.noted);
        // The clock may have been set back.
        let is_noted = noted.is_some_and(|noted| (noted..noted + NOTED_EVERY).contains(&time));
        let noted = noted.filter(|_| is_noted).unwrap_or(time);
        heard.insert(
            device,
            Heard {
                time,
                noted,
                cursor,
            },
        );
        drop(heard);
        if !is_noted {
            lock(&self.database).execute(
                "UPDATE devices SET heard = ?2 WHERE device = ?1",
                (device, time),
            )?;
        }
        Ok(())
    }

    /// Every device of the account that syncs, by name.
    pub(crate) fn known(&self, token: &Token) -> Result<Vec<Known>, Error> {
        let (_, account) = self.find(token)?;
        let database = lock(&self.database);
        let mut devices = database.prepare_cached(
            "SELECT device, name, heard FROM devices WHERE account = ?1 AND NOT is_browser
             ORDER BY name, device",
        )?;
        let devices = devices.query_map([account], |row| {
            let device: i64 = row.get(0)?;
            let heard = lock(&self.heard);
            let heard = heard.get(&device);
            Ok(Known {
                name: row.get(1)?,
                time: heard.map_or(row.get(2)?, |heard| Some(heard.time)),
                cursor: heard.map(|heard| heard.cursor),
            })
        })?;
        Ok(devices.collect::<Result<_, _>>()?)
    }

    /// When this returns, the token of that device is worth nothing. Does nothing if the account of
    /// `token` has no such device.
    pub fn revoke(&self, token: &Token, device: i64) -> Result<(), Error> {
        let (_, server) = self.enter(token)?;
        {
            // Asked again, because that can take a while and this device may be revoked by now.
            let database = lock(&self.database);
            let (_, account) = find(&database, token)?;
            database.execute(
                "DELETE FROM devices WHERE device = ?1 AND account = ?2",
                (device, account),
            )?;
        }
        lock(&self.heard).remove(&device);
        server.retire(device)?;
        Ok(())
    }

    /// The number of the device and the id of its account.
    pub(crate) fn find(&self, token: &Token) -> Result<(i64, String), Error> {
        find(&lock(&self.database), token)
    }

    /// The name of the account that a device belongs to.
    pub(crate) fn name(&self, token: &Token) -> Result<String, Error> {
        let sql =
            "SELECT accounts.name FROM devices JOIN accounts ON id = account WHERE token = ?1";
        lock(&self.database)
            .prepare_cached(sql)?
            .query_row([key(token)], |row| row.get(0))
            .optional()?
            .ok_or(Refusal::Denied.into())
    }
}

/// Changes nothing if it is so already, because it may belong to somebody else then. It may also not
/// be there.
fn close_to_others(path: &Path) -> io::Result<()> {
    let closed = fs::metadata(path).and_then(|metadata| {
        let mut permissions = metadata.permissions();
        if permissions.mode() & 0o077 == 0 {
            return Ok(());
        }
        permissions.set_mode(permissions.mode() & 0o700);
        fs::set_permissions(path, permissions)
    });
    match closed {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn find(database: &Connection, token: &Token) -> Result<(i64, String), Error> {
    database
        .prepare_cached("SELECT device, account FROM devices WHERE token = ?1")?
        .query_row([key(token)], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?
        .ok_or(Refusal::Denied.into())
}

/// What the database knows of a token. It is random, so unlike a password it needs no slow hash.
fn key(token: &Token) -> [u8; 32] {
    blake3::hash(token).into()
}

/// The parameters and the salt are in the result, so other ones later do not lock anyone out.
fn hash(password: &str) -> io::Result<PasswordHash> {
    let hash = Argon2::default().hash_password(password.as_bytes());
    hash.map_err(io::Error::other)
}
