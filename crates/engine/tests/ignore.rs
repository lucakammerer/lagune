//! Real Git decides what is right: the files that `git ls-files` lists as tracked or untracked are
//! the ones to sync.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use engine::{IgnoreFiles, Rules, Tracked};
use proptest::{prelude::*, test_runner::FileFailurePersistence};

/// An empty folder for one test.
fn empty_folder(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// Runs Git without the settings of whoever runs the tests. Returns the paths it lists.
fn git(folder: &Path, args: &[&str]) -> BTreeSet<String> {
    let mut command = Command::new("git");
    for name in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"] {
        command.env_remove(name);
    }
    let output = command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", env!("CARGO_TARGET_TMPDIR"))
        .env("XDG_CONFIG_HOME", env!("CARGO_TARGET_TMPDIR"))
        .current_dir(folder)
        .args(args)
        .output()
        .expect("git runs");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {errors}");
    let paths = String::from_utf8(output.stdout).unwrap();
    paths.split_terminator('\0').map(String::from).collect()
}

fn write(folder: &Path, path: &str, bytes: &str) {
    let path = folder.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// All files below `folder` that are not ignored, with their paths from there.
fn synced(folder: &Path) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    walk(folder, "", None, &mut found);
    found
}

fn walk(folder: &Path, path: &str, above: Option<(&Rules, &str)>, found: &mut BTreeSet<String>) {
    let read = |name| fs::read(folder.join(name)).unwrap_or_default();
    let tracked = || match fs::read(folder.join(".git/index")) {
        Ok(index) => Tracked::parse(&index).expect("the index is readable"),
        Err(_) => Tracked::default(),
    };
    let files = IgnoreFiles {
        gitignore: &read(".gitignore"),
        cloudignore: &read(".cloudignore"),
        laguneignore: &read(".laguneignore"),
        repository: folder.join(".git").exists().then(tracked),
    };
    let rules = match above {
        Some((above, name)) => above.enter(name, files),
        None => Rules::new(files),
    };
    for entry in fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let is_folder = entry.file_type().unwrap().is_dir();
        if rules.is_ignored(&name, is_folder) {
            continue;
        }
        if is_folder {
            let path = format!("{path}{name}/");
            walk(&entry.path(), &path, Some((&rules, &name)), found);
        } else {
            found.insert(format!("{path}{name}"));
        }
    }
}

const SOURCES: [&str; 4] = ["ls-files", "-zco", "--exclude-standard", "--deduplicate"];

fn paths(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|path| path.to_string()).collect()
}

/// The files that somebody added although a rule matches them are part of the project, and would be
/// missing on other devices without a word. What is new beside them is still ignored.
#[test]
fn a_repository_syncs_tracked_and_untracked_files_only() {
    // Version 4 leaves out what a path shares with the one before.
    let long = &format!("src/{}.js", "a".repeat(200));
    let formats = [
        ("sha1", "2"),
        ("sha1", "4"),
        ("sha256", "2"),
        ("sha256", "4"),
    ];
    for (hash, version) in formats {
        let folder = empty_folder("repository");
        git(&folder, &["init", "-q", "--object-format", hash]);
        git(&folder, &["config", "index.version", version]);
        write(&folder, ".gitignore", "node_modules/\n*.log\n/dist\n");
        write(&folder, "web/.gitignore", "\u{feff}!keep.log\r\n");
        for path in [
            "src/main.js",
            long,
            "node_modules/left-pad/index.js",
            "node_modules/patched/index.js",
            "node_modules/patched/new.js",
            "web/node_modules/x.js",
            "web/keep.log",
            "web/dist/x.js",
            "debug.log",
            "dist/bundle.js",
            "dist/new.js",
        ] {
            write(&folder, path, "");
        }
        git(
            &folder,
            &[
                "add",
                "-f",
                "src",
                "dist/bundle.js",
                "node_modules/patched/index.js",
            ],
        );
        // This one needs the longer entries of version 3.
        write(&folder, "src/later.js", "");
        git(&folder, &["add", "--intent-to-add", "src/later.js"]);
        write(&folder, "src/untracked.js", "");
        let expected = paths(&[
            ".gitignore",
            "dist/bundle.js",
            "node_modules/patched/index.js",
            long,
            "src/later.js",
            "src/main.js",
            "src/untracked.js",
            "web/.gitignore",
            "web/dist/x.js",
            "web/keep.log",
        ]);
        assert_eq!(git(&folder, &SOURCES), expected);
        assert_eq!(synced(&folder), expected, "{hash}, version {version}");
    }
}

