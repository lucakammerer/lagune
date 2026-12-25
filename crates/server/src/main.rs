use std::{env, io, path::Path, process::ExitCode};

use server::{Accounts, Error};

const USAGE: &str = "\
usage: server create <folder> <account>
           Reads the password from the standard input.
       server serve <folder> <address>
           The address is for example 127.0.0.1:8000. Passwords and files are not encrypted on the
           way, so let nobody but a proxy with TLS on the same computer reach it. That one must not
           limit the size of a request or the time until an answer.";

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["create", folder, name] => create(folder.as_ref(), name),
        ["serve", folder, address] => {
            Accounts::open(folder.as_ref()).and_then(|accounts| server::serve(accounts, address))
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:?}");
            ExitCode::FAILURE
        }
    }
}

fn create(folder: &Path, name: &str) -> Result<(), Error> {
    let mut password = String::new();
    io::stdin().read_line(&mut password)?;
    let password = password.trim_end_matches(['\r', '\n']);
    if password.is_empty() {
        return Err(io::Error::other("no password").into());
    }
    Accounts::open(folder)?.create(name, password)
}
