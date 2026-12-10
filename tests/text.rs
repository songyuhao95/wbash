#[path = "../src/files.rs"]
#[allow(dead_code)]
mod files;
#[path = "../src/text.rs"]
mod text;

use std::ffi::OsString;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "wbash-text-{}-{}-{}",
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
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type TextCommand = fn(
    &[OsString],
    &mut dyn std::io::Read,
    &mut dyn std::io::Write,
    &mut dyn std::io::Write,
) -> i32;

fn invoke(command: TextCommand, arguments: &[&str], input: &[u8]) -> (i32, Vec<u8>, Vec<u8>) {
    let arguments = arguments.iter().map(OsString::from).collect::<Vec<_>>();
    let mut input = Cursor::new(input);
    let mut output = Vec::new();
    let mut errors = Vec::new();
    let status = command(&arguments, &mut input, &mut output, &mut errors);
    (status, output, errors)
}

#[test]
fn cut_selects_fields_and_byte_positions_from_stdin() {
    assert_eq!(
        invoke(text::cut, &["-d", ",", "-f", "2"], b"a,9,x\nb,8,y\n"),
        (0, b"9\n8\n".to_vec(), Vec::new())
    );
    assert_eq!(
        invoke(text::cut, &["-c", "1-2"], b"abcd\nxy\n"),
        (0, b"ab\nxy\n".to_vec(), Vec::new())
    );
    assert_eq!(
        invoke(text::cut, &["-f", "3,1"], b"a\tb\tc\n"),
        (0, b"a\tc\n".to_vec(), Vec::new())
    );
}

#[test]
fn sort_applies_numeric_reverse_and_unique_options() {
    assert_eq!(
        invoke(text::sort, &["-n", "-r", "-u"], b"2\n10\n2\n"),
        (0, b"10\n2\n".to_vec(), Vec::new())
    );
    assert_eq!(
        invoke(text::sort, &["-n"], b"9007199254740993\n9007199254740992\n"),
        (
            0,
            b"9007199254740992\n9007199254740993\n".to_vec(),
            Vec::new()
        )
    );
}

#[test]
fn cut_and_sort_read_named_files() {
    let directory = TestDirectory::new();
    let rows = directory.path().join("rows.csv");
    let numbers = directory.path().join("numbers.txt");
    fs::write(&rows, b"a,9,x\nb,8,y\n").unwrap();
    fs::write(&numbers, b"2\n10\n2\n").unwrap();

    for (command, arguments, expected) in [
        (
            text::cut as TextCommand,
            vec![
                OsString::from("-d"),
                OsString::from(","),
                OsString::from("-f"),
                OsString::from("2"),
                rows.as_os_str().to_os_string(),
            ],
            b"9\n8\n".as_slice(),
        ),
        (
            text::sort,
            vec![
                OsString::from("-n"),
                OsString::from("-r"),
                OsString::from("-u"),
                numbers.as_os_str().to_os_string(),
            ],
            b"10\n2\n".as_slice(),
        ),
    ] {
        let mut input = Cursor::new([]);
        let mut output = Vec::new();
        let mut errors = Vec::new();
        assert_eq!(command(&arguments, &mut input, &mut output, &mut errors), 0);
        assert_eq!(output, expected);
        assert!(errors.is_empty());
    }
}

#[test]
fn uniq_counts_adjacent_groups_and_filters_duplicate_or_unique_lines() {
    assert_eq!(
        invoke(text::uniq, &["-c"], b"a\na\nb\na\n"),
        (0, b"      2 a\n      1 b\n      1 a\n".to_vec(), Vec::new())
    );
    assert_eq!(
        invoke(text::uniq, &["-d"], b"a\na\nb\n"),
        (0, b"a\n".to_vec(), Vec::new())
    );
    assert_eq!(
        invoke(text::uniq, &["-u"], b"a\na\nb\n"),
        (0, b"b\n".to_vec(), Vec::new())
    );
}

#[test]
fn wc_counts_bytes_words_lines_and_summarizes_multiple_files() {
    let directory = TestDirectory::new();
    let first = directory.path().join("a.txt");
    let second = directory.path().join("b.txt");
    fs::write(&first, b"one\nx").unwrap();
    fs::write(&second, "二".as_bytes()).unwrap();
    let arguments = vec![
        OsString::from("-l"),
        OsString::from("-w"),
        OsString::from("-c"),
        first.as_os_str().to_os_string(),
        second.as_os_str().to_os_string(),
    ];
    let mut input = Cursor::new([]);
    let mut output = Vec::new();
    let mut errors = Vec::new();
    let status = text::wc(&arguments, &mut input, &mut output, &mut errors);
    let expected = format!(
        "1 2 5 {}\n0 1 3 {}\n1 3 8 total\n",
        first.display(),
        second.display()
    );
    assert_eq!(status, 0);
    assert_eq!(output, expected.as_bytes());
    assert!(errors.is_empty());
}

#[test]
fn text_commands_reject_unlisted_options_with_status_two() {
    for command in [
        text::cut,
        text::sort,
        text::uniq,
        text::wc,
        text::tr,
        text::tee,
    ] {
        let (status, _, errors) = invoke(command, &["--unsupported"], b"");
        assert_eq!(status, 2);
        assert!(!errors.is_empty());
    }
}

#[test]
fn tr_translates_deletes_and_squeezes_byte_sets() {
    assert_eq!(
        invoke(text::tr, &["a-z", "A-Z"], b"abc xyz\n"),
        (0, b"ABC XYZ\n".to_vec(), Vec::new())
    );
    assert_eq!(
        invoke(text::tr, &["-d", "0-9"], b"a1b2\n"),
        (0, b"ab\n".to_vec(), Vec::new())
    );
    assert_eq!(
        invoke(text::tr, &["-s", "a"], b"aaabbaa\n"),
        (0, b"abba\n".to_vec(), Vec::new())
    );
}

#[test]
fn tee_copies_input_and_appends_raw_bytes_to_files() {
    let directory = TestDirectory::new();
    let path = directory.path().join("out.txt");
    fs::write(&path, b"old\n").unwrap();
    let arguments = vec![OsString::from("-a"), path.as_os_str().to_os_string()];
    let mut input = Cursor::new(b"new\n".as_slice());
    let mut output = Vec::new();
    let mut errors = Vec::new();
    let status = text::tee(&arguments, &mut input, &mut output, &mut errors);
    assert_eq!(status, 0);
    assert_eq!(output, b"new\n");
    assert_eq!(fs::read(path).unwrap(), b"old\nnew\n");
    assert!(errors.is_empty());
}
