#[path = "../src/external.rs"]
mod external;

#[path = "../src/files.rs"]
#[allow(dead_code)]
mod files;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const WBASH: &str = env!("CARGO_BIN_EXE_wbash-test-driver");
static ENVIRONMENT_LOCK: Mutex<()> = Mutex::new(());

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "wbash-external-{}-{}-{}",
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

    fn probe(&self, directory: &Path) -> PathBuf {
        let executable = directory.join("argv probe.exe");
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
fn shell_search_orders_scripts_and_native_executables() {
    let directory = TestDirectory::new();
    let scripts = directory.path().join("scripts");
    let binaries = directory.path().join("binaries");
    fs::create_dir(&scripts).unwrap();
    fs::create_dir(&binaries).unwrap();
    let script = scripts.join("probe");
    let executable = binaries.join("probe.exe");
    fs::write(&script, b"echo script").unwrap();
    fs::copy(WBASH, &executable).unwrap();
    let path = std::env::join_paths([&scripts, &binaries]).unwrap();
    let found = external::search_shell_with_path(OsStr::new("probe"), true, Some(&path)).unwrap();
    assert_eq!(found, [script.clone(), executable.clone()]);
    assert!(external::is_shell_script(&script));
    assert!(!external::is_shell_script(&executable));
}

#[test]
fn resolve_searches_path_in_order_and_returns_an_absolute_exe_path() {
    let _environment = ENVIRONMENT_LOCK.lock().unwrap();
    let directory = TestDirectory::new();
    let first = directory.path().join("first");
    let second = directory.path().join("second");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    let first_executable = directory.probe(&first);
    let _second_executable = directory.probe(&second);
    let path = std::env::join_paths([&first, &second]).unwrap();
    let saved_path = std::env::var_os("PATH");
    unsafe { std::env::set_var("PATH", path) };

    let resolved = external::resolve(OsStr::new("argv probe")).unwrap();

    if let Some(saved_path) = saved_path {
        unsafe { std::env::set_var("PATH", saved_path) };
    } else {
        unsafe { std::env::remove_var("PATH") };
    }
    assert_eq!(resolved, first_executable);
    assert!(resolved.is_absolute());
}

#[test]
fn resolve_requires_exe_and_does_not_search_the_working_directory_implicitly() {
    let _environment = ENVIRONMENT_LOCK.lock().unwrap();
    let directory = TestDirectory::new();
    let executable = directory.probe(directory.path());
    let saved_path = std::env::var_os("PATH");
    let saved_directory = std::env::current_dir().unwrap();
    unsafe { std::env::remove_var("PATH") };
    std::env::set_current_dir(directory.path()).unwrap();

    let missing = external::resolve(OsStr::new("argv probe")).unwrap_err();
    let wrong_extension = external::resolve(OsStr::new("argv probe.bat")).unwrap_err();
    let explicit = external::resolve(executable.as_os_str()).unwrap();
    let relative = external::resolve(OsStr::new(r".\argv probe.exe")).unwrap();

    std::env::set_current_dir(saved_directory).unwrap();
    if let Some(saved_path) = saved_path {
        unsafe { std::env::set_var("PATH", saved_path) };
    }
    assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(wrong_extension.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(explicit, executable);
    assert_eq!(relative, executable);
}

#[test]
fn resolve_script_accepts_text_files_with_explicit_and_path_names() {
    let _environment = ENVIRONMENT_LOCK.lock().unwrap();
    let directory = TestDirectory::new();
    let script = directory.path().join("helper");
    fs::write(&script, "printf ok\n").unwrap();
    let saved_path = std::env::var_os("PATH");
    let saved_directory = std::env::current_dir().unwrap();
    let path = std::env::join_paths([directory.path()]).unwrap();
    unsafe { std::env::set_var("PATH", path) };
    std::env::set_current_dir(directory.path()).unwrap();

    let explicit = external::resolve_script(OsStr::new("./helper")).unwrap();
    let searched = external::resolve_script(OsStr::new("helper")).unwrap();

    std::env::set_current_dir(saved_directory).unwrap();
    if let Some(saved_path) = saved_path {
        unsafe { std::env::set_var("PATH", saved_path) };
    }
    assert_eq!(explicit, script);
    assert_eq!(searched, script);
}

#[test]
fn resolve_script_with_path_accepts_a_non_environment_path() {
    let directory = TestDirectory::new();
    let script = directory.path().join("helper");
    fs::write(&script, "printf ok\n").unwrap();

    let resolved =
        external::resolve_script_with_path("helper".as_ref(), directory.path().as_os_str())
            .unwrap();

    assert_eq!(resolved, script);
}

#[test]
fn run_preserves_c_runtime_arguments_environment_cwd_and_exit_status() {
    let directory = TestDirectory::new();
    let executable = directory.probe(directory.path());
    let args = [
        OsString::from("space here"),
        OsString::from("quote\"inside"),
        OsString::from("trailing\\"),
        OsString::new(),
    ];
    let output = Command::new(&executable)
        .args(&args)
        .current_dir(directory.path())
        .env("WBASH_PROBE_ENV", "inherited")
        .output()
        .unwrap();
    assert!(output.status.success());
    let expected: Vec<_> = std::iter::once(format!("cwd:{}", directory.path().display()))
        .chain(std::iter::once("probe:inherited".to_string()))
        .chain(args.iter().map(|argument| {
            let encoded: Vec<_> = argument.encode_wide().collect();
            format!(
                "arg:{}",
                encoded
                    .iter()
                    .map(|unit| format!("{unit:04x}"))
                    .collect::<String>()
            )
        }))
        .collect();
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        expected
    );
    let source = format!("'{}' --exit=37", executable.display());
    let exit = Command::new(WBASH).args(["-c", &source]).output().unwrap();
    assert_eq!(exit.status.code(), Some(37));
}

#[test]
fn run_maps_missing_and_unstartable_programs_to_shell_statuses() {
    let missing = Command::new(WBASH)
        .args(["-c", "wbash-definitely-missing.exe"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(127));

    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("directory.exe")).unwrap();
    fs::write(directory.path().join("invalid.exe"), b"not an executable").unwrap();
    for source in [r"'.\directory.exe'", "'./invalid.exe'"] {
        let failed = Command::new(WBASH)
            .current_dir(directory.path())
            .args(["-c", source])
            .output()
            .unwrap();
        assert_eq!(failed.status.code(), Some(126), "{failed:?}");
        assert!(!failed.stderr.is_empty());
    }
}

#[test]
fn command_line_dispatch_runs_a_path_resolved_external_program() {
    let directory = TestDirectory::new();
    let executable = directory.probe(directory.path());
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .env("PATH", directory.path())
        .env("WBASH_PROBE_ENV", "from-shell")
        .args([
            "-c",
            r#""argv probe" "space here" "quote\"inside" "trailing\\" """#,
        ])
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("probe:from-shell"));
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("arg:0073007000610063006500200068006500720065")
    );
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("arg:00710075006f0074006500220069006e0073006900640065")
    );
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("arg:0074007200610069006c0069006e0067005c")
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("arg:"));
    assert!(output.stderr.is_empty());
    assert!(executable.exists());
}
