//! Who may use the server. Every account has a folder of its own with its journal and its chunks, so
//! no request can reach those of another one, whatever it names.

use std::{
    cmp::Reverse,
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
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};
use tokio::sync::Semaphore;

use crate::{
    Error, Server, Space,
    demo::Demo,
    history::seconds,
    lock, network, open_database, places, random,
    second_factor::{self, Factor},
    shares, web,
};

/// In characters, for everybody who chooses one in the app or for the first start.
pub const SHORTEST_PASSWORD: usize = 12;

pub struct Accounts {
    folder: PathBuf,
    pub(crate) database: Mutex<Connection>,
    /// The accounts that were used since the start.
    servers: Mutex<HashMap<String, Arc<Server>>>,
    /// What every device has said since the start.
    heard: Mutex<HashMap<i64, Heard>>,
    space: Arc<Space>,
    /// With this, there are no accounts at all. The visitors have what is in there.
    pub(crate) demo: Option<Demo>,
    /// Each upload keeps a thread until its last byte is there, also over a slow line. Everybody else
    /// needs threads too, so there must always be some left. They have none of the places of the devices,
    /// which would wait for them otherwise.
    pub(crate) uploads: Arc<Semaphore>,
    /// Each keeps a few megabytes until its last byte is sent, for as long as the browser does not read
    /// them.
    pub(crate) downloads: Arc<Semaphore>,
    pub(crate) answers: Arc<Semaphore>,
    /// For whoever has a link and no account.
    pub(crate) visits: shares::Places,
}

/// From the last `sync` of a device, or the last request of a browser.
struct Heard {
    time: i64,
    /// The last time that the database knows. A device can ask every second, and each time in there costs
    /// a write.
    noted: i64,
    /// Nothing from a browser.
    cursor: Option<Cursor>,
}

/// How much later than in the database a device can have asked, in seconds.
const NOTED_EVERY: i64 = 10 * 60;

/// Whether a row of `devices` is a browser that nobody has used for 30 days, or that signed in 180 days
/// ago. `?1` is the time now. One from before `began` was noted counts from then on. A device stays, or
/// a computer that was off for a month would stop syncing.
const OVER: &str = "(is_browser AND (max(coalesce(heard, 0), began) <= ?1 - 30 * 86400
    OR began <= ?1 - 180 * 86400))";

/// What the server knows of a device.
pub struct Known {
    pub device: i64,
    pub name: String,
    /// When it last asked, in seconds since 1970.
    pub time: Option<i64>,
    /// How much of the journal it had seen then. `None` if that was before the last start of the server.
    pub cursor: Option<Cursor>,
}

