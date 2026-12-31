use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const WBASH: &str = env!("CARGO_BIN_EXE_wbash-test-driver");

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "wbash-storage-{}-{}-{}",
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
            .0
            .join(format!("{command}{}", std::env::consts::EXE_SUFFIX));
        fs::copy(env!("CARGO_BIN_EXE_wbash"), &path).unwrap();
        path
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
fn allocation_size(path: &Path) -> u64 {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    #[repr(C)]
    struct FileStandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            creation: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        fn GetFileInformationByHandleEx(
            handle: *mut c_void,
            class: i32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0x80,
            0x1 | 0x2 | 0x4,
            std::ptr::null_mut(),
            3,
            0x02000000,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(raw as isize, -1);
    let file = unsafe { fs::File::from_raw_handle(raw) };
    let mut info = std::mem::MaybeUninit::<FileStandardInfo>::uninit();
    let result = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            1,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FileStandardInfo>() as u32,
        )
    };
    assert_ne!(result, 0);
    unsafe { info.assume_init().allocation_size as u64 }
}

#[cfg(windows)]
fn disk_space(path: &Path) -> (u64, u64, u64) {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    #[repr(C)]
    struct DiskSpaceInformation {
        actual_total_allocation_units: u64,
        actual_available_allocation_units: u64,
        actual_pool_unavailable_allocation_units: u64,
        caller_total_allocation_units: u64,
        caller_available_allocation_units: u64,
        caller_pool_unavailable_allocation_units: u64,
        used_allocation_units: u64,
        total_reserved_allocation_units: u64,
        volume_storage_reserve_allocation_units: u64,
        available_committed_allocation_units: u64,
        pool_available_allocation_units: u64,
        sectors_per_allocation_unit: u32,
        bytes_per_sector: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumePathNameW(path: *const u16, volume: *mut u16, length: u32) -> i32;
        fn GetDiskSpaceInformationW(root_path: *const u16, info: *mut DiskSpaceInformation) -> i32;
    }
    let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut root = vec![0u16; 32768];
    assert_ne!(
        unsafe { GetVolumePathNameW(path_wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) },
        0
    );
    let end = root
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(root.len());
    let root = std::ffi::OsString::from_wide(&root[..end]);
    let root_wide: Vec<u16> = root.encode_wide().chain(Some(0)).collect();
    let mut info = std::mem::MaybeUninit::<DiskSpaceInformation>::uninit();
    assert_eq!(
        unsafe { GetDiskSpaceInformationW(root_wide.as_ptr(), info.as_mut_ptr()) },
        0
    );
    let info = unsafe { info.assume_init() };
    let bytes_per_unit =
        u64::from(info.sectors_per_allocation_unit) * u64::from(info.bytes_per_sector);
    (
        info.actual_total_allocation_units * bytes_per_unit,
        info.used_allocation_units * bytes_per_unit,
        info.caller_available_allocation_units * bytes_per_unit,
    )
}

#[cfg(windows)]
#[test]
fn du_reports_windows_allocated_bytes_and_supports_summary_and_human_output() {
    let directory = TestDirectory::new();
    let tree = directory.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("allocated.bin"), vec![0x5a; 4097]).unwrap();
    fs::write(tree.join("empty.bin"), b"").unwrap();
    let expected = allocation_size(&tree)
        + allocation_size(&tree.join("allocated.bin"))
        + allocation_size(&tree.join("empty.bin"));

    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "du -s tree"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stderr, b"");
    let row = String::from_utf8(output.stdout).unwrap();
    assert_eq!(row.lines().count(), 1);
    assert_eq!(
        row.split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap(),
        expected
    );

    let human = Command::new(directory.entry("du"))
        .current_dir(directory.path())
        .args(["-sh", "tree"])
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(0), "{human:?}");
    let human_size = String::from_utf8_lossy(&human.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    assert!(
        human_size
            .chars()
            .last()
            .is_some_and(|unit| "KMG TPE".contains(unit))
            || expected < 1024
    );
}

