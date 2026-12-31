use std::fs::File;
use std::io::{Seek, Write};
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
            "wbash-regex-{}-{}-{}",
            std::process::id(),
            timestamp.as_nanos(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn entry(&self, command: &str) -> PathBuf {
        let path = self
            .0
            .join(format!("{command}{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(env!("CARGO_BIN_EXE_wbash"), &path).unwrap();
        path
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn invoke_grep(arguments: &[&str], input: &[u8]) -> (i32, Vec<u8>, Vec<u8>) {
    invoke_entry("grep", arguments, input)
}

fn invoke_sed(arguments: &[&str], input: &[u8]) -> (i32, Vec<u8>, Vec<u8>) {
    invoke_entry("sed", arguments, input)
}

fn invoke_entry(name: &str, arguments: &[&str], input: &[u8]) -> (i32, Vec<u8>, Vec<u8>) {
    let directory = TestDirectory::new();
    let mut child = Command::new(directory.entry(name))
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let result = child.wait_with_output().unwrap();
    (result.status.code().unwrap(), result.stdout, result.stderr)
}

#[test]
fn grep_supports_bre_ere_case_inversion_line_numbers_and_binary_input() {
    let (status, output, errors) = invoke_grep(
        &["-in", "-e", "^error\\|warn:", "-"],
        b"OK\nError: disk\nwarn: low\ninvalid:\xff\nbad:\xff\n",
    );
    assert_eq!(status, 0);
    assert_eq!(output, b"2:Error: disk\n3:warn: low\n");
    assert!(errors.is_empty());

    let (status, output, _) = invoke_grep(&["-E", "-n", "err(or)?", "-"], b"error\nerr\n");
    assert_eq!(status, 0);
    assert_eq!(output, b"1:error\n2:err\n");

    let (status, output, _) = invoke_grep(&["-v", "OK", "-"], b"OK\nbad:\xff\n");
    assert_eq!(status, 0);
    assert_eq!(output, b"bad:\xff\n");

    let (status, output, errors) = invoke_grep(&[r"\xFF", "-"], b"prefix:\xff");
    assert_eq!(status, 0);
    assert_eq!(output, b"prefix:\xff\n");
    assert!(errors.is_empty());
}

#[test]
fn grep_reports_no_match_and_invalid_patterns_with_contract_statuses() {
    let (status, output, errors) = invoke_grep(&["absent", "-"], b"present\n");
    assert_eq!(status, 1);
    assert!(output.is_empty());
    assert!(errors.is_empty());

    let (status, output, errors) = invoke_grep(&["-e", "[", "-"], b"line\n");
    assert_eq!(status, 2);
    assert!(output.is_empty());
    assert!(!errors.is_empty());
}

#[test]
fn grep_only_matching_chooses_the_longest_fragment_at_the_earliest_position() {
    let (status, output, errors) = invoke_grep(
        &["-Eonb", "-e", "b+", "-e", "a|ab+", "-e", "bbz"],
        b"skip\n abbz bb\nab",
    );
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"2:6:abb\n2:11:bb\n3:14:ab\n");
    assert!(errors.is_empty());

    let (status, output, errors) = invoke_grep(&["-Fob", "-e", "ab", "-e", "bba"], b"abba\n");
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"0:ab\n");
    assert!(errors.is_empty());

    let (status, output, errors) = invoke_grep(&["-Fob", "-e", "ab", "-e", "bb"], b"abbb\n");
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"0:ab\n2:bb\n");
    assert!(errors.is_empty());
}

#[test]
fn grep_only_matching_supports_long_records_with_ambiguous_repetition() {
    let input = vec![b'a'; 1024 * 1024];
    let (status, output, errors) = invoke_grep(&["-Eo", "a|a+a+"], &input);
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output.strip_suffix(b"\n"), Some(input.as_slice()));
    assert!(errors.is_empty());
}

