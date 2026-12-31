#![cfg(windows)]

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    AttachConsole, CTRL_BREAK_EVENT, CTRL_C_EVENT, FreeConsole, GenerateConsoleCtrlEvent,
    SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_CONSOLE, DETACHED_PROCESS, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

const WBASH: &str = env!("CARGO_BIN_EXE_wbash-test-driver");

unsafe extern "system" fn ignore_console_control(_event: u32) -> i32 {
    1
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let path = std::env::temp_dir().join(format!(
            "wbash-streams-{}-{}-{}",
            std::process::id(),
            time.as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn shell(&self, source: &str) -> Output {
        Command::new(WBASH)
            .current_dir(&self.0)
            .args(["-c", source])
            .output()
            .unwrap()
    }

    fn probe(&self) {
        let status = Command::new("rustc")
            .args([
                "--edition=2024",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/argv_probe.rs"),
                "-o",
            ])
            .arg(self.0.join("argv probe.exe"))
            .status()
            .unwrap();
        assert!(status.success());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn binary_pipeline_and_input_redirection_stream_multiple_megabytes() {
    let fixture = Fixture::new();
    let data: Vec<_> = (0..=255).cycle().take(4 * 1024 * 1024).collect();
    fs::write(fixture.0.join("source.bin"), &data).unwrap();
    let result = fixture.shell(r#"cat<source.bin | cat | cat>"copy file.bin""#);
    assert!(result.status.success(), "{result:?}");
    assert!(result.stdout.is_empty());
    assert!(result.stderr.is_empty());
    assert_eq!(fs::read(fixture.0.join("copy file.bin")).unwrap(), data);
}

#[test]
fn redirections_replace_and_duplicate_descriptors_left_to_right() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join("data"), b"line\r\n").unwrap();
    let result = fixture.shell("cat data absent >both 2>&1; cat data absent 2>&1 >out | cat");
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty());
    assert!(String::from_utf8_lossy(&result.stdout).starts_with("cat: absent:"));
    assert_eq!(fs::read(fixture.0.join("out")).unwrap(), b"line\r\n");
    let combined = fs::read(fixture.0.join("both")).unwrap();
    assert!(combined.starts_with(b"line\r\ncat: absent:"));

    let result = fixture.shell("cat data absent 2>errors >>out | cat; echo \"2\">literal");
    assert!(result.status.success(), "{result:?}");
    assert!(result.stdout.is_empty());
    assert!(result.stderr.is_empty());
    assert_eq!(
        fs::read(fixture.0.join("out")).unwrap(),
        b"line\r\nline\r\n"
    );
    assert_eq!(fs::read(fixture.0.join("literal")).unwrap(), b"2\n");
    assert!(
        fs::read(fixture.0.join("errors"))
            .unwrap()
            .starts_with(b"cat: absent:")
    );
}

#[test]
fn variable_descriptors_reserve_reuse_and_close_slots() {
    let fixture = Fixture::new();
    let result = fixture.shell(concat!(
        "exec 10>reserved; : {fd}>output; printf '%s\n' \"$fd\"; ",
        "printf 'first\n' >&\"$fd\"; : {fd}>&-; printf 'second\n' >&$fd; ",
        "exec {fd}>&-; exec {reused}>>output; printf '%s\n' \"$reused\"; ",
        "printf 'third\n' >&$reused; exec {reused}>&-; cat output"
    ));
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(result.stdout, b"11\n11\nfirst\nsecond\nthird\n");

    let result = fixture.shell("exec {fd}>closed; exec {fd}>&-; echo wrong >&$fd");
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Bad file descriptor"));
}

#[test]
fn varredir_close_closes_dynamic_descriptors_after_the_command() {
    let fixture = Fixture::new();
    let result = fixture.shell(concat!(
        "shopt -s varredir_close; ",
        ": {fd}>output; printf 'fd=%s\n' \"$fd\"; ",
        "printf 'closed=%s\n' \"$(cat <&$fd 2>/dev/null; echo $?)\"; ",
        "exec {reused}>second; printf 'reused=%s\n' \"$reused\"; ",
        "cat output second"
    ));
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"fd=10\nclosed=1\nreused=10\n");
    assert_eq!(result.stderr, b"wbash: $fd: Bad file descriptor\n");
}

#[test]
fn open_file_limits_apply_to_dynamic_descriptors_and_survive_subshells() {
    let fixture = Fixture::new();
    let result = fixture.shell(concat!(
        "ulimit -Sn 12; exec {first}>first; exec {second}>second; ",
        "printf '%s %s\\n' \"$first\" \"$second\"; ",
        "(ulimit -Sn 6; exec {missing}</dev/null; echo \"${missing-unset}\"); ",
        "ulimit -Sn; exec {first}>&-; exec {reused}>reused; echo \"$reused\""
    ));
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"10 11\nunset\n12\n10\n");
    let errors = String::from_utf8(result.stderr).unwrap();
    assert!(
        errors.contains("redirection error: cannot duplicate fd: Invalid argument"),
        "{errors}"
    );
    assert!(errors.contains("/dev/null: Invalid argument"), "{errors}");
    let result = fixture.shell("ulimit -n 6; ulimit -Sn 7; echo $?");
    assert_eq!(result.stdout, b"1\n");
    assert!(String::from_utf8_lossy(&result.stderr).contains("cannot modify limit"));
}

