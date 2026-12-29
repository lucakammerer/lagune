//! Puts the files of `web` and `demo` into the program, so that a new one needs no code.

use std::{
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

/// The folders in `web` whose files are in `app/`, beside the page of the app.
const APP: [&str; 3] = ["", "dist", "icons"];

const ICON: &str = "image/x-icon";

fn main() {
    let manifest = env::var("CARGO_MANIFEST_DIR").unwrap();
    let root = Path::new(&manifest).join("../..").canonicalize().unwrap();
    let web = root.join("web");

    // The address, the type and the bytes of each.
    let mut app = String::new();
    for folder in APP {
        for path in files(&web.join(folder)) {
            // The page itself is another one for every visitor, see `src/web.rs`. That for a link has an
            // address of its own.
            if !["index.html", "share.html"].contains(&name(&path))
                && let Some(kind) = kind(&path)
            {
                // Browsers also ask for this one without having read it in a page.
                let folder = if kind == ICON { "" } else { "app/" };
                add(&mut app, &format!("{folder}{}", name(&path)), kind, &path);
            }
        }
    }
    let mut site = String::new();
    for path in files(&web.join("site")) {
        let address = match name(&path).strip_suffix(".html") {
            Some("index") => "/".into(),
            // The others are made from it.
            Some("page") => continue,
            Some(page) => format!("/{page}"),
            // Browsers and search engines look for these there.
            None if matches!(kind(&path), Some(ICON | "application/xml")) => {
                format!("/{}", name(&path))
            }
            None => format!("/site/{}", name(&path)),
        };
        if let Some(kind) = kind(&path) {
            add(&mut site, &address, kind, &path);
        }
    }

    // The path and the bytes of each, see `demo/SOURCES.md`.
    let demo = root.join("demo");
    let mut samples = String::new();
    let mut folders: Vec<_> = entries(&demo)
        .into_iter()
        .filter(|it| it.is_dir())
        .collect();
    folders.reverse();
    while let Some(path) = folders.pop() {
        if path.is_dir() {
            folders.extend(entries(&path).into_iter().rev());
            continue;
        }
        let place = path.strip_prefix(&demo).unwrap().to_str().unwrap();
        writeln!(samples, "({place:?}, include_bytes!({path:?})),").unwrap();
    }

    let code = format!(
        "const APP: &[(&str, &str, &[u8])] = &[{app}];
         const SITE: &[(&str, &str, &[u8])] = &[{site}];"
    );
    let out = env::var("OUT_DIR").unwrap();
    fs::write(Path::new(&out).join("files.rs"), code).unwrap();
    fs::write(Path::new(&out).join("samples.rs"), format!("&[{samples}]")).unwrap();
    for folder in ["web/dist", "web/icons", "web/site", "demo"] {
        println!("cargo::rerun-if-changed=../../{folder}");
    }
}

fn add(table: &mut String, address: &str, kind: &str, path: &Path) {
    println!("cargo::rerun-if-changed={}", path.display());
    writeln!(table, "({address:?}, {kind:?}, include_bytes!({path:?})),").unwrap();
}

/// Nothing for what no browser asks for, for example a licence.
fn kind(path: &Path) -> Option<&'static str> {
    Some(match path.extension()?.to_str()? {
        "html" => "text/html",
        "css" => "text/css",
        "js" => "text/javascript",
        "woff2" => "font/woff2",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "ico" => ICON,
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "webmanifest" => "application/manifest+json",
        _ => return None,
    })
}

fn name(path: &Path) -> &str {
    path.file_name().unwrap().to_str().unwrap()
}

fn files(folder: &Path) -> Vec<PathBuf> {
    let entries = entries(folder).into_iter();
    entries.filter(|path| path.is_file()).collect()
}

/// By name. None if there is no such folder.
fn entries(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    entries.retain(|path| !name(path).starts_with('.'));
    entries.sort();
    entries
}