/// The rules of the outer repository end where the inner one starts, even if its folder is ignored
/// but tracked, as a submodule can be.
#[test]
fn a_repository_in_another_one_has_its_own_rules() {
    let folder = empty_folder("nested");
    let inner = folder.join("lib/inner");
    for repository in [&folder, &inner] {
        fs::create_dir_all(repository).unwrap();
        git(repository, &["init", "-q"]);
    }
    write(&folder, ".gitignore", "*.log\nlib/\n");
    write(&inner, ".gitignore", "*.tmp\n");
    for name in ["a.log", "a.tmp", "a.c"] {
        write(&folder, name, "");
        write(&inner, name, "");
    }
    let identity = ["-c", "user.name=x", "-c", "user.email=x"];
    let commit = ["commit", "-q", "--allow-empty", "-m", "x"];
    git(&inner, &[&identity[..], &commit].concat());
    git(&folder, &["add", "-f", "lib/inner"]);

    assert_eq!(
        git(&inner, &SOURCES),
        paths(&[".gitignore", "a.c", "a.log"])
    );
    let expected = [
        ".gitignore",
        "a.c",
        "a.tmp",
        "lib/inner/.gitignore",
        "lib/inner/a.c",
        "lib/inner/a.log",
    ];
    assert_eq!(synced(&folder), paths(&expected));
}

/// Other devices get no `.git` folder. If the rules did not count there, installing the
/// dependencies would send all of them to the server.
#[test]
fn gitignore_counts_without_a_repository() {
    let folder = empty_folder("no_repository");
    write(&folder, "project/.gitignore", "node_modules\n");
    write(&folder, "project/node_modules/x.js", "");
    write(&folder, "project/x.js", "");
    let expected = paths(&["project/.gitignore", "project/x.js"]);
    assert_eq!(synced(&folder), expected);
}

/// It is about this program only, so it knows better than any `.gitignore`, wherever that is, and
/// than what Git tracks.
#[test]
fn laguneignore_has_the_last_word() {
    let folder = empty_folder("laguneignore");
    git(&folder, &["init", "-q"]);
    write(&folder, ".laguneignore", "!.env\n*.iso\n");
    write(&folder, ".gitignore", "*.tmp\n");
    write(&folder, "sub/.gitignore", ".env\n!big.iso\n");
    for path in ["sub/.env", "sub/big.iso", "sub/x.tmp", "sub/x"] {
        write(&folder, path, "");
    }
    git(&folder, &["add", "-f", "sub/big.iso"]);
    let expected = [
        ".gitignore",
        ".laguneignore",
        "sub/.env",
        "sub/.gitignore",
        "sub/x",
    ];
    assert_eq!(synced(&folder), paths(&expected));
}

/// The folder is only entered for the files in it that Git tracks. `.laguneignore` decides about these
/// too, but cannot bring back the others.
#[test]
fn laguneignore_counts_in_a_folder_that_git_ignores() {
    let folder = empty_folder("laguneignore_in_ignored");
    git(&folder, &["init", "-q"]);
    write(&folder, ".laguneignore", "*.iso\n!keep.iso\n!new.js\n");
    write(&folder, ".gitignore", "dist/\n");
    let tracked = ["dist/big.iso", "dist/bundle.js", "dist/keep.iso"];
    for path in tracked.into_iter().chain(["dist/new.js"]) {
        write(&folder, path, "");
    }
    git(&folder, &[&["add", "-f"], &tracked[..]].concat());
    let expected = [
        ".gitignore",
        ".laguneignore",
        "dist/bundle.js",
        "dist/keep.iso",
    ];
    assert_eq!(synced(&folder), paths(&expected));
}

