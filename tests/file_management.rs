use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const WBASH: &str = env!("CARGO_BIN_EXE_wbash-test-driver");

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "wbash-file-test-{}-{}-{}",
            std::process::id(),
            timestamp.as_nanos(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn entry(&self, command: &str) -> PathBuf {
        let path = self
            .path()
            .join(format!("{command}{}", std::env::consts::EXE_SUFFIX));
        fs::copy(env!("CARGO_BIN_EXE_wbash"), &path).unwrap();
        path
    }

    fn shell(&self, source: &str) -> std::process::Output {
        Command::new(WBASH)
            .current_dir(self.path())
            .args(["-c", source])
            .output()
            .unwrap()
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct WorkspaceFile(PathBuf);

impl Drop for WorkspaceFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn touch_mkdir_and_rmdir_follow_confirmed_options() {
    let directory = TestDirectory::new();
    let created = directory.shell(r#"touch "new file"; mkdir -p "one/two"; rmdir "one/two""#);
    assert!(created.status.success(), "{created:?}");
    assert!(directory.path().join("new file").is_file());
    assert!(!directory.path().join("one/two").exists());

    fs::write(directory.path().join("kept"), b"data").unwrap();
    let no_create = directory.shell(r#"touch -c missing"#);
    assert!(no_create.status.success(), "{no_create:?}");
    assert!(!directory.path().join("missing").exists());

    let occupied = directory.shell(r#"rmdir "occupied""#);
    assert!(!occupied.status.success());
    assert!(!occupied.stderr.is_empty());
}

#[test]
fn ls_lists_hidden_files_and_metadata_fields() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join(".hidden"), b"x").unwrap();
    fs::write(directory.path().join("visible"), b"payload").unwrap();

    let listing = directory.shell(r#"ls -a -l"#);
    assert!(listing.status.success(), "{listing:?}");
    let text = String::from_utf8(listing.stdout).unwrap();
    assert!(text.contains(".hidden"));
    assert!(text.contains("visible"));
    assert!(text.contains("7"));
}

#[test]
fn recursive_copy_rejects_descendants_and_overwrites_regular_files() {
    let directory = TestDirectory::new();
    fs::create_dir_all(directory.path().join("source/sub")).unwrap();
    fs::write(directory.path().join("source/sub/data"), b"copied").unwrap();
    let copied = directory.shell(r#"cp -r source copied"#);
    assert!(copied.status.success(), "{copied:?}");
    assert_eq!(
        fs::read(directory.path().join("copied/sub/data")).unwrap(),
        b"copied"
    );

    fs::write(directory.path().join("destination-file"), b"old").unwrap();
    let overwrite = directory.shell(r#"cp source/sub/data destination-file"#);
    assert!(overwrite.status.success(), "{overwrite:?}");
    assert_eq!(
        fs::read(directory.path().join("destination-file")).unwrap(),
        b"copied"
    );

    let nested = directory.shell(r#"cp -r source source/sub/inside"#);
    assert!(!nested.status.success());
    assert!(String::from_utf8_lossy(&nested.stderr).contains("cannot copy"));
    assert!(!directory.path().join("source/sub/inside").exists());
}

#[test]
fn move_and_remove_preserve_expected_side_effects() {
    let directory = TestDirectory::new();
    fs::create_dir_all(directory.path().join("tree/child")).unwrap();
    fs::write(directory.path().join("tree/child/file"), b"content").unwrap();
    fs::write(directory.path().join("before"), b"before").unwrap();
    fs::write(directory.path().join("after"), b"old").unwrap();

    let moved = directory.shell(r#"mv before after"#);
    assert!(moved.status.success(), "{moved:?}");
    assert!(!directory.path().join("before").exists());
    assert_eq!(fs::read(directory.path().join("after")).unwrap(), b"before");

    let removed = directory.shell(r#"rm -r -f tree missing"#);
    assert!(removed.status.success(), "{removed:?}");
    assert!(!directory.path().join("tree").exists());
}

#[test]
fn recursive_remove_unlinks_directory_junction_without_removing_its_target() {
    let directory = TestDirectory::new();
    let target = directory.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep"), b"safe").unwrap();
    let junction = directory.path().join("junction");

    #[cfg(windows)]
    let created = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .output()
        .map(|result| result.status.success())
        .unwrap_or(false);
    #[cfg(not(windows))]
    let created = std::os::unix::fs::symlink(&target, &junction).is_ok();
    if !created {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let metadata = fs::symlink_metadata(&junction).unwrap();
        assert_ne!(
            metadata.file_attributes() & 0x400,
            0,
            "fixture must be a reparse point"
        );
        assert_ne!(
            metadata.file_attributes() & 0x10,
            0,
            "fixture must be a directory"
        );
    }

    let removed = directory.shell(r#"rm -r junction"#);
    assert!(removed.status.success(), "{removed:?}");
    assert!(!junction.exists());
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"safe");
}

#[test]
fn copy_and_move_reject_hardlink_self_targets() {
    let directory = TestDirectory::new();
    let source = directory.path().join("source");
    let hardlink = directory.path().join("hardlink");
    fs::write(&source, b"same file").unwrap();
    fs::hard_link(&source, &hardlink).unwrap();

    let copied = directory.shell(r#"cp source hardlink"#);
    assert!(!copied.status.success());
    assert!(String::from_utf8_lossy(&copied.stderr).contains("same file"));
    assert_eq!(fs::read(&source).unwrap(), b"same file");

    let moved = directory.shell(r#"mv source hardlink"#);
    assert!(!moved.status.success());
    assert!(String::from_utf8_lossy(&moved.stderr).contains("same file"));
    assert_eq!(fs::read(&source).unwrap(), b"same file");
}

#[test]
fn remove_clears_dos_readonly_before_unlinking() {
    let directory = TestDirectory::new();
    let readonly = directory.path().join("readonly");
    fs::write(&readonly, b"read only").unwrap();
    let mut permissions = fs::metadata(&readonly).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&readonly, permissions).unwrap();

    let removed = directory.shell(r#"rm -f readonly"#);
    assert!(removed.status.success(), "{removed:?}");
    assert!(!readonly.exists());
}

#[test]
fn copied_standalone_entry_uses_the_same_file_management_implementation() {
    let directory = TestDirectory::new();
    let standalone = Command::new(directory.entry("mkdir"))
        .current_dir(directory.path())
        .args(["-p", "standalone/child"])
        .output()
        .unwrap();
    assert!(standalone.status.success(), "{standalone:?}");
    assert!(directory.path().join("standalone/child").is_dir());
}

#[test]
fn all_file_management_standalone_aliases_dispatch_to_their_commands() {
    let directory = TestDirectory::new();

    let touch = Command::new(directory.entry("touch"))
        .current_dir(directory.path())
        .arg("created")
        .output()
        .unwrap();
    assert!(touch.status.success(), "{touch:?}");

    let mkdir = Command::new(directory.entry("mkdir"))
        .current_dir(directory.path())
        .args(["-p", "nested/empty"])
        .output()
        .unwrap();
    assert!(mkdir.status.success(), "{mkdir:?}");

    let ls = Command::new(directory.entry("ls"))
        .current_dir(directory.path())
        .args(["-a", "-l"])
        .output()
        .unwrap();
    assert!(ls.status.success(), "{ls:?}");
    assert!(String::from_utf8_lossy(&ls.stdout).contains("created"));

    fs::write(directory.path().join("source"), b"copy").unwrap();
    let cp = Command::new(directory.entry("cp"))
        .current_dir(directory.path())
        .args(["source", "copy"])
        .output()
        .unwrap();
    assert!(cp.status.success(), "{cp:?}");
    assert_eq!(fs::read(directory.path().join("copy")).unwrap(), b"copy");

    let mv = Command::new(directory.entry("mv"))
        .current_dir(directory.path())
        .args(["copy", "moved"])
        .output()
        .unwrap();
    assert!(mv.status.success(), "{mv:?}");
    assert!(!directory.path().join("copy").exists());

    let rmdir = Command::new(directory.entry("rmdir"))
        .current_dir(directory.path())
        .arg("nested/empty")
        .output()
        .unwrap();
    assert!(rmdir.status.success(), "{rmdir:?}");

    let rm = Command::new(directory.entry("rm"))
        .current_dir(directory.path())
        .arg("moved")
        .output()
        .unwrap();
    assert!(rm.status.success(), "{rm:?}");
    assert!(!directory.path().join("moved").exists());
}

#[cfg(windows)]
#[test]
fn cross_volume_move_copies_before_removing_the_source() {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let workspace = std::env::current_dir().unwrap();
    let temporary = std::env::temp_dir();
    let workspace_drive = workspace
        .to_string_lossy()
        .chars()
        .next()
        .unwrap_or_default();
    let temporary_drive = temporary
        .to_string_lossy()
        .chars()
        .next()
        .unwrap_or_default();
    if !workspace_drive.eq_ignore_ascii_case(&'D')
        || !temporary_drive.eq_ignore_ascii_case(&'C')
        || workspace_drive.eq_ignore_ascii_case(&temporary_drive)
    {
        return;
    }

    let fixture_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let source = workspace.join(format!(
        ".wbash-cross-volume-{}-{fixture_id}",
        std::process::id()
    ));
    let source = WorkspaceFile(source);
    let destination_dir = TestDirectory::new();
    let destination = destination_dir.path().join("moved");
    fs::write(&source.0, b"cross-volume contents").unwrap();

    let moved = Command::new(destination_dir.entry("mv"))
        .current_dir(&workspace)
        .arg(&source.0)
        .arg(&destination)
        .output()
        .unwrap();
    assert!(moved.status.success(), "{moved:?}");
    assert!(!source.0.exists());
    assert_eq!(fs::read(destination).unwrap(), b"cross-volume contents");
}
