#[path = "../src/search.rs"]
mod search;

mod files {
    pub fn windows_path(value: &std::ffi::OsStr) -> std::path::PathBuf {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::{OsStrExt, OsStringExt};
            let wide = value
                .encode_wide()
                .map(|character| {
                    if character == u16::from(b'/') {
                        u16::from(b'\\')
                    } else {
                        character
                    }
                })
                .collect::<Vec<_>>();
            std::path::PathBuf::from(std::ffi::OsString::from_wide(&wide))
        }
        #[cfg(not(windows))]
        {
            value.into()
        }
    }
}

fn has_utility(command: &str) -> bool {
    matches!(command, "echo" | "printf" | "cat")
}

mod pipeline {
    pub const BUILTIN_FLAG: &str = "--wbash-run-builtin";
}

mod external {
    pub fn resolve(program: &std::ffi::OsStr) -> std::io::Result<std::path::PathBuf> {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} not found", program.to_string_lossy()),
        ))
    }
}

use std::ffi::OsString;
use std::fs;
use std::io::Cursor;
use std::io::Write;
use std::path::MAIN_SEPARATOR;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const WBASH: &str = env!("CARGO_BIN_EXE_wbash-test-driver");
static PATH_LOCK: Mutex<()> = Mutex::new(());

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "wbash-search-test-{}-{}-{}",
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

    fn find(&self, arguments: &[&str]) -> (i32, Vec<u8>, Vec<u8>) {
        let arguments = arguments.iter().map(OsString::from).collect::<Vec<_>>();
        let mut input = Cursor::new(Vec::<u8>::new());
        let mut output = Vec::new();
        let mut errors = Vec::new();
        let status = search::find(&arguments, &mut input, &mut output, &mut errors);
        (status, output, errors)
    }

    fn xargs(&self, arguments: &[&str], input: &[u8]) -> (i32, Vec<u8>, Vec<u8>) {
        let arguments = arguments.iter().map(OsString::from).collect::<Vec<_>>();
        let mut input = Cursor::new(input);
        let mut output = Vec::new();
        let mut errors = Vec::new();
        let status = search::xargs(&arguments, &mut input, &mut output, &mut errors);
        (status, output, errors)
    }

    fn entry(&self, command: &str) -> PathBuf {
        let path = self
            .path()
            .join(format!("{command}{}", std::env::consts::EXE_SUFFIX));
        fs::copy(env!("CARGO_BIN_EXE_wbash"), &path).unwrap();
        path
    }

    fn argv_probe(&self) -> PathBuf {
        let executable = self.path().join("argv_probe.exe");
        let status = Command::new("rustc")
            .args([
                "--edition=2024",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/argv_probe.rs"),
                "-o",
            ])
            .arg(&executable)
            .status()
            .unwrap();
        assert!(status.success());
        executable
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn find_filters_name_type_and_maximum_depth_with_nul_output() {
    let directory = TestDirectory::new();
    fs::create_dir_all(directory.path().join("tree/sub/deep")).unwrap();
    fs::write(directory.path().join("tree/one.txt"), b"one").unwrap();
    fs::write(directory.path().join("tree/sub/two.txt"), b"two").unwrap();
    fs::write(directory.path().join("tree/sub/deep/three.txt"), b"three").unwrap();
    fs::write(directory.path().join("tree/sub/other.bin"), b"other").unwrap();
    let root = directory.path().join("tree").to_string_lossy().into_owned();

    let (status, output, errors) = directory.find(&[
        &root,
        "-maxdepth",
        "2",
        "-type",
        "f",
        "-name",
        "*.txt",
        "-print0",
    ]);
    assert_eq!(status, 0, "{}", String::from_utf8_lossy(&errors));
    assert!(errors.is_empty());
    let separator = MAIN_SEPARATOR;
    let expected = format!("{root}{separator}one.txt\0{root}{separator}sub{separator}two.txt\0");
    assert_eq!(output, expected.as_bytes());
}

#[test]
fn find_prints_matching_directories_and_supports_question_and_class_patterns() {
    let directory = TestDirectory::new();
    fs::create_dir_all(directory.path().join("samples")).unwrap();
    fs::create_dir(directory.path().join("samples/dir-a")).unwrap();
    fs::create_dir(directory.path().join("samples/dir-b")).unwrap();
    let root = directory
        .path()
        .join("samples")
        .to_string_lossy()
        .into_owned();

    let (status, output, errors) =
        directory.find(&[&root, "-type", "d", "-name", "dir-[a-b]", "-print"]);
    assert_eq!(status, 0, "{}", String::from_utf8_lossy(&errors));
    let separator = MAIN_SEPARATOR;
    assert_eq!(
        output,
        format!("{root}{separator}dir-a\n{root}{separator}dir-b\n").as_bytes()
    );
}

#[test]
fn find_and_tree_do_not_recurse_into_directory_reparse_points() {
    let directory = TestDirectory::new();
    let tree = directory.path().join("tree");
    let target = directory.path().join("target");
    fs::create_dir_all(&tree).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(target.join("hidden.txt"), b"target").unwrap();
    let link = tree.join("junction");

    #[cfg(windows)]
    let created = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .output()
        .map(|result| result.status.success())
        .unwrap_or(false);
    #[cfg(not(windows))]
    let created = std::os::unix::fs::symlink(&target, &link).is_ok();
    if !created {
        return;
    }
    let root = tree.to_string_lossy().into_owned();

    let (status, output, errors) =
        directory.find(&[&root, "-type", "f", "-name", "*.txt", "-print"]);
    assert_eq!(status, 0, "{}", String::from_utf8_lossy(&errors));
    assert!(output.is_empty());
    assert!(target.join("hidden.txt").exists());

    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "tree tree"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let listing = String::from_utf8(result.stdout).unwrap();
    assert!(listing.contains("junction -> "), "{listing}");
    assert!(!listing.contains("hidden.txt"), "{listing}");
}

#[test]
fn find_reports_invalid_options_and_missing_paths_with_distinct_statuses() {
    let directory = TestDirectory::new();
    let (invalid, _, invalid_errors) = directory.find(&["-maxdepth", "bad"]);
    assert_eq!(invalid, 2);
    assert!(String::from_utf8_lossy(&invalid_errors).contains("invalid maximum depth"));

    let (missing, _, missing_errors) = directory.find(&["not-present"]);
    assert_eq!(missing, 1);
    assert!(String::from_utf8_lossy(&missing_errors).contains("not-present"));
}

#[test]
fn find_runs_through_shell_dispatch() {
    let directory = TestDirectory::new();
    fs::create_dir_all(directory.path().join("tree")).unwrap();
    fs::write(directory.path().join("tree/one.txt"), b"one").unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r#"find tree -type f -name '*.txt' -print"#])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        format!("tree{MAIN_SEPARATOR}one.txt\n").as_bytes()
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn find_exec_batches_all_paths_across_the_windows_command_line_limit() {
    let directory = TestDirectory::new();
    let tree = directory.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let mut expected = Vec::new();
    for index in 0..180 {
        let name = format!("{index:03} {}.txt", "x".repeat(196));
        fs::write(tree.join(&name), b"").unwrap();
        expected.push(format!("tree{MAIN_SEPARATOR}{name}").into_bytes());
    }

    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r"find tree -type f -exec printf '%s\0' '{}' +"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert!(result.stderr.is_empty());
    let mut actual = result
        .stdout
        .strip_suffix(b"\0")
        .unwrap()
        .split(|byte| *byte == 0)
        .collect::<Vec<_>>();
    actual.sort_unstable();
    assert_eq!(actual, expected);
}

#[test]
fn copied_find_entry_uses_the_same_find_implementation() {
    let directory = TestDirectory::new();
    fs::create_dir_all(directory.path().join("tree")).unwrap();
    fs::write(directory.path().join("tree/one.txt"), b"one").unwrap();
    let standalone = Command::new(directory.entry("find"))
        .current_dir(directory.path())
        .args(["tree", "-type", "f", "-name", "*.txt", "-print"])
        .output()
        .unwrap();
    assert!(standalone.status.success(), "{standalone:?}");
    assert_eq!(
        standalone.stdout,
        format!("tree{MAIN_SEPARATOR}one.txt\n").as_bytes()
    );
    assert!(standalone.stderr.is_empty());
}

#[test]
fn xargs_skips_empty_input_with_r_and_rejects_zero_batch_size() {
    let directory = TestDirectory::new();
    let (status, output, errors) = directory.xargs(&["-r", "echo"], b" \r\n\t");
    assert_eq!(status, 0);
    assert!(output.is_empty());
    assert!(errors.is_empty());

    let (status, _, errors) = directory.xargs(&["-n", "0", "echo"], b"item");
    assert_eq!(status, 2);
    assert!(String::from_utf8_lossy(&errors).contains("invalid argument count"));
}

#[test]
fn xargs_runs_through_shell_dispatch_with_batching() {
    let directory = TestDirectory::new();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "printf '%s\\n' one two three | xargs -n 2 echo"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"one two\nthree\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn copied_xargs_entry_uses_the_same_xargs_implementation() {
    let directory = TestDirectory::new();
    let mut standalone = Command::new(directory.entry("xargs"))
        .current_dir(directory.path())
        .args(["-n", "2", "echo"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    standalone
        .stdin
        .take()
        .unwrap()
        .write_all(b"one two three")
        .unwrap();
    let standalone = standalone.wait_with_output().unwrap();
    assert!(standalone.status.success(), "{standalone:?}");
    assert_eq!(standalone.stdout, b"one two\nthree\n");
    assert!(standalone.stderr.is_empty());
}

#[cfg(windows)]
#[test]
fn xargs_preserves_nul_delimited_unicode_spaces_and_newlines() {
    let _path_guard = PATH_LOCK.lock().unwrap();
    let directory = TestDirectory::new();
    directory.argv_probe();
    let saved_path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths([directory.path(), Path::new(&saved_path)]).unwrap();
    unsafe { std::env::set_var("PATH", path) };
    let items = "name with space\nand newline\0世界.txt\0";
    fs::write(directory.path().join("arguments.bin"), items.as_bytes()).unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "cat arguments.bin | xargs -0 -n 1 argv_probe.exe"])
        .output()
        .unwrap();
    unsafe { std::env::set_var("PATH", saved_path) };
    assert!(result.status.success(), "{result:?}");
    let encode = |value: &str| {
        value
            .encode_utf16()
            .map(|unit| format!("{unit:04x}"))
            .collect::<String>()
    };
    let expected = format!(
        "cwd:{}\nprobe:\narg:{}\ncwd:{}\nprobe:\narg:{}\n",
        directory.path().display(),
        encode("name with space\nand newline"),
        directory.path().display(),
        encode("世界.txt")
    );
    assert_eq!(String::from_utf8_lossy(&result.stdout), expected);
    assert!(result.stderr.is_empty());
}

#[cfg(windows)]
#[test]
fn find_print0_piped_to_xargs_opens_paths_through_cat_on_path() {
    let _path_guard = PATH_LOCK.lock().unwrap();
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("tree")).unwrap();
    fs::write(directory.path().join("tree/空 格.txt"), b"first").unwrap();
    fs::write(directory.path().join("tree/other.txt"), b"second").unwrap();
    fs::copy(
        env!("CARGO_BIN_EXE_wbash"),
        directory.path().join("cat.exe"),
    )
    .unwrap();
    let saved_path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths([directory.path(), Path::new(&saved_path)]).unwrap();
    unsafe { std::env::set_var("PATH", path) };
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "find tree -type f -print0 | xargs -0 -n 1 cat"])
        .output()
        .unwrap();
    unsafe { std::env::set_var("PATH", saved_path) };
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"secondfirst");
    assert!(result.stderr.is_empty());
}
