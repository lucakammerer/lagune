//! The folder of a server that makes its first account itself.

use std::{
    fs::{self, File},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use server::{Accounts, Error, SHORTEST_PASSWORD};

/// Where the accounts are in the folder. The second one is from before the program had its name.
const ACCOUNTS: [&str; 2] = ["lagune", "cloud"];

/// Only this program makes something with these names. The first one is locked as long as it fills the
/// second one. The others are from before, too.
const LOCK: &str = ".lagune-lock";
const UNFINISHED: &str = ".lagune-unfinished";
const OLD: [&str; 2] = [".demo-lock", ".demo-unfinished"];

/// Linux makes this at the top of a new disk.
const LOST: &str = "lost+found";

/// The accounts in `folder`. If there are none yet, one with this name and password. Otherwise both do
/// not matter, so a password that was changed stays. Fails if there is anything else in the folder.
pub fn open(folder: &Path, name: &str, password: &str) -> Result<Accounts, Error> {
    if let Some(found) = find_inside(folder)? {
        let accounts = Accounts::open(&found)?;
        // Somebody made the folder by hand, or a copy of it broke off.
        if accounts.is_empty()? {
            refuse_lost_files(&found)?;
            check(name, password)?;
            accounts.create(name, password)?;
        }
        return Ok(accounts);
    }
    check(name, password)?;
    let accounts = folder.join(ACCOUNTS[0]);
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        // Another start can be at it, and have finished by now.
        let mut ours = [LOCK, UNFINISHED, ACCOUNTS[0], LOST].into_iter().chain(OLD);
        if !ours.any(|name| entry.file_name() == name) {
            let message = format!("{} is not from this program", entry.path().display());
            return Err(io::Error::other(message).into());
        }
    }
    // The system releases it if the process is killed.
    let lock = File::create(folder.join(LOCK))?;
    lock.lock()?;
    if !accounts.try_exists()? {
        // It gets its name when everything is in it, so nobody ever sees one without the account.
        let new = folder.join(UNFINISHED);
        match fs::remove_dir_all(&new) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => fs::create_dir(&new)?,
        }
        Accounts::open(&new)?.create(name, password)?;
        fs::rename(&new, &accounts)?;
        storage::sync_folder(folder)?;
    }
    Accounts::open(&accounts)
}

fn check(name: &str, password: &str) -> io::Result<()> {
    if name.is_empty() {
        return Err(io::Error::other(
            "LAGUNE_ACCOUNT is missing: the name of the account",
        ));
    }
    if password.chars().count() < SHORTEST_PASSWORD {
        let message =
            format!("LAGUNE_PASSWORD is missing or has less than {SHORTEST_PASSWORD} characters");
        return Err(io::Error::other(message));
    }
    Ok(())
}

/// Every account has a folder. If there is any, its account is not known any more, and a new one would hide
/// that something is missing.
fn refuse_lost_files(accounts: &Path) -> io::Result<()> {
    for entry in fs::read_dir(accounts)? {
        let entry = entry?;
        let folder = entry.path();
        if folder.is_dir() && entry.file_name() != LOST {
            let message = format!(
                "{} has files, but {} does not know whose. Was it restored only in part?",
                folder.display(),
                accounts.join("accounts.sqlite").display()
            );
            return Err(io::Error::other(message));
        }
    }
    Ok(())
}

/// The accounts in `folder`, or `folder` itself if `create` has put them right there.
pub fn find(folder: &Path) -> io::Result<Option<PathBuf>> {
    if folder.join("accounts.sqlite").try_exists()? {
        return Ok(Some(folder.into()));
    }
    find_inside(folder)
}

fn find_inside(folder: &Path) -> io::Result<Option<PathBuf>> {
    for name in ACCOUNTS {
        let accounts = folder.join(name);
        if accounts.try_exists()? {
            return Ok(Some(accounts));
        }
    }
    Ok(None)
}