#[test]
fn closing_an_unset_dynamic_descriptor_reports_the_script_location() {
    let fixture = Fixture::new();
    fs::write(
        fixture.0.join("close.sh"),
        "unset fd\nset -u\nexec {fd}>&-\necho after\n",
    )
    .unwrap();
    let result = Command::new(WBASH)
        .current_dir(&fixture.0)
        .arg("./close.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"after\n");
    assert_eq!(
        result.stderr,
        b"./close.sh: line 3: fd: ambiguous redirect\n"
    );
}

#[test]
fn dynamic_redirect_function_printing_uses_bash_forms() {
    let fixture = Fixture::new();
    let result = fixture.shell(concat!(
        "bar() { exec {fd}>$file; exec {fd}<&-; }; ",
        "declare -f bar; ",
        "doc() { exec {fd}<<EOF\ntext\nEOF\n}; declare -f doc"
    ));
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        concat!(
            "bar () \n{ \n    exec {fd}> $file;\n    exec {fd}>&-\n}\n",
            "doc () \n{ \n    exec  {fd}<<EOF\ntext\nEOF\n\n}\n"
        )
    );
}

#[test]
fn exec_only_preserves_explicit_descriptor_changes_and_failed_allocation_releases_slot() {
    let fixture = Fixture::new();
    let result = fixture.shell(concat!(
        "readonly locked=42; exec {locked}>locked; ",
        "exec {fd}>output; echo \"$fd\"; ",
        "{ exec 4>&$fd; echo temporary >&3; } 3>temporary; ",
        "echo leaked >&3; echo persistent >&4; cat temporary output"
    ));
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"10\ntemporary\npersistent\n");
    let errors = String::from_utf8(result.stderr).unwrap();
    assert!(errors.contains("locked: readonly variable"), "{errors}");
    assert!(
        errors.contains("locked: cannot assign fd to variable"),
        "{errors}"
    );
    assert!(errors.contains("3: Bad file descriptor"), "{errors}");
}

#[test]
fn exec_dynamic_descriptor_nameref_failure_keeps_exec_diagnostic_context() {
    let fixture = Fixture::new();
    let result = fixture.shell("declare -n ref; exec {ref}>output");
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let errors = String::from_utf8(result.stderr).unwrap();
    assert!(
        errors.contains("exec: `10': not a valid identifier"),
        "{errors}"
    );
    assert!(
        errors.contains("ref: cannot assign fd to variable"),
        "{errors}"
    );
}

#[test]
fn variable_descriptors_move_array_elements_and_supply_compound_input() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join("input"), b"one\ntwo\n").unwrap();
    let result = fixture.shell(concat!(
        "open() { exec {source[0]}<input; }; open; ",
        "read -r -u \"${source[0]}\" first; exec {moved}<&${source[0]}-; ",
        "read -r second <&\"$moved\"; exec {moved}<&-; ",
        "printf '%s\n' \"$first $second\"; ",
        "while read -r -u \"$fd\" line; do echo \"$line\"; done {fd}<input"
    ));
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(result.stdout, b"one two\none\ntwo\n");
}