#[test]
fn df_reports_volume_capacity_and_human_sizes() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("ordinary-file"),
        b"file on this volume",
    )
    .unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "df -h ."])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stderr, b"");
    let text = std::str::from_utf8(&result.stdout).unwrap();
    let rows: Vec<_> = text.lines().collect();
    assert_eq!(rows.len(), 2, "{text}");
    let columns: Vec<_> = rows[1].split_whitespace().collect();
    assert!(columns.len() >= 6, "{text}");
    assert!(
        columns[1]
            .chars()
            .last()
            .is_some_and(|unit| "KMG TPE".contains(unit))
    );
    assert!(
        columns[3]
            .chars()
            .last()
            .is_some_and(|unit| "KMG TPE".contains(unit))
    );

    let standalone = Command::new(directory.entry("df"))
        .current_dir(directory.path())
        .args(["-h", "."])
        .output()
        .unwrap();
    assert_eq!(standalone.status.code(), Some(0), "{standalone:?}");
    assert_eq!(standalone.stderr, b"");
    let standalone_text = std::str::from_utf8(&standalone.stdout).unwrap();
    let standalone_rows: Vec<_> = standalone_text.lines().collect();
    assert_eq!(standalone_rows.len(), 2, "{standalone_text}");
    assert_eq!(standalone_rows[0], rows[0]);
    let standalone_columns: Vec<_> = standalone_rows[1].split_whitespace().collect();
    assert_eq!(standalone_columns.len(), columns.len());
    for position in [0, 1, 5] {
        assert_eq!(standalone_columns[position], columns[position]);
    }

    #[cfg(windows)]
    {
        let before = disk_space(&directory.path().join("ordinary-file"));
        let result = Command::new(WBASH)
            .current_dir(directory.path())
            .args(["-c", "df ordinary-file"])
            .output()
            .unwrap();
        let after = disk_space(&directory.path().join("ordinary-file"));
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        assert_eq!(result.stderr, b"");
        let result = String::from_utf8(result.stdout).unwrap();
        let columns: Vec<_> = result.lines().nth(1).unwrap().split('\t').collect();
        assert_eq!(columns[1].parse::<u64>().unwrap(), before.0);
        assert_eq!(before.0, after.0);
        let tolerance = 64 * 1024 * 1024;
        for (column, first, last) in [(2, before.1, after.1), (3, before.2, after.2)] {
            let value = columns[column].parse::<u64>().unwrap();
            assert!(
                value.saturating_add(tolerance) >= first.min(last)
                    && value <= first.max(last).saturating_add(tolerance),
                "column {column}: value={value}, before={first}, after={last}"
            );
        }
    }
}

#[cfg(windows)]
#[test]
fn storage_commands_report_non_broken_pipe_stdout_errors() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("tree")).unwrap();
    fs::write(directory.path().join("tree/file"), b"data").unwrap();
    let read_only = directory.path().join("read-only-output");
    fs::write(&read_only, b"").unwrap();

    for command in ["du -sh tree", "df ."] {
        let result = Command::new(WBASH)
            .current_dir(directory.path())
            .args(["-c", command])
            .stdout(Stdio::from(fs::File::open(&read_only).unwrap()))
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("write error"),
            "{result:?}"
        );
    }
}

#[test]
fn diff_reports_identical_normal_unified_and_crlf_lf_results_at_both_entries() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("same-a"), b"first\nsecond\n").unwrap();
    fs::write(directory.path().join("same-b"), b"first\nsecond\n").unwrap();
    fs::write(directory.path().join("old"), b"first\r\nkeep\r\n").unwrap();
    fs::write(directory.path().join("new"), b"first\nchanged\n").unwrap();

    let same = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "diff same-a same-b"])
        .output()
        .unwrap();
    assert_eq!(same.status.code(), Some(0), "{same:?}");
    assert!(same.stdout.is_empty());
    assert!(same.stderr.is_empty());

    let normal = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "diff old new"])
        .output()
        .unwrap();
    assert_eq!(normal.status.code(), Some(1), "{normal:?}");
    assert!(String::from_utf8_lossy(&normal.stdout).contains("1,2c1,2"));
    assert!(normal.stderr.is_empty());

    let unified = Command::new(directory.entry("diff"))
        .current_dir(directory.path())
        .args(["-u", "old", "new"])
        .output()
        .unwrap();
    assert_eq!(unified.status.code(), Some(1), "{unified:?}");
    let text = String::from_utf8_lossy(&unified.stdout);
    assert!(text.contains("--- old\n+++ new\n"));
    assert!(text.contains("-first\r\n-keep\r\n+first\n+changed\n"));
    assert!(unified.stderr.is_empty());

    let missing = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "diff old missing"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2), "{missing:?}");
    assert!(!missing.stderr.is_empty());
}

#[test]
fn diff_handles_large_files_with_a_local_change_and_one_stdin_operand() {
    use std::io::Write;

    let directory = TestDirectory::new();
    let mut original = Vec::new();
    let mut modified = Vec::new();
    for line in 0..12_000 {
        let value = format!("record {line:05}\n");
        original.extend_from_slice(value.as_bytes());
        if line == 6_000 {
            modified.extend_from_slice(b"record changed\n");
        } else {
            modified.extend_from_slice(value.as_bytes());
        }
    }
    fs::write(directory.path().join("large-old"), &original).unwrap();
    fs::write(directory.path().join("large-new"), &modified).unwrap();

    let large = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "diff large-old large-new"])
        .output()
        .unwrap();
    assert_eq!(large.status.code(), Some(1), "{large:?}");
    assert!(String::from_utf8_lossy(&large.stdout).contains("6001c6001"));
    assert!(
        large.stdout.len() < 1_000,
        "diff output was unexpectedly large"
    );
    assert!(large.stderr.is_empty());

    let mut stdin_diff = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "diff - large-new"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    stdin_diff
        .stdin
        .take()
        .unwrap()
        .write_all(&original)
        .unwrap();
    let stdin_result = stdin_diff.wait_with_output().unwrap();
    assert_eq!(stdin_result.status.code(), Some(1), "{stdin_result:?}");
    assert!(String::from_utf8_lossy(&stdin_result.stdout).contains("6001c6001"));
    assert!(stdin_result.stderr.is_empty());
}
