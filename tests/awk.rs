#[path = "../src/awk.rs"]
mod awk;
#[allow(dead_code)]
#[path = "../src/files.rs"]
mod files;

use std::cell::Cell;
use std::ffi::OsString;
use std::io::{self, Cursor, Read, Write};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn acceptance_matrix_counts_matching_csv_records() {
    let arguments = [
        OsString::from("-F,"),
        OsString::from(r#"BEGIN {print "total"} $1 == "ok" {sum += $2} END {printf "%d\n", sum}"#),
    ];
    let mut input = Cursor::new(b"ok,2\nskip,9\nok,3\n");
    let mut output = Vec::new();
    let mut errors = Vec::new();

    let status = awk::awk(&arguments, &mut input, &mut output, &mut errors);

    assert_eq!(status, 0);
    assert_eq!(output, b"total\n5\n");
    assert!(errors.is_empty());
}

#[test]
fn processes_multiple_files_with_one_begin_and_end() {
    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);
    let directory = std::env::temp_dir().join(format!(
        "wbash-awk-test-{}-{}",
        std::process::id(),
        NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&directory).unwrap();
    let first = directory.join("first.csv");
    let second = directory.join("second.csv");
    std::fs::write(&first, b"ok,2\nskip,9\n").unwrap();
    std::fs::write(&second, b"ok,3\n").unwrap();

    let arguments = [
        OsString::from("-F"),
        OsString::from(","),
        OsString::from(r#"BEGIN {print "total"} $1 == "ok" {sum += $2} END {printf "%d\n", sum}"#),
        first.as_os_str().to_os_string(),
        second.as_os_str().to_os_string(),
    ];
    let mut input = Cursor::new(Vec::<u8>::new());
    let mut output = Vec::new();
    let mut errors = Vec::new();

    let status = awk::awk(&arguments, &mut input, &mut output, &mut errors);

    assert_eq!(status, 0);
    assert_eq!(output, b"total\n5\n");
    assert!(errors.is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn uses_default_whitespace_separator_and_reads_unicode_paths() {
    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);
    let directory = std::env::temp_dir().join(format!(
        "wbash-awk-path-test-{}-{}",
        std::process::id(),
        NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("données table.csv");
    std::fs::write(&path, b"alpha beta\n").unwrap();

    let arguments = [
        OsString::from("{print $1}"),
        path.as_os_str().to_os_string(),
    ];
    let mut input = Cursor::new(Vec::<u8>::new());
    let mut output = Vec::new();
    let mut errors = Vec::new();

    let status = awk::awk(&arguments, &mut input, &mut output, &mut errors);

    assert_eq!(status, 0);
    assert_eq!(output, b"alpha\n");
    assert!(errors.is_empty());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn unsupported_options_and_invalid_programs_return_status_two() {
    for arguments in [
        vec![
            OsString::from("-v"),
            OsString::from("x=1"),
            OsString::from("BEGIN {}"),
        ],
        vec![OsString::from("BEGIN {")],
    ] {
        let mut input = Cursor::new(Vec::<u8>::new());
        let mut output = Vec::new();
        let mut errors = Vec::new();

        let status = awk::awk(&arguments, &mut input, &mut output, &mut errors);

        assert_eq!(status, 2);
        assert!(output.is_empty());
        assert!(!errors.is_empty());
    }
}

#[test]
fn begin_action_writes_before_stdin_is_read() {
    struct ObservedReader {
        input: Cursor<&'static [u8]>,
        was_read: Rc<Cell<bool>>,
    }

    impl Read for ObservedReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.was_read.set(true);
            self.input.read(buffer)
        }
    }

    struct ObservedWriter {
        was_read: Rc<Cell<bool>>,
        first_write_saw_input: Option<bool>,
        bytes: Vec<u8>,
    }

    impl Write for ObservedWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.first_write_saw_input
                .get_or_insert_with(|| self.was_read.get());
            self.bytes.extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let was_read = Rc::new(Cell::new(false));
    let mut input = ObservedReader {
        input: Cursor::new(b"record\n"),
        was_read: Rc::clone(&was_read),
    };
    let mut output = ObservedWriter {
        was_read,
        first_write_saw_input: None,
        bytes: Vec::new(),
    };
    let mut errors = Vec::new();
    let arguments = [OsString::from(r#"BEGIN {print "begin"} {print}"#)];

    let status = awk::awk(&arguments, &mut input, &mut output, &mut errors);

    assert_eq!(status, 0);
    assert_eq!(output.bytes, b"begin\nrecord\n");
    assert_eq!(output.first_write_saw_input, Some(false));
    assert!(errors.is_empty());
}
