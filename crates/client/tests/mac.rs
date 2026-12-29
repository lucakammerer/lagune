//! What is different on a Mac: its disks, and the programs that sync some of its folders already.
#![cfg(target_os = "macos")]

use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    io::{self, ErrorKind, Read},
    os::unix::{
        fs::{MetadataExt, symlink},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::Duration,
};

use client::{Folder, Reason};
use engine::{Content, FileId, Op, Synced, Tree};
use rustix::fs::{XattrFlags, setxattr};

fn empty(path: PathBuf) -> PathBuf {
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn folder(name: &str) -> PathBuf {
    empty(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name))
}

fn scan(folder: &mut Folder) -> io::Result<()> {
    let mut last = folder.local().iter().map(|(id, _)| id.0).max();
    folder.scan(&Synced::default(), &Tree::default(), &mut |_| {
        let id = last.map_or(1, |id| id + 1);
        last = Some(id);
        FileId(id)
    })
}

fn names(folder: &Folder) -> BTreeSet<String> {
    let nodes = folder.local().iter();
    nodes.map(|(_, node)| node.name.clone()).collect()
}

fn hdiutil(arguments: &[&str], path: &Path) {
    let mut command = Command::new("hdiutil");
    let output = command.args(arguments).arg(path).output().unwrap();
    assert!(output.status.success(), "{arguments:?}: {output:?}");
}

/// Tries again as long as the system still uses the disk.
fn detach(path: &Path) -> Output {
    let mut tries = 0;
    loop {
        let mut command = Command::new("hdiutil");
        let output = command.args(["detach", "-force"]).arg(path).output();
        let output = output.unwrap();
        tries += 1;
        let is_busy = String::from_utf8_lossy(&output.stderr).contains("busy");
        if !is_busy || tries == 20 {
            return output;
        }
        thread::sleep(Duration::from_millis(500));
    }
}

/// A disk of its own.
struct Volume {
    image: PathBuf,
    path: PathBuf,
}

impl Volume {
    fn new(name: &str, system: &str) -> Self {
        // Only the owner of a folder can mount something there, and the disk of the other tests may know no
        // owners.
        let folder = empty(env::temp_dir().join(name));
        let volume = Self {
            image: folder.join("image.dmg"),
            path: folder.join("volume"),
        };
        fs::create_dir(&volume.path).unwrap();
        hdiutil(&["create", "-size", "30m", "-fs", system], &volume.image);
        volume.attach();
        volume
    }

    fn attach(&self) {
        let path = self.path.to_str().unwrap();
        hdiutil(&["attach", "-nobrowse", "-mountpoint", path], &self.image);
    }

    fn detach(&self) {
        let output = detach(&self.path);
        assert!(output.status.success(), "{output:?}");
    }

    fn synced(&self) -> PathBuf {
        empty(self.path.join("synced"))
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        // It fails if the test has done that already.
        detach(&self.path);
        let _ = fs::remove_dir_all(self.path.parent().unwrap());
    }
}

/// Unless the whole disk goes back to an older state. When a file was created is not enough to recognise it,
/// because programs can set that.
#[test]
fn a_disk_never_uses_the_number_of_a_file_again() {
    let volume = Volume::new("lagune-numbers", "APFS");
    let mut last = 0;
    for _ in 0..3 {
        for number in 0..5000 {
            let path = volume.path.join("file");
            let inode = File::create(&path).unwrap().metadata().unwrap().ino();
            assert!(inode > last, "{inode} after {last}, file {number}");
            last = inode;
            fs::remove_file(path).unwrap();
        }
        volume.detach();
        volume.attach();
    }
}

#[test]
fn only_apfs_is_synced() {
    for system in ["HFS+", "ExFAT"] {
        let volume = Volume::new("lagune-other-disk", system);
        let error = Folder::open(&volume.synced()).err().expect(system);
        assert_eq!(error.kind(), ErrorKind::Unsupported, "{system}: {error}");
        assert!(error.to_string().contains("APFS"), "{error}");
    }
}

/// Otherwise everything would look deleted.
#[test]
fn a_disk_that_is_taken_out_does_not_look_empty() {
    let volume = Volume::new("lagune-taken-out", "APFS");
    let path = volume.synced();
    fs::write(path.join("a"), "a").unwrap();
    let mut folder = Folder::open(&path).unwrap();
    scan(&mut folder).unwrap();
    volume.detach();
    for _ in 0..2 {
        scan(&mut folder).unwrap_err();
        assert!(names(&folder).contains("a"));
    }
    // The place where it was is an empty folder now.
    fs::create_dir(&path).unwrap();
    scan(&mut folder).unwrap_err();
    assert!(names(&folder).contains("a"));
}