/// A browser that is signed in.
pub struct Browser {
    pub device: i64,
    pub name: String,
    /// When it last asked for something, in seconds since 1970. `None` if it never did since this is noted.
    pub time: Option<i64>,
    /// Whether it is the one that asks.
    pub is_current: bool,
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
        -- About when it last asked for changes, or a browser for anything, in seconds since 1970. NULL if
        -- it never did.
        heard INTEGER,
        -- When a browser signed in. NULL for a device.
        began INTEGER
    ) STRICT;
    -- Who is not in there any more, until their journal takes nothing from them either. If that fails,
    -- nobody else would know that it is still to be done.
    CREATE TABLE IF NOT EXISTS signed_out (
        device INTEGER PRIMARY KEY,
        account TEXT NOT NULL
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS sign_out AFTER DELETE ON devices BEGIN
        INSERT OR IGNORE INTO signed_out VALUES (old.device, old.account);
    END;
    -- Whoever signs in to one of these accounts needs a code too. An older server knows nothing of it.
    CREATE TABLE IF NOT EXISTS second_factors (
        account TEXT PRIMARY KEY REFERENCES accounts,
        -- As it is, because without it nobody could say whether a code is right.
        secret BLOB NOT NULL,
        -- The step of the last code that was used, so that nobody can use it again, or one before it.
        latest INTEGER NOT NULL
    ) STRICT;
    -- The hash of each code for an emergency that was not used yet.
    CREATE TABLE IF NOT EXISTS emergency_codes (
        account TEXT NOT NULL REFERENCES accounts,
        code BLOB NOT NULL,
        PRIMARY KEY (account, code)
    ) STRICT, WITHOUT ROWID;
    -- When somebody had the right password and a wrong code, in seconds since 1970. In here, so that a
    -- restart does not forget it.
    CREATE TABLE IF NOT EXISTS wrong_codes (
        account TEXT NOT NULL REFERENCES accounts,
        time INTEGER NOT NULL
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
        let mut database = open_database(folder, "accounts.sqlite", TABLES)?;
        if database.prepare("SELECT heard FROM devices").is_err() {
            database.execute_batch(
                "BEGIN;
                 ALTER TABLE devices ADD COLUMN is_browser INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE devices ADD COLUMN heard INTEGER;
                 COMMIT;",
            )?;
        }
        if database.prepare("SELECT began FROM devices").is_err() {
            let change = database.transaction()?;
            change.execute_batch("ALTER TABLE devices ADD COLUMN began INTEGER")?;
            change.execute(
                "UPDATE devices SET began = ?1 WHERE is_browser",
                [seconds()],
            )?;
            change.commit()?;
        }
        database.execute_batch(shares::TABLE)?;
        for id in database
            .prepare("SELECT id FROM accounts")?
            .query_map((), |row| row.get::<_, String>(0))?
        {
            close_to_others(&folder.join(id?))?;
        }
        Ok(Self::new(folder, database, None))
    }

    /// Leaves some of the disk free from now on.
    pub fn with_space(self, space: Space) -> Self {
        let space = Arc::new(space);
        Self { space, ..self }
    }

    /// For the visitors of a demo and for nobody else.
    pub(crate) fn for_visitors(folder: &Path, demo: Demo) -> Result<Self, Error> {
        let database = Connection::open_in_memory()?;
        Ok(Self::new(folder, database, Some(demo)))
    }

    fn new(folder: &Path, database: Connection, demo: Option<Demo>) -> Self {
        Self {
            folder: folder.into(),
            database: database.into(),
            servers: Mutex::default(),
            heard: Mutex::default(),
            space: Arc::default(),
            demo,
            uploads: Arc::new(Semaphore::new(web::UPLOADS)),
            downloads: Arc::new(Semaphore::new(web::DOWNLOADS)),
            answers: places::memory(network::ANSWERS),
            visits: shares::Places::default(),
        }
    }

    /// Fails if nobody could sign in, because the disk has lost the list of accounts. With a new
    /// connection, or it would only show what the old one remembers.
    pub(crate) fn check(&self) -> Result<(), Error> {
        if let Some(demo) = &self.demo {
            return demo.is_ready();
        }
        let path = self.folder.join("accounts.sqlite");
        let database = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(database.query_row("SELECT count(*) FROM accounts", (), |_| Ok(()))?)
    }

    /// Whether nobody could sign in, because there is no account yet.
    pub fn is_empty(&self) -> Result<bool, Error> {
        let any = "SELECT 1 FROM accounts";
        Ok(!lock(&self.database).prepare(any)?.exists(())?)
    }

    /// Whether there is an account with this name.
    pub(crate) fn has(&self, name: &str) -> Result<bool, Error> {
        let database = lock(&self.database);
        let mut account = database.prepare_cached("SELECT 1 FROM accounts WHERE name = ?1")?;
        Ok(account.exists([name])?)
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
        self.add(name, password, None, device, false)
    }

    /// The same for a device or a browser, with a `code` if the account has a second factor.
    pub(crate) fn add(
        &self,
        name: &str,
        password: &str,
        code: Option<&str>,
        device: &str,
        is_browser: bool,
    ) -> Result<Token, Error> {
        let Some((account, expected)) = self.verify(name, password)? else {
            return Err(Refusal::Denied.into());
        };
        let token = random()?;
        // Random and not the next one: the journal still knows the number of a revoked device, and
        // that of one that a restored backup of the accounts has forgotten.
        let number = i64::from_ne_bytes(random()?);
        let mut database = lock(&self.database);
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !is_still(&change, &account, &expected)? {
            return Err(Refusal::Denied.into());
        }
        let change = with_code(change, &account, code)?;
        let began = is_browser.then(seconds);
        change.execute(
            "INSERT INTO devices VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            (number, account, device, key(&token), is_browser, began),
        )?;
        change.commit()?;
        Ok(token)
    }

    /// The id of the account and what is stored of its password. `None` if one of the two is wrong.
    fn verify(&self, name: &str, password: &str) -> Result<Option<(String, String)>, Error> {
        let account: Option<(String, String)> = lock(&self.database)
            .query_row(
                "SELECT id, password FROM accounts WHERE name = ?1",
                [name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((account, stored)) = account else {
            // Takes as long as a wrong password, so that nobody learns which accounts there are.
            hash(password)?;
            return Ok(None);
        };
        Ok(is_right(password, &stored)?.then_some((account, stored)))
    }

    /// For whoever runs the server and has forgotten it. All browsers are signed out, and `with_devices`
    /// also all devices that sync. A server that runs meanwhile notices it at once. False if there is no
    /// such account.
    pub fn set_password(&self, name: &str, new: &str, with_devices: bool) -> Result<bool, Error> {
        let new = hash(new)?.to_string();
        let mut database = lock(&self.database);
        let change = database.transaction()?;
        let Some(account) = id_of(&change, name)? else {
            return Ok(false);
        };
        change.execute(
            "UPDATE accounts SET password = ?2 WHERE id = ?1",
            (&account, new),
        )?;
        second_factor::forget_wrong_codes(&change, &account)?;
        delete(&change, &account, browsers_or_all(with_devices), None, None)?;
        change.commit()?;
        Ok(true)
    }

    /// The same for somebody who is signed in with `token` and knows the old one, with a `code` if the
    /// account has a second factor. This browser stays. False if the old password is wrong. `turn` ends
    /// when both are hashed, because everybody who signs in waits for it, and nobody should wait for the
    /// journal of somebody else.
    pub(crate) fn change_password(
        &self,
        token: &Token,
        old: &str,
        code: Option<&str>,
        new: &str,
        with_devices: bool,
        turn: impl Send,
    ) -> Result<bool, Error> {
        let (account, stored, new) = {
            let _turn = turn;
            let Some((account, stored)) = self.verify(&self.name(token)?, old)? else {
                return Ok(false);
            };
            (account, stored, hash(new)?.to_string())
        };
        let (device, server) = self.enter(token)?;
        {
            let mut database = lock(&self.database);
            let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // That took a while, and somebody may have signed out this one, or changed the password too.
            find(&change, token)?;
            if !is_still(&change, &account, &stored)? {
                return Ok(false);
            }
            let change = with_code(change, &account, code)?;
            change.execute(
                "UPDATE accounts SET password = ?2 WHERE id = ?1",
                (&account, new),
            )?;
            second_factor::forget_wrong_codes(&change, &account)?;
            let kind = browsers_or_all(with_devices);
            delete(&change, &account, kind, None, Some(device))?;
            change.commit()?;
        }
        self.forget(&account, Some(&server))?;
        Ok(true)
    }

    /// What there is to say about the second factor of the account of `token`. Here and for whatever
    /// changes it, `None` means that the password is wrong. For `turn` see [`Self::change_password`].
    pub(crate) fn second_factor(
        &self,
        token: &Token,
        password: &str,
        turn: impl Send,
    ) -> Result<Option<Factor>, Error> {
        let name = self.name(token)?;
        self.with_password(token, password, turn, |database, account| {
            second_factor::look(&database, account, &name, seconds())
        })
    }

    /// The codes for an emergency, which nobody can see again. `key` is from [`Self::second_factor`].
    pub(crate) fn turn_on_second_factor(
        &self,
        token: &Token,
        password: &str,
        key: &str,
        code: &str,
        turn: impl Send,
    ) -> Result<Option<Vec<String>>, Error> {
        self.with_password(token, password, turn, |change, account| {
            let codes = second_factor::turn_on(&change, account, key, code, seconds())?;
            change.commit()?;
            Ok(codes)
        })
    }

    /// New codes for an emergency instead of those from before.
    pub(crate) fn renew_codes(
        &self,
        token: &Token,
        password: &str,
        code: Option<&str>,
        turn: impl Send,
    ) -> Result<Option<Vec<String>>, Error> {
        self.with_password(token, password, turn, |change, account| {
            let change = with_code(change, account, code)?;
            let codes = second_factor::renew_codes(&change, account)?;
            change.commit()?;
            Ok(codes)
        })
    }

    pub(crate) fn turn_off_second_factor(
        &self,
        token: &Token,
        password: &str,
        code: Option<&str>,
        turn: impl Send,
    ) -> Result<Option<()>, Error> {
        self.with_password(token, password, turn, |change, account| {
            let change = with_code(change, account, code)?;
            second_factor::turn_off(&change, account)?;
            Ok(change.commit()?)
        })
    }

    /// Whether the account with this name has a second factor.
    pub fn has_second_factor(&self, name: &str) -> Result<bool, Error> {
        let factor = "SELECT 1 FROM second_factors JOIN accounts ON id = account WHERE name = ?1";
        Ok(lock(&self.database).prepare(factor)?.exists([name])?)
    }

    /// The same without a code, for whoever runs the server. A server that runs meanwhile notices it at
    /// once. False if there is no such account.
    pub fn reset_second_factor(&self, name: &str) -> Result<bool, Error> {
        let mut database = lock(&self.database);
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(account) = id_of(&change, name)? else {
            return Ok(false);
        };
        second_factor::turn_off(&change, &account)?;
        change.commit()?;
        Ok(true)
    }

    /// Does `work` with the account of `token`, while nobody else changes anything. It has to commit what it
    /// changes.
    fn with_password<T>(
        &self,
        token: &Token,
        password: &str,
        turn: impl Send,
        work: impl FnOnce(Transaction, &str) -> Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        let verified = {
            let _turn = turn;
            self.verify(&self.name(token)?, password)?
        };
        let Some((account, stored)) = verified else {
            return Ok(None);
        };
        let mut database = lock(&self.database);
        let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // As in `sign_out`.
        find(&change, token)?;
        if !is_still(&change, &account, &stored)? {
            return Ok(None);
        }
        Ok(Some(work(change, &account)?))
    }

    /// Every browser of the account, the one that was used last first.
    pub(crate) fn browsers(&self, token: &Token) -> Result<Vec<Browser>, Error> {
        let (current, account) = self.find(token)?;
        self.expire(Some(&account));
        let database = lock(&self.database);
        let mut browsers = database.prepare_cached(
            "SELECT device, name, heard FROM devices WHERE account = ?1 AND is_browser",
        )?;
        let browsers = browsers.query_map([account], |row| {
            let device = row.get(0)?;
            Ok(Browser {
                device,
                name: row.get(1)?,
                time: match lock(&self.heard).get(&device) {
                    Some(heard) => Some(heard.time),
                    None => row.get(2)?,
                },
                is_current: device == current,
            })
        })?;
        let mut browsers = browsers.collect::<Result<Vec<_>, _>>()?;
        browsers.sort_by_key(|it| (!it.is_current, Reverse(it.time), it.device));
        Ok(browsers)
    }

    /// Signs out `one` of the account of `token`, or all others if it is `None`: only browsers, only
    /// devices that sync, or both if `is_browser` is `None`. When this returns, their tokens are worth
    /// nothing, also for what is under way. If it fails, the next call for the account does what is left.
    /// False if the password is wrong, because a token alone must not be enough to lock its owner out. For
    /// `turn` see [`Self::change_password`].
    pub fn sign_out(
        &self,
        token: &Token,
        password: &str,
        is_browser: Option<bool>,
        one: Option<i64>,
        turn: impl Send,
    ) -> Result<bool, Error> {
        let verified = {
            let _turn = turn;
            self.verify(&self.name(token)?, password)?
        };
        let Some((account, stored)) = verified else {
            return Ok(false);
        };
        let (_, server) = self.enter(token)?;
        {
            let mut database = lock(&self.database);
            // That took a while. Nobody changes anything from here on, not even another process, so the
            // token and the password count as they are now.
            let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let (current, _) = find(&change, token)?;
            if !is_still(&change, &account, &stored)? {
                return Ok(false);
            }
            let kept = one.is_none().then_some(current);
            delete(&change, &account, is_browser, one, kept)?;
            change.commit()?;
        }
        self.forget(&account, Some(&server))?;
        Ok(true)
    }

    /// Signs out the browsers whose time is over, of one account or of all, also for what is under way. Their
    /// tokens are worth nothing anyway, so whatever fails holds up nobody and is tried again later.
    fn expire(&self, account: Option<&str>) {
        let accounts = match self.delete_expired(account) {
            Ok(accounts) => accounts,
            Err(error) => {
                eprintln!("{error:?}");
                return;
            }
        };
        for account in accounts {
            let server = lock(&self.servers).get(&account).cloned();
            if let Err(error) = self.forget(&account, server.as_deref()) {
                eprintln!("{error:?}");
            }
        }
    }

    /// Which accounts need [`Self::forget`] now.
    fn delete_expired(&self, account: Option<&str>) -> Result<Vec<String>, Error> {
        let database = lock(&self.database);
        let mut deletion = database.prepare_cached(&format!(
            "DELETE FROM devices WHERE {OVER} AND (?2 IS NULL OR account = ?2)"
        ))?;
        deletion.execute((seconds(), account))?;
        let mut accounts = database.prepare_cached(
            "SELECT DISTINCT account FROM signed_out WHERE ?1 IS NULL OR account = ?1",
        )?;
        let accounts = accounts.query_map([account], |row| row.get(0))?;
        Ok(accounts.collect::<Result<_, _>>()?)
    }

    /// After tokens of the account are gone, also those of an earlier time when this failed. `server` is
    /// `None` if nobody has used the account since the start, because then nothing is under way.
    fn forget(&self, account: &str, server: Option<&Server>) -> Result<(), Error> {
        let devices: Vec<i64> = {
            let database = lock(&self.database);
            let mut devices =
                database.prepare_cached("SELECT device FROM signed_out WHERE account = ?1")?;
            let devices = devices.query_map([account], |row| row.get(0))?;
            devices.collect::<Result<_, _>>()?
        };
        let mut result = Ok(());
        for device in devices {
            lock(&self.heard).remove(&device);
            if let Some(server) = server
                && let Err(error) = server.retire(device)
            {
                // One that fails must not keep the others in.
                result = Err(error.into());
                continue;
            }
            let done = "DELETE FROM signed_out WHERE device = ?1";
            if let Err(error) = lock(&self.database).execute(done, [device]) {
                // Then it is only done once more.
                eprintln!("{error:?}");
            }
        }
        result
    }

    /// The number of the device with this token, and the files of its account.
    pub fn enter(&self, token: &Token) -> Result<(i64, Arc<Server>), Error> {
        if let Some(demo) = &self.demo {
            return demo.enter(token);
        }
        let (device, account) = self.find(token)?;
        Ok((device, self.server(account)?))
    }

    /// The files of the account with this id.
    pub(crate) fn server(&self, account: String) -> Result<Arc<Server>, Error> {
        Ok(match lock(&self.servers).entry(account) {
            Entry::Occupied(entry) => entry.get().clone(),
            Entry::Vacant(entry) => {
                let folder = self.folder.join(entry.key());
                let server = Arc::new(Server::open_with(&folder, self.space.clone(), None)?);
                self.space.share(&server);
                entry.insert(server).clone()
            }
        })
    }

    /// [`Server::collect`] for every account that was used since the start. The others do not grow. Also
    /// removes the browsers and the links whose time is over.
    pub(crate) fn collect(&self, days: Option<u32>) {
        self.expire(None);
        if let Err(error) = shares::delete_expired(&lock(&self.database)) {
            eprintln!("{error:?}");
        }
        let servers: Vec<_> = lock(&self.servers).values().cloned().collect();
        for server in servers {
            if let Err(error) = server.collect(seconds(), days) {
                eprintln!("{error:?}");
            }
        }
    }

    /// The number and the name of every device of the account.
    pub fn devices(&self, token: &Token) -> Result<Vec<(i64, String)>, Error> {
        if let Some(demo) = &self.demo {
            return Ok(demo.devices());
        }
        let (_, account) = self.find(token)?;
        let database = lock(&self.database);
        let mut devices = database
            .prepare_cached("SELECT device, name FROM devices WHERE account = ?1 ORDER BY name")?;
        let devices = devices.query_map([account], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(devices.collect::<Result<_, _>>()?)
    }

    /// Notes that a device has asked what happened after `cursor`, or that a browser has asked for
    /// anything.
    pub(crate) fn hear(&self, device: i64, cursor: Option<Cursor>) -> Result<(), Error> {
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

    /// Every device of the account by name: only browsers, only those that sync, or both if `is_browser`
    /// is `None`.
    pub(crate) fn known(
        &self,
        token: &Token,
        is_browser: Option<bool>,
    ) -> Result<Vec<Known>, Error> {
        let (_, account) = self.find(token)?;
        self.expire(Some(&account));
        let database = lock(&self.database);
        let mut devices = database.prepare_cached(
            "SELECT device, name, heard FROM devices
             WHERE account = ?1 AND (?2 IS NULL OR is_browser = ?2) ORDER BY name, device",
        )?;
        let devices = devices.query_map((account, is_browser), |row| {
            let device: i64 = row.get(0)?;
            let heard = lock(&self.heard);
            let heard = heard.get(&device);
            Ok(Known {
                device,
                name: row.get(1)?,
                time: heard.map_or(row.get(2)?, |heard| Some(heard.time)),
                cursor: heard.and_then(|heard| heard.cursor),
            })
        })?;
        Ok(devices.collect::<Result<_, _>>()?)
    }

    /// When this returns, `token` is worth nothing. `device` has to be its own number, because the others
    /// need [`Accounts::sign_out`].
    pub fn revoke(&self, token: &Token, device: i64) -> Result<(), Error> {
        let (_, server) = self.enter(token)?;
        let account = {
            // Asked again, because that can take a while and this device may be revoked by now.
            let database = lock(&self.database);
            let (current, account) = find(&database, token)?;
            if device != current {
                return Err(Refusal::Denied.into());
            }
            delete(&database, &account, None, Some(device), None)?;
            account
        };
        self.forget(&account, Some(&server))
    }

    /// The number of the device and the id of its account. The second one is empty for a visitor.
    pub(crate) fn find(&self, token: &Token) -> Result<(i64, String), Error> {
        if let Some(demo) = &self.demo {
            demo.check(token)?;
            return Ok((0, String::new()));
        }
        find(&lock(&self.database), token)
    }

    /// [`Self::find`], but only for a device that syncs. What a browser keeps is worth nothing there.
    pub(crate) fn check_device(&self, token: &Token) -> Result<(i64, String), Error> {
        match look_up(&lock(&self.database), token)? {
            (device, account, false) => Ok((device, account)),
            _ => Err(Refusal::Denied.into()),
        }
    }

    /// The name of the account that a browser is signed in to, and only a browser. Notes that it was here.
    pub(crate) fn greet(&self, token: &Token) -> Result<String, Error> {
        let (device, _, true) = look_up(&lock(&self.database), token)? else {
            return Err(Refusal::Denied.into());
        };
        let name = self.name(token)?;
        // As for a device, nobody needs this.
        if let Err(error) = self.hear(device, None) {
            eprintln!("{error:?}");
        }
        Ok(name)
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

fn id_of(database: &Connection, name: &str) -> Result<Option<String>, Error> {
    let account = "SELECT id FROM accounts WHERE name = ?1";
    let id = database.query_row(account, [name], |row| row.get(0));
    Ok(id.optional()?)
}

/// `change` again if the account needs no code or `code` is right. Nothing else can be in it before that,
/// because a wrong one counts and is written although the rest does not happen.
fn with_code<'a>(
    change: Transaction<'a>,
    account: &str,
    code: Option<&str>,
) -> Result<Transaction<'a>, Error> {
    match second_factor::check(&change, account, code, seconds()) {
        Ok(()) => Ok(change),
        Err(error) => {
            change.commit()?;
            Err(error)
        }
    }
}

/// False if somebody has changed the password since it was looked at. `stored` is from
/// [`Accounts::verify`].
fn is_still(change: &Connection, account: &str, stored: &str) -> Result<bool, Error> {
    let same = "SELECT 1 FROM accounts WHERE id = ?1 AND password = ?2";
    Ok(change.prepare_cached(same)?.exists((account, stored))?)
}

/// Which ones a new password signs out, for [`delete`].
fn browsers_or_all(with_devices: bool) -> Option<bool> {
    (!with_devices).then_some(true)
}

/// Before [`Accounts::forget`]. `one` of the account or all, only browsers or only devices that sync if
/// `is_browser` is not `None`, and never `kept`.
fn delete(
    database: &Connection,
    account: &str,
    is_browser: Option<bool>,
    one: Option<i64>,
    kept: Option<i64>,
) -> rusqlite::Result<usize> {
    let mut deletion = database.prepare_cached(
        "DELETE FROM devices WHERE account = ?1 AND (?2 IS NULL OR is_browser = ?2)
         AND (?3 IS NULL OR device = ?3) AND device IS NOT ?4",
    )?;
    deletion.execute((account, is_browser, one, kept))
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

pub fn find(database: &Connection, token: &Token) -> Result<(i64, String), Error> {
    let (device, account, _) = look_up(database, token)?;
    Ok((device, account))
}

/// [`Accounts::find`], and whether it is a browser.
fn look_up(database: &Connection, token: &Token) -> Result<(i64, String, bool), Error> {
    let sql =
        format!("SELECT device, account, is_browser FROM devices WHERE token = ?2 AND NOT {OVER}");
    database
        .prepare_cached(&sql)?
        .query_row((seconds(), key(token)), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?
        .ok_or(Refusal::Denied.into())
}

/// What the database knows of a token. It is random, so unlike a password it needs no slow hash.
pub fn key(token: &Token) -> [u8; 32] {
    blake3::hash(token).into()
}

/// The parameters and the salt are in the result, so other ones later do not lock anyone out.
pub fn hash(password: &str) -> io::Result<PasswordHash> {
    let hash = Argon2::default().hash_password(password.as_bytes());
    hash.map_err(io::Error::other)
}

/// Whether `stored` is a [`hash`] of it.
pub fn is_right(password: &str, stored: &str) -> io::Result<bool> {
    let expected = PasswordHash::new(stored).map_err(io::Error::other)?;
    match Argon2::default().verify_password(password.as_bytes(), &expected) {
        Err(password_hash::Error::PasswordInvalid) => Ok(false),
        result => result.map(|()| true).map_err(io::Error::other),
    }
}
