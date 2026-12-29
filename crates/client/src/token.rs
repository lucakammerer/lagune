//! Where the token of this computer is: in its login, or on macOS in the keychain.

use blake3::Hash;
use client::Error;

pub enum Token {
    Here(Hash),
    /// The keychain has it under this name.
    #[cfg(target_os = "macos")]
    InKeychain(String),
}

#[cfg(target_os = "macos")]
const KEYCHAIN: &str = "keychain ";

impl Token {
    /// Keeps a new one. What this returns goes into the login.
    pub fn keep(token: Hash) -> Result<String, Error> {
        #[cfg(target_os = "macos")]
        if !keychain::is_off() {
            // It says nothing about the token, and no other computer has the same.
            let name = blake3::hash(token.as_bytes()).to_string();
            keychain::set(&name, &token).map_err(Error::Keychain)?;
            return Ok(format!("{KEYCHAIN}{name}"));
        }
        Ok(token.to_string())
    }

    /// `line` is from the login. One from before is in there itself. `None` if it is damaged.
    pub fn parse(line: &str) -> Option<Self> {
        #[cfg(target_os = "macos")]
        if let Some(name) = line.strip_prefix(KEYCHAIN) {
            return Some(Self::InKeychain(name.into()));
        }
        Hash::from_hex(line).ok().map(Self::Here)
    }

    pub fn read(&self) -> Result<Hash, Error> {
        match self {
            Self::Here(token) => Ok(*token),
            #[cfg(target_os = "macos")]
            Self::InKeychain(name) => keychain::get(name).map_err(Error::Keychain),
        }
    }

    /// Nothing needs it any more. If this fails, it is still worth nothing.
    pub fn forget(&self) {
        #[cfg(target_os = "macos")]
        if let Self::InKeychain(name) = self {
            keychain::delete(name);
        }
    }
}

#[cfg(target_os = "macos")]
mod keychain {
    use std::io::{self, ErrorKind};

    use blake3::Hash;
    use security_framework::{
        base::Error,
        passwords::{delete_generic_password, get_generic_password, set_generic_password},
    };

    /// What the user sees in the program for the keychain.
    const SERVICE: &str = "Lagune";

    /// `errSecItemNotFound`
    const NOT_FOUND: i32 = -25300;

    /// The tests have many computers, and nobody wants them all in their keychain.
    pub fn is_off() -> bool {
        cfg!(debug_assertions) && std::env::var_os("LAGUNE_TOKEN_IN_FILE").is_some()
    }

    pub fn set(name: &str, token: &Hash) -> io::Result<()> {
        set_generic_password(SERVICE, name, token.to_string().as_bytes()).map_err(failed)
    }

    pub fn get(name: &str) -> io::Result<Hash> {
        let token = get_generic_password(SERVICE, name).map_err(failed)?;
        Hash::from_hex(token).map_err(|_| io::Error::new(ErrorKind::InvalidData, "it is damaged"))
    }

    pub fn delete(name: &str) {
        let _ = delete_generic_password(SERVICE, name);
    }

    fn failed(error: Error) -> io::Error {
        let kind = match error.code() {
            NOT_FOUND => ErrorKind::NotFound,
            _ => ErrorKind::PermissionDenied,
        };
        io::Error::new(kind, error.to_string())
    }
}