#[test]
fn a_full_disk_changes_nothing() {
    let volume = Volume::new("lagune-full", "APFS");
    let path = volume.synced();
    fs::write(path.join("a"), "old").unwrap();
    let mut folder = Folder::open(&path).unwrap();
    scan(&mut folder).unwrap();
    let id = folder.local().iter().next().unwrap().0;
    let content = |bytes: &[u8]| Content(blake3::hash(bytes).into());
    let edit = |bytes: &[u8]| Op::Edit {
        id,
        content: content(bytes),
    };
    let mut large = io::repeat(1).take(100 << 20);
    let error = folder.apply(&edit(b"large"), &mut large).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::StorageFull, "{error}");
    assert_eq!(fs::read_to_string(path.join("a")).unwrap(), "old");
    scan(&mut folder).unwrap();
    assert_eq!(names(&folder), BTreeSet::from(["a".into()]));
    assert!(folder.apply(&edit(b"new"), &mut &b"new"[..]).unwrap());
    assert_eq!(fs::read_to_string(path.join("a")).unwrap(), "new");
}

/// Two programs would undo what the other one does, and reading what is only in the cloud would download it.
#[test]
fn a_folder_that_another_program_syncs_is_refused() {
    let home = folder("other-programs");
    let open = |path: &str| {
        let path = home.join(path);
        fs::create_dir_all(&path).unwrap();
        Folder::open(&path)
    };
    let refuse = |path: &str, program: &str| {
        let error = open(path).err().expect(path).to_string();
        assert!(error.contains(program), "{path}: {error}");
    };
    refuse("Library/Mobile Documents/com~apple~CloudDocs/a", "iCloud");
    refuse("Library/CloudStorage/OneDrive/a", "a cloud program");
    for (name, file, program) in [
        ("nextcloud", ".sync_0123456789ab.db", "Nextcloud"),
        ("nextcloud-old", "._sync_0123456789ab.db", "Nextcloud"),
        ("nextcloud-log", ".nextcloudsync.log", "Nextcloud"),
        ("dropbox", ".dropbox", "Dropbox"),
    ] {
        fs::create_dir_all(home.join(name)).unwrap();
        fs::write(home.join(name).join(file), "").unwrap();
        refuse(name, program);
        refuse(&format!("{name}/a/b"), program);
    }
    let desktop = home.join("Desktop");
    fs::create_dir(&desktop).unwrap();
    let flags = XattrFlags::empty();
    setxattr(&desktop, "com.apple.icloud.desktop", b"1", flags).unwrap();
    refuse("Desktop/a", "iCloud");
    // The settings of Dropbox are in the home folder of everybody who has it.
    fs::create_dir(home.join(".dropbox")).unwrap();
    open("Documents").unwrap();
}

#[test]
fn what_is_no_file_is_left_out() {
    let path = folder("no-files");
    let mut folder = Folder::open(&path).unwrap();
    symlink("nowhere", path.join("link")).unwrap();
    let _socket = UnixListener::bind(path.join("socket")).unwrap();
    let pipe = Command::new("mkfifo").arg(path.join("pipe")).status();
    assert!(pipe.unwrap().success());
    scan(&mut folder).unwrap();
    let left_out = folder.left_out().iter();
    let name = |id| folder.local().get(id).unwrap().name.clone();
    let left_out: BTreeSet<_> = left_out
        .map(|(id, reason)| (name(*id), reason.to_string()))
        .collect();
    let expected = [
        ("link", Reason::Link),
        ("pipe", Reason::Special),
        ("socket", Reason::Special),
    ];
    let expected = expected.map(|(name, reason)| (name.into(), reason.to_string()));
    assert_eq!(left_out, BTreeSet::from(expected));
}

/// Such a file is only there for a moment, unless the process was killed then.
#[test]
fn what_a_killed_process_left_to_flush_the_events_goes_away() {
    let path = folder("old-marker");
    let mut folder = Folder::open(&path).unwrap();
    let marker = path.join(".cloud-unfinished/flush-7");
    fs::write(&marker, "").unwrap();
    scan(&mut folder).unwrap();
    assert!(!marker.exists());
    assert_eq!(names(&folder), BTreeSet::new());
}

/// The disk finds `X` as `x` too, so it could look like one more name.
#[test]
fn one_name_of_a_hard_link_can_get_another_spelling() {
    let path = folder("spelling");
    fs::write(path.join("x"), "x").unwrap();
    fs::hard_link(path.join("x"), path.join("y")).unwrap();
    let mut folder = Folder::open(&path).unwrap();
    scan(&mut folder).unwrap();
    let id = |folder: &Folder, name: &str| folder.local().at(FileId::ROOT, name);
    let before = id(&folder, "y");
    fs::rename(path.join("x"), path.join("X")).unwrap();
    scan(&mut folder).unwrap();
    assert_eq!(names(&folder), BTreeSet::from(["X".into(), "y".into()]));
    assert_eq!(id(&folder, "y"), before);
}