#[test]
fn variable_descriptors_follow_shell_workers_and_share_offsets() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join("input"), b"one\ntwo\nthree\n").unwrap();
    fs::write(fixture.0.join("child.sh"), b"printf 'script\n' >&\"$1\"\n").unwrap();
    let result = fixture.shell(concat!(
        "exec {input}<input {output}>output; ",
        "(read -r -u \"$input\" first; echo \"$first\" >&$output); ",
        "second=$(read -r -u \"$input\" line; echo \"$line\"); ",
        ": | read -r -u \"$input\" || exit 1; ",
        "if read -r -u \"$input\" rest; then exit 2; fi; ",
        "printf '%s\n' \"$second\" >&$output | cat; ",
        "echo background >&$output & wait $!; ",
        "./child.sh \"$output\"; ",
        "(echo closed >&$output) {output}>&- 2>errors; ",
        "(echo temporary >&3) 3>temporary; ",
        "echo parent >&$output; cat output temporary"
    ));
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"one\ntwo\nbackground\nscript\nparent\ntemporary\n"
    );
    assert!(
        fs::read_to_string(fixture.0.join("errors"))
            .unwrap()
            .contains("Bad file descriptor")
    );
}

#[test]
fn pipeline_status_cwd_and_early_read_end_are_isolated() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.0.join("child")).unwrap();
    let mut data = b"first\n".to_vec();
    data.resize(4 * 1024 * 1024, b'x');
    fs::write(fixture.0.join("data"), &data).unwrap();
    let result = fixture.shell("cd child | pwd; cat data | head -n 1; cat absent | cat");
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        format!("{}\nfirst\n", fixture.0.display()).as_bytes()
    );
    assert!(String::from_utf8_lossy(&result.stderr).starts_with("cat: absent:"));
    assert_eq!(fixture.shell("echo x | cat absent").status.code(), Some(1));
}

#[test]
fn quoted_here_document_delimiter_keeps_body_literal_and_continues_after_terminator() {
    let fixture = Fixture::new();
    let result = fixture.shell("value=expanded\ncat <<'END'\n$value\nEND\necho after");
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"$value\nafter\n");
    assert!(result.stderr.is_empty());

    let result = fixture.shell("cat <<END\none\ntwo\nEND\n");
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"one\ntwo\n");
}

#[test]
fn unquoted_here_documents_expand_without_splitting_or_globbing_and_strip_tabs() {
    let fixture = Fixture::new();
    let result = fixture.shell(
        "value='one two'\ncat <<END\n$value $(printf expanded) *\nEND\n\
         cat <<-STOP\n\tfirst\n\t second\n\tSTOP\n",
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"one two expanded *\nfirst\n second\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn commands_fall_back_to_the_shell_for_text_scripts_without_executable_extensions() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join("helper"), "printf '<%s>\\n' \"$1\"\n").unwrap();
    let result = fixture.shell("./helper argument");
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<argument>\n");
    assert!(result.stderr.is_empty());

    let result = fixture.shell("missing-command\n");
    assert_eq!(result.status.code(), Some(127));
    assert_eq!(
        result.stderr,
        b"wbash: line 1: missing-command: command not found\n"
    );

    fs::write(fixture.0.join("script"), "missing-command\n").unwrap();
    let result = Command::new(WBASH)
        .arg("script")
        .current_dir(&fixture.0)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(127));
    assert_eq!(
        result.stderr,
        b"script: line 1: missing-command: command not found\n"
    );
}

#[test]
fn syntax_is_preflighted_and_redirection_failure_skips_only_its_stage() {
    let fixture = Fixture::new();
    for source in [
        "touch marker; echo |",
        "touch marker; echo >",
        "touch marker; cat <<x",
    ] {
        let result = fixture.shell(source);
        assert_eq!(result.status.code(), Some(2), "{source}: {result:?}");
        assert!(!fixture.0.join("marker").exists());
    }
    let result = fixture.shell("touch marker <absent | cat; >empty; echo next");
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"next\n");
    assert!(!result.stderr.is_empty());
    assert!(!fixture.0.join("marker").exists());
    assert_eq!(fs::read(fixture.0.join("empty")).unwrap(), b"");
}