/// That is what `.laguneignore` was called before, so folders have it. In one folder `.laguneignore`
/// decides last. The rules of an inner folder still come before those of the outer ones, whatever the
/// name of their file.
#[test]
fn cloudignore_still_counts() {
    let folder = empty_folder("cloudignore");
    write(&folder, ".cloudignore", "*.iso\n*.log\n!x.tmp\n");
    write(&folder, ".laguneignore", "!keep.iso\n*.tmp\n");
    write(&folder, "sub/.cloudignore", "!in.log\n");
    for path in ["big.iso", "keep.iso", "x.log", "x.tmp", "sub/in.log"] {
        write(&folder, path, "");
    }
    let expected = [
        ".cloudignore",
        ".laguneignore",
        "keep.iso",
        "sub/.cloudignore",
        "sub/in.log",
    ];
    assert_eq!(synced(&folder), paths(&expected));
}

/// A guess would leave out tracked files without a word.
#[test]
fn an_index_that_cannot_be_read_is_an_error() {
    let folder = empty_folder("index");
    git(&folder, &["init", "-q"]);
    write(&folder, "a", "");
    write(&folder, "b", "");
    git(&folder, &["add", "a", "b"]);
    let index = fs::read(folder.join(".git/index")).unwrap();
    assert!(Tracked::parse(&index).is_some());
    // The last 20 bytes are a checksum.
    for len in 0..index.len() - 20 {
        assert!(Tracked::parse(&index[..len]).is_none(), "{len} bytes");
    }
    // Extensions with a small letter are not optional. This one says that the rest is elsewhere.
    for (name, is_readable) in [("TREE", true), ("link", false)] {
        let index = [b"DIRC\0\0\0\x02\0\0\0\0", name.as_bytes(), &[0; 4 + 20]].concat();
        assert_eq!(Tracked::parse(&index).is_some(), is_readable, "{name}");
    }
    git(&folder, &["update-index", "--split-index"]);
    let index = fs::read(folder.join(".git/index")).unwrap();
    assert!(Tracked::parse(&index).is_none());
}

/// The index of a sparse checkout names only the folders that are left out. If something in one of
/// them is on the disk anyway, it may be tracked, so no rule may leave it out.
#[test]
fn files_in_a_folder_left_out_of_a_sparse_checkout_count_as_tracked() {
    let folder = empty_folder("sparse");
    git(&folder, &["init", "-q"]);
    write(&folder, ".gitignore", "*.log\n");
    for path in ["in/a", "out/a.log", "out/deep/b.log"] {
        write(&folder, path, "");
    }
    git(&folder, &["add", "-f", "."]);
    let identity = ["-c", "user.name=x", "-c", "user.email=x"];
    git(&folder, &[&identity[..], &["commit", "-qm", "x"]].concat());
    let sparse = ["sparse-checkout", "set", "--cone", "--sparse-index", "in"];
    git(&folder, &sparse);
    let index = fs::read(folder.join(".git/index")).unwrap();
    assert!(index.windows(4).any(|name| name == b"sdir"));
    assert_eq!(synced(&folder), paths(&[".gitignore", "in/a"]));

    write(&folder, "in/new.log", "");
    write(&folder, "out/a.log", "changed");
    write(&folder, "out/deep/b.log", "changed");
    // First ours, because Git may write the index anew.
    let found = synced(&folder);
    let expected = paths(&[".gitignore", "in/a", "out/a.log", "out/deep/b.log"]);
    assert_eq!(found, expected);
    assert_eq!(git(&folder, &SOURCES), expected);
}

