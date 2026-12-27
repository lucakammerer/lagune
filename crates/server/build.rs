//! Lists the files of the website and of the app in `web`, so that a new one needs no code.

use std::{env, fmt::Write, fs, path::Path};

/// Where in `web` a file is, and its address.
const FILES: [(&str, &str); 4] = [
    ("index.html", "/app"),
    ("style.css", "/app/style.css"),
    ("design.css", "/shared/design.css"),
    ("site/index.html", "/"),
];

/// Every file in the first one has its address in the second one.
const FOLDERS: [(&str, &str); 3] = [
    ("dist", "/app/"),
    ("fonts", "/shared/fonts/"),
    ("site", "/site/"),
];

fn main() {
    let manifest = env::var("CARGO_MANIFEST_DIR").unwrap();
    let web = Path::new(&manifest)
        .join("../../web")
        .canonicalize()
        .unwrap();
    let mut table = String::from("&[");
    let mut add = |path: &Path, address: &str| {
        let kind = match path.extension().and_then(|end| end.to_str()) {
            Some("html") => "text/html",
            Some("css") => "text/css",
            Some("js") => "text/javascript",
            Some("woff2") => "font/woff2",
            Some("webp") => "image/webp",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("svg") => "image/svg+xml",
            // For example a licence.
            _ => return,
        };
        writeln!(table, "({address:?}, {kind:?}, include_bytes!({path:?})),").unwrap();
    };
    for (file, address) in FILES {
        println!("cargo::rerun-if-changed=../../web/{file}");
        let path = web.join(file);
        if path.exists() {
            add(&path, address);
        }
    }
    for (folder, address) in FOLDERS {
        println!("cargo::rerun-if-changed=../../web/{folder}");
        let Ok(entries) = fs::read_dir(web.join(folder)) else {
            continue;
        };
        let mut paths: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().unwrap().to_str().unwrap();
            // Those are pages with an address of their own.
            if !name.ends_with(".html") {
                add(&path, &format!("{address}{name}"));
            }
        }
    }
    table.push(']');
    fs::write(
        Path::new(&env::var("OUT_DIR").unwrap()).join("files.rs"),
        table,
    )
    .unwrap();
}