#[test]
fn native_executable_interoperates_with_builtins_and_ends_after_an_early_reader() {
    let fixture = Fixture::new();
    fixture.probe();
    let input: Vec<_> = (0..=255).cycle().take(64 * 1024).collect();
    fs::write(fixture.0.join("binary"), &input).unwrap();
    let result = fixture.shell(r#"cat binary | "./argv probe.exe" --copy | cat >copied"#);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read(fixture.0.join("copied")).unwrap(), input);

    let result = fixture.shell(r#"".\argv probe.exe" --produce | head -n 1"#);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"first\n");
    assert_eq!(result.stderr, b"probe: diagnostic\n");

    let result = fixture.shell(r#""./argv probe.exe" --produce 2>&1 | head -n 2"#);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"probe: diagnostic\nfirst\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn tail_reads_last_lines_from_a_file_stdin_and_an_independent_entry() {
    let fixture = Fixture::new();
    let input: String = (1..=5000).map(|number| format!("{number}\r\n")).collect();
    fs::write(fixture.0.join("data"), input).unwrap();
    let expected: String = (4991..=5000)
        .map(|number| format!("{number}\r\n"))
        .collect();
    let result = fixture.shell("tail data");
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, expected.as_bytes());
    assert_eq!(
        fixture
            .shell(r#"printf 'one\ntwo\nthree' | tail -n 2"#)
            .stdout,
        b"two\nthree"
    );
    let alias = fixture.0.join("tail.exe");
    fs::copy(env!("CARGO_BIN_EXE_wbash"), &alias).unwrap();
    let result = Command::new(alias)
        .args(["-n", "2", "data"])
        .current_dir(&fixture.0)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"4999\r\n5000\r\n");
}

#[test]
fn ctrl_c_sender() {
    let Ok(target) = std::env::var("WBASH_TEST_CTRL_C_PID") else {
        return;
    };
    unsafe {
        assert_ne!(
            AttachConsole(target.parse().unwrap()),
            0,
            "{}",
            std::io::Error::last_os_error()
        );
        assert_ne!(SetConsoleCtrlHandler(Some(ignore_console_control), 1), 0);
        assert_ne!(GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0), 0);
        std::thread::sleep(Duration::from_millis(250));
        assert_ne!(FreeConsole(), 0);
    }
}

#[test]
fn ctrl_break_sender() {
    let Ok(target) = std::env::var("WBASH_TEST_CTRL_BREAK_PID") else {
        return;
    };
    unsafe {
        assert_ne!(
            AttachConsole(target.parse().unwrap()),
            0,
            "{}",
            std::io::Error::last_os_error()
        );
        assert_ne!(SetConsoleCtrlHandler(Some(ignore_console_control), 1), 0);
        assert_ne!(GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, 0), 0);
        std::thread::sleep(Duration::from_millis(250));
        assert_ne!(FreeConsole(), 0);
    }
}

fn send_ctrl_c(target: u32) {
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "ctrl_c_sender"])
        .env("WBASH_TEST_CTRL_C_PID", target.to_string())
        .creation_flags(DETACHED_PROCESS)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

fn send_ctrl_break(target: u32) {
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "ctrl_break_sender"])
        .env("WBASH_TEST_CTRL_BREAK_PID", target.to_string())
        .creation_flags(DETACHED_PROCESS)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

struct ConsoleRun {
    child: Child,
    lines: Receiver<Vec<u8>>,
}

impl ConsoleRun {
    fn start(fixture: &Fixture, exe: &std::path::Path, args: &[&str]) -> Self {
        let mut child = Command::new(exe)
            .args(args)
            .current_dir(&fixture.0)
            .creation_flags(CREATE_NEW_CONSOLE)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, lines) = mpsc::channel();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            loop {
                let mut line = Vec::new();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) if sender.send(std::mem::take(&mut line)).is_err() => return,
                    Ok(_) => {}
                }
            }
        });
        Self { child, lines }
    }

    fn line(&self) -> Vec<u8> {
        self.lines.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    fn interrupt(&mut self) {
        send_ctrl_c(self.child.id());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(130), "{status:?}");
                let mut errors = self.child.stderr.take().unwrap();
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(&mut errors, &mut bytes).unwrap();
                assert!(bytes.is_empty(), "{}", String::from_utf8_lossy(&bytes));
                return;
            }
            assert!(Instant::now() < deadline, "wbash did not exit after Ctrl+C");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn quit(&mut self) {
        send_ctrl_break(self.child.id());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert_eq!(status.code(), Some(131), "{status:?}");
                let mut errors = self.child.stderr.take().unwrap();
                let mut bytes = Vec::new();
                std::io::Read::read_to_end(&mut errors, &mut bytes).unwrap();
                assert!(bytes.is_empty(), "{}", String::from_utf8_lossy(&bytes));
                return;
            }
            assert!(
                Instant::now() < deadline,
                "wbash did not exit after Ctrl+Break"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ConsoleRun {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn follow_tracks_the_open_file_and_ctrl_c_stops_the_pipeline_and_standalone() {
    let fixture = Fixture::new();
    let path = fixture.0.join("app.log");
    fs::write(&path, b"old\ninitial\n").unwrap();
    let alias = fixture.0.join("tail.exe");
    fs::copy(env!("CARGO_BIN_EXE_wbash"), &alias).unwrap();
    let mut followed = ConsoleRun::start(
        &fixture,
        std::path::Path::new(WBASH),
        &["-c", "tail -n 1 -f app.log | cat; touch continued"],
    );
    assert_eq!(followed.line(), b"initial\n");
    let rotated = fixture.0.join("app.log.old");
    fs::rename(&path, &rotated).unwrap();
    fs::write(&path, b"replacement\n").unwrap();
    let mut file = OpenOptions::new().append(true).open(&rotated).unwrap();
    file.write_all(b"append\r\n").unwrap();
    assert_eq!(followed.line(), b"append\r\n");
    followed.interrupt();
    assert!(!fixture.0.join("continued").exists());
    assert!(followed.lines.recv_timeout(Duration::from_secs(2)).is_err());

    let mut standalone = ConsoleRun::start(&fixture, &alias, &["-n", "1", "-f", "app.log"]);
    assert_eq!(standalone.line(), b"replacement\n");
    standalone.interrupt();
}

#[test]
fn ctrl_break_returns_quit_status_for_a_console_job() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join("app.log"), b"initial\n").unwrap();
    let alias = fixture.0.join("tail.exe");
    fs::copy(env!("CARGO_BIN_EXE_wbash"), &alias).unwrap();
    let mut run = ConsoleRun::start(&fixture, &alias, &["-n", "1", "-f", "app.log"]);
    assert_eq!(run.line(), b"initial\n");
    run.quit();
}