/// Whoever starts a repository in a folder of another one can still have files there that the outer one
/// tracks.
#[test]
fn what_the_outer_repository_tracks_counts_in_the_inner_one() {
    let folder = empty_folder("tracked_outside");
    let inner = folder.join("sub");
    git(&folder, &["init", "-q"]);
    for path in ["sub/a.log", "sub/out/b", "sub/c"] {
        write(&folder, path, "");
    }
    git(&folder, &["add", "."]);
    git(&inner, &["init", "-q"]);
    write(&inner, ".gitignore", "*.log\nout/\n");
    write(&inner, "new.log", "");
    write(&inner, "out/new", "");
    let expected = paths(&["sub/.gitignore", "sub/a.log", "sub/c", "sub/out/b"]);
    assert_eq!(git(&folder, &SOURCES), expected);
    assert_eq!(synced(&folder), expected);
}

/// The random rules below have only a few brackets and names.
#[test]
fn brackets_match_the_same_bytes_as_in_git() {
    let folder = empty_folder("brackets");
    git(&folder, &["init", "-q"]);
    let classes = [
        "alnum", "alpha", "blank", "cntrl", "digit", "graph", "lower", "print", "punct", "space",
        "upper", "xdigit",
    ];
    let mut patterns: Vec<_> = classes.map(|class| format!("[[:{class}:]]")).into();
    patterns.extend(["[!-~]", "[+--]", "[\\]-a]", "[]-a]", "[[-\\]]"].map(String::from));
    for (index, pattern) in patterns.iter().enumerate() {
        write(&folder, &format!("{index}/.gitignore"), pattern);
        for byte in (1..=127).filter(|byte| !b"./".contains(byte)) {
            write(&folder, &format!("{index}/{}", char::from(byte)), "");
        }
    }
    assert_eq!(synced(&folder), git(&folder, &SOURCES));
}

/// There the outer one says of everything that it may be tracked, but the inner one knows better.
#[test]
fn a_repository_in_a_folder_left_out_of_a_sparse_checkout_has_its_own_rules() {
    let folder = empty_folder("sparse_outside");
    git(&folder, &["init", "-q"]);
    for path in ["in/a", "out/a"] {
        write(&folder, path, "");
    }
    git(&folder, &["add", "."]);
    let identity = ["-c", "user.name=x", "-c", "user.email=x"];
    git(&folder, &[&identity[..], &["commit", "-qm", "x"]].concat());
    let sparse = ["sparse-checkout", "set", "--cone", "--sparse-index", "in"];
    git(&folder, &sparse);
    let inner = folder.join("out/inner");
    write(&inner, ".gitignore", ".env\n");
    write(&inner, ".env", "password");
    git(&inner, &["init", "-q"]);
    assert_eq!(git(&inner, &SOURCES), paths(&[".gitignore"]));
    assert_eq!(synced(&folder), paths(&["in/a", "out/inner/.gitignore"]));
}

/// Where names do not differ by case, it is the same folder. Git accepts no such path on any system.
#[test]
fn a_git_folder_is_not_synced_in_any_case() {
    let rules = Rules::new(IgnoreFiles {
        laguneignore: b"!.GIT\n",
        ..IgnoreFiles::default()
    });
    for name in [".git", ".GIT", ".Git"] {
        assert!(rules.is_ignored(name, true), "{name}");
        assert!(rules.is_ignored(name, false), "{name}");
    }
    assert!(!rules.is_ignored(".gitx", true));
}

/// Git then reads the rules from its index.
#[test]
#[ignore = "the index has only the hash of the rules, so nobody tells the engine about them"]
fn rules_left_out_of_a_sparse_checkout_still_count() {
    let folder = empty_folder("sparse_rules");
    git(&folder, &["init", "-q"]);
    write(&folder, ".gitignore", ".env\n");
    write(&folder, "src/a", "");
    git(&folder, &["add", "."]);
    let identity = ["-c", "user.name=x", "-c", "user.email=x"];
    git(&folder, &[&identity[..], &["commit", "-qm", "x"]].concat());
    git(&folder, &["sparse-checkout", "set", "--no-cone", "/src/"]);
    assert!(!folder.join(".gitignore").exists());
    write(&folder, ".env", "password");
    write(&folder, "src/.env", "password");
    let found = synced(&folder);
    let listed = git(&folder, &SOURCES);
    assert!(!listed.contains(".env") && !listed.contains("src/.env"));
    assert_eq!(found, paths(&["src/a"]));
}