#[test]
fn grep_only_matching_keeps_record_selection_separate_from_fragment_output() {
    for (arguments, input, expected) in [
        (
            &["-Eob", "^|a*|$"][..],
            &b"baa b a\n"[..],
            &b"1:aa\n6:a\n"[..],
        ),
        (&["-o", "^"][..], &b"text\n"[..], &b""[..]),
        (&["-ov", "hit"][..], &b"hit\nskip\n"[..], &b""[..]),
        (
            &["-onm1", "-C1", "hit"][..],
            &b"skip\nhit hit\nhit\n"[..],
            &b"2:hit\n2:hit\n"[..],
        ),
        (
            &["-oznHbZ", "--label=log", "x.y"][..],
            &b"skip\0x\ny x\xffy\0"[..],
            &b"log\x002:5:x\ny\0log\x002:9:x\xffy\0"[..],
        ),
    ] {
        let (status, output, errors) = invoke_grep(arguments, input);
        assert_eq!(status, 0, "{arguments:?}: {errors:?}");
        assert_eq!(output, expected, "{arguments:?}");
        assert!(errors.is_empty(), "{arguments:?}: {errors:?}");
    }
}

#[test]
fn grep_only_matching_handles_binary_input_modes() {
    for (arguments, expected_status, expected) in [
        (
            &["-o", "hit$"][..],
            0,
            &b"Binary file (standard input) matches\n"[..],
        ),
        (&["-aob", "hit"][..], 0, &b"0:hit\n9:hit\n"[..]),
        (&["-oI", "hit"][..], 1, &b""[..]),
        (&["-oc", "hit"][..], 0, &b"2\n"[..]),
    ] {
        let (status, output, errors) = invoke_grep(arguments, b"hit\0skip\nhit\n");
        assert_eq!(status, expected_status, "{arguments:?}: {errors:?}");
        assert_eq!(output, expected, "{arguments:?}");
        assert!(errors.is_empty(), "{arguments:?}: {errors:?}");
    }
}

#[test]
fn sed_applies_addressed_delete_and_global_substitution_from_stdin() {
    let (status, output, errors) = invoke_sed(
        &["-e", "1d", "-e", "s/old/new/g", "-"],
        b"header\nold old\nkeep\n",
    );
    assert_eq!(status, 0);
    assert_eq!(output, b"new new\nkeep\n");
    assert!(errors.is_empty());
}

#[test]
fn sed_supports_ranges_and_last_line_address() {
    let (status, output, errors) = invoke_sed(&["-e", "2,$d", "-"], b"one\ntwo\nthree\n");
    assert_eq!(status, 0);
    assert_eq!(output, b"one\n");
    assert!(errors.is_empty());
}

#[test]
fn sed_copies_pattern_space_to_hold_space_and_back() {
    let (status, output, errors) = invoke_sed(&["-e", "1h;2g", "-"], b"first\nsecond\nthird\n");
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"first\nfirst\nthird\n");
    assert!(errors.is_empty());
}

#[test]
fn sed_appends_and_exchanges_pattern_and_hold_spaces() {
    let (status, output, errors) = invoke_sed(
        &["-e", "1h;2H;3G;4x", "-"],
        b"first\nsecond\nthird\nfourth\n",
    );
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(
        output,
        b"first\nsecond\nthird\nfirst\nsecond\nfirst\nsecond\n"
    );
    assert!(errors.is_empty());
}

#[test]
fn sed_branches_on_substitution_success_to_a_label() {
    let (status, output, errors) =
        invoke_sed(&["-e", "s/^x$/y/;t done;s/^/miss/;:done", "-"], b"x\nz\n");
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"y\nmissz\n");
    assert!(errors.is_empty());

    let (status, output, errors) = invoke_sed(&["-e", "s/x/y/;:again;t again", "-"], b"x\n");
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"y\n");
    assert!(errors.is_empty());
}