#[test]
fn ctrl_break_runs_quit_trap_and_continues_command_sequence() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join("app.log"), b"initial\n").unwrap();
    let mut run = ConsoleRun::start(
        &fixture,
        std::path::Path::new(WBASH),
        &[
            "-c",
            r#"trap 'printf "caught-%s\n" QUIT' QUIT; tail -n 1 -f app.log; printf 'continued\n'"#,
        ],
    );
    assert_eq!(run.line(), b"initial\n");
    send_ctrl_break(run.child.id());
    assert_eq!(run.line(), b"caught-QUIT\n");
    assert_eq!(run.line(), b"continued\n");
    let status = run.child.wait().unwrap();
    assert_eq!(status.code(), Some(0), "{status:?}");
}

#[test]
fn ctrl_c_reaps_external_descendants_before_returning() {
    let fixture = Fixture::new();
    fixture.probe();
    let mut run = ConsoleRun::start(
        &fixture,
        std::path::Path::new(WBASH),
        &["-c", r#""./argv probe.exe" --spawn-sleeper | cat"#],
    );
    let pid = String::from_utf8(run.line()).unwrap();
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid.trim().parse().unwrap()) };
    assert!(!process.is_null());
    run.interrupt();
    let exited = unsafe { WaitForSingleObject(process, 0) };
    unsafe { CloseHandle(process) };
    assert_eq!(exited, WAIT_OBJECT_0);
}

#[test]
fn ctrl_c_reaps_standalone_xargs_descendants_before_returning() {
    let fixture = Fixture::new();
    fixture.probe();
    let alias = fixture.0.join("xargs.exe");
    fs::copy(env!("CARGO_BIN_EXE_wbash"), &alias).unwrap();
    let mut run = ConsoleRun::start(&fixture, &alias, &["./argv probe.exe", "--spawn-sleeper"]);
    let pid = String::from_utf8(run.line()).unwrap();
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid.trim().parse().unwrap()) };
    assert!(!process.is_null());
    run.interrupt();
    let exited = unsafe { WaitForSingleObject(process, 0) };
    unsafe { CloseHandle(process) };
    assert_eq!(exited, WAIT_OBJECT_0);
}

#[test]
fn ctrl_c_reaps_standalone_find_exec_descendants_before_returning() {
    let fixture = Fixture::new();
    fixture.probe();
    let executable = fixture.0.join("find.exe");
    fs::copy(env!("CARGO_BIN_EXE_wbash"), &executable).unwrap();
    let mut run = ConsoleRun::start(
        &fixture,
        &executable,
        &[
            ".",
            "-maxdepth",
            "0",
            "-exec",
            "./argv probe.exe",
            "--spawn-sleeper",
            ";",
        ],
    );
    let pid = String::from_utf8(run.line()).unwrap();
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid.trim().parse().unwrap()) };
    assert!(!process.is_null());
    run.interrupt();
    let exited = unsafe { WaitForSingleObject(process, 0) };
    unsafe { CloseHandle(process) };
    assert_eq!(exited, WAIT_OBJECT_0);
}