/// Programs on macOS write names in the long form and rules in the short one. Git there treats them
/// as the same.
#[test]
#[ignore = "the engine compares bytes"]
fn both_unicode_forms_of_a_name_are_the_same() {
    let rules = Rules::new(IgnoreFiles {
        gitignore: "Passw\u{f6}rter.txt\n".as_bytes(),
        ..IgnoreFiles::default()
    });
    assert!(rules.is_ignored("Passw\u{f6}rter.txt", false));
    assert!(rules.is_ignored("Passwo\u{308}rter.txt", false));
}

/// Git 2.52 changed what two stars mean there. Whatever version somebody has, nothing is sent that it
/// ignores.
#[test]
fn two_stars_after_a_name_ignore_what_any_version_of_git_ignores() {
    let folder = empty_folder("two_stars");
    git(&folder, &["init", "-q"]);
    write(&folder, "ignored/.gitignore", "a**/b\n");
    write(&folder, "negated/.gitignore", "ab\nb\n!a**/b\n");
    for path in ["ab", "ax/b", "ax/y/b", "c"] {
        write(&folder, &format!("ignored/{path}"), "");
        write(&folder, &format!("negated/{path}"), "");
    }
    let expected = paths(&[
        "ignored/.gitignore",
        "ignored/c",
        "negated/.gitignore",
        "negated/ax/b",
        "negated/c",
    ]);
    assert_eq!(synced(&folder), expected);
    assert!(expected.is_subset(&git(&folder, &SOURCES)));
}

/// Matching must not take forever, however many ways there are to do it.
#[test]
fn many_stars_are_fast() {
    let gitignore = format!("{}b\n{}b\n", "*a".repeat(50), "**/a*".repeat(50));
    let rules = Rules::new(IgnoreFiles {
        gitignore: gitignore.as_bytes(),
        ..IgnoreFiles::default()
    });
    assert!(!rules.is_ignored(&"a".repeat(250), false));
}

/// Lines that hardly anybody writes, but every part of the syntax, valid or not.
fn line() -> impl Strategy<Value = String> {
    let part = prop::sample::select(vec![
        "a",
        "b",
        "a",
        "b",
        "é",
        " ",
        "-",
        "]",
        "!",
        "#",
        "/",
        "/",
        "/",
        "*",
        "*",
        "**",
        "**/",
        "/**",
        "?",
        "\\",
        "\\a",
        "\\*",
        "\\ ",
        "[ab]",
        "[!a]",
        "[^b]",
        "[a-b]",
        "[]a]",
        "[a\\]]",
        "[a-]",
        "[b-a]",
        "[\\a-\\b]",
        "[[:alpha:]]",
        "[![:alpha:]]",
        "[[:digit:]-b]",
        "[a[:digit:]-b]",
        "[[:x:]]",
        "[[:a]",
        "[",
        "[/]",
        "\r",
        "\0",
        "\t",
    ]);
    let start = prop::sample::select(vec![
        "", "", "", "!", "/", "**/", "#", "\\!", "\\#", "\u{feff}",
    ]);
    (start, prop::collection::vec(part, 0..5))
        .prop_map(|(start, parts)| start.to_owned() + &parts.concat())
        .prop_filter("depends on the version of Git", |line| {
            !has_two_stars_after_a_name(line)
        })
}