#[test]
fn sed_supports_unconditional_and_no_substitution_branches() {
    let (status, output, errors) = invoke_sed(
        &["-e", "s/x/y/;T failed;b done;:failed;s/^/miss/;:done", "-"],
        b"x\nz\n",
    );
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"y\nmissz\n");
    assert!(errors.is_empty());

    let (status, output, errors) = invoke_sed(&["-e", "b; s/x/y/", "-"], b"x\n");
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"x\n");
    assert!(errors.is_empty());
}

#[test]
fn sed_rejects_undefined_branch_labels_before_processing_input() {
    let (status, output, errors) = invoke_sed(&["-e", "b missing", "-"], b"data\n");
    assert_eq!(status, 4);
    assert!(output.is_empty());
    assert_eq!(errors, b"sed: can't find label for jump to `missing'\n");
}

#[test]
fn sed_resolves_branch_labels_across_expression_arguments() {
    let (status, output, errors) = invoke_sed(
        &["-e", "b done", "-e", "s/x/y/", "-e", ":done", "-"],
        b"x\n",
    );
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"x\n");
    assert!(errors.is_empty());
}

#[test]
fn sed_selects_matches_after_an_occurrence_and_reuses_the_last_expression() {
    let (status, output, errors) = invoke_sed(
        &["-nE", r"/(ab|cd)/s//[\1]/2gp"],
        b"ab none cd ab\nskip\ncd\n",
    );
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"ab none [cd] [ab]\n");
    assert!(errors.is_empty());
}

#[test]
fn sed_null_data_preserves_newlines_inside_records() {
    let (status, output, errors) = invoke_sed(
        &["-zn", r"s/^line.end$/<&>/p"],
        b"line\nend\0skip\0line\rend",
    );
    assert_eq!(status, 0, "{errors:?}");
    assert_eq!(output, b"<line\nend>\0<line\rend>");
    assert!(errors.is_empty());
}

#[test]
fn sed_separate_counts_records_and_closes_ranges_per_file() {
    let directory = TestDirectory::new();
    std::fs::write(directory.path().join("first"), b"before\nend\nafter\n").unwrap();
    std::fs::write(directory.path().join("second"), b"end\nskip\nlast").unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "sed -sn '0,/end/p; $p' first second"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"before\nend\nafter\nend\nlast");
    assert!(result.stderr.is_empty());
}

#[test]
fn sed_reads_files_and_applies_regex_address_and_substitution() {
    let path = std::env::temp_dir().join(format!("wbash-sed-{}.txt", std::process::id()));
    std::fs::write(&path, b"skip\nold line\nold again\n").unwrap();
    let (status, output, errors) =
        invoke_sed(&["-e", "/old/s/old/new/", path.to_str().unwrap()], b"");
    let _ = std::fs::remove_file(path);
    assert_eq!(status, 0);
    assert_eq!(output, b"skip\nnew line\nnew again\n");
    assert!(errors.is_empty());
}

#[test]
fn sed_in_place_discards_partial_output_and_keeps_the_previous_backup_on_error() {
    let directory = TestDirectory::new();
    let source = directory.path().join("input");
    let backup = directory.path().join("input.bak");
    std::fs::write(&source, b"first\nsecond\n").unwrap();
    std::fs::write(&backup, b"previous backup\n").unwrap();

    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "sed -i.bak '1p; 2s//changed/' input"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stdout.is_empty());
    assert_eq!(std::fs::read(source).unwrap(), b"first\nsecond\n");
    assert_eq!(std::fs::read(backup).unwrap(), b"previous backup\n");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[cfg(windows)]
#[test]
fn sed_in_place_keeps_a_protected_windows_dacl() {
    let directory = TestDirectory::new();
    let source = directory.path().join("input");
    std::fs::write(&source, b"old\n").unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            "setfacl --windows-sddl 'D:P(A;;FA;;;OW)(A;;FR;;;BU)' input \
             && getfacl --windows-sddl input >before \
             && sed -i.bak 's/old/new/' input \
             && getfacl --windows-sddl input >after",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(result.stdout.is_empty());
    assert!(result.stderr.is_empty());
    let before = std::fs::read(directory.path().join("before")).unwrap();
    assert!(before.starts_with(b"D:P"), "{before:?}");
    assert_eq!(
        std::fs::read(directory.path().join("after")).unwrap(),
        before
    );
    assert_eq!(std::fs::read(source).unwrap(), b"new\n");
    assert_eq!(
        std::fs::read(directory.path().join("input.bak")).unwrap(),
        b"old\n"
    );
}