/// See `two_stars_after_a_name_ignore_what_any_version_of_git_ignores`.
fn has_two_stars_after_a_name(line: &str) -> bool {
    let line = line.strip_prefix('!').unwrap_or(line);
    let start = line.split(['*', '?', '[', '\\']).next().unwrap();
    line[start.len()..].starts_with("**") && !start.is_empty() && !start.ends_with('/')
}

fn rules() -> impl Strategy<Value = String> {
    (prop::collection::vec(line(), 0..4), any::<bool>())
        .prop_map(|(lines, ends)| lines.join("\n") + if ends { "\n" } else { "" })
}

const NAMES: [&str; 12] = [
    "a", "b", "ab", "aab", "a b", "a ", "é", "!a", "#a", "a]", "*", "-",
];

/// Folders that each have their own rules, further rules in the folder `a`, and tracked files.
/// Many at once, because starting Git takes the most time.
fn folders() -> impl Strategy<Value = Vec<(String, String, Vec<String>)>> {
    let name = || prop::sample::select(NAMES.to_vec());
    let tracked = (name(), name()).prop_map(|(folder, name)| format!("{folder}/x/{name}"));
    let folder = (rules(), rules(), prop::collection::vec(tracked, 0..2));
    prop::collection::vec(folder, 40)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        max_shrink_iters: 200,
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("regressions"))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn ignores_what_git_ignores(folders in folders()) {
        let root = empty_folder("random");
        git(&root, &["init", "-q"]);
        let mut add = vec!["add".to_string(), "-f".into(), "--".into()];
        for (index, (outer, inner, tracked)) in folders.iter().enumerate() {
            let folder = root.join(index.to_string());
            for name in NAMES {
                write(&folder, &format!("{name}/x/{name}"), "");
                write(&folder, &format!("{name}/{name}"), "");
                write(&folder, &format!("x/{name}"), "");
            }
            write(&folder, ".gitignore", outer);
            write(&folder, "a/.gitignore", inner);
            for path in tracked {
                write(&folder, path, "");
                add.push(format!(":(literal){index}/{path}"));
            }
        }
        if add.len() > 3 {
            git(&root, &add.iter().map(String::as_str).collect::<Vec<_>>());
        }
        let (found, expected) = (synced(&root), git(&root, &SOURCES));
        if let Some(path) = found.symmetric_difference(&expected).next() {
            let index: usize = path.split('/').next().unwrap().parse().unwrap();
            let is_synced = found.contains(path);
            prop_assert!(false, "{path:?}, synced: {is_synced}, rules: {:?}", folders[index]);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 200,
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("regressions"))),
        ..ProptestConfig::default()
    })]

    /// Git has no such file, but its rules on the command line also decide before every `.gitignore`.
    /// The simulator cannot judge this, because it asks the engine what is ignored.
    #[test]
    fn laguneignore_decides_like_rules_on_the_command_line(
        lines in prop::collection::vec(line(), 0..4),
        outer in rules(),
        inner in rules(),
    ) {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("command_line");
        if !folder.exists() {
            fs::create_dir_all(&folder).unwrap();
            git(&folder, &["init", "-q"]);
            for name in NAMES {
                write(&folder, &format!("{name}/x/{name}"), "");
                write(&folder, &format!("{name}/{name}"), "");
                write(&folder, &format!("x/{name}"), "");
            }
        }
        // These are only different in a file.
        let is_plain = |line: &String| {
            let in_file = line.contains(['\0', '\r', '\u{feff}']) || line.ends_with(' ');
            !line.is_empty() && !line.starts_with('#') && !in_file
        };
        let lines: Vec<_> = lines.into_iter().filter(is_plain).collect();
        write(&folder, ".laguneignore", &lines.join("\n"));
        write(&folder, ".gitignore", &outer);
        write(&folder, "a/.gitignore", &inner);
        let mut args = vec!["ls-files", "-zo", "--exclude-per-directory=.gitignore"];
        args.extend(lines.iter().flat_map(|line| ["-x", line]));
        prop_assert_eq!(synced(&folder), git(&folder, &args));
    }
}