#[test]
fn sed_in_place_can_replace_a_symbolic_link_or_edit_its_target() {
    let directory = TestDirectory::new();
    let source = directory.path().join("source/input");
    let link = directory.path().join("link");
    let link_backup = directory.path().join("link.bak");
    std::fs::create_dir(source.parent().unwrap()).unwrap();
    std::fs::create_dir_all(directory.path().join("backup/source")).unwrap();
    std::fs::write(&source, b"old\n").unwrap();
    #[cfg(windows)]
    {
        let result = std::os::windows::fs::symlink_file("source/input", &link);
        if result
            .as_ref()
            .is_err_and(|error| error.raw_os_error() == Some(1314))
        {
            eprintln!("Windows file symlinks require the CreateSymbolicLink privilege");
            return;
        }
        result.unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("source/input", &link).unwrap();

    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "sed -i.bak 's/old/local/' link"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(!link.symlink_metadata().unwrap().is_symlink());
    assert!(link_backup.symlink_metadata().unwrap().is_symlink());
    assert_eq!(std::fs::read(&link).unwrap(), b"local\n");
    assert_eq!(std::fs::read(&source).unwrap(), b"old\n");

    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            "sed --follow-symlinks --in-place='backup/*' 's/old/target/' link.bak",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(link_backup.symlink_metadata().unwrap().is_symlink());
    assert_eq!(std::fs::read(link_backup).unwrap(), b"target\n");
    assert_eq!(std::fs::read(source).unwrap(), b"target\n");
    assert_eq!(
        std::fs::read(directory.path().join("backup/source/input")).unwrap(),
        b"old\n"
    );
}

#[test]
fn grep_cli_matches_bre_backreferences_and_terminates_selected_lines() {
    let directory = TestDirectory::new();
    std::fs::write(
        directory.path().join("records.bin"),
        b"abab\nabac\nprefix:\xff",
    )
    .unwrap();

    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r"grep -n '^\(ab\)\1$' records.bin"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"1:abab\n");
    assert!(result.stderr.is_empty());

    let result = Command::new(directory.entry("grep"))
        .current_dir(directory.path())
        .args([r"\xFF", "records.bin"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"prefix:\xff\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn grep_max_count_leaves_shared_file_input_after_the_last_match() {
    let directory = TestDirectory::new();
    let path = directory.path().join("input");
    std::fs::write(&path, b"skip\nhit 1\nhit 2\ntrailing\n").unwrap();
    let mut input = File::open(path).unwrap();
    let grep = directory.entry("grep");
    for (expected, position) in [
        (b"2:5:hit 1\n3-11-hit 2\n".as_slice(), 11),
        (b"1:0:hit 2\n2-6-trailing\n".as_slice(), 17),
    ] {
        let result = Command::new(&grep)
            .args(["-m1", "-A1", "-bn", "hit"])
            .stdin(Stdio::from(input.try_clone().unwrap()))
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(result.stdout, expected);
        assert!(result.stderr.is_empty());
        assert_eq!(input.stream_position().unwrap(), position);
    }
}

#[test]
fn sed_cli_applies_multiple_e_scripts_with_addressed_bre_capture_substitution() {
    let directory = TestDirectory::new();
    std::fs::write(
        directory.path().join("lines.txt"),
        b"header\nold old\nkeep\n",
    )
    .unwrap();

    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r"sed -e '1d' -e '/old/s/\(old\)/<\1>/g' lines.txt"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"<old> <old>\nkeep\n");
    assert!(result.stderr.is_empty());
}
