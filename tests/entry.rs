use std::env;
use std::fs;
use std::io::Write;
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
            "wbash-test-{}-{}-{}",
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
        let name = format!("{command}{}", std::env::consts::EXE_SUFFIX);
        let path = self.0.join(name);
        fs::copy(env!("CARGO_BIN_EXE_wbash"), &path).unwrap();
        path
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[cfg(windows)]
fn script_search_skips_files_without_windows_execute_access() {
    let directory = TestDirectory::new();
    let denied = directory.path().join("denied");
    let allowed = directory.path().join("allowed");
    fs::create_dir(&denied).unwrap();
    fs::create_dir(&allowed).unwrap();
    fs::write(denied.join("probe"), b"printf denied").unwrap();
    fs::write(allowed.join("probe"), b"printf allowed").unwrap();
    let result = Command::new("icacls.exe")
        .arg(denied.join("probe"))
        .args(["/deny", "*S-1-1-0:(X)"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let output = Command::new(WBASH)
        .args([
            "-c",
            "PATH=./denied:./allowed; probe; printf '\\n'; ./denied/probe; printf 'status:%s\\n' \"$?\"",
        ])
        .current_dir(directory.path())
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"allowed\nstatus:126\n", "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Permission denied"),
        "{output:?}"
    );
}

#[test]
#[cfg(windows)]
fn shell_history_tracks_script_commands_and_fc_substitutions() {
    let directory = TestDirectory::new();
    let history = directory.path().join("历史 文件");
    let script = format!(
        "HISTFILE='{}'\nHISTIGNORE='history*:fc*'\nset -o history\necho aa ab\nfc -s a=x\nhistory 4\n",
        history.display()
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-s"])
        .env_remove("BASH_ENV")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"aa ab\necho xx xb\nxx xb\n    1  echo aa ab\n    2  echo xx xb\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn history_replays_here_documents_with_original_line_boundaries() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "set -o history\nhistory -c\nvalue=expanded\ncat <<'END'\n$value\nEND\nhistory\nfc -s cat\n",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("cat <<'END'\n$value\nEND\n\n"), "{stdout}");
    assert!(
        stdout.ends_with("cat <<'END'\n$value\nEND\n\n$value\n"),
        "{stdout}"
    );
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}

#[test]
fn shopt_lists_bash_44_options_without_extended_localvar_options() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "shopt -p; shopt -s localvar_inherit; shopt -q localvar_inherit",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let options = String::from_utf8(output.stdout).unwrap();
    assert!(!options.contains("localvar_inherit"));
    assert!(!options.contains("localvar_unset"));
    assert!(options.contains("shopt -s cmdhist"));
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}

#[test]
fn shell_history_expands_previous_commands_in_script_mode() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "set -o history\nset -H\necho one\n!!\n"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"one\necho one\none\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn history_fc_ranges_and_shopt_queries_match_bash_state() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "HISTIGNORE='history*'\nset -o history\nhistory -s alpha\nhistory -s beta\nhistory -s gamma\nfc -l 2\nset +o history\nshopt -q -o history\nprintf 'status=%s\\n' \"$?\"\n",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"2\t beta\n3\t gamma\nstatus=1\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn bash_option_variables_are_dynamic_and_readonly() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"
shopt -u nullglob
without=$BASHOPTS
shopt -s nullglob
with=$BASHOPTS
case ":$without:" in *:nullglob:*) exit 10;; esac
case ":$with:" in *:nullglob:*) ;; *) exit 11;; esac
printf 'without:%s\nwith:%s\n' "$without" "$with"
declare -p SHELLOPTS BASHOPTS
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let lines: Vec<_> = stdout.lines().collect();
    assert!(lines[0].starts_with("without:"), "{stdout}");
    assert!(!lines[0].contains("nullglob"), "{stdout}");
    assert!(lines[1].contains(":nullglob:"), "{stdout}");
    assert!(lines[2].starts_with("declare -r SHELLOPTS=\""), "{stdout}");
    assert!(lines[3].starts_with("declare -r BASHOPTS=\""), "{stdout}");
    assert!(result.stderr.is_empty(), "{result:?}");

    for command in [
        "SHELLOPTS=changed",
        "BASHOPTS=changed",
        "unset SHELLOPTS",
        "unset BASHOPTS",
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", command])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{command}: {result:?}");
        let name = if command.contains("SHELLOPTS") {
            "SHELLOPTS"
        } else {
            "BASHOPTS"
        };
        let message = if command.starts_with("unset ") {
            format!("{name}: cannot unset: readonly variable")
        } else {
            format!("{name}: readonly variable")
        };
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(&message),
            "{command}: {result:?}"
        );
    }
}

#[test]
fn bash_version_is_available_in_noninteractive_shells() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "printf '%s\\n' \"${BASH_VERSION%\\.*}\""])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"4.4\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn bash_version_is_readonly() {
    for command in ["BASH_VERSION=changed", "unset BASH_VERSION"] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", command])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{command}: {result:?}");
        let expected = if command.starts_with("unset ") {
            "BASH_VERSION: cannot unset: readonly variable"
        } else {
            "BASH_VERSION: readonly variable"
        };
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "{command}: {result:?}"
        );
    }
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "declare -p BASH_VERSION"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -r BASH_VERSION=\"4.4.20(1)-release\"\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn bash_pid_is_integer_readonly_and_not_exported_by_default() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf 'pid:%s\\n' \"$BASHPID\"; declare -p BASHPID; export -p | grep BASHPID || true",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let lines: Vec<_> = stdout.lines().collect();
    assert!(
        lines[0].starts_with("pid:") && lines[0].len() > 4,
        "{stdout}"
    );
    assert!(lines[1].starts_with("declare -ir BASHPID=\""), "{stdout}");
    assert_eq!(lines.len(), 2, "{stdout}");
    assert!(result.stderr.is_empty(), "{result:?}");

    for command in ["BASHPID=changed", "unset BASHPID"] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", command])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{command}: {result:?}");
        let expected = if command.starts_with("unset ") {
            "BASHPID: cannot unset: readonly variable"
        } else {
            "BASHPID: readonly variable"
        };
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "{command}: {result:?}"
        );
    }
}

#[test]
fn parent_pid_is_integer_readonly_and_not_exported_by_default() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf 'ppid:%s\\n' \"$PPID\"; declare -p PPID; export -p | grep PPID || true",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let lines: Vec<_> = stdout.lines().collect();
    assert!(
        lines[0].starts_with("ppid:") && lines[0].len() > 5,
        "{stdout}"
    );
    assert!(lines[1].starts_with("declare -ir PPID=\""), "{stdout}");
    assert_eq!(lines.len(), 2, "{stdout}");
    assert!(result.stderr.is_empty(), "{result:?}");

    for command in ["PPID=changed", "unset PPID"] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", command])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{command}: {result:?}");
        let expected = if command.starts_with("unset ") {
            "PPID: cannot unset: readonly variable"
        } else {
            "PPID: readonly variable"
        };
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "{command}: {result:?}"
        );
    }
}

#[test]
fn timed_and_empty_negated_commands_match_bash_statuses() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "TIMEFORMAT=$'real %2R\\nuser %2U\\nsys %2S'\n!\nprintf 'empty=%s\\n' \"$?\"\n! !\nprintf 'double=%s\\n' \"$?\"\ntime ! echo timed\nprintf 'timed=%s\\n' \"$?\"\n",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"empty=1\ndouble=0\ntimed\ntimed=1\n");
    assert_eq!(output.stderr, b"real 0.00\nuser 0.00\nsys 0.00\n");
}

#[test]
fn keyword_assignments_reach_commands_without_becoming_arguments() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "set -k\nunset WBASH_KEYWORD_TEST\nprintenv WBASH_KEYWORD_TEST WBASH_KEYWORD_TEST=temporary\nprintf 'global:<%s>\\n' \"${WBASH_KEYWORD_TEST-unset}\"\nWBASH_KEYWORD_TEST=persistent\nprintf 'persisted:<%s>\\n' \"$WBASH_KEYWORD_TEST\"\n",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stdout,
        b"temporary\nglobal:<unset>\npersisted:<persistent>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
#[cfg(windows)]
fn public_bc_runs_arbitrary_precision_decimal_expressions() {
    let directory = TestDirectory::new();
    let bc = directory.entry("bc");
    let mut child = Command::new(&bc)
        .args(["-q"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"2+3*4\nscale=4; 22/7\na=123456789012345678901234567890; a*3\nsqrt(81)\n")
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"14\n3.1428\n370370367037037036703703703670\n9.0000\n"
    );
    let shell = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "printf '7/2\\n' | bc -q"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(shell.status.code(), Some(0), "{shell:?}");
    assert_eq!(shell.stdout, b"3\n");
    let invalid = Command::new(&bc).args(["--bad"]).output().unwrap();
    assert_eq!(invalid.status.code(), Some(1), "{invalid:?}");
}

#[test]
#[cfg(windows)]
fn public_bc_streams_and_respects_decimal_scales() {
    use std::io::{BufRead, BufReader};

    let directory = TestDirectory::new();
    let mut child = Command::new(directory.entry("bc"))
        .args(["-q", "-l"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let stdin = child.stdin.as_mut().unwrap();
    stdin.write_all(b"scale=3; 1/2; 5%2; 1.20*2.0\n").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    for expected in [".500\n", "0\n", "2.400\n"] {
        line.clear();
        stdout.read_line(&mut line).unwrap();
        assert_eq!(line, expected);
    }
    stdin
        .write_all(b"scale=10; s(0); c(0); a(1); l(1); e(0); j(0,0)\n")
        .unwrap();
    drop(child.stdin.take());
    let mut remaining = String::new();
    std::io::Read::read_to_string(&mut stdout, &mut remaining).unwrap();
    assert_eq!(
        remaining,
        "0\n1.0000000000\n.7853981633\n0\n1.0000000000\n1.0000000000\n"
    );
    assert!(child.wait().unwrap().success());
}

#[test]
#[cfg(windows)]
fn public_jq_filters_streams_and_binds_arguments() {
    let directory = TestDirectory::new();
    let jq = directory.entry("jq");
    let run = |arguments: &[&str], input: &[u8]| {
        let mut child = Command::new(&jq)
            .current_dir(directory.path())
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.as_mut().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    };
    let result = run(
        &["-c", ".items | map(.n) | add"],
        br#"{"items":[{"n":2},{"n":3}]}"#,
    );
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"5\n");
    assert!(result.stderr.is_empty());
    let bindings = run(
        &[
            "-nc",
            "--arg",
            "name",
            "中文",
            "--argjson",
            "n",
            "42",
            "{name:$name,n:$n}",
        ],
        b"",
    );
    assert_eq!(bindings.status.code(), Some(0), "{bindings:?}");
    assert_eq!(bindings.stdout, "{\"name\":\"中文\",\"n\":42}\n".as_bytes());
    let inputs = run(&["-nc", "[inputs]"], b"1\n2\n3\n");
    assert_eq!(inputs.status.code(), Some(0), "{inputs:?}");
    assert_eq!(inputs.stdout, b"[1,2,3]\n");
    let raw = run(&["-Rs", "."], "中文\nnext\n".as_bytes());
    assert_eq!(raw.status.code(), Some(0), "{raw:?}");
    assert_eq!(raw.stdout, "\"中文\\nnext\\n\"\n".as_bytes());
    let status = run(&["-e", ".missing"], b"{}\n");
    assert_eq!(status.status.code(), Some(1), "{status:?}");
    let invalid = run(&["."], b"{bad}\n");
    assert_eq!(invalid.status.code(), Some(4), "{invalid:?}");
    let syntax = run(&["-n", ".["], b"");
    assert_eq!(syntax.status.code(), Some(3), "{syntax:?}");
}

#[test]
#[cfg(windows)]
fn public_jq_reads_filter_files_and_keeps_input_order() {
    let directory = TestDirectory::new();
    std::fs::write(
        directory.path().join("filter.jq"),
        "input_filename + \":\" + (.n|tostring)",
    )
    .unwrap();
    std::fs::write(directory.path().join("第一.json"), "{\"n\":1}\n").unwrap();
    std::fs::write(directory.path().join("second.json"), "{\"n\":2}\n").unwrap();
    let result = Command::new(directory.entry("jq"))
        .current_dir(directory.path())
        .args(["-r", "-f", "filter.jq", "第一.json", "second.json"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, "第一.json:1\nsecond.json:2\n".as_bytes());
}

#[test]
#[cfg(windows)]
fn public_top_samples_processes_in_batch_mode() {
    let directory = TestDirectory::new();
    let top = directory.entry("top");
    let pid = std::process::id().to_string();
    let result = Command::new(&top)
        .args(["-b", "-n", "2", "-d", "0.1", "-p", &pid, "-o", "PID"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    let text = String::from_utf8(result.stdout).unwrap();
    assert_eq!(text.matches("%Cpu(s):").count(), 2);
    assert_eq!(
        text.lines()
            .filter(|line| line.split_whitespace().next() == Some(&pid))
            .count(),
        2
    );
    let shell = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "top -b -n 1 -p \"$1\"", "wbash", &pid])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(shell.status.code(), Some(0), "{shell:?}");
    assert!(String::from_utf8_lossy(&shell.stdout).contains(&pid));
    let fields = Command::new(&top).arg("-O").output().unwrap();
    assert!(String::from_utf8_lossy(&fields.stdout).contains("%CPU"));
    let invalid = Command::new(&top).args(["-o", "unknown"]).output().unwrap();
    assert_eq!(invalid.status.code(), Some(2), "{invalid:?}");
}

#[test]
#[cfg(windows)]
fn public_nohup_preserves_status_and_survives_shell_exit() {
    let directory = TestDirectory::new();
    let nohup = directory.entry("nohup");
    let shell = env!("CARGO_BIN_EXE_wbash");
    let result = Command::new(&nohup)
        .args(["printf", "%s", "中文路径"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, "中文路径".as_bytes());
    let failed = Command::new(&nohup)
        .args(["cmd.exe", "/d", "/c", "exit", "7"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(7), "{failed:?}");
    let missing = Command::new(&nohup)
        .arg("wbash-no-such-command")
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(127), "{missing:?}");
    let mut parent = Command::new(shell)
        .args([
            "-c",
            "nohup \"$1\" -c \"$2\"",
            "wbash",
            shell,
            "printf ready > ready; sleep 2; printf done > done",
        ])
        .current_dir(directory.path())
        .env_remove("BASH_ENV")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let wait_for = |path: &Path| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        path.exists()
    };
    let ready = wait_for(&directory.path().join("ready"));
    let _ = parent.kill();
    let _ = parent.wait();
    assert!(ready, "detached command did not start");
    assert!(
        wait_for(&directory.path().join("done")),
        "detached command stopped with its shell"
    );
    assert_eq!(fs::read(directory.path().join("done")).unwrap(), b"done");
}

#[test]
#[cfg(windows)]
fn public_watch_repeats_commands_and_reports_failures() {
    let directory = TestDirectory::new();
    let watch = directory.entry("watch");
    let shell = env!("CARGO_BIN_EXE_wbash");
    for (executable, arguments) in [
        (
            watch.as_os_str(),
            vec!["-t", "-q", "1", "-n", "0.1", "printf hello"],
        ),
        (
            std::ffi::OsStr::new(shell),
            vec!["-c", "watch -t -q 1 -n 0.1 'printf hello'"],
        ),
    ] {
        let result = Command::new(executable)
            .args(&arguments)
            .env_remove("BASH_ENV")
            .env_remove("WATCH_INTERVAL")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        assert_eq!(result.stdout, b"hello\r\nhello\r\n");
        assert!(result.stderr.is_empty(), "{result:?}");
    }
    let failed = Command::new(&watch)
        .args(["-t", "-e", "-x", "cmd.exe", "/d", "/c", "exit", "7"])
        .env_remove("WATCH_INTERVAL")
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(7), "{failed:?}");
    let changed = Command::new(&watch)
        .args([
            "--no-title",
            "--chgexit",
            "--interval=0.1",
            "echo tick >> ticks; cat ticks",
        ])
        .env_remove("WATCH_INTERVAL")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(changed.status.code(), Some(0), "{changed:?}");
    assert_eq!(changed.stdout, b"tick\r\ntick\r\ntick\r\n");
    assert!(changed.stderr.is_empty(), "{changed:?}");
    let invalid = Command::new(&watch)
        .args(["-f", "-g", "echo"])
        .env_remove("WATCH_INTERVAL")
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2), "{invalid:?}");
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("cannot be combined"));
}

#[test]
#[cfg(windows)]
fn public_ssh_and_scp_forward_to_windows_openssh() {
    let directory = TestDirectory::new();
    let missing = directory.path().join("missing-client");
    let ssh = directory.entry("ssh");
    let scp = directory.entry("scp");
    let unavailable = Command::new(&ssh)
        .arg("-V")
        .env("WBASH_OPENSSH_DIR", &missing)
        .output()
        .unwrap();
    assert_eq!(unavailable.status.code(), Some(127), "{unavailable:?}");
    assert!(String::from_utf8_lossy(&unavailable.stderr).contains("OpenSSH client not found"));
    for (name, executable) in [("ssh", &ssh), ("scp", &scp)] {
        let help = Command::new(executable).arg("--help").output().unwrap();
        assert_eq!(help.status.code(), Some(0), "{help:?}");
        let help = String::from_utf8(help.stdout).unwrap();
        assert!(help.contains(name) && help.contains("Usage:") && help.contains("--help"));
    }
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/OpenSSH");
    if !system.join("ssh.exe").is_file() || !system.join("scp.exe").is_file() {
        return;
    }
    let version = Command::new(ssh)
        .arg("-V")
        .env("WBASH_OPENSSH_DIR", &system)
        .output()
        .unwrap();
    assert_eq!(version.status.code(), Some(0), "{version:?}");
    assert!(String::from_utf8_lossy(&version.stderr).contains("OpenSSH"));
    let redirected = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "ssh -V 2> 'version.txt'"])
        .env("WBASH_OPENSSH_DIR", &system)
        .env_remove("BASH_ENV")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(redirected.status.code(), Some(0), "{redirected:?}");
    assert!(redirected.stdout.is_empty() && redirected.stderr.is_empty());
    assert!(
        String::from_utf8_lossy(&fs::read(directory.path().join("version.txt")).unwrap())
            .contains("OpenSSH")
    );
    fs::write(directory.path().join("源 file.txt"), b"copy contents\0\xff").unwrap();
    let copied = Command::new(scp)
        .args(["-q", "源 file.txt", "目标 file.txt"])
        .env("WBASH_OPENSSH_DIR", &system)
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(copied.status.code(), Some(0), "{copied:?}");
    assert_eq!(
        fs::read(directory.path().join("目标 file.txt")).unwrap(),
        b"copy contents\0\xff"
    );
    let shell_copy = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "scp '源 file.txt' 'shell copy.txt'"])
        .env("WBASH_OPENSSH_DIR", &system)
        .env_remove("BASH_ENV")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(shell_copy.status.code(), Some(0), "{shell_copy:?}");
    assert_eq!(
        fs::read(directory.path().join("shell copy.txt")).unwrap(),
        b"copy contents\0\xff"
    );
    let native = Command::new(system.join("scp.exe"))
        .arg("-!")
        .output()
        .unwrap();
    let forwarded = Command::new(directory.path().join("scp.exe"))
        .arg("-!")
        .env("WBASH_OPENSSH_DIR", &system)
        .output()
        .unwrap();
    assert_eq!(forwarded.status.code(), native.status.code());
    assert_eq!(forwarded.stdout, native.stdout);
    let native_error = String::from_utf8(native.stderr).unwrap();
    let forwarded_error = String::from_utf8(forwarded.stderr).unwrap();
    assert_eq!(
        forwarded_error.split_once(": ").map(|(_, message)| message),
        native_error.split_once(": ").map(|(_, message)| message)
    );
    assert!(forwarded_error.contains("unknown option"));
}

#[test]
#[cfg(windows)]
fn public_pgrep_and_pkill_select_and_signal_a_test_child() {
    let directory = TestDirectory::new();
    let probe_name = format!("wbash-probe-{}", std::process::id());
    let probe_path = directory.path().join(format!("{probe_name}.exe"));
    fs::copy(env!("CARGO_BIN_EXE_wbash"), &probe_path).unwrap();
    let mut child = Command::new(&probe_path)
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let parent = std::process::id().to_string();
    let pattern = format!("{probe_name}\\.exe");
    let pgrep = directory.entry("pgrep");
    let pkill = directory.entry("pkill");
    let names = Command::new(&pgrep)
        .args(["-P", &parent, "-xl", &pattern])
        .output()
        .unwrap();
    let full = Command::new(&pgrep)
        .args(["-P", &parent, "-fc", &probe_name])
        .output()
        .unwrap();
    let check = Command::new(&pkill)
        .args(["-0", "-P", &parent, "-x", &pattern])
        .output()
        .unwrap();
    let signal = Command::new(&pkill)
        .args(["-TERM", "-P", &parent, "-x", &pattern])
        .output()
        .unwrap();
    let mut status = None;
    for _ in 0..100 {
        status = child.try_wait().unwrap();
        if status.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert_eq!(names.status.code(), Some(0), "{names:?}");
    assert!(String::from_utf8_lossy(&names.stdout).starts_with(&child.id().to_string()));
    assert_eq!(full.status.code(), Some(0), "{full:?}");
    assert_eq!(full.stdout, b"1\n");
    assert_eq!(check.status.code(), Some(0), "{check:?}");
    assert_eq!(signal.status.code(), Some(0), "{signal:?}");
    assert_eq!(status.and_then(|status| status.code()), Some(143));
    for (name, executable) in [("pgrep", pgrep), ("pkill", pkill)] {
        let help = Command::new(executable).arg("--help").output().unwrap();
        assert_eq!(help.status.code(), Some(0), "{help:?}");
        assert!(help.stderr.is_empty());
        let help = String::from_utf8(help.stdout).unwrap();
        assert!(help.contains(name) && help.contains("Usage:") && help.contains("--help"));
    }
}

#[test]
#[cfg(windows)]
fn public_id_and_clear_use_windows_identity_and_terminal_sequences() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "id -u; id -g; id -G; id -un; clear -x"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    let text = String::from_utf8(result.stdout).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 5);
    assert!(lines[0].parse::<u32>().is_ok() && lines[1].parse::<u32>().is_ok());
    assert!(
        lines[2]
            .split_whitespace()
            .all(|value| value.parse::<u32>().is_ok())
    );
    assert!(!lines[3].is_empty());
    assert_eq!(lines[4], "\x1b[H\x1b[2J");

    let id = directory.entry("id");
    let zero = Command::new(&id).args(["-uz"]).output().unwrap();
    assert_eq!(zero.status.code(), Some(0), "{zero:?}");
    assert_eq!(zero.stdout, format!("{}\0", lines[0]).as_bytes());
    let invalid = Command::new(&id).args(["-u", "-g"]).output().unwrap();
    assert!(!invalid.status.success() && !invalid.stderr.is_empty());
    for (name, executable) in [("id", id), ("clear", directory.entry("clear"))] {
        let help = Command::new(executable).arg("--help").output().unwrap();
        assert_eq!(help.status.code(), Some(0), "{help:?}");
        assert!(help.stderr.is_empty());
        let help = String::from_utf8(help.stdout).unwrap();
        assert!(help.contains(name) && help.contains("Usage:") && help.contains("--help"));
    }
}

#[test]
#[cfg(windows)]
fn public_uname_and_timeout_report_platform_and_child_status() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "uname -s; timeout 5 cmd.exe /d /c exit 23"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(23), "{result:?}");
    assert_eq!(result.stdout, b"Windows_NT\n");
    assert!(result.stderr.is_empty(), "{result:?}");

    let timeout = directory.entry("timeout");
    let expired = Command::new(&timeout)
        .args(["0.2", env!("CARGO_BIN_EXE_wbash"), "-c", "sleep 5"])
        .output()
        .unwrap();
    assert_eq!(expired.status.code(), Some(124), "{expired:?}");
    assert!(expired.stdout.is_empty() && expired.stderr.is_empty());
    let invalid = Command::new(&timeout)
        .args(["invalid", "cmd.exe"])
        .output()
        .unwrap();
    assert!(!invalid.status.success() && !invalid.stderr.is_empty());

    for (command, executable) in [("timeout", timeout), ("uname", directory.entry("uname"))] {
        let help = Command::new(executable).arg("--help").output().unwrap();
        assert_eq!(help.status.code(), Some(0), "{help:?}");
        assert!(help.stderr.is_empty());
        let help = String::from_utf8(help.stdout).unwrap();
        assert!(help.contains(command) && help.contains("--help"), "{help}");
    }
}

#[test]
fn public_date_and_env_support_fixed_values_and_child_status() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "date -u -d @0 +%Y-%m-%d; env -i WBASH_TEST=value"])
        .env("WBASH_MUST_NOT_LEAK", "inherited")
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"1970-01-01\nWBASH_TEST=value\n");
    assert!(result.stderr.is_empty(), "{result:?}");

    let date = directory.entry("date");
    let invalid = Command::new(&date)
        .args(["-u", "-d", "not a valid date"])
        .output()
        .unwrap();
    assert!(!invalid.status.success(), "{invalid:?}");
    assert!(invalid.stdout.is_empty() && !invalid.stderr.is_empty());
    let env_command = directory.entry("env");
    let child = Command::new(&env_command)
        .args([
            "-i",
            "WBASH_TEST=value",
            env!("CARGO_BIN_EXE_wbash"),
            "-c",
            "exit 23",
        ])
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(23), "{child:?}");
    assert!(
        child.stdout.is_empty() && child.stderr.is_empty(),
        "{child:?}"
    );

    for (command, executable) in [("date", date), ("env", env_command)] {
        let help = Command::new(executable).arg("--help").output().unwrap();
        assert_eq!(help.status.code(), Some(0), "{help:?}");
        assert!(help.stderr.is_empty());
        let help = String::from_utf8(help.stdout).unwrap();
        assert!(help.contains(command) && help.contains("--help"), "{help}");
    }
}

#[test]
fn public_help_describes_startup_without_executing_a_script() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["--help", "missing.sh"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    let help = String::from_utf8(result.stdout).unwrap();
    for expected in [
        "Usage:",
        "-c command",
        "-s",
        "-o name",
        "--posix",
        "Examples:",
    ] {
        assert!(help.contains(expected), "missing {expected}: {help}");
    }
}

#[test]
fn every_published_entry_provides_help() {
    let directory = TestDirectory::new();
    for name in include_str!("../src/commands.txt").split_whitespace() {
        let executable = directory.entry(name);
        let result = Command::new(executable)
            .arg("--help")
            .env_remove("BASH_ENV")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(0), "{name}: {result:?}");
        assert!(result.stderr.is_empty(), "{name}: {result:?}");
        let help = String::from_utf8(result.stdout).unwrap();
        assert!(help.contains(name), "{name}: {help}");
        assert!(
            help.contains("Usage:") && help.contains("--help"),
            "{name}: {help}"
        );
    }
}

#[test]
fn builtin_help_rejects_utilities_and_disabled_builtins() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "builtin cat --help; printf 'utility:%s\\n' \"$?\"; enable -n read; builtin read --help; printf 'disabled:%s\\n' \"$?\"; PATH= read --help; printf 'direct:%s\\n' \"$?\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"utility:1\ndisabled:1\ndirect:127\n");
    let errors = String::from_utf8(result.stderr).unwrap();
    assert!(errors.contains("cat: not a shell builtin"), "{errors}");
    assert!(errors.contains("read: not a shell builtin"), "{errors}");
}

#[test]
fn subshell_redirection_errors_keep_the_script_location() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("diagnostic.sh"),
        "\n( : > missing/file )\nvalue=$( : > missing/file )\nset -- a; : \"${@:1:$(($# - 2))}\"\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./diagnostic.sh")
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stdout.is_empty());
    let errors = String::from_utf8(result.stderr).unwrap();
    assert!(
        errors.contains("./diagnostic.sh: line 2: missing/file: No such file or directory"),
        "{errors}"
    );
    assert!(
        errors.contains("./diagnostic.sh: line 3: missing/file: No such file or directory"),
        "{errors}"
    );
    assert!(
        errors.contains("./diagnostic.sh: line 4: $(($# - 2)): substring expression < 0"),
        "{errors}"
    );
}

#[test]
fn shell_builtin_help_uses_command_resolution_and_redirects() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "read --help >read-help; command --help >command-help; builtin trap --help >trap-help; echo() { printf 'function:%s\\n' \"$1\"; }; echo --help; builtin echo --help >echo-help",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"function:--help\n");
    assert!(result.stderr.is_empty(), "{result:?}");
    for (filename, command) in [
        ("read-help", "read"),
        ("command-help", "command"),
        ("trap-help", "trap"),
        ("echo-help", "echo"),
    ] {
        let help = fs::read_to_string(directory.path().join(filename)).unwrap();
        assert!(help.starts_with(command), "{help}");
        assert!(
            help.contains("Usage:") && help.contains("Example:"),
            "{help}"
        );
    }
    let standalone = directory.entry("echo");
    let result = Command::new(standalone).arg("--help").output().unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stdout).starts_with("echo -"));
    assert!(result.stderr.is_empty());
}

#[test]
fn declared_help_times_and_suspend_builtins_are_dispatched() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "type help times suspend; help -d read; help >all-help; help missing 2>missing-help || printf 'missing:%s\\n' \"$?\"; help times >times-help; times; suspend -z 2>suspend-error; printf 'suspend:%s\\n' \"$?\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.contains("help is a shell builtin"), "{stdout}");
    assert!(stdout.contains("times is a shell builtin"), "{stdout}");
    assert!(stdout.contains("suspend is a shell builtin"), "{stdout}");
    assert!(stdout.contains("read -"), "{stdout}");
    assert!(stdout.contains("missing:1"), "{stdout}");
    let time_lines: Vec<_> = stdout
        .lines()
        .filter(|line| line.split_whitespace().count() == 2)
        .collect();
    assert_eq!(time_lines.len(), 2, "{stdout}");
    assert!(
        fs::read_to_string(directory.path().join("times-help"))
            .unwrap()
            .starts_with("times - ")
    );
    let all_help = fs::read_to_string(directory.path().join("all-help")).unwrap();
    assert!(all_help.contains("Shell commands:"), "{all_help}");
    assert!(all_help.contains("times - "), "{all_help}");
    assert!(
        fs::read_to_string(directory.path().join("missing-help"))
            .unwrap()
            .contains("no help topics")
    );
    assert!(
        fs::read_to_string(directory.path().join("suspend-error"))
            .unwrap()
            .contains("invalid option")
    );
    assert!(stdout.contains("suspend:2"), "{stdout}");
}

#[test]
fn programmable_completion_specs_and_generators_share_shell_state() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"complete -W 'start stop status' -P pre- -S : tool
complete -p tool
compgen -W 'start stop status' -X '&op*' -P '[' -S ']' -- st
compopt -o nospace tool
compopt tool
complete -r tool
complete -p tool 2>/dev/null || printf 'removed\n'
suggest() { COMPREPLY=("$2-one" "$2-two"); }
compgen -F suggest -- value
compgen -W 'one two' missing || printf 'no-match\n'"#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"complete -W 'start stop status' -P 'pre-' -S ':' tool\n[start]\n[status]\ncompopt -o nospace tool\nremoved\nvalue-one\nvalue-two\nno-match\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn programmable_completion_validates_options_and_preserves_pipeline_isolation() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "complete -W 'one two' tool; complete -r tool | cat; complete -p tool; compgen -W 'one two' -- t | cat; compgen -A invalid 2>/dev/null || printf 'invalid:%s\\n' \"$?\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"complete -W 'one two' tool\ntwo\ninvalid:2\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn programmable_completion_expands_words_and_runs_command_generators() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"items='red blue'
compgen -W '$items {one,two} "two words"' -- ''
generator() { printf 'from:%s\n' "$2"; }
compgen -C generator -- word
compgen -A function -- marker
marker() { :; }
compgen -A function -- marker
complete -W words 2>/dev/null || printf 'missing:%s\n' "$?""#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"red\nblue\none\ntwo\ntwo words\nfrom:word\nmarker\nmissing:2\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn programmable_file_completion_honors_fignore_and_force_fignore() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("visible.txt"), b"").unwrap();
    fs::write(directory.path().join("visible.log"), b"").unwrap();
    fs::write(directory.path().join("only.txt"), b"").unwrap();
    let run = |script: &str| {
        Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", script])
            .current_dir(directory.path())
            .env_remove("BASH_ENV")
            .output()
            .unwrap()
    };
    let filtered = run("FIGNORE=.txt; compgen -f -- ''");
    assert_eq!(filtered.status.code(), Some(0), "{filtered:?}");
    assert_eq!(filtered.stdout, b"visible.log\n");
    assert!(filtered.stderr.is_empty(), "{filtered:?}");
    let fallback = run("FIGNORE=.txt; shopt -u force_fignore; compgen -f -- only");
    assert_eq!(fallback.status.code(), Some(0), "{fallback:?}");
    assert_eq!(fallback.stdout, b"only.txt\n");
    assert!(fallback.stderr.is_empty(), "{fallback:?}");
}

#[test]
fn programmable_completion_exports_wordbreaks_to_functions() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"COMP_WORDBREAKS=:
suggest() { if [[ $COMP_WORDBREAKS == : ]]; then COMPREPLY=(custom); else COMPREPLY=(missing); fi; }
compgen -F suggest -- value"#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"custom\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_command_string_keeps_stdin_and_returns_the_command_status() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "cat; exit 23"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let data = b"public command input\r\n\0\xff";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), data).unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(23), "{result:?}");
    assert_eq!(result.stdout, data);
    assert!(result.stderr.is_empty());
}

#[test]
fn public_exit_trap_runs_before_the_shell_returns() {
    let directory = TestDirectory::new();
    let marker = directory.path().join("cleanup marker");
    let command = format!(
        "trap 'printf cleanup > \"{}\"' EXIT; printf body; exit 23",
        marker.display()
    );
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", &command])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(23), "{result:?}");
    assert_eq!(result.stdout, b"body");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(fs::read(marker).unwrap(), b"cleanup");
}

#[test]
fn public_hup_trap_runs_without_replacing_the_default_signal_status() {
    let trapped = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "trap 'printf trapped' HUP; kill -HUP $$; printf after",
        ])
        .output()
        .unwrap();
    assert_eq!(trapped.status.code(), Some(0), "{trapped:?}");
    assert_eq!(trapped.stdout, b"trappedafter");
    assert!(trapped.stderr.is_empty(), "{trapped:?}");

    let default_action = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "kill -HUP $$; printf after"])
        .output()
        .unwrap();
    assert_eq!(
        default_action.status.code(),
        Some(129),
        "{default_action:?}"
    );
    assert!(default_action.stdout.is_empty(), "{default_action:?}");
    assert!(default_action.stderr.is_empty(), "{default_action:?}");
}

#[test]
fn script_diagnostics_keep_posix_relative_spelling() {
    let directory = TestDirectory::new();
    let script = directory.path().join("relative-script.sh");
    fs::write(&script, b"missing_command_for_relative_script\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./relative-script.sh")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(127), "{result:?}");
    assert_eq!(
        result.stderr,
        b"./relative-script.sh: line 1: missing_command_for_relative_script: command not found\n"
    );
}

#[test]
fn nested_relative_script_diagnostics_normalize_windows_separators() {
    let directory = TestDirectory::new();
    let nested = directory.path().join("nested");
    fs::create_dir(&nested).unwrap();
    let script = nested.join("relative-script.sh");
    fs::write(&script, b"missing_command_for_nested_relative_script\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg(r".\nested\relative-script.sh")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(127), "{result:?}");
    assert_eq!(
        result.stderr,
        b"./nested/relative-script.sh: line 1: missing_command_for_nested_relative_script: command not found\n"
    );
}

#[test]
fn command_substitution_diagnostics_keep_the_parent_script_context() {
    let directory = TestDirectory::new();
    let script = directory.path().join("substitution-script.sh");
    fs::write(&script, b": <(./missing-substitution-file)\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./substitution-script.sh")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert_eq!(
        result.stderr,
        b"./substitution-script.sh: line 1: ./missing-substitution-file: No such file or directory\n"
    );
}

#[test]
fn trap_print_accepts_numeric_exit_signal_filters() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "trap 'echo exit' EXIT; trap -p 0; trap -p EXIT; trap - EXIT",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"trap -- 'echo exit' EXIT\ntrap -- 'echo exit' EXIT\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn trap_print_reuses_actions_containing_single_quotes() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "trap \"printf 'quoted'\" INT; trap -p INT"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"trap -- 'printf '\\''quoted'\\''' SIGINT\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn trap_without_options_reuses_actions_containing_single_quotes() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "trap \"printf 'quoted'\" INT; trap"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"trap -- 'printf '\\''quoted'\\''' SIGINT\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn trap_accepts_combined_options_and_option_terminator() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "trap 'echo caught' INT; trap -p -- INT; trap -lp | head -n 1",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(
        result.stdout.starts_with(b"trap -- 'echo caught' SIGINT\n"),
        "{result:?}"
    );
    assert!(result.stdout.contains(&b'1'), "{result:?}");
    assert!(result.stdout.contains(&b'S'), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn trap_single_signal_spec_reverts_the_existing_trap() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "trap 'echo caught' INT; trap INT; trap -p INT; trap 'echo exit' 0; trap 0; trap -p EXIT",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn xtrace_reports_expanded_words_and_nested_commands_to_stderr() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .env_remove("PS4")
        .args([
            "-xc",
            r#"PS4='[${label}] '; label=trace
f() { printf '%s\n' "$1"; }
value=$(printf 'two words')
f "$value"
[[ -n "$value" ]]
: "$-"
eval ': evaluated'
set +x
printf done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"two words\ndone");
    assert_eq!(
        result.stderr,
        b"+ PS4='[${label}] '\n[] label=trace\n[[trace] printf 'two words'\n[trace] value='two words'\n[trace] f 'two words'\n[trace] printf '%s\\n' 'two words'\n[trace] [[ -n two words ]]\n[trace] : hxB\n[trace] eval ': evaluated'\n[[trace] : evaluated\n[trace] set +x\n"
    );
}

#[test]
fn xtrace_uses_and_closes_the_persistent_trace_descriptor() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env_remove("BASH_XTRACEFD")
        .env_remove("PS4")
        .args([
            "-c",
            "exec 4>trace; BASH_XTRACEFD=4; set -o xtrace; echo body; unset BASH_XTRACEFD; echo restored; set +o xtrace; echo silent",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"body\nrestored\nsilent\n");
    assert_eq!(result.stderr, b"+ echo restored\n+ set +o xtrace\n");
    assert_eq!(
        fs::read(directory.path().join("trace")).unwrap(),
        b"+ echo body\n+ unset BASH_XTRACEFD\n"
    );
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "exec 4>closed; BASH_XTRACEFD=4; unset BASH_XTRACEFD; echo error >&4",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("4: Bad file descriptor"));
}

#[test]
fn err_trap_preserves_failure_status_and_obeys_errtrace() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"
trap 'printf "ERR %s %s [%s]\n" "$?" "$BASH_COMMAND" "${PIPESTATUS[*]}"' ERR
false && echo wrong
! true
if false; then echo wrong; fi
false | true
set -o pipefail
false | true
printf 'status %s [%s]\n' "$?" "${PIPESTATUS[*]}"
trap 'printf "ERR %s\n" "$?"' ERR
f() { false; echo inside; }
f
value=$(false; echo plain)
printf '%s\n' "$value"
set -E
f
value=$(false; echo inherited)
printf '%s\n' "$value"
set +E
f
set -e
false
echo wrong"#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"ERR 1 true [1 0]\nstatus 1 [1 0]\ninside\nplain\nERR 1\ninside\nERR 1\ninherited\ninside\nERR 1\n"
    );
}

#[test]
fn err_trap_is_not_reentered_and_can_disable_errexit() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-cE",
            r#"
trap -- 'set +e; printf "outer=%s inner=%s\n" "$BASH_COMMAND" "$(printf "%s" "$BASH_COMMAND"; false)"; false' ERR
set -e
false
printf 'continued %s\n' "$?"
trap - err
false
echo done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"outer=false inner=false\ncontinued 1\ndone\n"
    );
}

#[test]
fn public_array_pattern_replacement_keeps_nested_quotes_balanced() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "values=(a b c)\ntransformed=(\"${values[@]/#/\"-iname '\"}\")\nprintf '<%s>\\n' \"${transformed[@]}\"",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"<-iname 'a>\n<-iname 'b>\n<-iname 'c>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_parameter_defaults_keep_nested_quote_removal_semantics() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"unset dbg other
value=expanded
printf '<%s>\n' "${dbg-'"'hey}" "${dbg-'"hey'}" "${dbg-"hey"}" "${dbg-'hey $value'}"
printf '<%s>\n' "${dbg-  a  \q \}  }" "${dbg-"a \q \} "}" "${dbg-${other-'"'hey}}"
printf '<%s>\n' "${dbg-$(printf '%s' '} "')}" "${dbg-`printf '%s' '}'`}" "${dbg-"}"}"
printf '<%s>\n' "${dbg-$'a\nb'}" "${dbg-#lead (say hi) }"
printf '<%s>\n' "${dbg:="assigned value"}" "$dbg""#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<''hey>\n<'hey'>\n<hey>\n<'hey expanded'>\n<  a  \\q }  >\n<a q } >\n<''hey>\n<} \">\n<}>\n<}>\n<a\nb>\n<#lead (say hi) >\n<assigned value>\n<assigned value>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_startup_ifs_can_be_saved_and_restored_for_array_expansion() {
    let source = r#"declare -p IFS
printf 'startup:<%s>\n' "$IFS"
saved=$IFS
IFS=
values=('a b' 'c d' 'e f')
printf 'empty:<%s>\n' ${values[@]:1:2}
IFS=$saved
printf 'restored:<%s>\n' ${values[@]:1:2}
unset IFS
printf 'unset:<%s>\n' "${IFS-unset}"
printf 'unset-slice:<%s>\n' ${values[@]:1:2}"#;
    for inherited in [None, Some(",")] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wbash"));
        command.args(["-c", source]).env_remove("BASH_ENV");
        if let Some(value) = inherited {
            command.env("IFS", value);
        } else {
            command.env_remove("IFS");
        }
        let result = command.output().unwrap();
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        let declaration = if inherited.is_some() {
            b"declare -x IFS=$' \\t\\n'\n"
        } else {
            b"declare -- IFS=$' \\t\\n'\n"
        };
        assert_eq!(
            result.stdout.strip_prefix(declaration).unwrap(),
            b"startup:< \t\n>\nempty:<c d>\nempty:<e f>\n\
              restored:<c>\nrestored:<d>\nrestored:<e>\nrestored:<f>\n\
              unset:<unset>\nunset-slice:<c>\nunset-slice:<d>\nunset-slice:<e>\nunset-slice:<f>\n"
        );
        assert!(result.stderr.is_empty(), "{result:?}");
    }
}

#[test]
fn public_set_single_dash_ends_options_and_preserves_parameters_without_operands() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"set -- kept 'two words'
set -
printf 'kept:<%s>\n' "$#" "$@"
IFS=
value=abc
set - ${value/b/1 2 3}
printf 'replacement:<%s>\n' "$#" "$@"
set - -u -- last
printf 'option-like:<%s>\n' "$#" "$@"
set --
printf 'cleared:<%s>\n' "$#""#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"kept:<2>\nkept:<kept>\nkept:<two words>\nreplacement:<1>\nreplacement:<a1 2 3c>\n\
          option-like:<3>\noption-like:<-u>\noption-like:<-->\noption-like:<last>\ncleared:<0>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_noninteractive_shell_loads_bash_env_before_the_command() {
    let directory = TestDirectory::new();
    let startup = directory.path().join("bash-env");
    fs::write(
        &startup,
        "startup_value=loaded\nstartup_function() { printf 'from-startup\\n'; }\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "startup_function; printf '%s\\n' \"$startup_value\""])
        .env("BASH_ENV", startup)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"from-startup\nloaded\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn underscore_special_parameter_tracks_the_previous_command_argument() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"printf '%s\n' first second
printf 'before:<%s>\n' "$_"
show_last() { printf 'function:<%s>\n' "$_"; }
show_last function-argument
printf 'after:<%s>\n' "$_""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"first\nsecond\nbefore:<second>\nfunction:<function-argument>\nafter:<function-argument>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn underscore_special_parameter_is_initialized_before_nounset_commands() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-u",
            "-c",
            r#"printf 'initial:<%s>\n' "$_"
printf '%s\n' initialized
printf 'after:<%s>\n' "$_""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"initial:<wbash>\ninitialized\nafter:<initialized>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_shell_pid_expansion_keeps_the_invoking_pid_in_workers() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("source.sh"),
        b"printf 'source:%s\\n' \"$$\"\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("child.sh"),
        b"[ \"$$\" -gt 0 ] && [ \"$$\" -ne \"$1\" ] && printf 'new shell\\n'\n",
    )
    .unwrap();
    let wbash = env!("CARGO_BIN_EXE_wbash");
    let child = Command::new(wbash)
        .current_dir(directory.path())
        .env("WBASH_PID_SHELL", wbash)
        .args([
            "-c",
            r#"pid=$$
printf 'direct:%s:%s\n' "$pid" "${$}"
printf 'quoted:%s:%s\n' '$$' "\$\$"
[ "${#$}" = "${#pid}" ] && [ "${$:-missing}" = "$pid" ] && [ "${$:1}" = "${pid:1}" ] && printf 'operators\n'
[ "$(($$ + 1))" -eq "$((pid + 1))" ] && printf 'arithmetic\n'
declare -a captured=(')' $$)
printf 'array:%s\n' "${captured[1]}"
( printf 'subshell:%s\n' "$$" )
printf 'substitution:%s\n' "$(printf '%s' "$$")"
{ printf 'pipeline:%s\n' "$$"; } | cat
{ printf 'background:%s\n' "$$"; } &
wait "$!"
. ./source.sh
"$WBASH_PID_SHELL" ./child.sh "$pid"
printf 'after child\n'
"#,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        format!(
            "direct:{pid}:{pid}\nquoted:$$:$$\noperators\narithmetic\narray:{pid}\n\
             subshell:{pid}\nsubstitution:{pid}\npipeline:{pid}\nbackground:{pid}\n\
             source:{pid}\nnew shell\nafter child\n"
        )
    );
}

#[test]
fn public_script_readonly_identifier_errors_include_the_script_location() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("script.sh"),
        b"readonly a[5]\nprintf 'continued\\n'\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./script.sh")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"continued\n");
    assert_eq!(
        output.stderr,
        b"./script.sh: line 1: readonly: `a[5]': not a valid identifier\n"
    );
}

#[test]
fn set_allexport_exports_assignments_until_disabled() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "unset WBASH_AUTO_EXPORT WBASH_AUTO_EXPORT_OPTION; set -a; WBASH_AUTO_EXPORT=one; set +a; WBASH_NOT_AUTO_EXPORT=two; set -o allexport; WBASH_AUTO_EXPORT_OPTION=three; set +o allexport; export -p",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(
        output.contains("declare -x WBASH_AUTO_EXPORT=\"one\""),
        "{output}"
    );
    assert!(
        output.contains("declare -x WBASH_AUTO_EXPORT_OPTION=\"three\""),
        "{output}"
    );
    assert!(!output.contains("WBASH_NOT_AUTO_EXPORT"), "{output}");
    assert!(result.stderr.is_empty());
}

#[test]
fn set_noexec_parses_and_skips_commands() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "set -n; printf 'not-run\\n'; set +n; printf 'also-not-run\\n'",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn bash_subshell_depth_is_available_in_workers() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf 'parent=%s\\n' \"$BASH_SUBSHELL\"; (printf 'child=%s\\n' \"$BASH_SUBSHELL\"); printf x | (read value; printf 'pipe=%s\\n' \"$BASH_SUBSHELL\")",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"parent=0\nchild=1\npipe=1\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn bash_pid_is_dynamic_and_dollar_pid_stays_the_shell_pid() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "parent=$BASHPID; printf 'parent=%s:%s\\n' \"$parent\" \"$$\"; (printf 'child=%s:%s\\n' \"$BASHPID\" \"$$\"); printf x | (read value; printf 'pipe=%s:%s\\n' \"$BASHPID\" \"$$\")",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let lines: Vec<_> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            line.split_once('=')
                .unwrap()
                .1
                .split(':')
                .map(|value| value.parse::<u32>().unwrap())
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines.iter().all(|line| line.len() == 2), "{lines:?}");
    let parent = lines[0][0];
    assert!(parent > 0, "{lines:?}");
    assert_eq!(lines[0][1], parent, "{lines:?}");
    assert_ne!(lines[1][0], parent, "{lines:?}");
    assert_eq!(lines[1][1], parent, "{lines:?}");
    assert_ne!(lines[2][0], parent, "{lines:?}");
    assert_eq!(lines[2][1], parent, "{lines:?}");
}

#[test]
fn execfail_continues_after_a_failed_exec() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "shopt -s execfail; exec wbash-command-that-does-not-exist; printf 'status=%s\\n' \"$?\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"status=127\n");
    assert_eq!(
        output.stderr,
        b"wbash: line 1: exec: wbash-command-that-does-not-exist: not found\n"
    );
}

#[test]
fn launch_failures_use_stable_posix_diagnostics() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("folder")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["-c", "./folder"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(126), "{output:?}");
    assert_eq!(output.stderr, b"wbash: line 1: ./folder: Is a directory\n");
}

#[test]
fn missing_script_uses_stable_posix_diagnostic() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["missing-script"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(127), "{output:?}");
    assert_eq!(
        output.stderr,
        b"wbash: missing-script: No such file or directory\n"
    );
}

#[test]
fn script_directory_uses_stable_posix_diagnostic() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("folder")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["folder"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(126), "{output:?}");
    assert_eq!(output.stderr, b"wbash: folder: Is a directory\n");
}

#[test]
fn source_directory_uses_the_source_builtin_diagnostic() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("folder")).unwrap();
    fs::write(directory.path().join("script.sh"), ". ./folder\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("script.sh")
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        output.stderr,
        b"script.sh: line 1: ./folder: is a directory\n"
    );
}

#[test]
fn dot_root_directory_keeps_the_dot_builtin_diagnostic() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", ". /"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stderr, b"wbash: line 1: .: /: is a directory\n");
}

#[test]
fn source_dev_null_is_an_empty_script() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "printf 'before\\n'; . /dev/null; printf 'after\\n'"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"before\nafter\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn empty_path_uses_no_such_file_diagnostic_for_normal_commands() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "PATH=; missing-command"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(127), "{output:?}");
    assert_eq!(
        output.stderr,
        b"wbash: line 1: missing-command: No such file or directory\n"
    );
}

#[test]
fn path_search_skips_directory_candidates_before_text_scripts() {
    let directory = TestDirectory::new();
    let first = directory.path().join("first");
    let second = directory.path().join("second");
    fs::create_dir_all(first.join("tool")).unwrap();
    fs::create_dir(&second).unwrap();
    fs::write(second.join("tool"), "printf 'from-second\\n'\n").unwrap();
    let path = format!("{};{}", first.display(), second.display());
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "tool"])
        .env("PATH", path)
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"from-second\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn path_search_uses_the_current_directory_for_empty_components() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("tool"),
        "printf 'from-current-directory\\n'\n",
    )
    .unwrap();
    let path = format!(";{}", directory.path().display());
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["-c", "tool"])
        .env("PATH", path)
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"from-current-directory\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn command_search_uses_an_unexported_shell_path() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("tool"),
        "printf 'from-shell-path:%s:%s\\n' \"$0\" \"${BASH_SOURCE[0]}\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "declare +x PATH; PATH=\"$WBASH_TEST_PATH\"; tool"])
        .env("WBASH_TEST_PATH", directory.path())
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"from-shell-path:tool:tool\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn exec_not_found_keeps_the_exec_context() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("exec.sh"),
        "shopt -s execfail\nexec missing-command\nprintf 'status=%s\\n' \"$?\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("exec.sh")
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"status=127\n");
    assert_eq!(
        output.stderr,
        b"exec.sh: line 2: exec: missing-command: not found\n"
    );
}

#[test]
fn explicit_missing_exec_path_returns_posix_not_found() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("exec.sh"),
        "shopt -s execfail\nexec ./missing-command\nprintf 'status=%s\\n' \"$?\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("exec.sh")
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"status=127\n");
    assert_eq!(
        output.stderr,
        b"exec.sh: line 2: ./missing-command: No such file or directory\n"
    );
}

#[test]
fn sh_compatibility_sets_the_command_name_for_c_scripts() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "PATH=; command -p sh -c 'printf \"%s\\n\" \"$0\"'"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"sh\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn exec_a_sets_the_command_name_for_wbash_children() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "exec -a ohio-state \"$THIS_SH\" -c 'printf \"name=%s\\n\" \"$0\"'",
        ])
        .env("THIS_SH", WBASH)
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"name=ohio-state\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn exec_l_sets_the_login_command_name_for_wbash_children() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "exec -l \"$THIS_SH\" -c 'printf \"name=%s\\n\" \"$0\"'",
        ])
        .env("THIS_SH", WBASH)
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"name=-wbash-test-driver\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
#[cfg(windows)]
fn posix_tmp_and_dev_null_paths_work_for_scripts() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("wbash-path-test"),
        "printf 'startup\\n'\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf 'body\\n'; . /dev/null; printf 'source=%s\\n' \"$?\"",
        ])
        .env("BASH_ENV", "/tmp/wbash-path-test")
        .env("TMPDIR", directory.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"startup\nbody\nsource=0\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn script_recovers_after_unquoted_array_operator_syntax_error() {
    let directory = TestDirectory::new();
    let script = directory.path().join("array-error.sh");
    fs::write(
        &script,
        "set +o posix\nset +a\nprintf 'before\\n'\ntest=(first & second)\nprintf 'syntax-status:%s\\n' \"$?\"\nprintf 'after\\n'\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .arg(script.as_os_str())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"before\nsyntax-status:1\nafter\n");
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(
        error.contains(": line 4: syntax error near unexpected token `&'"),
        "{error}"
    );
    assert!(error.contains("test=(first & second)"), "{error}");
}

#[test]
fn script_recovers_after_unquoted_array_redirection() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("array-redirection.sh"),
        "values=(previous)\nvalues=( <> < > ! )\nprintf 'status:%s\\n' \"$?\"\ndeclare -p values\n",
    )
    .unwrap();
    let result = Command::new(WBASH)
        .arg("./array-redirection.sh")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"status:1\ndeclare -a values=([0]=\"previous\")\n"
    );
    assert_eq!(
        result.stderr,
        b"./array-redirection.sh: line 2: syntax error near unexpected token `<>'\n\
./array-redirection.sh: line 2: `values=( <> < > ! )'\n"
    );
}

#[test]
fn ordinary_commands_reject_compound_array_arguments() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("array-command.sh"),
        "printf '%s\\n' -a values=(one 'two three')\nprintf 'unexpected\\n'\n",
    )
    .unwrap();
    let result = Command::new(WBASH)
        .arg("./array-command.sh")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert_eq!(
        result.stderr,
        b"./array-command.sh: line 1: syntax error near unexpected token `('\n\
./array-command.sh: line 1: `printf '%s\\n' -a values=(one 'two three')'\n"
    );
}

#[test]
fn public_command_string_expands_ansi_c_quoted_words() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"printf '<%s>\n' $'line\nbreak' $'\101\x42' pre$'\t'post $'\u96ea' $'\U0001f600' $'\cA' $'\c' $'\q' $''"#,
        ])
        .env("LC_ALL", "C.UTF-8")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<line\nbreak>\n<AB>\n<pre\tpost>\n<\xe9\x9b\xaa>\n<\xf0\x9f\x98\x80>\n<\x01>\n<\\c>\n<\\q>\n<>\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_honors_extquote_in_parameter_defaults() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"unset value; shopt -u extquote; eval 'printf "<%s>\n" "${value:-$'\''disabled\nvalue'\''}"'; shopt -s extquote; eval 'printf "<%s>\n" "${value:-$'\''enabled-again\nvalue'\''}"'"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<$'disabled\\nvalue'>\n<enabled-again\nvalue>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_command_string_truncates_braced_ansi_c_hex_escapes_like_bash() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"printf '<%s>\n' $'ab\x{}cd' $'ab\x{41}cd' $'ab\x41cd' $'ab\x{4}cd' $'ab\x{cde' $'\x{abcX' $'\x{01234567X' $'\x{1}bcd' $'\x{41}b' $'ab\x{c}de' $'\xg' $'\x{X'"#,
        ])
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<ab>\n<abAcd>\n<abAcd>\n<ab\x04cd>\n<ab\xde>\n<\xbcX>\n<gX>\n<\x01bcd>\n<Ab>\n<ab\x0cde>\n<\\xg>\n<>\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_uses_bash_c_locale_ansi_unicode_fallback() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", r#"printf '<%s>\n' $'\u96ea' $'\U0001f600'"#])
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<\\u96EA>\n<\\u0001F600>\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_preserves_high_ansi_c_bytes() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", r#"printf '<%s>\n' $'\377' $'\xFF'"#])
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<\xff>\n<\xff>\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn test_compares_raw_byte_markers_with_equivalent_utf8_bytes() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"a=$'\302\200'; printf -v b '\U00000080'; [ "$a" = "$b" ] && printf 'equal\n' || printf 'different\n'"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"equal\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_command_string_expands_locale_translation_quotes() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"world=chet; d=$"hello"," "$"world"; printf '<%s>\n' $d; printf '<%s>\n' "$d"; printf '<%s>\n' $"hello, $world"; printf '<%s>\n' \$"hello, $world""#,
        ])
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<hello,>\n<world>\n<hello, world>\n<hello, chet>\n<$hello, chet>\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_matches_ansi_c_pattern_replacement_and_control_backslash() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"v="'"; printf '[%s]\n' "${v/$'\''/x}" ${v/$'\''/x}; printf '%s' $'\c[\c\\\c]\c^\c_\c?'; shopt -s xpg_echo; set -o history; set -H; echo; echo ok"#,
        ])
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"[x]\n[x]\n\x1b\x1c\x1d\x1e\x1f\x7f\nok\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_exposes_positional_parameters_to_subshells() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"printf '<%s>\n' "$0" "$#" "$1" "$2" "${10}" "$(printf '[%s]' "$1" "$2")""#,
            "脚本 零",
            "雪 花",
            "",
            "3",
            "4",
            "5",
            "6",
            "7",
            "8",
            "9",
            "line\n\"ten\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        "<脚本 零>\n<10>\n<雪 花>\n<>\n<line\n\"ten\">\n<[雪 花][]>\n".as_bytes()
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_uses_invocation_name_without_an_override() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", r#"printf '<%s>\n' "$0" "$#""#])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<wbash>\n<0>\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_expands_brace_sequences() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", r#"printf '<%s>\n' x{1..3}y {3..1} {1..5..2}"#])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<x1y>\n<x2y>\n<x3y>\n<3>\n<2>\n<1>\n<1>\n<3>\n<5>\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_does_not_brace_expand_assignment_values() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "WBASH_BRACE_ASSIGNMENT={left,right}; printf 'assignment=<%s>\\n' \"$WBASH_BRACE_ASSIGNMENT\"; printf 'arguments=<%s>\\n' x={left,right}",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"assignment=<{left,right}>\narguments=<x=left>\narguments=<x=right>\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_preserves_brace_sequence_padding_and_quoting() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"value='{6..8}'; printf '<%s>\n' {01..03} {10..1..-3} "{1..3}" \{1..3\} "$value""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<01>\n<02>\n<03>\n<10>\n<7>\n<4>\n<1>\n<{1..3}>\n<{1..3}>\n<{6..8}>\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_reports_ambiguous_brace_redirections() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            ": >{brace-left,brace-right}; printf 'status=%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"status=1\n");
    assert!(String::from_utf8_lossy(&result.stderr).contains("ambiguous redirect"));
    assert!(!directory.path().join("{brace-left,brace-right}").exists());
    assert!(!directory.path().join("brace-left").exists());
    assert!(!directory.path().join("brace-right").exists());
}

#[test]
fn public_command_string_here_strings_expand_without_splitting_or_globbing() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("match.txt"), b"").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "value='two words *.txt'; cat <<< $value; cat <<< \"$value $(printf command)\"; cat <<< \"\"; printf 'pipeline:<%s>\\n' \"$(printf ignored | cat <<< 'right side')\"; printf 'status:%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"two words *.txt\ntwo words *.txt command\n\npipeline:<right side>\nstatus:0\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_command_string_expands_ascii_letter_sequences() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", r#"printf '<%s>\n' {c..a} {a..e..2}"#])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<c>\n<b>\n<a>\n<a>\n<c>\n<e>\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_expands_nested_brace_lists() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", r#"printf '<%s>\n' pre{a,{b,c}}post"#])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<preapost>\n<prebpost>\n<precpost>\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_expands_for_lists_but_not_case_patterns() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "for item in x{1,2}; do printf 'for=<%s>\\n' \"$item\"; done; case item2 in item{1,2}) printf 'case=matched\\n';; *) printf 'case=literal\\n';; esac",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"for=<x1>\nfor=<x2>\ncase=literal\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_expands_braces_inside_arithmetic_for_bodies() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "for ((index=0; index<1; index++)); do printf '<%s>\\n' x{a,b}; done",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<xa>\n<xb>\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_shopt_nocasematch_affects_case_only() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("Alpha.txt"), b"").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "shopt -s nocasematch; LC_ALL=C; case AbÉ in abé) printf wrong;; *) printf 'case=C-ascii-only\\n';; esac; case A in [a]) printf 'bracket=C-ascii\\n';; esac; LC_ALL=C.UTF-8; case AbÉ in abé) printf 'case=utf8-matched\\n';; esac; case É in [é]) printf 'bracket=utf8\\n';; esac; printf 'glob=%s\\n' a*.txt; shopt -q nocasematch; printf 'query=%s\\n' \"$?\"; shopt -u nocasematch; shopt -q nocasematch; printf 'disabled=%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"case=C-ascii-only\nbracket=C-ascii\ncase=utf8-matched\nbracket=utf8\nglob=a*.txt\nquery=0\ndisabled=1\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_shopt_globasciiranges_uses_ascii_ranges() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("É.txt"), b"").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "LC_ALL=C.UTF-8; value=É; case $value in [A-É]) printf 'case=native\\n';; *) printf 'case=miss\\n';; esac; printf 'parameter=<%s>\\n' \"${value#[A-É]}\"; if [[ $value == [A-É] ]]; then printf 'conditional=native\\n'; else printf 'conditional=miss\\n'; fi; shopt -s nullglob globasciiranges; case $value in [A-É]) printf 'ascii-case=wrong\\n';; *) printf 'ascii-case=miss\\n';; esac; printf 'ascii-parameter=<%s>\\n' \"${value#[A-É]}\"; if [[ $value == [A-É] ]]; then printf 'ascii-conditional=wrong\\n'; else printf 'ascii-conditional=miss\\n'; fi; printf 'pathname=<%s>\\n' [A-É].txt",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"case=native\nparameter=<>\nconditional=native\nascii-case=miss\nascii-parameter=<\xC3\x89>\nascii-conditional=miss\npathname=<>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_command_string_shopt_nocasematch_is_inherited_and_isolated() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "shopt -s nocasematch; (shopt -u nocasematch; case AbÉ in abé) printf 'subshell=matched\\n';; *) printf 'subshell=disabled\\n';; esac); case AbÉ in abé) printf 'parent=matched\\n';; esac; case AbÉ in abé) printf 'pipeline=matched\\n';; esac | cat",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"subshell=disabled\nparent=matched\npipeline=matched\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn shopt_autocd_and_cdable_vars_change_directory_with_shell_state() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("child")).unwrap();
    fs::create_dir(directory.path().join("variable-target")).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "shopt -s autocd; child; printf 'auto:%s:%s\\n' \"$PWD\" \"$OLDPWD\"; target=../variable-target; shopt -s cdable_vars; cd target; printf 'var:%s:%s\\n' \"$PWD\" \"$OLDPWD\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let output = String::from_utf8_lossy(&result.stdout);
    let root = directory.path().to_string_lossy();
    let child = directory
        .path()
        .join("child")
        .to_string_lossy()
        .into_owned();
    let variable_target = directory
        .path()
        .join("variable-target")
        .to_string_lossy()
        .into_owned();
    assert!(output.contains(&format!("auto:{child}:{root}")), "{output}");
    assert!(
        output.contains(&format!("var:{variable_target}:{child}")),
        "{output}"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn shopt_cdspell_corrects_unique_directory_typos_but_rejects_ambiguity() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("child")).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "shopt -s cdspell; cd chlid; printf 'corrected:%s:%s\\n' \"$PWD\" \"$OLDPWD\"; cd ..; mkdir chile; cd chil; printf 'ambiguous:%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let output = String::from_utf8_lossy(&result.stdout);
    let root = directory.path().to_string_lossy();
    let child = directory
        .path()
        .join("child")
        .to_string_lossy()
        .into_owned();
    assert!(
        output.contains(&format!("corrected:{child}:{root}")),
        "{output}"
    );
    assert!(output.contains("ambiguous:1"), "{output}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("cd: chil"),
        "{result:?}"
    );
}

#[test]
fn shopt_checkhash_researches_path_after_a_cached_executable_disappears() {
    let directory = TestDirectory::new();
    let first = directory.path().join("first");
    let second = directory.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let command = env::var_os("ComSpec").unwrap();
    fs::copy(&command, first.join("tool.exe")).unwrap();
    fs::copy(&command, second.join("tool.exe")).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            &format!(
                "hash -p '{}' tool; cmd.exe /d /c del '{}'; shopt -s checkhash; PATH='{}'; tool /d /c exit 0; printf 'status:%s\\n' \"$?\"",
                first.join("tool.exe").display(),
                first.join("tool.exe").display(),
                second.display(),
            ),
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(String::from_utf8_lossy(&result.stdout), "status:0\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_command_string_shopt_nocaseglob_matches_paths_without_changing_case() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("Alpha.txt"), b"").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "shopt -s nocasematch; printf 'case-option=%s\\n' a*.txt; shopt -u nocasematch; shopt -s nocaseglob; printf 'glob-option=%s\\n' a*.txt; shopt -q nocaseglob; printf 'query=%s\\n' \"$?\"; (shopt -u nocaseglob; printf 'subshell=%s\\n' a*.txt); printf 'parent=%s\\n' a*.txt",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"case-option=a*.txt\nglob-option=Alpha.txt\nquery=0\nsubshell=a*.txt\nparent=Alpha.txt\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_shopt_nullglob_removes_unmatched_patterns() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf 'default=<%s>\\n' absent*.txt; shopt -s nullglob; printf 'null=<%s>\\n' absent*.txt; shopt -q nullglob; printf 'query=%s\\n' \"$?\"; (shopt -u nullglob; printf 'subshell=<%s>\\n' absent*.txt); printf 'parent=<%s>\\n' absent*.txt",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"default=<absent*.txt>\nnull=<>\nquery=0\nsubshell=<absent*.txt>\nparent=<>\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_shopt_dotglob_includes_hidden_pathnames() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("visible.txt"), b"").unwrap();
    fs::write(directory.path().join(".hidden.txt"), b"").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "printf 'default=%s\\n' *.txt; shopt -s dotglob; printf 'enabled=%s\\n' *.txt; (shopt -u dotglob; printf 'subshell=%s\\n' *.txt); printf 'parent=%s\\n' *.txt; shopt -q dotglob; printf 'query=%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"default=visible.txt\nenabled=.hidden.txt\nenabled=visible.txt\nsubshell=visible.txt\nparent=.hidden.txt\nparent=visible.txt\nquery=0\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_command_string_shopt_globstar_walks_directories_recursively() {
    let directory = TestDirectory::new();
    fs::create_dir_all(directory.path().join("a/deep")).unwrap();
    fs::create_dir_all(directory.path().join("b")).unwrap();
    fs::create_dir_all(directory.path().join(".hidden")).unwrap();
    fs::write(directory.path().join("root.txt"), b"").unwrap();
    fs::write(directory.path().join("a/one.txt"), b"").unwrap();
    fs::write(directory.path().join("a/deep/two.txt"), b"").unwrap();
    fs::write(directory.path().join("b/other.log"), b"").unwrap();
    fs::write(directory.path().join(".hidden/secret.txt"), b"").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("LC_ALL", "C")
        .args([
            "-c",
            r#"shopt -q globstar; printf 'default:%s\n' "$?"
printf 'off=%s\n' **/*.txt
shopt -s globstar
printf 'on=%s\n' **/*.txt
printf 'all=%s\n' **
printf 'dirs=%s\n' **/
printf 'prefix=%s\n' a/**
printf 'prefix-dirs=%s\n' a/**/
printf 'mixed=%s\n' [ab]/**/two.txt
printf 'adjacent=%s\n' **/**/*.txt
printf 'separate=%s\n' **/*/**/*.txt
printf 'slashes=%s\n' a//**//two.txt
printf 'quoted=%s\n' "*"*/*.txt
(shopt -u globstar; printf 'subshell=%s\n' **/*.txt)
printf 'parent=%s\n' **/*.txt
(shopt -s dotglob; printf 'hidden=%s\n' **/*.txt)
shopt -p globstar"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        std::str::from_utf8(&result.stdout).unwrap(),
        "default:1\n\
         off=a/one.txt\n\
         on=a/deep/two.txt\non=a/one.txt\non=root.txt\n\
         all=a\nall=a/deep\nall=a/deep/two.txt\nall=a/one.txt\nall=b\nall=b/other.log\nall=root.txt\n\
         dirs=a/\ndirs=a/deep/\ndirs=b/\n\
         prefix=a/\nprefix=a/deep\nprefix=a/deep/two.txt\nprefix=a/one.txt\n\
         prefix-dirs=a/\nprefix-dirs=a/deep/\n\
         mixed=a/deep/two.txt\n\
         adjacent=a/deep/two.txt\nadjacent=a/one.txt\nadjacent=root.txt\n\
         separate=a/deep/two.txt\nseparate=a/deep/two.txt\nseparate=a/one.txt\n\
         slashes=a//deep/two.txt\n\
         quoted=**/*.txt\n\
         subshell=a/one.txt\n\
         parent=a/deep/two.txt\nparent=a/one.txt\nparent=root.txt\n\
         hidden=.hidden/secret.txt\nhidden=a/deep/two.txt\nhidden=a/one.txt\nhidden=root.txt\n\
         shopt -s globstar\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_command_string_shopt_failglob_skips_unmatched_commands() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "shopt -s failglob; printf 'before\\n'; printf 'missing=<%s>\\n' absent*.txt; printf 'after:%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"before\nafter:1\n");
    assert_eq!(result.stderr, b"wbash: no match: absent*.txt\n");
}

#[test]
fn public_test_and_bracket_builtins_return_bash_truth_statuses() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "type -t test '['; if test value; then printf 'test=true\\n'; fi; if test ''; then printf wrong; else printf 'empty=false\\n'; fi; if [ left = left ]; then printf 'bracket=true\\n'; fi; [ left = right ]; printf 'status=%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"builtin\nbuiltin\ntest=true\nempty=false\nbracket=true\nstatus=1\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_test_builtin_evaluates_integer_file_and_logical_expressions() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("file"), b"content").unwrap();
    fs::create_dir(directory.path().join("folder")).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "test 10 -gt 2 && printf 'integer=true\\n'; test -f file -a -s file && printf 'file=true\\n'; test -r file -a -w file && printf 'readwrite=true\\n'; test -t 0 || printf 'terminal=false\\n'; test file -ef file && printf 'same-file=true\\n'; test file -nt missing && printf 'newer=true\\n'; test missing -ot file && printf 'older=true\\n'; test -d folder -o -e missing && printf 'or=true\\n'; test '(' -f file -a -s file ')' -o -e missing && printf 'group=true\\n'; test ! -e missing && printf 'negation=true\\n'; test ! -e file || printf 'three-argument-not=false\\n'; test '(' value ')' && printf 'three-argument-parens=true\\n'; test 4 -eq 5 || printf 'integer-false\\n'; set -- one two; while test \"$#\" -gt 0; do shift; done; printf 'while-status=%s\\n' \"$?\"; test x = x | cat",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"integer=true\nfile=true\nreadwrite=true\nterminal=false\nsame-file=true\nnewer=true\nolder=true\nor=true\ngroup=true\nnegation=true\nthree-argument-not=false\nthree-argument-parens=true\ninteger-false\nwhile-status=0\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_test_builtin_covers_string_integer_and_argument_count_rules() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("Cargo.toml"), b"").unwrap();
    fs::write(directory.path().join("program.exe"), b"").unwrap();
    fs::write(directory.path().join("program.com"), b"").unwrap();
    fs::write(directory.path().join("input"), b"content").unwrap();
    let link = directory.path().join("link");
    let link_result = std::os::windows::fs::symlink_file("input", &link);
    let link_checks = if link_result
        .as_ref()
        .is_err_and(|error| error.raw_os_error() == Some(1314))
    {
        String::new()
    } else {
        link_result.unwrap();
        "; test -L link && test -h link && printf 'link-flags\\n'".to_owned()
    };
    let command = format!(
        r#"test; printf 'zero=%s\n' "$?"
test ''; printf 'empty=%s\n' "$?"
test value; printf 'one=%s\n' "$?"
test ! value; printf 'two-not=%s\n' "$?"
test ! value = value; printf 'four-not=%s\n' "$?"
test ! value = other; printf 'four-not-false=%s\n' "$?"
test alpha == alpha && printf 'string-equal\n'
test alpha != beta && printf 'string-not-equal\n'
test alpha \< beta && printf 'string-less\n'
test beta \> alpha && printf 'string-greater\n'
test 1 -eq 1 && printf 'integer-eq\n'
test 1 -ne 2 && printf 'integer-ne\n'
test 2 -gt 1 && printf 'integer-gt\n'
test 2 -ge 2 && printf 'integer-ge\n'
test 1 -lt 2 && printf 'integer-lt\n'
test 2 -le 2 && printf 'integer-le\n'
test +1 -eq 1 && printf 'integer-plus\n'
test -1 -lt 0 && printf 'integer-minus\n'
test ' 1' -eq 1 && printf 'integer-leading-space\n'
test '1 ' -eq 1; printf 'integer-trailing-space=%s\n' "$?"
test -n value && printf 'nonempty\n'
test -z '' && printf 'empty-string\n'
test -a input && printf 'exists-a\n'
test -x program.exe && test -x program.com && printf 'executables\n'
test x -o x -a '' && printf 'and-before-or\n'
test x -eq 1 -a; printf 'missing-and=%s\n' "$?"
test x -eq 1 -o; printf 'missing-or=%s\n' "$?"
test value -eq 1; printf 'invalid-integer=%s\n' "$?"
test 9223372036854775808 -gt 1; printf 'integer-overflow=%s\n' "$?"{link_checks}; printf ''"#
    );
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", &command])
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        if link_checks.is_empty() {
            b"zero=1\nempty=1\none=0\ntwo-not=1\nfour-not=1\nfour-not-false=0\nstring-equal\nstring-not-equal\nstring-less\nstring-greater\ninteger-eq\ninteger-ne\ninteger-gt\ninteger-ge\ninteger-lt\ninteger-le\ninteger-plus\ninteger-minus\ninteger-leading-space\ninteger-trailing-space=0\nnonempty\nempty-string\nexists-a\nexecutables\nand-before-or\nmissing-and=2\nmissing-or=2\ninvalid-integer=2\ninteger-overflow=2\n".as_slice()
        } else {
            b"zero=1\nempty=1\none=0\ntwo-not=1\nfour-not=1\nfour-not-false=0\nstring-equal\nstring-not-equal\nstring-less\nstring-greater\ninteger-eq\ninteger-ne\ninteger-gt\ninteger-ge\ninteger-lt\ninteger-le\ninteger-plus\ninteger-minus\ninteger-leading-space\ninteger-trailing-space=0\nnonempty\nempty-string\nexists-a\nexecutables\nand-before-or\nmissing-and=2\nmissing-or=2\ninvalid-integer=2\ninteger-overflow=2\nlink-flags\n".as_slice()
        }
    );
    assert_eq!(
        result.stderr,
        b"test: x: integer expression expected\ntest: x: integer expression expected\ntest: value: integer expression expected\ntest: 9223372036854775808: integer expression expected\n"
    );
}

#[test]
fn public_test_builtin_uses_bash_argument_count_rules() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "test -n; printf 'single=%s\\n' \"$?\"; test ! value; printf 'not-two=%s\\n' \"$?\"; test ! ''; printf 'not-empty=%s\\n' \"$?\"; test --; printf 'dash=%s\\n' \"$?\"; test -- value; printf 'dash-two=%s\\n' \"$?\"; [ value; printf 'missing-close=%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"single=0\nnot-two=1\nnot-empty=0\ndash=0\ndash-two=2\nmissing-close=2\n"
    );
    assert_eq!(
        result.stderr,
        b"test: --: unary operator expected\n[: missing `]'\n"
    );
}

#[test]
fn public_test_builtin_interprets_operators_only_in_operator_positions() {
    let directory = TestDirectory::new();
    let script = directory.path().join("conditional.sh");
    let command = r#"test -n -eq; printf '%s\n' "$?"
test '(' ! '' ')'; printf '%s\n' "$?"
test ! '(' value ')'; printf '%s\n' "$?"
test '(' -n -eq ')'; printf '%s\n' "$?"
test -n = literal -a ''; printf '%s\n' "$?"
test x -a -z = -z; printf '%s\n' "$?"
test -r . -a -w .; printf '%s\n' "$?"
test ! invalid operand; printf '%s\n' "$?"
test left middle right; printf '%s\n' "$?"
test x -a x -a; printf '%s\n' "$?"
test x -a x extra extra; printf '%s\n' "$?"
test x -a '(' value -o value; printf '%s\n' "$?"
test x -a '(' value extra ')'; printf '%s\n' "$?"
test "$1" -eq 1; printf '%s\n' "$?"
test "$2" -eq 1; printf '%s\n' "$?""#;
    fs::write(&script, command).unwrap();
    for arguments in [
        vec!["-c", command, "conditional"],
        vec![script.file_name().unwrap().to_str().unwrap()],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(&arguments)
            .args(["\u{000b}1", "1\n"])
            .current_dir(directory.path())
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(
            result.stdout,
            b"0\n0\n1\n0\n1\n0\n0\n2\n2\n2\n2\n2\n2\n0\n2\n"
        );
        assert_eq!(
            result.stderr,
            b"test: invalid: unary operator expected\ntest: middle: binary operator expected\ntest: argument expected\ntest: too many arguments\ntest: `)' expected\ntest: `)' expected, found extra\ntest: 1\n: integer expression expected\n"
        );
    }
}

#[test]
fn positional_parameters_can_be_replaced_and_shifted_in_the_current_shell() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"printf '<%s>\n' "$0" "$#" "$1" "$2"; set -- "新 值" ""; printf '<%s>\n' "$0" "$#" "$1" "$2"; shift; printf '<%s>\n' "$#" "$1"; shift 0; printf '<%s>\n' "$#"; shift 2"#,
            "invoker",
            "first",
            "second",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<invoker>\n<2>\n<first>\n<second>\n<invoker>\n<2>\n<\xe6\x96\xb0 \xe5\x80\xbc>\n<>\n<1>\n<>\n<1>\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn set_without_double_dash_assigns_remaining_positional_parameters() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"set -u first "two words" ""; printf '<%s>\n' "$#" "$1" "$2" "$3"; set --; printf '<%s>\n' "$#""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<3>\n<first>\n<two words>\n<>\n<0>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn unquoted_positional_parameters_split_using_the_current_ifs() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"show() { printf '<%s>\n' "$#"; printf '[%s]\n' "$@"; }; IFS=/; set -- "tom dick harry"; show $1; value='left/right'; show $value; show $(printf 'one/two')"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<1>\n[tom dick harry]\n<2>\n[left]\n[right]\n<2>\n[one]\n[two]\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn unquoted_array_star_keeps_elements_separate_when_ifs_is_empty() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"IFS=; values=(bob "tom dick harry" joe); set ${values[*]}; printf '<%s>\n' "$#" "$1" "$2" "$3"; set ${values[@]}; printf '<%s>\n' "$#" "$1" "$2" "$3""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<3>\n<bob>\n<tom dick harry>\n<joe>\n<3>\n<bob>\n<tom dick harry>\n<joe>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn quoted_at_expands_to_distinct_arguments_and_preserves_empty_values() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"printf '{%s}' "$@"; echo; printf '{%s}' pre"$@"post; echo; printf '<%s>' "$*"; echo; IFS=:; printf '<%s>' "$*"; echo; IFS=; printf '<%s>' "$*"; echo; set -- ""; printf '<%s>' "$@"; echo; set --; printf '[%s]' "$@"; echo; printf '<%s>\n' before"$@"after"#,
            "invoker",
            "alpha",
            "",
            "雪 花",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        "{alpha}{}{雪 花}\n{prealpha}{}{雪 花post}\n<alpha  雪 花>\n<alpha::雪 花>\n<alpha雪 花>\n<>\n[]\n<beforeafter>\n".as_bytes()
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn parameter_transformations_cover_escape_attributes_arrays_and_prefix_names() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"unset _WBASH_ALPHA _WBASH_ALPINE
x=' \t\n'
declare -r scalar=foo
declare -a values=(one "two words")
declare -A associative=([two]="b c" [three]="" [four]="de" [one]="1")
_WBASH_ALPHA=1
_WBASH_ALPINE=2
printf 'E:<%s>\n' "${x@E}"
printf 'attr:<%s>\n' "${scalar@a}"
printf 'array:<%s>\n' "${values[@]@A}"
printf 'assoc:<%s>\n' "${associative[@]@A}"
printf 'names:<%s>\n' ${!_WBASH_AL@}"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"E:< \t\n>\nattr:<r>\narray:<declare -a values=([0]=\"one\" [1]=\"two words\")>\nassoc:<declare -A associative=([two]=\"b c\" [three]=\"\" [four]=\"de\" [one]=\"1\" )>\nnames:<_WBASH_ALPHA>\nnames:<_WBASH_ALPINE>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn parameter_transformations_handle_array_elements_and_prompt_expansion() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=(4 "ab cd")
printf 'element:<%s>\n' "${values[1]@Q}"
set -- ab "cd ef" '' gh
printf 'positional:<%s>\n' "${@@A}"
HOST=host
SHELL_LEVEL=2
NPS1='\[\]${HOST}($SHELL_LEVEL)[\v]\$ '
printf 'prompt:<%s>\n' "${NPS1@P}""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"element:<'ab cd'>\npositional:<set -- 'ab' 'cd ef' '' 'gh'>\nprompt:<host(2)[4.4]$ >\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");

    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "x=one; printf '%s\\n' \"${x@C}\""])
        .output()
        .unwrap();
    assert!(!result.status.success(), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("${x@C}: bad substitution"),
        "{result:?}"
    );
}

#[test]
fn unquoted_at_splits_fields_and_expands_positional_globs() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("a.txt"), b"").unwrap();
    fs::write(directory.path().join("b.txt"), b"").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "printf '<%s>\\n' $@",
            "invoker",
            "first two",
            "",
            "*.txt",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<first>\n<two>\n<a.txt>\n<b.txt>\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn unquoted_positional_expansions_follow_ifs_and_keep_nonwhitespace_empty_fields() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"IFS=:; printf '<%s>\n' $@; printf '[%s]\n' $*; IFS=; printf '{%s}\n' $@"#,
            "invoker",
            "left:right",
            "",
            "last word",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<left>\n<right>\n<>\n<last word>\n[left]\n[right]\n[]\n[last word]\n{left:right}\n{last word}\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn ifs_whitespace_and_nonwhitespace_delimiters_preserve_empty_fields() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"show() { printf '%s:' "$#"; for field in "$@"; do printf '<%s>' "$field"; done; printf '\n'; }
IFS=': '
for value in ' :' ': :' 'a :' 'a: :b' ' :x' 'x: ' 'x::' '  ' 'a  b' ': : ' 'a : b'; do show $value; done
set -- ' :' ': :' 'a: :b'; show $@; show "$@"
values=(' :' ': :' 'a: :b'); show ${values[@]}; show "${values[@]}""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"1:<>\n2:<><>\n1:<a>\n3:<a><><b>\n2:<><x>\n1:<x>\n2:<x><>\n0:\n2:<a><b>\n2:<><>\n2:<a><b>\n7:<><><><><a><><b>\n3:< :><: :><a: :b>\n7:<><><><><a><><b>\n3:< :><: :><a: :b>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn repeated_command_substitutions_release_worker_snapshots() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"for index in {1..125}; do value=$(printf '%s' "$index"); [ "$value" = "$index" ] || exit 1; done; printf 'done\n'"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"done\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn read_mixed_ifs_keeps_the_last_variable_remainder() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"for value in '  :: ' ' : ' 'a : b : c :' 'a :' 'a: ' ': :' 'a b c' '  a : : b  '; do
IFS=': ' read -r first rest <<< "$value"
printf '<%s>|<%s>\n' "$first" "$rest"
done
for value in 'a:' ': :' 'a : b : c :' '  :: '; do
IFS=': ' read -r only <<< "$value"
printf 'one:<%s>\n' "$only"
done
value=' a  b\ '
read first rest <<< "$value"; printf 'two:<%s>|<%s>\n' "$first" "$rest"
read only <<< "$value"; printf 'single:<%s>\n' "$only""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<>|<>\n<>|<>\n<a>|<b : c :>\n<a>|<>\n<a>|<>\n<>|<>\n<a>|<b c>\n<a>|<: b>\none:<a>\none:<: :>\none:<a : b : c :>\none:<::>\ntwo:<a>|<b >\nsingle:<a  b>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_script_keeps_its_name_arguments_stdin_and_last_status() {
    let directory = TestDirectory::new();
    let script = "示例 script.sh";
    fs::write(
        directory.path().join(script),
        b"#!/usr/bin/env bash\nvalue=\"$1\"\nprintf '<%s>\\n' \"$0\" \"$#\" \"$value\" \"$2\"\ncat\nexit 23\n",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([script, "雪 花", ""])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"script data\n").unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(23), "{result:?}");
    assert_eq!(
        result.stdout,
        "<示例 script.sh>\n<2>\n<雪 花>\n<>\nscript data\n".as_bytes()
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn public_source_runs_in_the_calling_shell_and_returns_its_status() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("source.sh"),
        b"SOURCE_VALUE='set by source'\nprintf 'inside:%s:%s\\n' \"$#\" \"$1\"\nfalse\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("pipeline.sh"),
        b"PIPELINE_SOURCE_VALUE=inside\nprintf 'pipeline-source\\n'\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("loop-return.sh"),
        b"while return 6; do printf 'unreachable\\n'; done\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"source ./source.sh
source_status=$?
printf 'after-source:%s:%s:%s\n' "$SOURCE_VALUE" "$#" "$source_status"
. ./source.sh
dot_status=$?
printf 'after-dot:%s\n' "$dot_status"
source ./pipeline.sh | cat
printf 'pipeline-parent:<%s>\n' "$PIPELINE_SOURCE_VALUE"
loader=source
"$loader" ./pipeline.sh | cat
printf 'expanded-pipeline-parent:<%s>\n' "$PIPELINE_SOURCE_VALUE"
source ./loop-return.sh
printf 'loop-return:%s\n' "$?"
type -t source ."#,
            "caller",
            "first arg",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"inside:1:first arg\nafter-source:set by source:1:1\ninside:1:first arg\nafter-dot:1\npipeline-source\npipeline-parent:<>\npipeline-source\nexpanded-pipeline-parent:<>\nloop-return:6\nbuiltin\nbuiltin\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn source_pipeline_can_wait_for_a_background_command() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("background-source.sh"),
        b"cat & wait\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "printf 'pipeline-input\\n' | source ./background-source.sh | cat",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"pipeline-input\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_source_arguments_are_temporary_until_the_sourced_file_sets_them() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("arguments.sh"),
        b"printf 'source:%s:%s\\n' \"$#\" \"$1\"\nreturn 7\nprintf 'not-run\\n'\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("set-arguments.sh"),
        b"set -- changed values\n",
    )
    .unwrap();
    fs::write(directory.path().join("shift-zero.sh"), b"shift 0\n").unwrap();
    fs::write(directory.path().join("shift-one.sh"), b"shift\n").unwrap();
    fs::write(
        directory.path().join("nested.sh"),
        b"set -- hidden\nsource ./shift-zero.sh\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"source ./arguments.sh inner
source_status=$?
printf 'caller:%s:%s:%s\n' "$#" "$1" "$source_status"
. ./set-arguments.sh temporary
printf 'set:%s:%s\n' "$#" "$1"
. ./shift-zero.sh temporary
printf 'shift-zero:%s:%s\n' "$#" "$1"
. ./shift-one.sh temporary remaining
printf 'shift-one:%s:%s\n' "$#" "$1"
. ./nested.sh temporary
printf 'nested:%s:%s\n' "$#" "$1"
call_source() {
    source ./set-arguments.sh temporary
    printf 'function:%s:%s\n' "$#" "$1"
}
call_source function-argument"#,
            "caller",
            "outer",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"source:1:inner\ncaller:1:outer:7\nset:2:changed\nshift-zero:2:changed\nshift-one:2:changed\nnested:2:changed\nfunction:1:function-argument\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_source_searches_path_only_when_sourcepath_is_enabled() {
    let directory = TestDirectory::new();
    let path_directory = directory.path().join("scripts");
    fs::create_dir(&path_directory).unwrap();
    fs::write(
        path_directory.join("from-path.sh"),
        b"PATH_SOURCE_VALUE=loaded\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("PATH", &path_directory)
        .args([
            "-c",
            "shopt -q sourcepath; default=$?; source from-path.sh; enabled=$?; shopt -u sourcepath; source from-path.sh; disabled=$?; shopt -s sourcepath; . -- from-path.sh; reenabled=$?; printf 'sourcepath:%s:%s:%s:%s:%s\\n' \"$default\" \"$enabled\" \"$disabled\" \"$reenabled\" \"$PATH_SOURCE_VALUE\"",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"sourcepath:0:0:1:0:loaded\n");
    assert!(!result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_path_search_prefers_an_earlier_shell_script_to_a_later_executable() {
    let directory = TestDirectory::new();
    let scripts = directory.path().join("scripts");
    let binaries = directory.path().join("binaries");
    fs::create_dir(&scripts).unwrap();
    fs::create_dir(&binaries).unwrap();
    fs::write(scripts.join("pathprobe"), b"printf script").unwrap();
    fs::copy(env!("CARGO_BIN_EXE_wbash"), binaries.join("pathprobe.exe")).unwrap();
    for (paths, expected) in [
        ([&scripts, &binaries], b"script".as_slice()),
        ([&binaries, &scripts], b"native".as_slice()),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .env("PATH", std::env::join_paths(paths).unwrap())
            .args(["-c", "pathprobe -c 'printf native'"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        assert_eq!(result.stdout, expected, "{result:?}");
        assert!(result.stderr.is_empty(), "{result:?}");
    }
}

#[test]
fn public_nested_shell_reports_its_invoked_name_for_missing_scripts() {
    let binary = env!("CARGO_BIN_EXE_wbash").replace('\\', "/");
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .env("WBASH_PROBE", &binary)
        .env_remove("BASH_ENV")
        .args([
            "-c",
            r#""$WBASH_PROBE" missing-script; printf '%s' "$?"; "$WBASH_PROBE" -c 'printf ":%s" "$0"'"#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, format!("127:{binary}").as_bytes());
    assert_eq!(
        result.stderr,
        format!("{binary}: missing-script: No such file or directory\n").as_bytes()
    );
}

#[test]
fn public_type_hash_and_execution_share_the_shell_path() {
    let directory = TestDirectory::new();
    let scripts = directory.path().join("scripts");
    let binaries = directory.path().join("binaries");
    fs::create_dir(&scripts).unwrap();
    fs::create_dir(&binaries).unwrap();
    fs::write(scripts.join("pathprobe"), b"printf script").unwrap();
    fs::copy(env!("CARGO_BIN_EXE_wbash"), binaries.join("pathprobe.exe")).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .env("PATH", &binaries)
        .env(
            "WBASH_SEARCH_PATH",
            std::env::join_paths([&scripts, &binaries]).unwrap(),
        )
        .args([
            "-c",
            r#"PATH=$WBASH_SEARCH_PATH
hash pathprobe || exit 1
[[ "$(type -P pathprobe)" == "$(hash -t pathprobe)" ]] || exit 2
pathprobe -c 'printf native'
pathprobe -c 'printf native'"#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"scriptscript");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_source_uses_temporary_assignment_prefixes() {
    let directory = TestDirectory::new();
    let path_directory = directory.path().join("scripts");
    fs::create_dir(&path_directory).unwrap();
    fs::write(
        path_directory.join("from-path.sh"),
        b"printf 'inside:<%s>:<%s>\\n' \"$PATH\" \"$WBASH_SOURCE_PREFIX\"\nWBASH_SOURCE_PREFIX=changed\nSOURCE_PERSISTENT=visible\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env_remove("WBASH_SOURCE_PREFIX")
        .args([
            "-c",
            r#"original=$PATH
WBASH_SOURCE_PREFIX=outer
PATH=./scripts WBASH_SOURCE_PREFIX='white space *' source from-path.sh
printf 'after:<%s>:<%s>:<%s>\n' "$?" "$WBASH_SOURCE_PREFIX" "$SOURCE_PERSISTENT"
test "$PATH" = "$original" && printf 'path-restored\n'
SOURCE_PERSISTENT=parent
PATH=./scripts . from-path.sh | cat
printf 'pipeline-parent:<%s>:<%s>\n' "$WBASH_SOURCE_PREFIX" "$SOURCE_PERSISTENT""#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"inside:<./scripts>:<white space *>\nafter:<0>:<outer>:<visible>\npath-restored\ninside:<./scripts>:<outer>\npipeline-parent:<outer>:<parent>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_source_skips_a_readonly_prefix_and_uses_the_remaining_assignments() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("prefix.sh"),
        b"printf 'inside:<%s>:<%s>:<%s>\\n' \"$WBASH_BEFORE\" \"$WBASH_LOCKED\" \"$WBASH_AFTER\"\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env_remove("WBASH_BEFORE")
        .env_remove("WBASH_AFTER")
        .args([
            "-c",
            r#"readonly WBASH_LOCKED=original
WBASH_BEFORE=first WBASH_LOCKED=changed WBASH_AFTER=last source ./prefix.sh
printf 'caller:<%s>:<%s>:<%s>:<%s>\n' "$?" "$WBASH_BEFORE" "$WBASH_LOCKED" "$WBASH_AFTER""#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"inside:<first>:<original>:<last>\ncaller:<0>:<>:<original>:<>\n"
    );
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("WBASH_LOCKED: readonly variable"),
        "{result:?}"
    );
}

#[test]
fn public_source_preserves_completed_commands_and_stops_reading_after_return() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("early-return.sh"),
        b"VALUE=visible\nprintf 'before-return\\n'\nreturn 7\nprintf wrong; )\n",
    )
    .unwrap();
    fs::write(
        directory.path().join("bad.sh"),
        b"VALUE=changed\nprintf 'before-error\\n'\nprintf wrong; )\nprintf also-wrong\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"source ./early-return.sh
printf 'returned:<%s>:<%s>\n' "$?" "$VALUE"
source ./bad.sh
printf 'failed:<%s>:<%s>\n' "$?" "$VALUE""#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"before-return\nreturned:<7>:<visible>\nbefore-error\nfailed:<1>:<changed>\n"
    );
    let errors = String::from_utf8_lossy(&result.stderr);
    assert!(errors.contains("./bad.sh"), "{result:?}");
    assert!(!errors.contains("early-return.sh"), "{result:?}");
}

#[test]
fn public_script_inputs_execute_complete_commands_before_reading_later_syntax() {
    let directory = TestDirectory::new();
    let executable = env!("CARGO_BIN_EXE_wbash");
    let command = "printf 'before-error\\n'\nprintf wrong; )\nprintf also-wrong";
    fs::write(directory.path().join("bad.sh"), command).unwrap();
    for (arguments, status) in [(&["-c", command][..], 1), (&["bad.sh"][..], 2)] {
        let result = Command::new(executable)
            .current_dir(directory.path())
            .args(arguments)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(status), "{result:?}");
        assert_eq!(result.stdout, b"before-error\n");
        assert!(!result.stderr.is_empty(), "{result:?}");
    }
    fs::write(
        directory.path().join("early-exit.sh"),
        b"printf 'before-exit\\n'\nexit 7\nprintf wrong; )\n",
    )
    .unwrap();
    let result = Command::new(executable)
        .current_dir(directory.path())
        .arg("early-exit.sh")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(7), "{result:?}");
    assert_eq!(result.stdout, b"before-exit\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn interactive_option_enables_alias_expansion_in_script_files() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("interactive.sh"),
        b"shopt expand_aliases\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["-i", "interactive.sh"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"expand_aliases \ton\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_expand_aliases_changes_later_inputs_and_is_inherited_by_source() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("greet.sh"), b"greet\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"alias greet='printf "first\n"'
shopt -q expand_aliases
printf 'default:<%s>\n' "$?"
shopt -q
printf 'query-all:<%s>\n' "$?"
shopt -s expand_aliases; greet 2>/dev/null; printf 'same-input:<%s>\n' "$?"
greet
alias greet='printf "second\n"'; greet
source ./greet.sh | cat
shopt -u expand_aliases; greet
greet 2>/dev/null; printf 'disabled:<%s>\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"default:<1>\nquery-all:<0>\nsame-input:<127>\nfirst\nfirst\nsecond\nsecond\ndisabled:<127>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_alias_expansion_keeps_command_position_after_assignment_prefixes() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "shopt -s expand_aliases\nalias say='printf \"%s\\\\n\" '\nfirst=one second='two words' say expanded\nprintf 'assignments:%s:%s\\n' \"$first\" \"$second\"\ncurrent=before\ncurrent=temporary printf 'expansion-before-assignment:<%s>\\n' \"$current\"\nprintf 'restored:<%s>\\n' \"$current\"\nWBASH_ALIAS_PREFIX=visible cmd.exe /d /c \"echo %WBASH_ALIAS_PREFIX%\" | tr -d '\\r'\nprintf 'restored-env:<%s>\\n' \"$WBASH_ALIAS_PREFIX\"",
        ])
        .env_remove("WBASH_ALIAS_PREFIX")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"expanded\nassignments::\nexpansion-before-assignment:<before>\nrestored:<before>\nvisible\nrestored-env:<>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_extglob_matches_case_patterns_and_pathnames() {
    let directory = TestDirectory::new();
    for name in ["alpha.txt", "beta.txt", "gamma.md", "delta.txt"] {
        fs::write(directory.path().join(name), b"").unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"shopt -s extglob
case abc in @(abc|def)) printf 'exact\n';; esac
case ababab in +(ab)) printf 'one-or-more\n';; esac
case abab in *(ab)) printf 'zero-or-more\n';; esac
case ab in ?(ab)) printf 'zero-or-one\n';; esac
case gamma in !(alpha|beta)) printf 'negative\n';; esac
case foo in @(@(foo|bar)|baz)) printf 'nested\n';; esac
case bar in @(foo|bar)) printf 'pipeline\n';; esac | cat
printf 'substitution:%s\n' "$(case foo in @(foo|bar)) printf matched;; esac)"
printf 'paths:%s\n' @(alpha|beta|delta).txt
printf 'mixed:%s\n' @(*.txt|*.md)
shopt -q extglob; printf 'enabled:%s\n' "$?"
shopt -u extglob
shopt -q extglob; printf 'disabled:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"exact\none-or-more\nzero-or-more\nzero-or-one\nnegative\nnested\npipeline\nsubstitution:matched\npaths:alpha.txt\npaths:beta.txt\npaths:delta.txt\nmixed:alpha.txt\nmixed:beta.txt\nmixed:delta.txt\nmixed:gamma.md\nenabled:0\ndisabled:1\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");

    let disabled = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "case foo in @(foo|bar)) printf matched;; esac"])
        .output()
        .unwrap();
    assert_eq!(disabled.status.code(), Some(1), "{disabled:?}");
    assert!(disabled.stdout.is_empty(), "{disabled:?}");
    assert!(String::from_utf8_lossy(&disabled.stderr).contains("invalid 'case' command"));
}

#[test]
fn standard_input_script_receives_arguments_and_returns_its_last_status() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-s", "two words", ""])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        child.stdin.as_mut().unwrap(),
        b"printf '<%s>\\n' \"$0\" \"$#\" \"$1\" \"$2\"\nexit 23\n",
    )
    .unwrap();
    drop(child.stdin.take());
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(23));
    assert_eq!(result.stdout, b"<wbash>\n<2>\n<two words>\n<>\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn public_script_file_executes_while_and_until_loops() {
    let directory = TestDirectory::new();
    let script = "loop script.sh";
    fs::write(
        directory.path().join(script),
        b"set -- one two; while shift; do printf '<%s>\\n' \"$#\"; done\nset --; until shift; do set -- x; printf '[%s]\\n' \"$#\"; done\nexit 17\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg(script)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(17), "{result:?}");
    assert_eq!(result.stdout, b"<1>\n<0>\n[1]\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_noninteractive_entry_returns_source_specific_errors() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("folder")).unwrap();
    fs::write(directory.path().join("invalid.sh"), b"echo broken |\n").unwrap();
    fs::write(directory.path().join("empty.sh"), b"").unwrap();
    for (args, status, diagnostic) in [
        (&["absent.sh"][..], 127, "absent.sh"),
        (&["folder"][..], 126, "folder"),
        (&["-c", "echo broken |"][..], 1, "-c"),
        (&["invalid.sh"][..], 2, "invalid.sh"),
        (&["-c", ""][..], 0, ""),
        (&["empty.sh"][..], 0, ""),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .current_dir(directory.path())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(status), "{args:?}: {result:?}");
        assert!(result.stdout.is_empty(), "{args:?}: {result:?}");
        if diagnostic.is_empty() {
            assert!(result.stderr.is_empty(), "{args:?}: {result:?}");
        } else {
            assert!(
                String::from_utf8_lossy(&result.stderr).contains(diagnostic),
                "{args:?}: {result:?}"
            );
        }
    }
}

#[test]
fn cat_reads_a_quoted_path_and_preserves_bytes_at_both_entries() {
    let directory = TestDirectory::new();
    let data = b"hello\r\n\0\xff";
    fs::create_dir(directory.path().join("space dir")).unwrap();
    fs::write(directory.path().join("space dir/file.txt"), data).unwrap();

    let shell = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r#"cat "space dir/file.txt""#])
        .output()
        .unwrap();
    assert!(shell.status.success(), "{:?}", shell);
    assert_eq!(shell.stdout, data);
    assert!(shell.stderr.is_empty());

    #[cfg(windows)]
    {
        let backslash = Command::new(WBASH)
            .current_dir(directory.path())
            .args(["-c", r#"cat "space dir\file.txt""#])
            .output()
            .unwrap();
        assert_eq!(backslash, shell);
    }

    let standalone_args = if cfg!(windows) {
        r"space dir\file.txt"
    } else {
        "space dir/file.txt"
    };
    let standalone = Command::new(directory.entry("cat"))
        .current_dir(directory.path())
        .arg(standalone_args)
        .output()
        .unwrap();
    assert_eq!(standalone, shell);
}

#[test]
fn cat_combines_files_and_stdin_with_shell_word_concatenation() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("ab cd"), b"first\n").unwrap();
    fs::write(directory.path().join("stdin"), b"from stdin\n").unwrap();
    fs::write(directory.path().join("a b"), b"last").unwrap();

    let stdin = fs::File::open(directory.path().join("stdin")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["-c", r#"cat ab" cd" - a\ b"#])
        .stdin(Stdio::from(stdin))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"first\nfrom stdin\nlast");
    assert!(output.stderr.is_empty());
}

#[test]
fn cat_reads_shell_standard_input_device_aliases() {
    let directory = TestDirectory::new();
    let input_path = directory.path().join("stdin");
    fs::write(&input_path, b"from device\n").unwrap();
    for operand in ["/dev/stdin", "/dev/fd/0"] {
        let stdin = fs::File::open(&input_path).unwrap();
        let output = Command::new(WBASH)
            .current_dir(directory.path())
            .args(["-c", &format!("cat {operand}")])
            .stdin(Stdio::from(stdin))
            .output()
            .unwrap();
        assert!(output.status.success(), "{operand}: {output:?}");
        assert_eq!(output.stdout, b"from device\n", "{operand}: {output:?}");
        assert!(output.stderr.is_empty(), "{operand}: {output:?}");
    }
}

#[test]
fn cat_reads_an_extra_shell_descriptor_path() {
    let result = Command::new(WBASH)
        .args(["-c", "exec 9<<< 'from-fd'; cat /dev/fd/9"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"from-fd\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn cat_reads_multiple_extra_shell_descriptor_paths() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            "exec 9<<< 'first'; exec 10<<< 'second'; cat /dev/fd/9 /dev/fd/10",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"first\nsecond\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn cat_reads_an_extra_shell_descriptor_in_a_pipeline() {
    let result = Command::new(WBASH)
        .args(["-c", "exec 9<<< 'from-fd'; cat /dev/fd/9 | tr a-z A-Z"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"FROM-FD\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn source_reads_shell_standard_input_device_aliases() {
    for filename in ["/dev/stdin", "/dev/fd/0"] {
        let mut child = Command::new(WBASH)
            .args([
                "-c",
                &format!("source {filename}; printf '<%s>\\n' \"$value\""),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"value=from-source\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{filename}: {output:?}");
        assert_eq!(output.stdout, b"<from-source>\n", "{filename}: {output:?}");
        assert!(output.stderr.is_empty(), "{filename}: {output:?}");
    }
}

#[test]
fn empty_shell_arguments_are_kept_and_incomplete_quotes_fail() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("present"), b"present\n").unwrap();

    let empty_and_present = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r#"cat "" present ''"#])
        .output()
        .unwrap();
    assert_eq!(empty_and_present.status.code(), Some(1));
    assert_eq!(empty_and_present.stdout, b"present\n");
    assert_eq!(
        String::from_utf8_lossy(&empty_and_present.stderr)
            .lines()
            .count(),
        2
    );

    let unclosed = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r#"cat present "unclosed"#])
        .output()
        .unwrap();
    assert_eq!(unclosed.status.code(), Some(2));
    assert!(unclosed.stdout.is_empty());
    assert!(!unclosed.stderr.is_empty());
}

#[test]
fn head_selects_default_and_requested_lines_at_both_entries() {
    let directory = TestDirectory::new();
    let lines = b"01\r\n02\r\n03\r\n04\r\n05\r\n06\r\n07\r\n08\r\n09\r\n10\r\n11\r\n12";
    fs::write(directory.path().join("lines.txt"), lines).unwrap();

    let default = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r#"head "lines.txt""#])
        .output()
        .unwrap();
    assert!(default.status.success(), "{default:?}");
    assert_eq!(
        default.stdout,
        b"01\r\n02\r\n03\r\n04\r\n05\r\n06\r\n07\r\n08\r\n09\r\n10\r\n"
    );
    assert!(default.stderr.is_empty());

    let explicit = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r#"head -n 2 "lines.txt""#])
        .output()
        .unwrap();
    let standalone = Command::new(directory.entry("head"))
        .current_dir(directory.path())
        .args(["-n", "2", "lines.txt"])
        .output()
        .unwrap();
    assert!(explicit.status.success(), "{explicit:?}");
    assert_eq!(explicit.stdout, b"01\r\n02\r\n");
    assert!(explicit.stderr.is_empty());
    assert_eq!(standalone, explicit);

    let input = fs::File::open(directory.path().join("lines.txt")).unwrap();
    let stdin = Command::new(directory.entry("head"))
        .args(["-n", "2"])
        .stdin(Stdio::from(input))
        .output()
        .unwrap();
    assert_eq!(stdin, explicit);
}

#[test]
fn semicolon_sequences_persist_cd_and_return_the_last_status() {
    let directory = TestDirectory::new();
    let child = directory.path().join("child folder");
    fs::create_dir(&child).unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r#"cd "missing"; cd "child folder"; pwd;"#])
        .output()
        .unwrap();

    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        String::from_utf8(result.stdout).unwrap().trim_end(),
        child.to_str().unwrap(),
    );
    assert!(String::from_utf8_lossy(&result.stderr).contains("missing"));
}

#[test]
fn echo_and_printf_preserve_literal_arguments_and_format_repeated_values() {
    let directory = TestDirectory::new();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            r#"echo -n 'a\tb'; printf '<%s:%03d>\n' ab" cd" 7 escaped\; 8 "" 0"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"a\\tb<ab cd:007>\n<escaped;:008>\n<:000>\n");
    assert!(result.stderr.is_empty());

    let echo = Command::new(directory.entry("echo"))
        .args(["-n", r"a\tb"])
        .output()
        .unwrap();
    assert!(echo.status.success(), "{echo:?}");
    assert_eq!(echo.stdout, b"a\\tb");
    assert!(echo.stderr.is_empty());

    let printf = Command::new(directory.entry("printf"))
        .args([r"<%s:%03d>\n", "ab cd", "7", "escaped;", "8", "", "0"])
        .output()
        .unwrap();
    assert!(printf.status.success(), "{printf:?}");
    assert_eq!(printf.stdout, b"<ab cd:007>\n<escaped;:008>\n<:000>\n");
    assert!(printf.stderr.is_empty());
}

#[test]
fn printf_v_assigns_scalars_and_array_elements_without_printing() {
    let directory = TestDirectory::new();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            r#"printf -v scalar '%s/%d' abc 42; printf -v indexed[2] '%b' 'hi there'; declare -A map; printf -v map[key] '%s' value; printf '<%s><%s><%s>\n' "$scalar" "${indexed[2]}" "${map[key]}"; printf '%s' plain"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<abc/42><hi there><value>\nplain");
    assert!(result.stderr.is_empty());

    let inline = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "printf '<%s>\n' body"])
        .output()
        .unwrap();
    assert!(inline.status.success(), "{inline:?}");
    assert_eq!(inline.stdout, b"<body>\n");
    assert!(inline.stderr.is_empty());
}

#[test]
fn printf_v_reports_nameref_target_errors_with_script_location() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "declare -n ref; printf -v ref /"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stderr,
        b"wbash: line 0: printf: `/': not a valid identifier\n"
    );
}

#[test]
fn cd_resolves_home_and_its_standalone_entry_leaves_the_parent_directory() {
    let directory = TestDirectory::new();
    let home = directory.path().join("home");
    let profile = directory.path().join("profile");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&profile).unwrap();
    let parent = std::env::current_dir().unwrap();

    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .env("HOME", &home)
        .env("USERPROFILE", &profile)
        .args(["-c", "cd; pwd"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim_end(),
        home.to_str().unwrap()
    );

    #[cfg(windows)]
    {
        let output = Command::new(WBASH)
            .current_dir(directory.path())
            .env_remove("HOME")
            .env("USERPROFILE", &profile)
            .args(["-c", "cd; pwd"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim_end(),
            profile.to_str().unwrap()
        );
    }

    let standalone = directory.entry("cd");
    let output = Command::new(&standalone).arg(&home).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());

    let output = Command::new(&standalone)
        .current_dir(directory.path())
        .arg("missing")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
    assert_eq!(std::env::current_dir().unwrap(), parent);

    let output = Command::new(directory.entry("pwd"))
        .current_dir(&home)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim_end(),
        home.to_str().unwrap()
    );
}

#[test]
fn cd_tracks_directory_variables_without_changing_the_parent_of_a_worker() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("child folder")).unwrap();
    let wbash = env!("CARGO_BIN_EXE_wbash");
    let output = Command::new(wbash)
        .current_dir(directory.path())
        .env("PWD", "not a directory")
        .env("OLDPWD", "not a directory")
        .env("WBASH_DIRECTORY_SHELL", wbash)
        .args([
            "-c",
            r#"[ "$PWD" -ef . ] && printf 'startup:%s\n' "${OLDPWD-unset}"
cd - 2>/dev/null; printf 'initial-dash:%s\n' "$?"
base=$PWD
HOME='child folder'; cd
child=$PWD
[ "$PWD" -ef . ] && [ "$OLDPWD" = "$base" ] && printf 'entered\n'
"$WBASH_DIRECTORY_SHELL" -c '[ "$PWD" -ef . ] && [ "$OLDPWD" = "$1" ] && printf "exported\n"' worker "$base"
cd missing 2>/dev/null; status=$?
[ "$PWD" = "$child" ] && [ "$OLDPWD" = "$base" ] && printf 'failed:%s\n' "$status"
( cd "$OLDPWD"; [ "$PWD" = "$base" ] && [ "$OLDPWD" = "$child" ] && printf 'subshell\n' )
printf '' | cd "$OLDPWD"
[ "$PWD" -ef . ] && [ "$PWD" = "$child" ] && [ "$OLDPWD" = "$base" ] && printf 'isolated\n'
cd -- - > returned
read -r returned < "$child/returned"
[ "$returned" = "$base" ] && [ "$PWD" = "$base" ] && [ "$OLDPWD" = "$child" ] && printf 'returned\n'
unset HOME
cd 2>/dev/null; printf 'unset-home:%s\n' "$?"
PWD=override; cd ''; printf 'empty:%s:%s\n' "$?" "$OLDPWD"
unset PWD; cd .; printf 'unset-pwd:%s\n' "${OLDPWD-unset}"
declare -p PWD OLDPWD
"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let (behavior, declarations) = stdout.split_once("declare -- PWD=").unwrap();
    assert_eq!(
        behavior,
        "startup:unset\ninitial-dash:1\nentered\nexported\nfailed:1\nsubshell\nisolated\nreturned\nunset-home:1\nempty:0:override\nunset-pwd:unset\n"
    );
    assert!(
        declarations.ends_with("\ndeclare -x OLDPWD\n"),
        "{declarations:?}"
    );
}

#[test]
fn directory_stack_supports_rotation_without_changing_the_current_directory() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("第一目录")).unwrap();
    fs::create_dir(directory.path().join("第二目录")).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"base=$PWD
pushd '第一目录' >/dev/null
pushd '../第二目录' >/dev/null
[ "$PWD" -ef "$base/第二目录" ] || exit 10
[ "${DIRSTACK[1]}" -ef "$base/第一目录" ] || exit 11
[ "${DIRSTACK[2]}" -ef "$base" ] || exit 12
pushd -n +2 >/dev/null
[ "$PWD" -ef "$base/第二目录" ] || exit 13
[ "${DIRSTACK[0]}" -ef "$base" ] || exit 14
popd -n +1 >/dev/null
[ "${DIRSTACK[1]}" -ef "$base/第一目录" ] || exit 15
pushd +1 >/dev/null
[ "$PWD" -ef "$base/第一目录" ] || exit 16
dirs -p
printf 'dirstack-ok:%s:%s\n' "$PWD" "${#DIRSTACK[@]}"
"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("dirstack-ok:"));
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn invalid_or_unsupported_syntax_prevents_all_sequence_output() {
    let directory = TestDirectory::new();
    for source in [
        "echo before; echo after |",
        "echo before; echo 'unfinished",
        "echo before; echo after &&",
        "echo before; echo after ||",
        "echo before; echo after && || echo last",
        "echo before\necho after",
        "echo before # comment\necho after",
        "echo before; echo $(pwd",
        "echo before; echo $(echo \"$(pwd)\") )",
    ] {
        let output = Command::new(WBASH)
            .current_dir(directory.path())
            .args(["-c", source])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{source}: {output:?}");
        assert!(output.stdout.is_empty(), "{source}: {output:?}");
        assert!(!output.stderr.is_empty(), "{source}: {output:?}");
    }

    for source in [
        "echo first; # semicolon already separates commands\necho second;\n",
        "echo first; echo second\n# trailing comment\n",
    ] {
        let output = Command::new(WBASH).args(["-c", source]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"first\nsecond\n");
    }
}

#[test]
fn command_substitution_preserves_quoting_and_evaluates_nested_commands() {
    let directory = TestDirectory::new();
    for name in ["a.txt", "b.txt"] {
        fs::write(directory.path().join(name), b"").unwrap();
    }
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            r#"printf '<%s>\n' "$(printf 'one\ntwo\n\n')" $(printf 'one\ntwo\n') "$(printf '%s' "$(printf 'a)b')")" '$(echo literal)' \$\(quoted\) $(printf '%s' '*.txt') "$(printf '%s' '*.txt')""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<one\ntwo>\n<one>\n<two>\n<a)b>\n<$(echo literal)>\n<$(quoted)>\n<a.txt>\n<b.txt>\n<*.txt>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn command_substitution_disambiguates_parenthesized_commands_from_arithmetic() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "echo $((echo left);(echo right))"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"left right\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn function_printing_keeps_multiline_arithmetic_expansions() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "swap32_posix()\n{\n  local arg\n  for arg in \"$@\"; do\n    echo $((\n      ($arg & 255) << 24 |\n      ($arg & 65280) << 8\n    ))\n  done\n}\ntype swap32_posix",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stdout,
        b"swap32_posix is a function\nswap32_posix () \n{ \n    local arg;\n    for arg in \"$@\";\n    do\n        echo $((\n                        ($arg & 255) << 24 |\n                        ($arg & 65280) << 8\n                ));\n    done\n}\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn command_substitution_isolates_environment_and_directory_and_sets_status() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("sub dir")).unwrap();
    fs::write(directory.path().join("sub dir/input"), b"inside\n").unwrap();
    fs::write(directory.path().join("input"), b"outside\n").unwrap();
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .env("WBASH_TEST_LOCAL", "parent")
        .args([
            "-c",
            r#"printf '<%s>\n' "$(cd 'sub dir'; export WBASH_TEST_LOCAL=child; echo "$WBASH_TEST_LOCAL"; cat input)" "$WBASH_TEST_LOCAL"; cat input; $(grep absent input) || echo status; echo "$(exit)" done"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<child\ninside>\n<parent>\noutside\nstatus\n done\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn command_substitution_reads_piped_input_and_drains_large_stdout() {
    let directory = TestDirectory::new();
    let mut payload = b"large input".to_vec();
    payload.resize(payload.len() + 500_000, b'\n');
    fs::write(directory.path().join("payload"), &payload).unwrap();
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            r#"printf 'pipe\n' | printf '<%s>\n' "$(cat)" | cat; printf '<%s>\n' "$(cat payload | wc -l)" "$(cat payload)""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"<pipe>\n<500000>\n<large input>\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn command_substitution_treats_an_out_of_range_io_number_as_a_command_name() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"{ echo "$(1111111111111111111111</dev/stdin)"; } <<<'hi'"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"\n");
    assert!(
        output.stderr.ends_with(b": command not found\n"),
        "{output:?}"
    );
    assert!(
        !output
            .stderr
            .windows(b"unsupported redirection descriptor".len())
            .any(|window| window == b"unsupported redirection descriptor")
    );
}

#[test]
fn here_string_supports_command_substitution_stdin_device() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"{ echo "$(1111111111111111111111</dev/stdin)"; } <<<'hi'"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"\n");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("command not found"),
        "{output:?}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("os error 5"),
        "{output:?}"
    );
}

#[test]
fn script_mode_command_substitution_keeps_stdin_device_redirections() {
    let directory = TestDirectory::new();
    let script = directory.path().join("stdin-device.sh");
    fs::write(
        &script,
        br#"{ : "$({xxxxxxxxxxxxxxxxxxxx}</dev/stdin)"; } <<<'hi'
echo ${xxxxxxxxxxxxxxxxxxxx}
{ echo "$(1111111111111111111111</dev/stdin)"; } <<<'hi'
"#,
    )
    .unwrap();
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .arg(&script)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"\n\n");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("command not found"),
        "{output:?}"
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("/dev/stdin"),
        "{output:?}"
    );
}

#[test]
fn command_substitution_syntax_is_checked_when_the_branch_executes() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"echo first || echo "$(pwd |)"; echo second; echo "$(pwd |)" || echo fallback; echo skipped"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"first\nsecond\n");
    assert!(output.stderr.starts_with(b"wbash: command substitution:"));
}

#[test]
fn command_substitution_reports_closed_parenthesis_syntax_errors() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("closed.sub"),
        b": $( for z in 1 2 3; do )\n: $( for z in 1 2 3; done )\necho after\n",
    )
    .unwrap();
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./closed.sub")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"after\n");
    assert_eq!(
        output.stderr,
        b"./closed.sub: command substitution: line 2: syntax error near unexpected token `)'\n./closed.sub: command substitution: line 2: ` for z in 1 2 3; do )'\n./closed.sub: command substitution: line 3: syntax error near unexpected token `done'\n./closed.sub: command substitution: line 3: ` for z in 1 2 3; done )'\n"
    );
}

#[test]
fn backtick_command_substitution_reports_script_lines_and_keeps_trailing_escape() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("substitution.sh"),
        b"# probe\nvalue=one\nresult=\x60echo first\nmissing-command\x60\nprintf '<%s>\\n' \x60echo tail \\\\\x60\n",
    )
    .unwrap();
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./substitution.sh")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"<tail>\n<\\>\n");
    assert_eq!(
        output.stderr,
        b"./substitution.sh: line 5: missing-command: command not found\n"
    );
}

#[test]
fn environment_variables_and_home_tilde_expand_with_shell_quoting() {
    let directory = TestDirectory::new();
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            r#"printf '<%s>\n' $WBASH_TEST_VALUE ${WBASH_TEST_VALUE} "$WBASH_TEST_VALUE" '$WBASH_TEST_VALUE' \$WBASH_TEST_VALUE $WBASH_TEST_UNSET"#,
        ])
        .env("WBASH_TEST_VALUE", "hello value")
        .env_remove("WBASH_TEST_UNSET")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<hello>\n<value>\n<hello>\n<value>\n<hello value>\n<$WBASH_TEST_VALUE>\n<$WBASH_TEST_VALUE>\n"
    );

    fs::write(directory.path().join("a.txt"), b"").unwrap();
    fs::write(directory.path().join("b.txt"), b"").unwrap();
    let glob = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "echo $WBASH_TEST_PATTERN"])
        .env("WBASH_TEST_PATTERN", "*.txt")
        .output()
        .unwrap();
    assert!(glob.status.success(), "{glob:?}");
    assert_eq!(glob.stdout, b"a.txt b.txt\n");

    let home = directory.path().join("home folder");
    fs::create_dir_all(home.join("child")).unwrap();
    let tilde = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", "cd ~/child; pwd"])
        .env("HOME", &home)
        .output()
        .unwrap();
    assert!(tilde.status.success(), "{tilde:?}");
    assert_eq!(
        String::from_utf8(tilde.stdout).unwrap().trim_end(),
        home.join("child").to_str().unwrap()
    );
    let quoted_tilde = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r#"printf '<%s>\n' ~ "~/child""#])
        .env("HOME", &home)
        .output()
        .unwrap();
    assert!(quoted_tilde.status.success(), "{quoted_tilde:?}");
    assert_eq!(
        quoted_tilde.stdout,
        format!("<{}>\n<~/child>\n", home.display()).as_bytes()
    );
}

#[test]
fn assignment_tilde_expansion_preserves_fields_and_quoting() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"HOME='/a b'
declare one=~ 'two=~' three=~/'sp ace' four=~:~/bin
declare -a array[3]=~ index=(~ "~/child" ~/'d e')
declare -A keys=([Key]=~)
plain=~
joined=base
joined+=~:/other:~/last
declare -p one two three four array index keys plain joined
printf '<%s>\n' ~ "~" var=~ "var="~ 'var'=~ var=~:/srv:~ invalid-name=~
printf '<%s>\n' ~"quoted" ~/suffix ~:end bare=~'quoted'
set -o posix
printf 'posix:<%s>\n' var=~ var=~:~/child
declare posix=~:~/bin
declare -p posix > tilde.out
cat tilde.out
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"declare -- one=\"/a b\"\n\
          declare -- two=\"~\"\n\
          declare -- three=\"/a b/sp ace\"\n\
          declare -- four=\"/a b:/a b/bin\"\n\
          declare -a array=([3]=\"/a b\")\n\
          declare -a index=([0]=\"/a b\" [1]=\"~/child\" [2]=\"/a b/d e\")\n\
          declare -A keys=([Key]=\"/a b\" )\n\
          declare -- plain=\"/a b\"\n\
          declare -- joined=\"base/a b:/other:/a b/last\"\n\
          </a b>\n<~>\n<var=/a b>\n<var=~>\n<var=~>\n<var=/a b:/srv:/a b>\n<invalid-name=~>\n\
          <~quoted>\n</a b/suffix>\n</a b:end>\n<bare=~quoted>\n\
          posix:<var=~>\nposix:<var=~:/a b/child>\n\
          declare -- posix=\"/a b:/a b/bin\"\n"
    );
    assert_eq!(
        fs::read(directory.path().join("tilde.out")).unwrap(),
        b"declare -- posix=\"/a b:/a b/bin\"\n"
    );
}

#[test]
fn tilde_expansion_uses_the_current_shell_home_assignment() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"HOME='/virtual/home path'; printf '<%s>\n' ~ ~/child "~/child"; HOME=; printf '<%s>\n' ~"#,
        ])
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"</virtual/home path>\n</virtual/home path/child>\n<~/child>\n<>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn indexed_arrays_assign_and_expand_elements() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"values=(alpha "two words" gamma); values[4]="four value"; values[1]=updated; unset 'values[0]'; printf '<%s>\n' "${values[@]}" "${values[1]}" "${values[-1]}" "$values" "${#values[@]}"; printf 'sub=<%s>\n' "$(printf '[%s]' "${values[@]}")"; unset 'values[-1]'; printf 'after-unset:<%s>:<%s>\n' "${#values[@]}" "${values[-1]}"; unset 'values[@]'; printf 'after-clear:<%s>\n' "${#values[@]}"; empty=(); set -- "${empty[@]}"; printf 'empty-at:%s\n' "$#"; set -- "pre${empty[@]}post" "${empty[*]}"; printf 'empty-words:%s\n' "$#"; printf '[%s]\n' "$@""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<updated>\n<gamma>\n<four value>\n<updated>\n<four value>\n<>\n<3>\nsub=<[updated][gamma][four value]>\nafter-unset:<2>:<gamma>\nafter-clear:<0>\nempty-at:0\nempty-words:2\n[prepost]\n[]\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn indexed_array_subscripts_expand_tilde_before_arithmetic() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=(zero one two three)
HOME=2
printf '<%s>\n' "${values[~]}"
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(output.stdout, b"<two>\n");
}

#[test]
fn arithmetic_array_subscripts_expand_parameters_without_ifs_splitting() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=(0 1 2 3)
index='1-+1'
expression='values[$index]'
IFS=-
printf 'split:<%s>\n' "$((expression))"
IFS=$' \t\n'
printf 'quoted:<%s>\n' "$(( "$expression" ))"
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(output.stdout, b"split:<0>\nquoted:<0>\n");
}

#[test]
fn conditional_array_pattern_removal_keeps_nonempty_aggregate() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"foo=(0 0 0)
[[ -z ${foo[@]#0} ]]
status=$?
bar=${foo[@]#0}
printf 'status:<%s> bar:<%s> values:<%s>\n' "$status" "$bar" "${foo[*]}"
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(output.stdout, b"status:<1> bar:<> values:<0 0 0>\n");
}

#[test]
fn bash_aliases_array_tracks_aliases_and_can_be_detached() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("aliases.sh"),
        br#"declare -p BASH_ALIASES
alias first='printf first'
alias second='printf second'
declare -p BASH_ALIASES
alias ed='printf ed' ah='printf ah'
printf 'order <%s>\n' "${!BASH_ALIASES[@]}"
unalias ed
alias ed='printf new'
printf 'reinsert <%s>\n' "${!BASH_ALIASES[@]}"
unalias ed ah
printf 'lookup <%s> <%s>\n' "${BASH_ALIASES[first]}" "${BASH_ALIASES[second]}"
BASH_ALIASES[third]='printf third'
alias third
unset 'BASH_ALIASES[first]'
printf 'unset element:<%s>\n' "${BASH_ALIASES[first]}"
alias first
unalias second
declare -p BASH_ALIASES
f() {
    local -A BASH_ALIASES=([first]=inner)
    alias inside='printf inside'
    declare -p BASH_ALIASES
}
f
printf 'after function <%s> <%s>\n' "${BASH_ALIASES[first]}" "${BASH_ALIASES[inside]}"
(alias sub='printf sub'; printf 'subshell <%s>\n' "${BASH_ALIASES[sub]}")
printf 'parent <%s>\n' "${BASH_ALIASES[sub]}"
unset BASH_ALIASES
declare -p BASH_ALIASES
alias fourth='printf fourth'
declare -p BASH_ALIASES
declare -A BASH_ALIASES=([independent]=yes)
alias fifth='printf fifth'
declare -p BASH_ALIASES
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./aliases.sh")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stdout,
        b"declare -A BASH_ALIASES=()\n\
          declare -A BASH_ALIASES=([second]=\"printf second\" [first]=\"printf first\" )\n\
          order <second>\norder <first>\norder <ed>\norder <ah>\n\
          reinsert <second>\nreinsert <first>\nreinsert <ah>\nreinsert <ed>\n\
          lookup <printf first> <printf second>\n\
          alias third='printf third'\n\
          unset element:<printf first>\n\
          alias first='printf first'\n\
          declare -A BASH_ALIASES=([third]=\"printf third\" [first]=\"printf first\" )\n\
          declare -A BASH_ALIASES=([first]=\"inner\" )\n\
          after function <printf first> <printf inside>\n\
          subshell <printf sub>\n\
          parent <>\n\
          declare -A BASH_ALIASES=([independent]=\"yes\" )\n"
    );
    assert_eq!(
        output.stderr,
        b"./aliases.sh: line 29: declare: BASH_ALIASES: not found\n\
          ./aliases.sh: line 31: declare: BASH_ALIASES: not found\n"
    );
}

#[test]
fn scalar_assignments_preserve_positional_and_array_list_separators() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"set -- 'a+b' '' 'c:d' 'e f'
values=("$@")
IFS=+
star=$* at=$@ array_star=${values[*]} array_at=${values[@]}
printf 'plain <%s> <%s> <%s> <%s>\n' "$star" "$at" "$array_star" "$array_at"
star=${*/a/x} at=${@/a/x} array_star=${values[*]/a/x} array_at=${values[@]/a/x}
printf 'replace <%s> <%s> <%s> <%s>\n' "$star" "$at" "$array_star" "$array_at"
IFS=:
at=${@#a} array_at=${values[@]^^} quoted="${values[@]^^}"
printf 'modify <%s> <%s> <%s>\n' "$at" "$array_at" "$quoted"
IFS=
printf 'argument <%s>\n' ${@/a/x}
at=${@/a/x} array_at=${values[@]/a/x} removed=${values[@]#a}
printf 'empty IFS <%s> <%s> <%s>\n' "$at" "$array_at" "$removed"
unset IFS
star=$* at=$@
printf 'unset IFS <%s> <%s>\n' "$star" "$at"
"#,
        ])
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"plain <a+b++c:d+e f> <a+b  c:d e f> <a+b++c:d+e f> <a+b  c:d e f>\n\
          replace <x+b++c:d+e f> <x b  c:d e f> <x+b++c:d+e f> <x b  c:d e f>\n\
          modify <+b  c d e f> <A+B  C D E F> <A+B  C:D E F>\n\
          argument <x+bc:de f>\n\
          empty IFS <x+bc:de f> <x+b c:d e f> <+bc:de f>\n\
          unset IFS <a+b c:d e f> <a+b  c:d e f>\n"
    );
}

#[test]
fn mixed_array_declarations_expand_and_assign_operands_in_order() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"declare -a aa=(before)
declare -a aa=(changed) after="$aa"
declare -p aa after
declare -a aa=(before)
declare -a before="$aa" aa=(changed) after="$aa"
declare -p before aa after
printf 'start\n' > changes
declare -a early="$(printf 'early\n' >> changes; printf 'one')" raw=($(printf 'raw\n' >> changes; printf 'two')) late="$(printf 'late\n' >> changes; printf 'three')" quote='($(printf "quote\n" >> changes; printf "four"))'
cat changes
declare -p early raw late quote
declare -a first=value second='($first)' third='(${second[0]})'
declare -p first second third
declare -a a=old
declare -a a=one b=(${a[0]}) a=new d='(${a[0]})'
declare -p a b d
declare -a seq=(zero) seq+=('one space') seq='(end)' seq+=([3]=ready) view='(${seq[@]})'
declare -p seq view
declare -a a=(old)
declare -a words{1,2}=$a a=(changed) after{1,2}=$a b=(extra) c='($b)'
declare -p words1 words2 a after1 after2 b c
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"declare -a aa=([0]=\"changed\")\n\
          declare -a after=([0]=\"changed\")\n\
          declare -a before=([0]=\"before\")\n\
          declare -a aa=([0]=\"changed\")\n\
          declare -a after=([0]=\"changed\")\n\
          start\nearly\nraw\nlate\nquote\n\
          declare -a early=([0]=\"one\")\n\
          declare -a raw=([0]=\"two\")\n\
          declare -a late=([0]=\"three\")\n\
          declare -a quote=([0]=\"four\")\n\
          declare -a first=([0]=\"value\")\n\
          declare -a second=([0]=\"value\")\n\
          declare -a third=([0]=\"value\")\n\
          declare -a a=([0]=\"new\")\n\
          declare -a b=([0]=\"old\")\n\
          declare -a d=([0]=\"new\")\n\
          declare -a seq=([0]=\"end\")\n\
          declare -a view=([0]=\"end\")\n\
          declare -a words1=([0]=\"old\")\n\
          declare -a words2=([0]=\"old\")\n\
          declare -a a=([0]=\"changed\")\n\
          declare -a after1=([0]=\"changed\")\n\
          declare -a after2=([0]=\"changed\")\n\
          declare -a b=([0]=\"extra\")\n\
          declare -a c=([0]=\"extra\")\n"
    );
    assert_eq!(
        fs::read(directory.path().join("changes")).unwrap(),
        b"start\nearly\nraw\nlate\nquote\n"
    );
}

#[test]
fn mixed_array_declarations_continue_after_invalid_and_readonly_operands() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("orders.sh"),
        br#"declare -ar locked=(old)
declare -a 'locked=(new)' valid='(second)' illegal-name=bad third='($valid)'
printf 'declare status:%s\n' "$?"
declare -p locked valid third
declare -a first=earlier arr='(good [2+]disallowed [5]=later)' tail=last
printf 'next status:%s\n' "$?"
declare -p first arr tail
declare -a option_end=(text) -i second=(2+2) final='(3+3)'
printf 'option status:%s\n' "$?"
declare -p option_end second final
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./orders.sh")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stderr,
        b"./orders.sh: line 2: declare: locked: readonly variable\n\
          ./orders.sh: line 2: declare: `illegal-name=bad': not a valid identifier\n\
          ./orders.sh: line 8: declare: `-i': not a valid identifier\n"
    );
    assert_eq!(
        output.stdout,
        b"declare status:1\n\
          declare -ar locked=([0]=\"old\")\n\
          declare -a valid=([0]=\"second\")\n\
          declare -a third=([0]=\"second\")\n\
          next status:0\n\
          declare -a first=([0]=\"earlier\")\n\
          declare -a arr=([0]=\"good\" [1]=\"[2+]disallowed\" [5]=\"later\")\n\
          declare -a tail=([0]=\"last\")\n\
          option status:1\n\
          declare -a option_end=([0]=\"text\")\n\
          declare -a second=([0]=\"2+2\")\n\
          declare -a final=([0]=\"3+3\")\n"
    );
}

#[test]
fn mixed_array_declarations_in_pipeline_keep_bindings_in_the_worker() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"declare -a parent=(outer)
declare -a initial=one quoted='($(printf "%s" "$initial" >> effects; printf "%s" "$initial"))' raw=($(printf r >> effects; printf raw)) parent='(inside)' | cat
printf 'pipeline status:%s\n' "$?"
declare -p parent
printf 'leaked:<%s>:<%s>:<%s>\n' "${initial-unset}" "${quoted-unset}" "${raw-unset}"
cat effects
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"pipeline status:0\n\
          declare -a parent=([0]=\"outer\")\n\
          leaked:<unset>:<unset>:<unset>\n\
          rone"
    );
    assert_eq!(fs::read(directory.path().join("effects")).unwrap(), b"rone");
}

#[test]
fn declare_expands_array_initializer_once_before_parsing_elements() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"initializer='( zeroind )'
declare -a quoted="$initializer" unquoted=$initializer
declare -a existing
declare scalar="$(printf scalar >> trace; printf '%s' "$initializer")" existing="$(printf existing >> trace; printf '%s' '( one "two words" )')"
declare existing[2]="$initializer"
declare -a measured="$(printf outer >> trace; printf '%s' '($(printf inner >> trace; printf three))')"
status=$?
printf '' | declare quoted='( changed )'
pipeline_status=$?
declare -p quoted unquoted existing measured scalar
printf 'pipeline:<%s>\n' "$pipeline_status"
exit "$status"
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"declare -a quoted=([0]=\"zeroind\")\n\
          declare -a unquoted=([0]=\"zeroind\")\n\
          declare -a existing=([0]=\"one\" [1]=\"two words\" [2]=\"( zeroind )\")\n\
          declare -a measured=([0]=\"three\")\n\
          declare -- scalar=\"( zeroind )\"\n\
          pipeline:<0>\n"
    );
    assert_eq!(
        fs::read(directory.path().join("trace")).unwrap(),
        b"scalarexistingouterinner"
    );
}

#[test]
fn declare_compound_array_keeps_earlier_elements_after_arithmetic_subscript_error() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("subscript-error.sh"),
        r#"array=(old)
partial='([0]=new [$(printf "total 0")]=bad [2]=skipped)'
declare -a array="$partial"
status=$?
declare -p array
printf 'declare:<%s>\n' "$status"
bad='([total +]=bad [2]=skipped)'
declare -a fresh="$bad"
status=$?
declare -p fresh
printf 'declare:<%s>\n' "$status"
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./subscript-error.sh")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stdout,
        b"declare -a array=([0]=\"new\")\ndeclare:<1>\ndeclare -a fresh=()\ndeclare:<1>\n"
    );
    assert_eq!(
        output.stderr,
        b"./subscript-error.sh: line 3: total 0: syntax error in expression (error token is \"0\")\n\
          ./subscript-error.sh: line 8: total +: syntax error: operand expected (error token is \"+\")\n"
    );
}

#[test]
fn declare_compound_array_arithmetic_subscript_error_aborts_command_string() {
    for (expression, diagnostic) in [
        (
            "total 0",
            "syntax error in expression (error token is \"0\")",
        ),
        (
            "total +",
            "syntax error: operand expected (error token is \"+\")",
        ),
    ] {
        let script = format!("declare -a a='([{expression}]=stop)'; printf wrong\nprintf wrong");
        let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", &script, "arith"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(
            output.stderr,
            format!("arith: {expression}: {diagnostic}\n").as_bytes()
        );
    }
}

#[test]
fn arithmetic_expansion_missing_operand_discards_only_the_current_input() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf '%s' \"$((total +))\"; printf wrong\nprintf recovered",
            "arith",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"recovered");
    assert_eq!(
        output.stderr,
        b"arith: total +: syntax error: operand expected (error token is \"+\")\n"
    );
}

#[test]
fn compound_array_elements_read_earlier_writes_and_use_their_expansion_streams() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"bare=("$(printf bare >&2; printf 2)" [bare[0]]=from_bare) 2>bare.trace
declare -a quoted='("$(printf quoted >&2; printf 2)" [quoted[0]]=from_quoted)' 2>quoted.trace
declare -p bare quoted
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stderr, b"bare");
    assert_eq!(
        output.stdout,
        b"declare -a bare=([0]=\"2\" [2]=\"from_bare\")\n\
          declare -a quoted=([0]=\"2\" [2]=\"from_quoted\")\n"
    );
    assert_eq!(fs::read(directory.path().join("bare.trace")).unwrap(), b"");
    assert_eq!(
        fs::read(directory.path().join("quoted.trace")).unwrap(),
        b"quoted"
    );
}

#[test]
fn arithmetic_missing_unary_operand_reports_bash_script_diagnostic() {
    let directory = TestDirectory::new();
    let source = format!("{}echo $(( ~ ))\n", "\n".repeat(75));
    fs::write(directory.path().join("array17.sub"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["./array17.sub"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        output.stderr,
        b"./array17.sub: line 76: ~ : syntax error: operand expected (error token is \"~ \")\n"
    );
    assert!(output.stdout.is_empty(), "{output:?}");
}

#[test]
fn indexed_array_keys_preserve_sparse_indices_and_list_boundaries() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=([1]=one [5]="" [14]=last)
IFS=,
set -- "pre${!values[@]}post" "${!values[*]}"
printf '<%s>\n' "$@"
IFS=
set -- ${!values[*]} ${!values[@]}
printf '[%s]\n' "$@"
set -u
empty=()
unset missing
set -- "${!empty[@]}" "${!missing[@]}" "${!missing[*]}"
printf 'empty:%s:<%s>\n' "$#" "$1"
printf 'worker:%s\n' "$(printf '%s;' "${!values[@]}")""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<pre1>\n<5>\n<14post>\n<1,5,14>\n[1 5 14]\n[1]\n[5]\n[14]\nempty:1:<>\nworker:1;5;14;\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn indexed_array_slices_measure_offsets_against_the_actual_subscripts() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=([1]=one [2]="" [4]="four words" [7]=seven)
set -- "${values[@]:1:3}"; printf 'argc:%s\n' "$#"; printf '<%s>\n' "$@"
set -- "${values[@]:3:3}"; printf 'argc:%s\n' "$#"; printf '<%s>\n' "$@"
set -- "${values[@]: -3:2}"; printf 'argc:%s\n' "$#"; printf '<%s>\n' "$@"
set -- "${values[@]: -9}" "${values[@]:8:4}"; printf 'out:%s\n' "$#"
IFS=,; printf 'star:<%s>\n' "${values[*]:1:3}""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"argc:3\n<one>\n<>\n<four words>\nargc:2\n<four words>\n<seven>\n\
argc:1\n<seven>\nout:0\nstar:<one,,four words>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn scalar_parameters_can_be_read_as_index_zero() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"plain=nordholz; empty=''; export WBASH_SCALAR_ARRAY=extra
printf '<%s>\n' "${plain[0]}" "${plain[1]}" "${#plain[$((0))]}" \
    "${#plain[@]}" "${plain[@]}" "${!plain[@]}" "${#empty[@]}" \
    "${!empty[@]}" "${WBASH_SCALAR_ARRAY[0]}" "${!WBASH_SCALAR_ARRAY[*]}"
printf 'slice:<%s>\n' "${plain[@]:1:2}" "${plain[*]:0:2}""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<nordholz>\n<>\n<8>\n<1>\n<nordholz>\n<0>\n<1>\n<0>\n<extra>\n<0>\nslice:<or>\nslice:<no>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn indexed_array_compound_assignments_honor_explicit_subscripts() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "WBASH_INDEXED_LIST=([2]=two [0]=zero tail); declare -p WBASH_INDEXED_LIST; printf '<%s>\\n' \"${WBASH_INDEXED_LIST[@]}\" \"${#WBASH_INDEXED_LIST[@]}\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a WBASH_INDEXED_LIST=([0]=\"zero\" [1]=\"tail\" [2]=\"two\")\n<zero>\n<tail>\n<two>\n<3>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn indexed_array_element_compound_assignment_reports_error_and_continues() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=(seed)
printf 'before\n'
values[7]=(first second); printf 'unexpected\n'
printf 'status:%s count:%s\n' "$?" "${#values[@]}"
printf 'value:<%s>\n' "${values[0]}"
printf 'after\n'"#,
            "bash",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"before\nstatus:1 count:1\nvalue:<seed>\nafter\n"
    );
    assert_eq!(
        result.stderr,
        b"bash: line 2: values[7]: cannot assign list to array member\n"
    );
}

#[test]
fn invalid_indexed_assignments_discard_the_current_input_unit() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("subscripts.sh"),
        br#"values=(seed two)
values[]=empty; printf 'unexpected empty\n'
printf 'empty:%s\n' "$?"
values[*]=star; printf 'unexpected star\n'
printf 'star:%s\n' "$?"
values[@]=at; printf 'unexpected at\n'
printf 'at:%s\n' "$?"
values[   ]=blank
values[ -99 ]=negative; printf 'unexpected negative\n'
printf 'negative:%s\n' "$?"
declare -r locked[100]
locked[-2]=negative
printf 'locked-negative:%s\n' "$?"
printf 'bad value: <%s>\n' "${values[   ]}"; printf 'unexpected expansion\n'
printf 'expansion:%s\n' "$?"
declare -p values locked
"#,
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./subscripts.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"empty:1\nstar:1\nat:1\nnegative:1\nlocked-negative:1\nexpansion:1\ndeclare -a values=([0]=\"blank\" [1]=\"two\")\ndeclare -ar locked\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stderr),
        "\
./subscripts.sh: line 2: values[]: bad array subscript\n\
./subscripts.sh: line 4: values[*]: bad array subscript\n\
./subscripts.sh: line 6: values[@]: bad array subscript\n\
./subscripts.sh: line 9: values[ -99 ]: bad array subscript\n\
./subscripts.sh: line 12: locked[-2]: bad array subscript\n\
./subscripts.sh: line 14: ${values[   ]}: bad substitution\n"
    );
}

#[test]
fn reading_out_of_range_negative_index_from_empty_array_reports_error() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("negative-read.sh"),
        b"values[-2]=value\n\
printf 'empty:<%s>\\n' \"${values[-4]}\"\n\
values[5]=value\n\
printf 'underflow:<%s>\\n' \"${values[-7]}\"\n\
printf 'negative-hole:<%s>\\n' \"${values[-5]}\"\n\
printf 'positive-hole:<%s>\\n' \"${values[1]}\"\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./negative-read.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"empty:<>\nunderflow:<>\nnegative-hole:<>\npositive-hole:<>\n"
    );
    assert_eq!(
        result.stderr,
        b"./negative-read.sh: line 1: values[-2]: bad array subscript\n\
./negative-read.sh: line 2: values: bad array subscript\n\
./negative-read.sh: line 4: values: bad array subscript\n"
    );
}

#[test]
fn compound_indexed_assignments_keep_valid_elements_after_invalid_members() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("members.sh"),
        br#"values=([9]=old)
values=(one []=empty [1]='two words' [*]=star [@]=at [-99]=negative tail [-1]=replacement after)
printf 'status:%s\n' "$?"
declare -p values
set -- '[8]=variable'
literal=('[7]=literal' "$1" [1+2]='real index' [ 2 + 2 ]='space expression')
declare -p literal
"#,
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./members.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"status:0\ndeclare -a values=([0]=\"one\" [1]=\"two words\" [2]=\"replacement\" [3]=\"after\")\ndeclare -a literal=([0]=\"[7]=literal\" [1]=\"[8]=variable\" [3]=\"real index\" [4]=\"space expression\")\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stderr),
        "\
./members.sh: line 2: []=empty: bad array subscript\n\
./members.sh: line 2: [*]=star: cannot assign to non-numeric index\n\
./members.sh: line 2: [@]=at: cannot assign to non-numeric index\n\
./members.sh: line 2: [-99]=negative: bad array subscript\n"
    );
}

#[test]
fn read_assigns_indexed_elements_without_prompting_on_redirected_input() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=(seed)
printf 'element two\n' | ( read -p 'hidden prompt' 'values[2]'; declare -p values )
read -p 'hidden prompt' 'values[2]' <<< 'element two'
read -a other -p 'hidden prompt' <<< 'three four'
printf 'status:%s\n' "$?"
declare -p values other
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a values=([0]=\"seed\" [2]=\"element two\")\nstatus:0\ndeclare -a values=([0]=\"seed\" [2]=\"element two\")\ndeclare -a other=([0]=\"three\" [1]=\"four\")\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn pattern_operators_preserve_indexed_array_and_positional_expansion_rules() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=([2]='a/first last' [5]='b/bravo' [9]='' [12]='a/again')
IFS=:
slot=2
printf 'at:<%s>\n' "${values[@]##*/}"
printf 'star:<%s>\n' "${values[*]%%/*}"
printf 'bracket:<%s>\n' "${values[@]%%[ab]*}"
printf 'replace:<%s>\n' "${values[@]/#a\//root\/}"
printf 'selected:<%s>\n' "${values[$slot]##*/}" "${values[6/3]//a/A}"
joined="${values[@]##*/}"
joined_star="${values[*]##*/}"
printf 'assignment:<%s>\n' "$joined" "$joined_star"
values=(one/two:three four/five)
printf 'unquoted:<%s>\n' ${values[@]#*/}
IFS=
printf 'no-ifs-star:<%s>\n' ${values[*]#*/}
empty=()
set -u
set -- "${empty[@]##*/}" "${missing[@]##*/}" "${missing[*]##*/}"
printf 'empty:%s:<%s>\n' "$#" "$1"
scalar=a/value
printf 'scalar:<%s>\n' "${scalar[@]#*/}" "${scalar[0]#*/}"
set -- 'a/word pair' 'another'
printf 'positional:<%s>\n' "${@#*/}" "${*//a/A}"
"#,
        ])
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\
at:<first last>\nat:<bravo>\nat:<>\nat:<again>\n\
star:<a:b::a>\nbracket:<>\nbracket:<>\nbracket:<>\nbracket:<>\n\
replace:<root/first last>\nreplace:<b/bravo>\nreplace:<>\nreplace:<root/again>\n\
selected:<first last>\nselected:<A/first lAst>\n\
assignment:<first last bravo  again>\nassignment:<first last:bravo::again>\n\
unquoted:<two>\nunquoted:<three>\nunquoted:<five>\n\
no-ifs-star:<two:threefive>\nempty:1:<>\nscalar:<value>\nscalar:<value>\n\
positional:<word pair>\npositional:<another>\npositional:<A/word pAirAnother>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn indexed_array_substrings_select_elements_and_preserve_quoting() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=(alpha "two words" gamma delta)
printf 'unquoted-at:<%s>\n' ${values[@]:1:2}
printf 'quoted-at:<%s>\n' "${values[@]:1:2}"
printf 'quoted-star:<%s>\n' "${values[*]:1:2}"
printf 'negative-offset:<%s>\n' "${values[@]: -2}"
IFS=,
printf 'ifs-star:<%s>\n' "${values[*]:1:2}""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"unquoted-at:<two>\nunquoted-at:<words>\nunquoted-at:<gamma>\n\
          quoted-at:<two words>\nquoted-at:<gamma>\n\
          quoted-star:<two words gamma>\n\
          negative-offset:<gamma>\nnegative-offset:<delta>\n\
          ifs-star:<two words,gamma>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_array_element_substrings_resolve_subscripts_before_slicing_text() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"name=nordholz
printf 'scalar:<%s>\n' "${name[$(( 0 ))]:2}" "${name[$(( 0 ))]:2:4}" "${name[$(( 2 ))]:2}"
values=([0]='a b c' [3]=nordholz [5]=tail)
printf 'indexed:<%s>\n' "${values[1 ? 3 : 0]:2}" "${values[-1]: -2}" "${values[1]:2}"
printf 'split:<%s>\n' ${values[0]:2} "${values[0]:2}"
index=3
result="${values[index++]:2:4}"
printf 'assignment:<%s>\n' "$result" "$index""#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"scalar:<rdholz>\nscalar:<rdho>\nscalar:<>\nindexed:<rdholz>\nindexed:<il>\nindexed:<>\n\
          split:<b>\nsplit:<c>\nsplit:<b c>\nassignment:<rdho>\nassignment:<4>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_array_builtin_diagnostics_use_the_active_script_and_command_names() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("diagnostics.sh"),
        br#"scalar=hello
values=(keep)
unset 'scalar[2]'
printf 'unset:<%s:%s>\n' "$?" "$scalar"
declare +a values
printf 'destroy:<%s:%s>\n' "$?" "${values[0]}"
declare -a '[]=asdf' 'values[]=bad' 'extra[0]=new'
printf 'declare:<%s:%s:%s>\n' "$?" "${values[0]}" "${extra[0]}"
typeset -p WBASH_MISSING_DIAGNOSTIC_VARIABLE
printf 'typeset:<%s>\n' "$?"
"#,
    )
    .unwrap();

    for arguments in [
        &["./diagnostics.sh"][..],
        &["-c", "source ./diagnostics.sh", "caller"][..],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .current_dir(directory.path())
            .env_remove("BASH_ENV")
            .env_remove("WBASH_MISSING_DIAGNOSTIC_VARIABLE")
            .args(arguments)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        assert_eq!(
            result.stdout,
            b"unset:<1:hello>\ndestroy:<1:keep>\ndeclare:<1:keep:new>\ntypeset:<1>\n"
        );
        assert_eq!(
            result.stderr,
            b"./diagnostics.sh: line 3: unset: scalar: not an array variable\n\
              ./diagnostics.sh: line 5: declare: values: cannot destroy array variables in this way\n\
              ./diagnostics.sh: line 7: declare: `[]=asdf': not a valid identifier\n\
              ./diagnostics.sh: line 7: values[]: bad array subscript\n\
              ./diagnostics.sh: line 9: typeset: WBASH_MISSING_DIAGNOSTIC_VARIABLE: not found\n"
        );
    }

    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .env_remove("BASH_ENV")
        .args(["-c", "scalar=hello; unset 'scalar[2]'", "caller"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert_eq!(
        result.stderr,
        b"caller: line 0: unset: scalar: not an array variable\n"
    );
}

#[test]
fn public_unset_array_length_preserves_subshell_diagnostics_and_parent_execution() {
    let directory = tempfile::tempdir().unwrap();
    let evaluated = r#"set -u
( printf '<%s>\n' "${#WBASH_ABSENT_ARRAY[4]}" )
printf 'single:%s\n' "$?"
(
    printf 'begun\n'
    ( printf '<%s>\n' "${#WBASH_ABSENT_ARRAY[4]}" )
)
printf 'nested:%s\n' "$?"
(
    set +u
    scalar=hello
    unset 'scalar[2]'
)
printf 'builtin:%s\n' "$?"
"#;
    fs::write(directory.path().join("subshell.sh"), evaluated).unwrap();
    for (arguments, script_name, single_line, nested_line, builtin_line) in [
        (&["./subshell.sh"][..], "./subshell.sh", 2, 6, 12),
        (
            &["-c", "source ./subshell.sh", "caller"][..],
            "./subshell.sh",
            2,
            6,
            12,
        ),
        (&["-c", evaluated, "caller"][..], "caller", 1, 5, 11),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .current_dir(directory.path())
            .env_remove("BASH_ENV")
            .env_remove("WBASH_ABSENT_ARRAY")
            .args(arguments)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(0), "{result:?}");
        assert_eq!(result.stdout, b"single:1\nbegun\nnested:1\nbuiltin:1\n");
        assert_eq!(
            result.stderr,
            format!(
                "{script_name}: line {single_line}: WBASH_ABSENT_ARRAY: unbound variable\n\
                 {script_name}: line {nested_line}: WBASH_ABSENT_ARRAY: unbound variable\n\
                 {script_name}: line {builtin_line}: unset: scalar: not an array variable\n"
            )
            .as_bytes()
        );
    }

    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .env_remove("BASH_ENV")
        .env_remove("WBASH_ABSENT_ARRAY")
        .args([
            "-c",
            r#"set -u; ( printf '%s\n' "${#WBASH_ABSENT_ARRAY[4]}" ); printf 'done:%s\n' "$?""#,
            "caller",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"done:1\n");
    assert_eq!(
        result.stderr,
        b"caller: WBASH_ABSENT_ARRAY: unbound variable\n"
    );
}

#[test]
fn public_nounset_distinguishes_unassigned_arrays_from_empty_arrays_and_holes() {
    let directory = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env_remove("BASH_ENV")
        .env_remove("WBASH_UNASSIGNED_LENGTH")
        .args([
            "-c",
            r#"set -u
values=([2]=stored)
printf 'sparse:<%s> version:<%s>\n' "${#values[4]}" "${#BASH_VERSINFO[@]}"
printf 'sparse-count:<%s>\n' "${#values[@]}"
values=()
printf 'empty:<%s>\n' "${#values[4]}" "${#values[@]}"
declare -a WBASH_UNASSIGNED_LENGTH
printf '<%s>\n' "${#WBASH_UNASSIGNED_LENGTH[$(printf evaluated > index-evaluated; printf 0)]}"; printf 'discarded\n'
printf 'next:<%s>\n' "$?""#,
            "caller",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"sparse:<0> version:<6>\nsparse-count:<1>\nempty:<0>\nempty:<0>\nnext:<1>\n"
    );
    assert_eq!(
        result.stderr,
        b"caller: line 7: WBASH_UNASSIGNED_LENGTH: unbound variable\n"
    );
    assert!(!directory.path().join("index-evaluated").exists());
}

#[test]
fn public_parameter_pattern_words_keep_shell_command_tokens_literal() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"name=nordholz
printf 'replace:<%s>\n' ${name[$(( 0 ))]//h/!} "${name[$(( 2 ))]//h/!}"
printf 'remove:<%s>\n' "${name[$(( 0 ))]##??}" "${name[$(( 2 ))]##??}"
printf 'replace:<%s>\n' "${name/h/if}"
unset fallback
printf 'word:<%s>\n' ${fallback-#lead} ${fallback-then}"#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"replace:<nord!olz>\nreplace:<>\nremove:<rdholz>\nremove:<>\n\
          replace:<nordifolz>\nword:<#lead>\nword:<then>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_parameter_case_modification_preserves_each_array_and_positional_field() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"LC_ALL=C
values=(fooq '' barq '')
IFS=/
printf 'star:<%s>\n' "${values[*]^?}" "${values[*]^^?}"
printf 'at:<%s>\n' "${values[@]^?}" "${values[@]^^?}"
set -- ABc 'De F' ''
printf 'positionals:<%s>\n' "${@,,[ABF]}" "${*,D}"
value=abca
printf 'scalar:<%s>\n' "${value^b}" "${value^^[ab]}" "${value^^"[ab]"}" "${value^^}"
pattern='[ab]'
printf 'dynamic:<%s>\n' "${value^^$pattern}" "${value^^"$pattern"}"
printf 'byte:<%s>\n' "${value^^??}"
result="${values[@]^^}"
printf 'assignment:<%s>\n' "$result"
value=ABc
printf 'brace:<%s>\n' pre{"${value,,}",word}"#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"star:<Fooq//Barq/>\nstar:<FOOQ//BARQ/>\nat:<Fooq>\nat:<>\nat:<Barq>\nat:<>\n\
          at:<FOOQ>\nat:<>\nat:<BARQ>\nat:<>\npositionals:<abc>\npositionals:<De f>\n\
          positionals:<>\npositionals:<ABc/de F/>\nscalar:<abca>\nscalar:<ABcA>\n\
          scalar:<abca>\nscalar:<ABCA>\ndynamic:<ABcA>\ndynamic:<abca>\nbyte:<abca>\n\
          assignment:<FOOQ  BARQ >\nbrace:<preabc>\nbrace:<preword>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_parameter_case_modification_uses_c_and_c_utf8_character_mappings() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"LC_ALL=C.UTF-8
value='éßωıİ'
printf 'upper:<%s>\n' "${value^^}" "${value^?}"
printf 'lower:<%s>\n' "${value,,}" "${value,,[[:upper:]]}"
value='ȺẞſŊ'
printf 'second:<%s>\n' "${value^^}" "${value,,}"
LC_ALL=C
value='éßaωA'
printf 'c:<%s>\n' "${value^^}" "${value,,}" "${value^}""#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        "upper:<ÉßΩIİ>\nupper:<Éßωıİ>\nlower:<éßωıi>\nlower:<éßωıi>\n\
         second:<ȺẞSŊ>\nsecond:<ⱥßſŋ>\nc:<éßAωA>\nc:<éßaωa>\nc:<éßaωA>\n"
            .as_bytes()
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_parameter_toggle_case_flips_first_or_all_matching_characters() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"LC_ALL=C
value=aBcDe
printf 'toggle:<%s>\n' "${value~}" "${value~~}" "${value~~[aeiou]}"
declare -A map=([key]=Value)
printf 'assoc:<%s>\n' "${map[key]~}" "${map[key]~~}""#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"toggle:<ABcDe>\ntoggle:<AbCdE>\ntoggle:<ABcDE>\nassoc:<value>\nassoc:<vALUE>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn read_delimiters_declaration_quoting_and_function_printing_match_bash_forms() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"IFS=/ read -r -d $'\000' -a parts <<< /kghfjk/i
declare -p parts
f() { echo hi; }
typeset -f f
(echo hidden) >&-
printf 'closed\n'"#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a parts=([0]=\"\" [1]=\"kghfjk\" [2]=$'i\\n')\nf () \n{ \n    echo hi\n}\nclosed\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn type_and_declare_print_simple_functions_consistently() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "sample() { echo 'one; two';\n echo three; }; type sample; declare -f sample",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"sample is a function\nsample () \n{ \n    echo 'one; two';\n    echo three\n}\nsample () \n{ \n    echo 'one; two';\n    echo three\n}\n"
    );
}

#[test]
fn session_builtins_write_through_pipeline_streams() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "shopt -s expand_aliases; alias preview='echo sample'; type preview | cat",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"preview is aliased to `echo sample'\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn history_pipeline_keeps_the_session_output_stream() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash-test-driver"))
        .args(["--wbash-test-session", "echo one\nhistory 1 | cat"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"one\n    2  history 1 | cat\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn jobs_pipeline_keeps_the_session_output_stream() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf 'background\\n' >background-output &\njobs | cat\nwait",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    let stdout = String::from_utf8(result.stdout.clone()).unwrap();
    assert!(stdout.contains("[1]+ "), "{stdout:?}");
    assert!(stdout.contains("background-output"), "{stdout:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn compound_function_printing_uses_shell_structure() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "sample() { # ignored\n if true; then echo first; elif false; then echo second; else echo third; fi; echo done; }; declare -f sample",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(result.stdout, b"sample () \n{ \n    if true; then\n        echo first;\n    else\n        if false; then\n            echo second;\n        else\n            echo third;\n        fi;\n    fi;\n    echo done\n}\n");
}

#[test]
fn percent_in_function_names_survives_eval_and_printing() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "eval 'odd%name() { echo works; }'; type odd%name; odd%name",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"odd%name is a function\nodd%name () \n{ \n    echo works\n}\nworks\n"
    );
}

#[test]
fn exec_streams_respect_compound_and_function_redirect_scopes() {
    let directory = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "exec 3>&1; exec >outer; { printf inner; } >inner; printf after; \
             { exec >nested; printf nested; } >temporary; printf end; \
             f() { printf function; }; f >function; exec 1>&3; printf done",
        ])
        .current_dir(directory.path())
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"done");
    assert!(output.stderr.is_empty(), "{output:?}");
    for (name, expected) in [
        ("outer", "afterend"),
        ("inner", "inner"),
        ("nested", "nested"),
        ("temporary", ""),
        ("function", "function"),
    ] {
        assert_eq!(
            std::fs::read(directory.path().join(name)).unwrap(),
            expected.as_bytes(),
            "{name}"
        );
    }
}

#[test]
fn eval_and_source_redirects_override_persistent_exec_streams() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("source.sh"),
        "printf sourced; exec 4>other; exec >nested; printf nested",
    )
    .unwrap();
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            "exec >outer; eval 'printf evaluated' >eval; . ./source.sh >sourceout; printf after; printf persistent >&4",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    for (name, expected) in [
        ("outer", "after"),
        ("eval", "evaluated"),
        ("sourceout", "sourced"),
        ("nested", "nested"),
        ("other", "persistent"),
    ] {
        assert_eq!(
            fs::read(directory.path().join(name)).unwrap(),
            expected.as_bytes(),
            "{name}"
        );
    }
}

#[test]
fn compound_extra_descriptors_restore_only_locally_redirected_fds() {
    let directory = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "exec 3>original; { printf local >&3; exec 4>other; } 3>local; \
             printf restored >&3; printf persistent >&4; \
             { exec 3>replacement; printf reopened >&3; } 3>&-; printf final >&3",
        ])
        .current_dir(directory.path())
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    for (name, expected) in [
        ("original", "restoredfinal"),
        ("local", "local"),
        ("other", "persistent"),
        ("replacement", "reopened"),
    ] {
        assert_eq!(
            std::fs::read(directory.path().join(name)).unwrap(),
            expected.as_bytes(),
            "{name}"
        );
    }
}

#[test]
fn compound_function_redirects_print_on_the_correct_command() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "sub() ( echo hi ) 2>&1; group() { { echo hi; } >&2; echo done; }; declare -f sub; declare -f group",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(result.stdout, b"sub () \n{ \n    ( echo hi ) 2>&1\n}\ngroup () \n{ \n    { \n        echo hi\n    } 1>&2;\n    echo done\n}\n");
}

#[test]
fn heredoc_after_compound_closer_runs_inside_the_compound() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "(cat <<EOF; )\ninside\nEOF\nprintf 'after\\n'\nf() { cat <<EOF; }\nfunction body\nEOF\nf\n",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"inside\nafter\nfunction body\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn external_command_can_consume_a_heredoc() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "cat <<EOF\nheredoc input\nEOF\n"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"heredoc input\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn heredoc_continuations_preserve_quoted_and_unquoted_lines() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "cat << EO\\\nF\njoined \\\nline\nEO\\\nF\ncat << 'EOF'\nquoted \\\nline\nEOF\ncat <<-END\n\tfirst\\\n\tsecond\n\tEND\n",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"joined line\nquoted \\\nline\nfirstsecond\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn function_heredocs_keep_braces_and_round_trip_through_declare() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"sample() {
    cat <<'END'
}
  literal $value
END
}
definition=$(declare -f sample)
unset -f sample
eval "$definition"
sample
type sample
declare -f sample"#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    let definition = "sample () \n{ \n    cat  <<'END'\n}\n  literal $value\nEND\n\n}\n";
    assert_eq!(
        result.stdout,
        format!("}}\n  literal $value\nsample is a function\n{definition}{definition}").as_bytes()
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn nested_compounds_preserve_here_documents() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "for item in one two; do\n ( cat <<END\n$item\nEND\n )\ndone\n{ cat <<'END'\n} literal\nEND\n}\n",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"one\ntwo\n} literal\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn coprocess_exchanges_lines_and_waits() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "coproc worker { read -r line; printf 'reply:%s\\n' \"$line\"; }\nprintf 'hello\\n' >&\"${worker[1]}\"\nread -r -u \"${worker[0]}\" reply\nprintf '%s\\n' \"$reply\"\nwait \"$worker_PID\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"reply:hello\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn output_process_substitution_delivers_the_written_file() {
    let directory = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf 'payload\\n' > >(cat > consumer); printf 'done\\n'",
        ])
        .env_remove("BASH_ENV")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"done\n");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        std::fs::read(directory.path().join("consumer")).unwrap(),
        b"payload\n"
    );
}

#[test]
fn input_process_substitution_streams_to_the_consumer() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "cat <(printf 'payload\\n')"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"payload\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn output_process_substitution_starts_consumer_before_next_command() {
    let directory = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf 'payload\\n' > >(read -r first; printf ready > ready; cat > consumer); sleep 0.2; test -f ready",
        ])
        .env_remove("BASH_ENV")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        std::fs::read(directory.path().join("consumer")).unwrap(),
        b""
    );
}

#[test]
fn process_substitution_jobs_are_not_visible_to_jobs_builtin() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", ": <(sleep 1); jobs -p"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn process_substitution_sets_last_pid_for_wait() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "cat <(exit 123) >/dev/null; wait \"$!\"; printf '%s\\n' \"$?\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"123\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn unused_input_process_substitution_does_not_block_shell_exit() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "printf '%s\\n' <(printf payload)"])
        .env_remove("BASH_ENV")
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(0), "{status:?}");
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let status = child.wait().unwrap();
            panic!("process substitution did not exit: {status:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn simple_coprocesses_preserve_arguments_and_exit_status() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "coproc printf '%s\\n' 'simple value'\npid=$COPROC_PID\nread -r -u \"${COPROC[0]}\" value\nwait \"$pid\"\nprintf '<%s>:%s:%s\\n' \"$value\" \"$?\" \"${COPROC_PID-unset}\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"<simple value>:0:unset\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn coprocess_replaces_an_empty_nameref_before_assigning_descriptors() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n ref; coproc ref { :; }; printf '%s\\n' \"$ref\"; wait \"$ref_PID\"; declare -p ref",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(result.stdout.starts_with(b"63\n"), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("declare -a ref=([0]=\"63\" [1]=\"62\")"),
        "{result:?}"
    );
    assert_eq!(
        result.stderr,
        b"wbash: line 1: warning: ref: removing nameref attribute\n"
    );
}

#[test]
fn coprocess_reports_readonly_cleanup_and_preserves_the_variable() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -r ROVAR=42; declare -p ROVAR; coproc ROVAR { :; }; wait; declare -p ROVAR",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -r ROVAR=\"42\"\ndeclare -r ROVAR=\"42\"\n"
    );
    assert_eq!(
        result.stderr,
        b"wbash: line 1: ROVAR: readonly variable\nwbash: line 0: ROVAR: cannot unset: readonly variable\n"
    );
}

#[test]
fn coprocess_force_cleans_a_readonly_pid_variable() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -r RO=x; declare -r RO_PID; coproc RO { :; }; declare -p RO_PID; wait; declare -p RO RO_PID",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(result.stdout, b"declare -r RO_PID\ndeclare -r RO=\"x\"\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 1: RO: readonly variable\nwbash: line 0: RO: cannot unset: readonly variable\nwbash: line 0: declare: RO_PID: not found\n"
    );
}

#[test]
fn coprocess_rejects_an_invalid_named_coprocess_before_starting_it() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "coproc @ { :; }; printf 'continued:%s\\n' \"$?\""])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"continued:1\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 1: `@': not a valid identifier\n"
    );
}

#[test]
fn coprocess_distinguishes_exit_codes_from_signals() {
    let directory = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"coproc { exit 143; }
pid=$COPROC_PID
wait "$pid"
printf 'normal:%s\n' "$?"
coproc worker { sleep 10; }
pid=$worker_PID
(kill -TERM "$pid")
wait "$pid" 2>signal-message
printf 'signal:%s\n' "$?"
cat signal-message"#,
        ])
        .env_remove("BASH_ENV")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"normal:143\nsignal:143\nTerminated\t\tcoproc worker { sleep 10; }\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn command_builtin_dispatches_builtins_and_function_bodies_keep_here_documents() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"f() {
	cat <<\EOF
hi
EOF
}
f
IFS=: command eval 'v=a:b'
printf '<%s>\n' "$v""#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"hi\n<a:b>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn command_p_uses_startup_path_without_leaking_path() {
    let directory = TestDirectory::new();
    directory.entry("wbash");
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"PATH=; command -p wbash -c 'printf "command-p\n"'; printf 'path=%s\n' "${PATH-unset}""#,
        ])
        .env("PATH", directory.path())
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"command-p\npath=\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn command_p_query_uses_startup_path_without_leaking_path() {
    let directory = TestDirectory::new();
    let executable = directory.entry("wbash");
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"PATH=; command -pv wbash; command -pV wbash >/dev/null || exit 23; printf 'path=%s\n' "${PATH-unset}""#,
        ])
        .env("PATH", directory.path())
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        format!("{}\npath=\n", executable.display()).into_bytes()
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn command_v_uses_the_temporary_path_for_each_query() {
    let directory = TestDirectory::new();
    let executable = directory.entry("wbash");
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"PATH="$WBASH_TEST_PATH" command -v wbash; printf 'first=%s\n' "$?"
PATH= command -v wbash; printf 'second=%s\n' "$?""#,
        ])
        .env("PATH", directory.path())
        .env("WBASH_TEST_PATH", directory.path())
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        format!("{}\nfirst=0\nsecond=1\n", executable.display()).into_bytes()
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn command_p_query_uses_virtual_wbash_utilities_only_with_the_default_path() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"PATH="$TMPDIR" command -pv cat >/dev/null; printf 'default=%s\n' "$?"
PATH="$TMPDIR" command -v cat >/dev/null; printf 'temporary=%s\n' "$?"
PATH= command -pV cat >/dev/null; printf 'empty=%s\n' "$?""#,
        ])
        .env("TMPDIR", "C:\\wbash-empty-path")
        .env("PATH", "/usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.")
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"default=0\ntemporary=1\nempty=0\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn command_p_uses_bash_default_path_when_startup_path_is_unset() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "unset PATH; command -p sh -c 'printf \"path=%s\\n\" \"$PATH\"'; printf 'outer=%s\\n' \"${PATH-unset}\"",
        ])
        .env_remove("PATH")
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"path=/usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.\nouter=unset\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn command_p_uses_bash_default_path_when_startup_path_is_empty() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "command -p sh -c 'printf \"path=%s\\n\" \"$PATH\"'; printf 'outer=<%s>\\n' \"$PATH\"",
        ])
        .env("PATH", "")
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"path=/usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.\nouter=<>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn command_p_restores_an_exported_path_for_following_children() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "PATH=/restored; export PATH; command -p sh -c 'printf \"default=%s\\n\" \"$PATH\"'; sh -c 'printf \"restored=%s\\n\" \"$PATH\"'",
        ])
        .env("PATH", "")
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"default=/usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.\nrestored=/restored\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn pipeline_subshell_can_spawn_background_external_commands() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "printf 'child\\n' | ( cat & wait )"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"child\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn pipeline_compound_workers_inherit_standard_input_for_loop_bodies() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf 'one\\ntwo\\n' | for item in 1 2; do cat & wait; done",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"one\ntwo\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn arithmetic_shift_operators_are_not_mistaken_for_here_documents() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "value=2; printf '%s\\n' \"$(( value << 2 ))\"; (( value <<= 3 )); printf '%s\\n' \"$value\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"8\n16\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn getopts_parses_grouped_options_and_stops_at_operands() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"set -- -a -b val rest
while getopts 'ab:c' option; do
    printf '%s:%s\n' "$option" "$OPTARG"
done
printf 'index:%s operand:%s\n' "$OPTIND" "$1""#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"a:\nb:val\nindex:4 operand:-a\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn getopts_reports_nameref_target_errors_as_getopts_diagnostics() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "declare -n option; getopts x option -h"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stderr,
        b"wbash: illegal option -- h\ngetopts: `?': not a valid identifier\n"
    );
}

#[test]
fn getopts_rejects_a_chain_ending_in_an_empty_nameref() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n outer=inner; declare -n inner; getopts x outer -h",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stderr,
        b"wbash: illegal option -- h\ngetopts: `?': not a valid identifier\n"
    );
}

#[test]
fn nameref_rejects_explicit_and_scalar_empty_targets() {
    let explicit = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "declare -n ref=''"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(explicit.status.code(), Some(1), "{explicit:?}");
    assert!(explicit.stdout.is_empty(), "{explicit:?}");
    assert_eq!(
        explicit.stderr,
        b"wbash: line 0: declare: `': not a valid identifier\n"
    );

    let scalar = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "ref=''; declare -n ref"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(scalar.status.code(), Some(1), "{scalar:?}");
    assert!(scalar.stdout.is_empty(), "{scalar:?}");
    assert_eq!(
        scalar.stderr,
        b"wbash: line 0: declare: `': invalid variable name for name reference\n"
    );
}

#[test]
fn unset_nameref_does_not_remove_a_scalar_variable() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "value=/; unset -n value; declare -n value"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(result.stdout, b"");
    assert_eq!(
        result.stderr,
        b"wbash: line 0: declare: `/': invalid variable name for name reference\n"
    );
}

#[test]
fn tilde_plus_and_minus_expand_to_pwd_and_oldpwd() {
    let directory = TestDirectory::new();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            r#"mkdir a; mkdir b; cd a; cd ../b; printf '%s\n%s\n' "$PWD" ~+; printf '%s\n%s\n' "$OLDPWD" ~-"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let lines: Vec<&[u8]> = result.stdout.split(|byte| *byte == b'\n').collect();
    assert_eq!(lines[0], lines[1], "{result:?}");
    assert_eq!(lines[2], lines[3], "{result:?}");
    assert!(lines[0].ends_with(b"b"), "{result:?}");
    assert!(lines[2].ends_with(b"a"), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn declare_n_creates_namerefs_that_read_and_write_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"bar=one
typeset -n foo=bar
foo=two
printf '%s:%s:%s\n' "$bar" "${!foo}" "$foo"
declare -p foo"#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"two:bar:two\ndeclare -n foo=\"bar\"\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn select_reads_a_menu_choice_and_updates_reply_and_target() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"typeset -n choice=selected
select choice in slash; do
    printf 'choice=%s reply=%s selected=%s\n' "$choice" "$REPLY" "$selected"
    break
done <<< 1"#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"1) slash\nchoice=slash reply=1 selected=slash\n"
    );
    assert_eq!(result.stderr, b"#? ", "{result:?}");
}

#[test]
fn namerefs_dereference_array_targets_for_reads_writes_and_unset() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"typeset -n foo=bar
bar=( 1 3 5 7 9 )
printf '<%s>\n' "${foo[@]}"
printf '%s\n' "${foo[4]}"
foo[2]=42
printf '<%s>\n' "${bar[@]}"
typeset -n ref=map
typeset -A map=([apple]=red)
printf '%s\n' "${ref[apple]}"
ref[grape]=purple
printf '%s\n' "${map[grape]}"
typeset -n view=values
values=(zero one)
unset view[0]
declare -p values"#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<1>\n<3>\n<5>\n<7>\n<9>\n9\n<1>\n<3>\n<42>\n<7>\n<9>\nred\npurple\ndeclare -a values=([1]=\"one\")\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn declarations_follow_nameref_targets_for_array_and_integer_attributes() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"typeset -n ref=target
typeset -A ref
ref[key]=value
typeset -p target
typeset -n integer_ref=number
typeset -i integer_ref
number=4+3
printf '%s\n' "$number""#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -A target=([key]=\"value\" )\n7\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn readonly_nameref_protects_the_target() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "typeset -n ref=foo; readonly ref; foo=4"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("foo: readonly variable"),
        "{result:?}"
    );
}

#[test]
fn nameref_declaration_cannot_replace_readonly_scalar() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -r value=one; declare -n value; declare -p value",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -r value=\"one\"\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 0: declare: value: readonly variable\n"
    );
}

#[test]
fn readonly_nameref_cannot_be_removed_with_unset_n_or_plus_n() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "bar=one; declare -rn ref=bar; unset bar; unset -n ref; first=$?; declare +n ref; second=$?; printf '%s:%s\\n' \"$first\" \"$second\"; declare -p ref",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"1:1\ndeclare -nr ref=\"bar\"\n");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("ref: cannot unset: readonly variable"),
        "{result:?}"
    );
    assert!(stderr.contains("ref: readonly variable"), "{result:?}");
}

#[test]
fn namerefs_preserve_array_element_targets_and_for_loop_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "values=(zero one two); declare -n element='values[1]'; printf '%s\\n' \"$element\"; element=changed; printf '%s\\n' \"${values[1]}\"; declare -n current=element; printf '%s\\n' \"$current\"; for current in values[0] values[2]; do printf '%s:%s\\n' \"${!current}\" \"$current\"; done; printf '%s\\n' \"${values[@]}\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"one\nchanged\nchanged\nvalues[0]:zero\nvalues[2]:two\nzero\nchanged\ntwo\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn nameref_array_subscript_expands_shell_parameters_before_arithmetic() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "x=(42); zero=0; declare -n ref='x[$zero]'; printf 'before:<%s>\\n' \"$ref\"; ref=4; printf 'after:<%s>\\n' \"$ref\"; declare -p x",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"before:<42>\nafter:<4>\ndeclare -a x=([0]=\"4\")\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn nameref_array_subscript_runs_command_substitutions_before_arithmetic() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "x=(42); declare -n ref='x[$(printf 0)]'; printf 'before:<%s>\\n' \"$ref\"; ref=4; printf 'after:<%s>\\n' \"$ref\"; declare -p x",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"before:<42>\nafter:<4>\ndeclare -a x=([0]=\"4\")\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn nameref_array_subscript_zero_reads_scalar_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "ck() { typeset -n ref=$1; printf '<%s>\\n' \"$ref\"; }; bar=4; typeset -n foo='bar[0]'; ck foo; printf 'direct:<%s>\\n' \"$foo\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"<4>\ndirect:<4>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn nameref_declaration_append_preserves_existing_target() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n ref=values; declare -n ref+='[@]'; declare -p ref",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -n ref=\"values[@]\"\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn array_attributes_reject_nameref_array_element_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n ref='XXX[0]'; declare -A ref; ref[foo]=bar; declare -p ref XXX[0]",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(result.stdout, b"declare -n ref=\"XXX[0]\"\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 1: `XXX[0]': not a valid identifier\nwbash: line 0: declare: XXX[0]: not found\n"
    );
}

#[test]
fn read_and_mapfile_reject_nameref_array_element_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "values=(); declare -n ref='values[0]'; mapfile ref <<< 'one'; read ref <<< 'two'; read -a ref <<< 'three four'; declare -p values",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -a values=()\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 1: mapfile: `values[0]': not a valid identifier\nwbash: line 1: read: `values[0]': not a valid identifier\nwbash: line 1: read: `values[0]': not a valid identifier\n"
    );
}

#[test]
fn declare_and_compound_assignment_reject_nameref_array_element_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n ref='XXX[0]'; typeset ref=4; declare -p ref XXX; unset -n ref; unset XXX; declare -n ref='XXX[0]'; ref+=([2]=x); declare -p ref XXX[0]",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -n ref=\"XXX[0]\"\ndeclare -a XXX=([0]=\"4\")\ndeclare -n ref=\"XXX[0]\"\n"
    );
    assert_eq!(
        result.stderr,
        b"wbash: line 1: `XXX[0]': not a valid identifier\nwbash: line 0: declare: XXX[0]: not found\n"
    );
}

#[test]
fn nameref_compound_array_assignment_updates_the_target_array() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "typeset -n short=long; short=(a b); printf '<%s>\\n' \"${long[*]}\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"<a b>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn unset_nameref_array_element_removes_scalar_target() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "x=42; typeset -n ref='x[2]'; unset ref; printf '<%s>\\n' \"${x-unset}\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"<unset>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn circular_nameref_assignment_does_not_materialize_a_value() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "typeset -n v=w; typeset -n w=x; typeset -n x=v; x=4; printf '%s\\n' \"$x\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\n");
    assert!(String::from_utf8_lossy(&result.stderr).contains("circular name reference"));
}

#[test]
fn circular_nameref_warns_only_when_dereferenced() {
    let declaration = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n v=w; declare -n w=x; declare -n x=v; printf 'ready\\n'",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(declaration.status.code(), Some(0), "{declaration:?}");
    assert_eq!(declaration.stdout, b"ready\n");
    assert!(declaration.stderr.is_empty(), "{declaration:?}");

    let dereference = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n v=w; declare -n w=x; declare -n x=v; x=4; printf '%s\\n' \"$x\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(dereference.status.code(), Some(0), "{dereference:?}");
    assert_eq!(dereference.stdout, b"\n");
    assert!(
        String::from_utf8_lossy(&dereference.stderr).contains("circular name reference"),
        "{dereference:?}"
    );
}

#[test]
fn array_nameref_cycles_break_or_reject_without_recursing() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "typeset -n a=b b; b=a[1]; a=foo; typeset -p a b"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a a=([1]=\"foo\")\ndeclare -n b=\"a[1]\"\n"
    );
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("warning: a: removing nameref attribute"),
        "{result:?}"
    );

    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "typeset -n a=a[0]; a=foo"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("`a[0]': not a valid identifier"),
        "{result:?}"
    );
}

#[test]
fn local_nameref_self_target_updates_the_outer_binding() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "v=global; f(){ typeset -n v=$1; v=inside; printf 'inside:%s\\n' \"$v\"; }; f v; printf 'outside:%s\\n' \"$v\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"inside:inside\noutside:inside\n");
    assert!(String::from_utf8_lossy(&result.stderr).contains("circular name reference"));
}

#[test]
fn function_nameref_declaration_validates_a_temporary_assignment() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "f(){ declare -n ref; }; ref=/ f"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stderr,
        b"wbash: line 0: declare: `/': invalid variable name for name reference\n"
    );
}

#[test]
fn executing_a_windows_binary_as_a_script_reports_a_binary_error() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .arg(env!("CARGO_BIN_EXE_wbash"))
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(126), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("cannot execute binary file"),
        "{result:?}"
    );
}

#[test]
fn unquoted_self_nameref_expansion_is_empty_inside_function() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "ref=; add_X_echo(){ local -n ref=$1; ref+=X; echo inside $ref; }; add_X_echo ref; echo outside \"$ref\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"inside\noutside X\n");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("warning: ref: circular name reference"),
        "{result:?}"
    );
}

#[test]
fn nameref_append_self_reference_uses_runtime_diagnostic() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "typeset -n ref=re ref+=f"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stderr,
        b"wbash: line 0: ref: nameref variable self references not allowed\n"
    );
}

#[test]
fn arithmetic_nameref_assignment_reports_only_the_invalid_target() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("script.sh"),
        "declare -n ref\n((ref=0))\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["./script.sh"])
        .current_dir(directory.path())
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stderr,
        b"./script.sh: line 2: ((: `0': not a valid identifier\n"
    );
}

#[test]
fn script_nameref_expansion_errors_keep_script_location() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("script.sh"),
        "declare -n ref\n: ${ref:=/}\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["./script.sh"])
        .current_dir(directory.path())
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stderr,
        b"./script.sh: line 2: `/': not a valid identifier\n"
    );
}

#[test]
fn export_follows_nameref_target() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "typeset -n ref=var; export ref; declare -p var"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"declare -x var\n");

    let declaration = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "typeset -nx ref=var; declare -p var"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(declaration.status.success(), "{declaration:?}");
    assert_eq!(declaration.stdout, b"declare -x var\n");
}

#[test]
fn empty_nameref_assignment_sets_the_reference_target() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "qux=three; typeset -n ref; ref=qux; printf '%s\\n' \"$ref\"; unset qux; printf '%s\\n' \"${ref-unset}\"; qux=four; printf '%s\\n' \"$ref\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"three\nunset\nfour\n");
}

#[test]
fn nameref_rejects_invalid_targets_and_accepts_array_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"declare -n ref
ref=/
first=$?
ref=var[123]
second=$?
declare -p ref
declare -n bad=/
third=$?
declare -n value
value=7*6
fourth=$?
declare -p value
printf '%s:%s:%s:%s\n' "$first" "$second" "$third" "$fourth""#,
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -n ref=\"var[123]\"\ndeclare -n value\n1:0:1:1\n"
    );
    assert_eq!(
        result.stderr,
        b"wbash: line 1: `/': not a valid identifier\nwbash: line 6: declare: `/': invalid variable name for name reference\nwbash: line 9: `7*6': not a valid identifier\n"
    );
}

#[test]
fn nameref_for_loop_rejects_invalid_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n loop\nfor loop in /; do :; done\nstatus=$?\ndeclare -p loop\nprintf '%s\\n' \"$status\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -n loop\n1\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 1: `/': not a valid identifier\n"
    );
}

#[test]
fn array_attributes_replace_empty_namerefs() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n indexed; declare -a indexed; declare -p indexed; indexed[0]=7; declare -p indexed; declare -n associative; declare -A associative; declare -p associative",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a indexed\ndeclare -a indexed=([0]=\"7\")\ndeclare -A associative\n"
    );
    assert_eq!(result.stderr, b"");
}

#[test]
fn mapfile_reports_removing_an_empty_nameref_attribute() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n values; mapfile values < /dev/null; declare -p values",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -a values=()\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 1: warning: values: removing nameref attribute\n"
    );
}

#[test]
fn declare_assignment_rejects_invalid_empty_nameref_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n value; declare value=42; status=$?; declare -p value; printf '%s\\n' \"$status\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"1\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 0: declare: `42': not a valid identifier\nwbash: line 0: declare: value: not found\n"
    );
}

#[test]
fn readonly_rejects_nameref_array_element_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "var=foo; typeset -n ref='var[0]'; readonly ref; status=$?; typeset -p var; printf '%s\\n' \"$status\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -- var=\"foo\"\n1\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 0: readonly: `var[0]': not a valid identifier\n"
    );
}

#[test]
fn empty_nameref_array_assignment_is_rejected() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n ref\nref[0]=foo\nstatus=$?\ndeclare -p ref\nprintf '%s\\n' \"$status\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -n ref\n1\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 1: `': not a valid identifier\n"
    );
}

#[test]
fn readonly_nameref_attribute_removal_is_rejected() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "bar=one; declare -rn ref=bar; declare +r -n ref; first=$?; bar=two; declare +r -n ref; second=$?; printf '%s:%s:%s\\n' \"$first\" \"$second\" \"$bar\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"1:1:two\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 0: declare: ref: readonly variable\nwbash: line 0: declare: ref: readonly variable\n"
    );
}

#[test]
fn readonly_empty_nameref_attribute_removal_is_a_noop() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "typeset -n foo; typeset -r foo; typeset +r foo; declare -p foo",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -nr foo\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn removing_empty_nameref_keeps_undeclared_scalar_empty() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -n ref; declare -r -n ref; declare +n ref; declare -p ref",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -r ref\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn nameref_temporary_export_is_not_persistent() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "typeset -n ref=var; unset var; ref=xxx typeset -p ref var; typeset -p var",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -n ref=\"var\"\ndeclare -x var=\"xxx\"\n"
    );
    assert_eq!(result.stderr, b"wbash: line 0: typeset: var: not found\n");
}

#[test]
fn exported_nameref_keeps_reference_environment_value() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "typeset -nx ref=var; typeset -p ref; var=foo; printenv ref; export ref; printenv var",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"declare -nx ref=\"var\"\nvar\nfoo\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn nameref_array_star_assignment_reports_bad_subscript() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "typeset -n ref=var[@]; ref=42"])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(result.stdout, b"");
    assert_eq!(
        result.stderr,
        b"wbash: line 1: var[@]: bad array subscript\n"
    );
}

#[test]
fn nameref_does_not_replace_existing_array() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "x=(the browns suck); y=(one two three); typeset -n x=y; printf '%s -- %s\\n' \"$x\" \"$?\"",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.stdout, b"the -- 1\n");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("reference variable cannot be an array")
    );
}

#[test]
fn indexed_array_words_keep_quoted_shell_operators_as_literal_elements() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "values=(first '&' second '<' '<>' '>' '!'); printf '<%s>\\n' \"${values[@]}\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<first>\n<&>\n<second>\n<<>\n<<>>\n<>>\n<!>\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn invalid_negative_array_assignment_preserves_existing_elements() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=(retained)
values[-2]=discarded; printf 'unexpected\n'
status=$?
printf 'value:<%s>\n' "${values[0]}"
printf 'status:%s\n' "$status"
"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"value:<retained>\nstatus:1\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("bad array subscript"));
}

#[test]
fn indexed_array_declarations_distinguish_empty_and_never_assigned() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"declare -a deferred
empty=()
last=(one)
cleared=(one two)
starred=(one two)
unset 'last[0]' 'cleared[@]' 'starred[*]'
declare -p deferred empty last
for name in cleared starred; do
    declare -p "$name" 2>/dev/null
    printf 'lookup %s:%s\n' "$name" "$?"
done
printf 'worker:\n%s\n' "$(declare -p deferred empty last)"
cleared=scalar
declare -p cleared
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"\
declare -a deferred\ndeclare -a empty=()\ndeclare -a last=()\n\
lookup cleared:1\nlookup starred:1\n\
worker:\ndeclare -a deferred\ndeclare -a empty=()\ndeclare -a last=()\n\
declare -- cleared=\"scalar\"\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn declare_array_converts_scalars_and_preserves_array_attributes() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"WBASH_DECLARE_ARRAY=seed; declare -a WBASH_DECLARE_ARRAY; printf 'existing=<%s><%s><%s>\n' "${#WBASH_DECLARE_ARRAY[@]}" "${WBASH_DECLARE_ARRAY[0]}" "$WBASH_DECLARE_ARRAY"; WBASH_DECLARE_ARRAY=reset; WBASH_DECLARE_ARRAY[2]=tail; printf 'updated=<%s><%s><%s><%s>\n' "${#WBASH_DECLARE_ARRAY[@]}" "${WBASH_DECLARE_ARRAY[0]}" "${WBASH_DECLARE_ARRAY[2]}" "$WBASH_DECLARE_ARRAY"; declare -a WBASH_EMPTY_ARRAY; printf 'empty=<%s>\n' "${#WBASH_EMPTY_ARRAY[@]}""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"existing=<1><seed><seed>\nupdated=<2><reset><tail><reset>\nempty=<0>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn declare_array_parses_quoted_compound_initializers() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=(alpha "two words" gamma)
declare -a snapshot='([1]=first [4]="two words" tail)'
declare -a copy='("${values[@]}")'
declare -p snapshot copy"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a snapshot=([1]=\"first\" [4]=\"two words\" [5]=\"tail\")\n\
          declare -a copy=([0]=\"alpha\" [1]=\"two words\" [2]=\"gamma\")\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn declare_array_lists_indexed_arrays_with_bash_declarations() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"WBASH_DECLARE_LIST=(alpha "two words"); WBASH_DECLARE_LIST[4]=last; declare -a WBASH_EMPTY_LIST; declare -a | grep WBASH_"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a WBASH_DECLARE_LIST=([0]=\"alpha\" [1]=\"two words\" [4]=\"last\")\ndeclare -a WBASH_EMPTY_LIST\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn declared_bash_arrays_match_script_context() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("array-list.sh"),
        b"declare -a\nprintf 'context:<%s><%s><%s><%s><%s><%s><%s>\\n' \"${BASH_SOURCE[0]}\" \"${BASH_LINENO[0]}\" \"${#BASH_ARGC[@]}\" \"${#BASH_ARGV[@]}\" \"${#FUNCNAME[@]}\" \"${#DIRSTACK[@]}\" \"${#GROUPS[@]}\"\n",
    )
    .unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./array-list.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let groups = Command::new(WBASH).args(["-c", "id -G"]).output().unwrap();
    assert!(groups.status.success(), "{groups:?}");
    let groups = std::str::from_utf8(&groups.stdout).unwrap();
    let groups: Vec<_> = groups.split_whitespace().collect();
    let expected = format!(
        "{}declare -a GROUPS=()\ncontext:<./array-list.sh><0><0><0><0><1><{}>\n",
        concat!(
            "declare -a BASH_ARGC=()\ndeclare -a BASH_ARGV=()\n",
            "declare -a BASH_LINENO=([0]=\"0\")\ndeclare -a BASH_SOURCE=([0]=\"./array-list.sh\")\n",
            "declare -ar BASH_VERSINFO=([0]=\"4\" [1]=\"4\" [2]=\"20\" [3]=\"1\" [4]=\"release\" [5]=\"x86_64-redhat-linux-gnu\")\n",
            "declare -a DIRSTACK=()\ndeclare -a FUNCNAME\n",
        ),
        groups.len(),
    );
    assert_eq!(result.stdout, expected.as_bytes(),);
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn read_array_assigns_fields_and_keeps_scalar_reads_in_session() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "read -a values; read -r first rest; read; printf 'array:<%s><%s><%s>\\n' \"${#values[@]}\" \"${values[0]}\" \"${values[3]}\"; printf 'scalar:<%s><%s>\\n' \"$first\" \"$rest\"; printf 'reply:<%s>\\n' \"$REPLY\"",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"alpha two words gamma\nfirst two words remain\nwhole line remains intact\n")
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"array:<4><alpha><gamma>\nscalar:<first><two words remain>\nreply:<whole line remains intact>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn read_n_counts_utf8_characters_without_splitting_the_last_character() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "read -n 5 value; printf '<%s> %s\\n' \"$value\" \"${#value}\"",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all("абвгдеж\n".as_bytes())
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, "<абвгд> 5\n".as_bytes());
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn readonly_indexed_arrays_keep_their_values_and_reject_mutation() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "values=(first \"two words\")\nreadonly -a values\ndeclare -ar snapshot=(left right)\ndeclare -p values snapshot\nreadonly -a\ndeclare -ar\nset -o posix\nreadonly -a\nset +o posix\nvalues[1]=changed\nunset 'values[0]'\nprintf 'values=<%s>\\n' \"${values[@]}\"\nprintf 'snapshot=<%s>\\n' \"${snapshot[@]}\"",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -ar values=([0]=\"first\" [1]=\"two words\")\ndeclare -ar snapshot=([0]=\"left\" [1]=\"right\")\ndeclare -ar BASH_VERSINFO=([0]=\"4\" [1]=\"4\" [2]=\"20\" [3]=\"1\" [4]=\"release\" [5]=\"x86_64-redhat-linux-gnu\")\ndeclare -ar snapshot=([0]=\"left\" [1]=\"right\")\ndeclare -ar values=([0]=\"first\" [1]=\"two words\")\ndeclare -ar BASH_VERSINFO=([0]=\"4\" [1]=\"4\" [2]=\"20\" [3]=\"1\" [4]=\"release\" [5]=\"x86_64-redhat-linux-gnu\")\ndeclare -ar snapshot=([0]=\"left\" [1]=\"right\")\ndeclare -ar values=([0]=\"first\" [1]=\"two words\")\nreadonly -a BASH_VERSINFO=([0]=\"4\" [1]=\"4\" [2]=\"20\" [3]=\"1\" [4]=\"release\" [5]=\"x86_64-redhat-linux-gnu\")\nreadonly -a snapshot=([0]=\"left\" [1]=\"right\")\nreadonly -a values=([0]=\"first\" [1]=\"two words\")\nvalues=<first>\nvalues=<two words>\nsnapshot=<left>\nsnapshot=<right>\n"
    );
    let errors = String::from_utf8_lossy(&result.stderr);
    assert!(errors.contains("values: readonly variable"), "{errors}");
    assert!(
        errors.contains("cannot unset: readonly variable"),
        "{errors}"
    );
}

#[test]
fn declare_print_array_filters_requested_names() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "WBASH_PRINT_ARRAY=(one two); WBASH_PRINT_OTHER=(three); WBASH_PRINT_SCALAR=value; declare -pa WBASH_PRINT_OTHER WBASH_PRINT_SCALAR WBASH_PRINT_MISSING WBASH_PRINT_ARRAY",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a WBASH_PRINT_OTHER=([0]=\"three\")\ndeclare -- WBASH_PRINT_SCALAR=\"value\"\ndeclare -a WBASH_PRINT_ARRAY=([0]=\"one\" [1]=\"two\")\n"
    );
    assert_eq!(
        result.stderr,
        b"wbash: line 0: declare: WBASH_PRINT_MISSING: not found\n"
    );
}

#[test]
fn declare_array_accepts_subscripted_declarations_and_assignments() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -a WBASH_DECL_SUBSCRIPT[256]; declare -p WBASH_DECL_SUBSCRIPT; declare -a WBASH_DECL_SUBSCRIPT[4]=tail; declare -pa WBASH_DECL_SUBSCRIPT",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a WBASH_DECL_SUBSCRIPT\ndeclare -a WBASH_DECL_SUBSCRIPT=([4]=\"tail\")\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn declare_reports_empty_array_subscripts_as_bad_subscripts() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("empty-array-subscript.sh"),
        b"declare -r WBASH_EMPTY_SUBSCRIPT[]=value\n\
printf 'declare:%s\\n' \"$?\"\n\
declare -a []=value\n\
printf 'identifier:%s\\n' \"$?\"\n",
    )
    .unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./empty-array-subscript.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"declare:1\nidentifier:1\n");
    assert_eq!(
        result.stderr,
        b"./empty-array-subscript.sh: line 1: WBASH_EMPTY_SUBSCRIPT[]: bad array subscript\n\
          ./empty-array-subscript.sh: line 3: declare: `[]=value': not a valid identifier\n"
    );
}

#[test]
fn integer_attributes_evaluate_scalar_and_indexed_array_assignments() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -i WBASH_INTEGER=1+2; WBASH_INTEGER=WBASH_INTEGER*4; declare -i -a WBASH_INTEGER_ARRAY; WBASH_INTEGER_ARRAY=(2+4 1+6 7+2); WBASH_INTEGER_ARRAY[4]=4+1; typeset -i -a WBASH_TYPESET_ARRAY=(3+3); declare -p WBASH_INTEGER WBASH_INTEGER_ARRAY WBASH_TYPESET_ARRAY; declare +i WBASH_INTEGER; WBASH_INTEGER=2+3; declare -p WBASH_INTEGER",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -i WBASH_INTEGER=\"12\"\ndeclare -ai WBASH_INTEGER_ARRAY=([0]=\"6\" [1]=\"7\" [2]=\"9\" [4]=\"5\")\ndeclare -ai WBASH_TYPESET_ARRAY=([0]=\"6\")\ndeclare -- WBASH_INTEGER=\"2+3\"\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn integer_attribute_arithmetic_errors_abort_command_strings() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "target=08\ndeclare -n reference=target\ndeclare -i reference\nreference=09\ndeclare -p target reference",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert_eq!(
        result.stderr,
        b"wbash: line 3: 09: value too great for base (error token is \"09\")\n"
    );
}

#[test]
fn integer_attribute_arithmetic_errors_continue_for_scalar_assignments() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -i value; value=2#110#11; printf 'after:%s\\n' \"$?\"; printf 'still-running\\n'",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"after:1\nstill-running\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 1: 2#110#11: invalid number (error token is \"2#110#11\")\n"
    );
}

#[test]
fn eval_expands_compound_arguments_in_place_before_reparsing() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"text='one two'; eval values=( "" "$text" "$(printf three)" [7]=tail ) ';' 'assigned=done'; declare -p values assigned"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a values=([0]=\"one\" [1]=\"two\" [2]=\"three\" [7]=\"tail\")\n\
declare -- assigned=\"done\"\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn let_accepts_parenthesized_assignment_arguments_and_suffixes() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"five=5; let first=($five + 3) 'first*=2' second=(first + 2); let third=(4*3)/2; declare -i number; number=(5+3); number=(4*3)/2; plain=(4*3)/2; declare -p first second third number plain"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -- first=\"16\"\ndeclare -- second=\"18\"\ndeclare -- third=\"6\"\n\
declare -ai number=([0]=\"6\")\ndeclare -- plain=\"(4*3)/2\"\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn array_initializers_allow_newlines_comments_and_reserved_words() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            "declare -a values=(case in # a closing ) in a comment\nif then ! last\\ \n); declare -p values",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a values=([0]=\"case\" [1]=\"in\" [2]=\"if\" [3]=\"then\" [4]=\"!\" [5]=\"last \")\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn declare_array_subscripted_compound_initializer_replaces_array_contents() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -a WBASH_DECL_ELEMENT[10]=test; declare -a WBASH_DECL_ELEMENT[10]='(test)'; declare -p WBASH_DECL_ELEMENT",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a WBASH_DECL_ELEMENT=([0]=\"test\")\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn declare_plus_array_keeps_arrays_and_rejects_attribute_removal() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "WBASH_DECL_PLUS_SCALAR=value; WBASH_DECL_PLUS_ARRAY=(one two); readonly -a WBASH_DECL_PLUS_ARRAY; declare +a WBASH_DECL_PLUS_SCALAR; declare +a WBASH_DECL_PLUS_ARRAY; status=$?; declare -p WBASH_DECL_PLUS_SCALAR WBASH_DECL_PLUS_ARRAY; printf 'status:%s\\n' \"$status\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -- WBASH_DECL_PLUS_SCALAR=\"value\"\ndeclare -ar WBASH_DECL_PLUS_ARRAY=([0]=\"one\" [1]=\"two\")\nstatus:1\n"
    );
    assert_eq!(
        result.stderr,
        b"wbash: line 0: declare: WBASH_DECL_PLUS_ARRAY: cannot destroy array variables in this way\n"
    );
}

#[test]
fn declare_plus_readonly_rejects_removing_readonly() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "set +e; declare -r WBASH_PLUS_R=value; declare +r WBASH_PLUS_R; printf 'value:%s status:%s\\n' \"$WBASH_PLUS_R\" \"$?\"; f(){ :; }; declare -ft f; declare +t f; declare -ft f; declare +t f; printf 'done\\n'",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"value:value status:1\ndone\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 0: declare: WBASH_PLUS_R: readonly variable\n"
    );
}

#[test]
fn unset_rejects_array_subscripts_on_scalar_variables() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "WBASH_UNSET_SCALAR=held; unset 'WBASH_UNSET_SCALAR[2]'; status=$?; printf 'value:<%s> status:%s\\n' \"$WBASH_UNSET_SCALAR\" \"$status\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"value:<held> status:1\n");
    assert_eq!(
        result.stderr,
        b"wbash: line 0: unset: WBASH_UNSET_SCALAR: not an array variable\n"
    );
}

#[test]
fn unset_scalar_array_subscript_zero_removes_the_binding() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("scalar.sh"),
        br#"scalar=held
unset 'scalar[0]'
printf 'zero:%s:<%s>\n' "$?" "${scalar-unset}"
scalar=held
unset 'scalar[4-4]'
printf 'arithmetic:%s:<%s>\n' "$?" "${scalar-unset}"
scalar=held
unset 'scalar[-1]'
printf 'negative:%s:<%s>\n' "$?" "${scalar-unset}"
unset 'scalar[@]'
printf 'all:%s:<%s>\n' "$?" "${scalar-unset}"
unset 'scalar[]'
printf 'empty:%s:<%s>\n' "$?" "${scalar-unset}"
readonly scalar=frozen
unset 'scalar[0]'
printf 'readonly:%s:<%s>\n' "$?" "${scalar-unset}"
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./scalar.sh")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stdout,
        b"zero:0:<unset>\narithmetic:0:<unset>\nnegative:1:<held>\n\
          all:1:<held>\nempty:1:<held>\nreadonly:1:<frozen>\n"
    );
    assert_eq!(
        output.stderr,
        b"./scalar.sh: line 8: unset: scalar: not an array variable\n\
          ./scalar.sh: line 10: unset: scalar: not an array variable\n\
          ./scalar.sh: line 12: unset: `scalar[]': not a valid identifier\n\
          ./scalar.sh: line 15: unset: scalar: cannot unset: readonly variable\n"
    );
}

#[test]
fn declare_readonly_marks_and_prints_scalar_variables() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare -r WBASH_DECL_READONLY=held; declare -p WBASH_DECL_READONLY; printf 'value:<%s>\\n' \"$WBASH_DECL_READONLY\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -r WBASH_DECL_READONLY=\"held\"\nvalue:<held>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn readonly_functions_reject_redefinition_and_unset() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "func() { printf 'old\\n'; }; readonly -f func; declare -Fr; func() { printf 'new\\n'; }; unset -f func; printf 'status:%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"declare -fr func\nstatus:1\n");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("func: readonly function"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn builtin_error_options_and_verbose_shift_match_bash() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "let; hash -v; set +o hashall; hash -p C:/none foo; set -- a b; shopt -s shift_verbose; shift 5; shift -2",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let errors = String::from_utf8_lossy(&result.stderr);
    assert!(errors.contains("let: expression expected"), "{errors}");
    assert!(errors.contains("hash: -v: invalid option"), "{errors}");
    assert!(errors.contains("hash: hashing disabled"), "{errors}");
    assert!(
        errors.contains("shift: 5: shift count out of range"),
        "{errors}"
    );
    assert!(
        errors.contains("shift: -2: shift count out of range"),
        "{errors}"
    );
}

#[test]
fn declare_without_attributes_assigns_scalars_and_indexed_elements() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "declare WBASH_DECL_PLAIN=word; declare WBASH_DECL_PLAIN_ARRAY[4]=item; declare -p WBASH_DECL_PLAIN WBASH_DECL_PLAIN_ARRAY",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -- WBASH_DECL_PLAIN=\"word\"\ndeclare -a WBASH_DECL_PLAIN_ARRAY=([4]=\"item\")\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn indexed_array_element_length_uses_the_selected_value() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=(alpha "two words"); values[2]="hello world"; values[7]=last; printf '<%s>\n' "${#values[2]}" "${#values[-1]}" "${#values[@]}" "${#values[9]}"; values[8]="雪🌨"; LC_ALL=C; printf '<%s>\n' "${#values[8]}"; LC_ALL=C.UTF-8; printf '<%s>\n' "${#values[8]}""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"<11>\n<4>\n<4>\n<0>\n<7>\n<2>\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn indexed_array_ansi_c_bytes_survive_shell_and_stream_boundaries() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"LC_ALL=C
raw=$'\x80'
text='é'
values=($'\x7f' "$raw" $'\377' $'\xc3\xa9' "$text")
printf 'lengths:<%s>:<%s>\n' "${#raw}" "${#text}"
printf 'array:<%s>\n' "${values[@]}"
printf 'pipe:<%s>\n' "${values[@]}" | cat > helper.out
cat helper.out
copy=$(printf '%s' "${values[1]}")
printf 'substitution:<%s> length:<%s>\n' "$copy" "${#copy}"
LC_ALL=C.UTF-8
printf 'utf8-lengths:<%s>:<%s>\n' "${#values[1]}" "${#values[3]}""#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"lengths:<1>:<2>\narray:<\x7f>\narray:<\x80>\narray:<\xff>\narray:<\xc3\xa9>\narray:<\xc3\xa9>\n\
          pipe:<\x7f>\npipe:<\x80>\npipe:<\xff>\npipe:<\xc3\xa9>\npipe:<\xc3\xa9>\n\
          substitution:<\x80> length:<1>\nutf8-lengths:<1>:<1>\n"
    );
    assert_eq!(
        fs::read(directory.path().join("helper.out")).unwrap(),
        b"pipe:<\x7f>\npipe:<\x80>\npipe:<\xff>\npipe:<\xc3\xa9>\npipe:<\xc3\xa9>\n"
    );
}

#[test]
fn associative_array_preserves_brackets_in_keys() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"declare -A entries
entries=(["version[agent]"]='two words' ["unbalanced]"]=square [0]=zero)
key='version[agent]'
printf 'lookup:<%s>:<%s>:<%s>\n' "${entries[$key]}" "${entries["unbalanced]"]}" "$entries"
printf 'keys:<%s>\n' "${!entries[@]}"
printf 'values:<%s>\n' "${entries[@]}"
printf 'lengths:%s:%s\n' "${#entries[@]}" "${#entries[$key]}"
declare -p entries
entries["version[agent]"]=edited
declare entries["literal key"]='declared value'
declare -A more["single key"]=created
printf 'updated:<%s>:<%s>:<%s>\n' "${entries[$key]}" "${entries["literal key"]}" "${more["single key"]}"
declare -p entries more
( entries["version[agent]"]=worker; printf 'worker:<%s>\n' "${entries[$key]}" > helper.out )
cat helper.out
printf 'parent:<%s>\n' "${entries[$key]}"
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        concat!(
            "lookup:<two words>:<square>:<zero>\n",
            "keys:<version[agent]>\nkeys:<unbalanced]>\nkeys:<0>\n",
            "values:<two words>\nvalues:<square>\nvalues:<zero>\nlengths:3:9\n",
            "declare -A entries=([\"version[agent]\"]=\"two words\" [\"unbalanced]\"]=\"square\" [0]=\"zero\" )\n",
            "updated:<edited>:<declared value>:<created>\n",
            "declare -A entries=([\"version[agent]\"]=\"edited\" [\"unbalanced]\"]=\"square\" [0]=\"zero\" [\"literal key\"]=\"declared value\" )\n",
            "declare -A more=([\"single key\"]=\"created\" )\n",
            "worker:<worker>\nparent:<edited>\n",
        )
        .as_bytes()
    );
    assert_eq!(
        fs::read(directory.path().join("helper.out")).unwrap(),
        b"worker:<worker>\n"
    );
}

#[test]
fn associative_array_initializer_expands_keys_before_values() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"declare -A probe=([""]=x); printf 'invalid-declare:%s\n' "$?"; declare -A data=([old]=old)
data=([$(printf key >> trace; printf first)]=$(printf value >> trace; printf first-value) [copy]="${data[first]}" [was]="${data[old]}" [brace]=p{a,b})
cat trace
printf '\n'
declare -p data
key='@'
data=(["@"]="quoted" ["$key"]="variable" [@]="bare" [""]="empty" "$(printf skipped > marker; printf invalid)" [valid]=ok)
printf 'assign:%s\n' "$?"
declare -p data
"#,
            "bash",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stdout,
        b"invalid-declare:0\nkeyvalue\ndeclare -A data=([brace]=\"p{a,b}\" [copy]=\"first-value\" [was]=\"\" [first]=\"first-value\" )\n\
          assign:0\ndeclare -A data=([\"@\"]=\"variable\" [valid]=\"ok\" )\n"
    );
    assert_eq!(
        output.stderr,
        b"bash: [\"\"]=x: bad array subscript\n\
          bash: line 6: [@]=\"bare\": invalid associative array key\n\
          bash: line 6: [\"\"]=\"empty\": bad array subscript\n\
          bash: line 6: data: \"$(printf skipped > marker; printf invalid)\": must use subscript when assigning associative array\n"
    );
    assert_eq!(
        fs::read(directory.path().join("trace")).unwrap(),
        b"keyvalue"
    );
    assert!(!directory.path().join("marker").exists());
}

#[test]
fn indexed_array_export_attribute_stays_out_of_child_environment() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("WBASH_AX", "inherited")
        .args([
            "-c",
            r#"WBASH_AX=(temporary) | cat
printf 'parent:<%s>\n' "$WBASH_AX"
awk 'BEGIN { printf "parent-env:<%s>\n", ENVIRON["WBASH_AX"] }' </dev/null
declare -ax WBASH_AX
printf 'converted:<%s>\n' "${WBASH_AX[0]}"
WBASH_AX[$(printf 1001) - 1001]=1
printf 'value:<%s>\n' "${WBASH_AX[0]}"
declare -p WBASH_AX
export -p | grep WBASH_AX
declare -px | grep WBASH_AX
awk 'BEGIN { print ("WBASH_AX" in ENVIRON) ? "exported" : "absent" }' </dev/null
declare +x WBASH_AX
declare -p WBASH_AX
printf 'file:<%s>\n' "${WBASH_AX[0]}" > helper.out
cat helper.out
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"parent:<inherited>\nparent-env:<inherited>\nconverted:<inherited>\n\
          value:<1>\ndeclare -ax WBASH_AX=([0]=\"1\")\n\
          declare -ax WBASH_AX=([0]=\"1\")\ndeclare -ax WBASH_AX=([0]=\"1\")\n\
          absent\ndeclare -a WBASH_AX=([0]=\"1\")\nfile:<1>\n"
    );
    assert_eq!(
        fs::read(directory.path().join("helper.out")).unwrap(),
        b"file:<1>\n"
    );
}

#[test]
fn indexed_array_global_declaration_updates_bindings_hidden_by_function_locals() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"scope=outer
list=(outer)
show() { printf 'nested:<%s>:<%s>\n' "$scope" "${list[0]}"; }
write_scope() {
  declare scope=local
  declare -a list=(local)
  declare -g scope=updated
  declare -g -a list=(updated)
  declare -g list[2]=visible
  printf 'function:<%s>:<%s>\n' "$scope" "${list[0]}" > helper.out
  printf 'element:<%s>\n' "${list[2]}"
  show
}
printf 'before:<%s>:<%s>\n' "$scope" "${list[0]}"
write_scope
cat helper.out
printf 'after:<%s>:<%s>\n' "$scope" "${list[0]}"
declare -p list
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"before:<outer>:<outer>\nelement:<visible>\nnested:<local>:<local>\n\
          function:<local>:<local>\nafter:<updated>:<updated>\n\
          declare -a list=([0]=\"updated\")\n"
    );
    assert_eq!(
        fs::read(directory.path().join("helper.out")).unwrap(),
        b"function:<local>:<local>\n"
    );
}

#[test]
fn indexed_array_append_preserves_sparse_indices_and_element_values() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"x=([2]=two [5]=five)
x+=( six [-1]=last after [10]=ten next )
declare -p x
x[-2]+=foo
x[20]+=new
printf '<%s>:<%s>\n' "${x[-2]}" "${x[20]}"
declare -p x > helper.out
cat helper.out
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"declare -a x=([2]=\"two\" [5]=\"five\" [6]=\"last\" [7]=\"after\" [10]=\"ten\" [11]=\"next\")\n\
          <>:<new>\n\
          declare -a x=([2]=\"two\" [5]=\"five\" [6]=\"last\" [7]=\"after\" [10]=\"tenfoo\" [11]=\"next\" [20]=\"new\")\n"
    );
    assert_eq!(
        fs::read(directory.path().join("helper.out")).unwrap(),
        b"declare -a x=([2]=\"two\" [5]=\"five\" [6]=\"last\" [7]=\"after\" [10]=\"tenfoo\" [11]=\"next\" [20]=\"new\")\n"
    );
}

#[test]
fn declare_array_case_attributes_apply_to_new_assignments() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("LC_ALL", "C")
        .args([
            "-c",
            r#"declare -a words=(One Two)
declare -l words
declare -p words
declare -l words[2]=THREE
words[1]+=TAIL
declare -p words
init=([4]=MIXED)
declare -ul words=("${init[@]}" FOUR)
declare -p words
declare -a +l words=(MiXeD)
declare -p words
declare -Au map=([Key]=value)
map[Key]+=tail
map+=( [Other]=next )
declare -p map
printf '<%s>:<%s>\n' "${map[Key]}" "${map[Other]}"
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"declare -al words=([0]=\"One\" [1]=\"Two\")\n\
          declare -al words=([0]=\"One\" [1]=\"twotail\" [2]=\"three\")\n\
          declare -a words=([0]=\"MIXED\" [1]=\"FOUR\")\n\
          declare -a words=([0]=\"MiXeD\")\n\
          declare -Au map=([Other]=\"NEXT\" [Key]=\"VALUETAIL\" )\n\
          <VALUETAIL>:<NEXT>\n"
    );
}

#[test]
fn declare_scalar_case_attributes_preserve_scope_and_worker_state() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("LC_ALL", "C")
        .args([
            "-c",
            r#"label=MiXeD
declare -l label
declare -p label
label+=TAIL
declare -u label+=more
declare -p label
declare -c title='aBCD EFGH'
printf '%s\n' "$title"
declare -iu number=2+3
number+=2
declare -p number
declare -rl fixed=KEEP
declare -u fixed
declare -p fixed
declare -l label=outer
probe() {
    local -u label=inner
    ( label=child; printf '%s\n' "$label" ) | cat
    declare -p label
    declare -gl label=Global
}
probe
printf '%s\n' "$label"
export label=EXPORTED
export -p | grep '^declare -xl label='
show() { printf '%s\n' "$label"; }
label=RAW show
label+=TAIL show
printf '%s\n' "$label" > helper.out
cat helper.out
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"declare -l label=\"MiXeD\"\n\
          declare -u label=\"MIXEDTAILMORE\"\n\
          Abcd efgh\n\
          declare -iu number=\"7\"\n\
          declare -ru fixed=\"keep\"\n\
          CHILD\n\
          declare -u label=\"INNER\"\n\
          global\n\
          declare -xl label=\"exported\"\n\
          RAW\n\
          exportedtail\n\
          exported\n"
    );
    assert_eq!(
        fs::read(directory.path().join("helper.out")).unwrap(),
        b"exported\n"
    );
}

#[test]
fn declare_case_attributes_preserve_bytes_and_filter_listings() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("LC_ALL", "C")
        .args([
            "-c",
            r#"declare -l value
value=$'A\303\211\377Z'
printf '%s\n' "$value"
LC_ALL=C.utf8
declare -u value=$'a\303\251\303\237\317\203\377z'
printf '%s\n' "$value"
declare -c value=$'\377ABC'
printf '%s\n' "$value"
declare -l lower=LOW indexed=(ONE)
declare -Au assoc=([Key]=VALUE)
declare -u upper=UP
declare -lp
declare -ulp
declare -aup
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"a\xc3\x89\xffz\nA\xc3\x89\xc3\x9f\xce\xa3\xffZ\n\xffabc\n\
          declare -al indexed=([0]=\"one\")\n\
          declare -l lower=\"low\"\n\
          declare -Au assoc=([Key]=\"VALUE\" )\n\
          declare -al indexed=([0]=\"one\")\n\
          declare -l lower=\"low\"\n\
          declare -u upper=\"UP\"\n"
    );
}

#[test]
fn declare_parenthesized_array_element_warns_only_when_creating_array() {
    let directory = TestDirectory::new();
    let source = r#"declare 'created[1]=(var)' 2> warn.out
printf 'status:%s\n' "$?"
declare existing[3]=before
declare existing[1]='(var)'
payload='(literal)'
declare via_value[1]="$payload"
scalar=before
declare scalar[1]='(var)'
declare -a typed[4]='(yes two)'
declare -A assoc[Key]='([A]=yes [B]=two)'
declare -p created existing via_value scalar typed assoc
cat warn.out
"#;
    fs::write(directory.path().join("quoted.sh"), source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./quoted.sh")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stderr,
        b"./quoted.sh: line 6: warning: via_value[1]=(literal): quoted compound array assignment deprecated\n\
          ./quoted.sh: line 8: warning: scalar[1]=(var): quoted compound array assignment deprecated\n"
    );
    let redirected =
        b"./quoted.sh: line 1: warning: created[1]=(var): quoted compound array assignment deprecated\n";
    assert_eq!(
        output.stdout,
        [
            b"status:0\n\
              declare -a created=([1]=\"(var)\")\n\
              declare -a existing=([1]=\"(var)\" [3]=\"before\")\n\
              declare -a via_value=([1]=\"(literal)\")\n\
              declare -a scalar=([0]=\"before\" [1]=\"(var)\")\n\
              declare -a typed=([0]=\"yes\" [1]=\"two\")\n\
              declare -A assoc=([A]=\"yes\" [B]=\"two\" )\n"
                .as_slice(),
            redirected,
        ]
        .concat()
    );
    assert_eq!(
        fs::read(directory.path().join("warn.out")).unwrap(),
        redirected
    );
}

#[test]
fn array_append_expands_before_indexing_and_keeps_integer_and_worker_semantics() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"x=(one)
x+=( "$((x[3] = 9))" )
declare -p x
x=([0]=a [0]+=b)
x+=( [0]+=c [0]+=d )
x+=(pipeline) | cat
declare -p x
declare -A pairs=([key]=one)
pairs+=( [key]+=two [new]=added )
pairs[key]+=three
declare -p pairs
declare -ai n=([0]=2)
n[0]+=n[0]++
n[2]+=2+3
declare -p n
declare -a words=(one)
declare -a 'words+=(two "three four")'
declare -p words
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"declare -a x=([0]=\"one\" [3]=\"9\" [4]=\"9\")\n\
          declare -a x=([0]=\"abcd\")\n\
          declare -A pairs=([key]=\"onetwothree\" [new]=\"added\" )\n\
          declare -ai n=([0]=\"4\" [2]=\"5\")\n\
          declare -a words=([0]=\"one\" [1]=\"two\" [2]=\"three four\")\n"
    );
}

#[test]
fn unset_negative_array_indices_distinguishes_out_of_range_from_holes() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"x=([2]=two [5]=five)
unset 'x[-10]'; printf 'invalid:%s\n' "$?"
unset 'x[-3]'; printf 'hole:%s\n' "$?"
unset 'x[-1]'; printf 'last:%s\n' "$?"
declare -a empty=()
unset 'empty[-1]'; printf 'empty:%s\n' "$?"
unset 'unset_array[-1]'; printf 'missing:%s\n' "$?"
declare -p x empty > helper.out
cat helper.out
"#,
            "bash",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        output.stderr,
        b"bash: line 1: unset: [-10]: bad array subscript\n\
          bash: line 5: unset: [-1]: bad array subscript\n"
    );
    assert_eq!(
        output.stdout,
        b"invalid:1\nhole:0\nlast:0\nempty:1\nmissing:0\n\
          declare -a x=([2]=\"two\")\ndeclare -a empty=()\n"
    );
    assert_eq!(
        fs::read(directory.path().join("helper.out")).unwrap(),
        b"declare -a x=([2]=\"two\")\ndeclare -a empty=()\n"
    );
}

#[test]
fn function_local_bindings_survive_nested_calls_and_worker_snapshots() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("WBASH_SCOPE_VALUE", "inherited")
        .args([
            "-c",
            r#"number=outer
entries=([2]=outer)
nested() { number=$((number + 2)); printf 'nested:<%s>\n' "$number"; }
outer() {
  local WBASH_SCOPE_VALUE=local
  local -i number=2+3
  local -A entries=([key]='two words')
  nested
  ( local stage=child; number=99; printf 'child:<%s>:<%s>:<%s>\n' "$stage" "$number" "${entries[key]}" ) | cat
  printf 'substitution:<%s>\n' "$(printf '%s' "${entries[key]}")"
  awk 'BEGIN { printf "environment:<%s>\n", ENVIRON["WBASH_SCOPE_VALUE"] }' </dev/null
  printf 'parent:<%s>:<%s>\n' "$number" "${stage-unset}"
  unset number
  printf 'unset:<%s>\n' "${number-unset}"
  return 7
}
outer
printf 'returned:<%s>:<%s>:<%s>\n' "$?" "$number" "${entries[2]}"
awk 'BEGIN { printf "environment:<%s>\n", ENVIRON["WBASH_SCOPE_VALUE"] }' </dev/null
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"nested:<7>\nchild:<child>:<99>:<two words>\nsubstitution:<two words>\n\
          environment:<local>\nparent:<7>:<unset>\nunset:<unset>\n\
          returned:<7>:<outer>:<outer>\nenvironment:<inherited>\n"
    );
}

#[test]
fn local_unset_variable_shadows_exported_global() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "export WBASH_LOCAL_SHADOW=global; probe() { local WBASH_LOCAL_SHADOW; printf '<%s>\\n' \"${WBASH_LOCAL_SHADOW-unset}\"; }; probe; WBASH_LOCAL_SHADOW=temporary probe",
        ])
        .env_remove("WBASH_LOCAL_SHADOW")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"<unset>\n<temporary>\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn localvar_inherit_copies_values_and_attributes() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"value=outer; declare -i number=7; probe() { local value number; printf 'values:<%s>:<%s>\n' "$value" "$number"; declare -p value number; }; shopt -s localvar_inherit; probe"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"values:<outer>:<7>\ndeclare -- value=\"outer\"\ndeclare -i number=\"7\"\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn localvar_unset_keeps_previous_scope_unset_until_return() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"value=global; inner() { unset value; printf 'inner:<%s>\n' "${value-unset}"; }; outer() { local value=outer; inner; printf 'outer:<%s>\n' "${value-unset}"; }; shopt -s localvar_unset; outer; printf 'global:<%s>\n' "$value""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"inner:<unset>\nouter:<unset>\nglobal:<global>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn indexed_array_brace_expansion_precedes_parameters_and_arithmetic() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("1=taila"), b"glob decoy\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"unset missing
part='two words'
parts=({Mon,Tues,Wednes}day "$part"{1..2} '{quoted,literal}' {,end} ${missing:-'{later,expanded}'} [12]=tail{a,b} [15]=fixed)
declare -p parts
declare -a direct=({aa,bb} [5]=v{1,2} "{xx,yy}")
declare -p direct
declare -a 'quoted=({aa,bb} [5]=v{1,2} "{xx,yy}")'
declare -p quoted
empties=({,last} {left,''} ""{,suffix} {x,y}"")
declare -p empties
values=(pre ${missing}{,} {left,"$missing"} ${missing}{,end} "$missing"{,last} after)
declare -p values
counter=0
items=({x,y}$((counter++)))
declare -p items
printf 'counter:<%s>\n' "$counter"
"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        concat!(
            "declare -a parts=([0]=\"Monday\" [1]=\"Tuesday\" [2]=\"Wednesday\" [3]=\"two words1\" ",
            "[4]=\"two words2\" [5]=\"{quoted,literal}\" [6]=\"end\" [7]=\"{later,expanded}\" ",
            "[8]=\"[12]=taila\" [9]=\"[12]=tailb\" [15]=\"fixed\")\n",
            "declare -a direct=([0]=\"aa\" [1]=\"bb\" [2]=\"[5]=v1\" [3]=\"[5]=v2\" [4]=\"{xx,yy}\")\n",
            "declare -a quoted=([0]=\"aa\" [1]=\"bb\" [2]=\"[5]=v1\" [3]=\"[5]=v2\" [4]=\"{xx,yy}\")\n",
            "declare -a empties=([0]=\"last\" [1]=\"left\" [2]=\"\" [3]=\"\" [4]=\"suffix\" [5]=\"x\" [6]=\"y\")\n",
            "declare -a values=([0]=\"pre\" [1]=\"left\" [2]=\"\" [3]=\"end\" [4]=\"\" [5]=\"last\" [6]=\"after\")\n",
            "declare -a items=([0]=\"x0\" [1]=\"y1\")\ncounter:<2>\n"
        )
    );
    assert_eq!(
        fs::read(directory.path().join("1=taila")).unwrap(),
        b"glob decoy\n"
    );
}

#[test]
fn array_element_default_expansion_uses_the_element_value() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            "indexed=(zero one two); declare -A associative=([key]=value); unset 'indexed[1]'; unset 'associative[key]'; printf '<%s>|<%s>\\n' \"${indexed[1]-fallback}\" \"${associative[key]-fallback}\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<fallback>|<fallback>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn nameref_array_element_default_expansion_uses_the_target_element() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            "values=(zero one two); declare -n reference='values[1]'; unset reference; printf '<%s>\\n' \"${values[1]-fallback}\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<fallback>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn indexed_array_byte_expansions_follow_the_active_locale() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"LC_ALL=C
values=($'\x80' $'\xc3\xa9')
raw=${values[0]}
accent=${values[1]}
printf 'parts:<%s><%s><%s><%s>\n' "${accent:0:1}" "${accent:1:1}" "${accent#?}" "${accent/?/x}"
IFS=$'\x80'
value="left${raw}right"
set -- $value "$value"
printf 'split:%s:<%s>:<%s>:<%s>\n' "$#" "$1" "$2" "$3"
IFS= read -r line <<< "$raw"
printf 'read:<%s>\n' "$line"
export WBASH_BYTES=$raw
( printf 'export:<%s>\n' "$WBASH_BYTES" )
LC_ALL=C.UTF-8
printf 'utf8:<%s>:<%s>:<%s>\n' "${accent:0:1}" "${accent^^}" "${raw#?}"
case "$raw" in "$raw") echo exact;; *) echo missed;; esac
case "$raw" in ?) echo one;; *) echo missed;; esac
case "$raw" in [[:print:]]) echo printable;; *) echo nonprinting;; esac
case "$accent" in é) echo accent;; *) echo missed;; esac
case "$accent" in $'\xc3\xa9') echo accent-bytes;; *) echo missed;; esac
case "$accent" in [[:alpha:]]) echo alpha;; *) echo missed;; esac
printf 'nul:<%s><%s><%s>\n' a$'a\0b'c $'\400b' $'\x00b'
declare -p raw accent
LC_ALL=C
value=xéy
IFS=$'\xc3'
set -- $value
printf 'byte-ifs:%s:<%s>:<%s>\n' "$#" "$1" "$2"
read -r -a fields <<< "$value"
printf 'byte-read:<%s>\n' "${fields[@]}"
LC_ALL=C.UTF-8
value=x$'\xc3\xa9'y
IFS=é
set -- $value
printf 'utf8-ifs:%s:<%s>:<%s>\n' "$#" "$1" "$2"
read -r -a fields <<< "$value"
printf 'utf8-read:<%s>\n' "${fields[@]}""#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"parts:<\xc3><\xa9><\xa9><x\xa9>\n\
          split:3:<left>:<right>:<left\x80right>\nread:<\x80>\nexport:<\x80>\n\
          utf8:<\xc3\xa9>:<\xc3\x89>:<>\nexact\none\nnonprinting\naccent\naccent-bytes\nalpha\nnul:<aac><><>\n\
          declare -- raw=\"\x80\"\ndeclare -- accent=\"\xc3\xa9\"\n\
          byte-ifs:2:<x>:<\xa9y>\nbyte-read:<x>\nbyte-read:<\xa9y>\n\
          utf8-ifs:2:<x>:<y>\nutf8-read:<x>\nutf8-read:<y>\n"
    );
}

#[test]
fn indexed_array_byte_escapes_preserve_unicode_in_native_arguments_and_paths() {
    let directory = TestDirectory::new();
    let glyph = '\u{e080}';
    let name = format!("{glyph}.txt");
    let source = format!(
        r#"LC_ALL=C.UTF-8
values=($'\x80' "$1" '{glyph}' $'\uE080')
printf 'values:<%s>\n' "${{values[@]}}"
printf 'lengths:%s:%s\n' "${{#values[0]}}" "${{#values[1]}}"
case "${{values[0]}}" in "${{values[1]}}") echo wrong;; *) echo distinct;; esac
printf 'payload\n' > "$1.txt"
cat {glyph}*.txt | cat
printf 'glob:<%s>\n' *.txt
"#
    );
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["-c", &source, "test-name", &glyph.to_string()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let mut expected = b"values:<\x80>\n".to_vec();
    expected.extend_from_slice(
        format!(
            "values:<{glyph}>\nvalues:<{glyph}>\nvalues:<{glyph}>\n\
             lengths:1:1\ndistinct\npayload\nglob:<{name}>\n"
        )
        .as_bytes(),
    );
    assert_eq!(output.stdout, expected);
    assert_eq!(fs::read(directory.path().join(name)).unwrap(), b"payload\n");
}

#[test]
fn indexed_array_subscripts_expand_shell_parameters_before_arithmetic() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "_ENV=/bin/true; x=${_ENV[(_$-=0)+(_=1)-_${-%%*i*}]}; printf 'value:<%s>\\n' \"$x\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"value:<>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn indexed_array_assignment_accepts_arithmetic_subscripts_with_spaces() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "values=(zero); values[7 + 8]='two words'; declare WBASH_QUOTED_INDEX[\"7 + 8\"]='quoted index'; declare -p values WBASH_QUOTED_INDEX",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"declare -a values=([0]=\"zero\" [15]=\"two words\")\ndeclare -a WBASH_QUOTED_INDEX=([15]=\"quoted index\")\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn arithmetic_expressions_read_and_update_indexed_array_elements() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"values=(3 6); printf 'sum=<%s>\n' "$((values[0] + values[1]))"; ((values[1] += 4)); ((values[3] = values[1] * 2)); ((values[1]++)); ((values[1 + 2] += 1)); printf '<%s>\n' "$((values[0]))" "$((values[1]))" "$((values[3]))" "$((values[-1]))" "${#values[@]}"; let "values[0] += 2"; printf '<%s>\n' "$((values[0]))""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"sum=<9>\n<3>\n<11>\n<21>\n<21>\n<3>\n<5>\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn parameter_default_and_alternate_operators_use_set_and_empty_rules() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("WBASH_PARAM_GLOB_TARGET.txt"),
        b"match\n",
    )
    .unwrap();
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            r#"printf '<%s>\n' "${WBASH_PARAM_UNSET-default}" "${WBASH_PARAM_UNSET:-${WBASH_PARAM_INNER}}" ${WBASH_PARAM_UNSET:-${WBASH_PARAM_INNER}} ${WBASH_PARAM_UNSET:-two words} "${WBASH_PARAM_UNSET:-"two words"}" WBASH_PARAM_GLOB_* "${WBASH_PARAM_UNSET:-WBASH_PARAM_GLOB_*}" ${WBASH_PARAM_UNSET:-a;b} ${WBASH_PARAM_UNSET:-\}} "${WBASH_PARAM_EMPTY-default}" "${WBASH_PARAM_EMPTY:-fallback}" "${WBASH_PARAM_SET:-fallback}" "${WBASH_PARAM_UNSET+alternate}" "${WBASH_PARAM_UNSET:+alternate}" "${WBASH_PARAM_EMPTY+alternate}" "${WBASH_PARAM_EMPTY:+alternate}" "${WBASH_PARAM_SET+alternate}" "${WBASH_PARAM_SET:+alternate}"; IFS=,; printf 'ifs=<%s>\n' ${WBASH_PARAM_UNSET:-two words}"#,
        ])
        .env_remove("WBASH_PARAM_UNSET")
        .env("WBASH_PARAM_INNER", "nested value")
        .env("WBASH_PARAM_EMPTY", "")
        .env("WBASH_PARAM_SET", "present")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<default>\n<nested value>\n<nested>\n<value>\n<two>\n<words>\n<two words>\n<WBASH_PARAM_GLOB_TARGET.txt>\n<WBASH_PARAM_GLOB_*>\n<a;b>\n<}>\n<>\n<fallback>\n<present>\n<>\n<>\n<alternate>\n<>\n<alternate>\n<alternate>\nifs=<two words>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn parameter_assignment_operators_store_only_when_required() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"unset WBASH_PARAM_ASSIGN WBASH_PARAM_EMPTY; WBASH_PARAM_PRESENT=present; printf '<%s>\n' "${WBASH_PARAM_ASSIGN=assigned}" "$WBASH_PARAM_ASSIGN" "${WBASH_PARAM_EMPTY:=nonempty}" "$WBASH_PARAM_EMPTY" "${WBASH_PARAM_PRESENT:=unused}" "$WBASH_PARAM_PRESENT""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<assigned>\n<assigned>\n<nonempty>\n<nonempty>\n<present>\n<present>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn positional_parameter_assignment_expansion_reports_cannot_assign_diagnostic() {
    for expression in ["${6=arg6}", "${6=\"arg6\"}", "${6:=arg6}", "${6:=\"arg6\"}"] {
        let script = format!("printf '%s\\n' \"{expression}\"");
        let output = Command::new(WBASH).args(["-c", &script]).output().unwrap();
        assert!(!output.status.success(), "{expression}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("$6: cannot assign in this way"),
            "{expression}: {output:?}"
        );
    }
}

#[test]
fn parameter_operators_accept_positional_and_status_parameters() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"false; printf '<%s>\n' "${0:-shell}" "${1:-first}" "${2:-second}" "${?:-zero}""#,
            "command-name",
            "provided",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<command-name>\n<provided>\n<second>\n<1>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn parameter_length_counts_bytes_characters_and_positional_arguments() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"unset wbash_length_unset
value='é中🙂é'; empty=''
LC_ALL=C
printf 'bytes:%s:%s:%s:%s:%s:%s\n' "${#value}" "${#0}" "${#1}" "${#10}" "${#13}" "${#wbash_length_unset}"
LC_ALL=C.UTF-8
printf 'characters:%s:%s:%s:%s\n' "${#value}" "${#0}" "${#1}" "${#empty}"
printf 'arguments:%s:%s:%s:%s\n' "${#}" "${#@}" "${#*}" "${##}"
( exit 127 ); printf 'status:%s:%s\n' "${#?}" "$?"
printf 'nested:%s\n' "${wbash_length_unset:-${#value}}"
printf 'worker:%s:%s\n' "${#value}" "${#@}" | cat
cat <<EOF
here:${#value}:${#@}
EOF
IFS=2; value=ab; set -- _${#value}_ "${#value}"
printf 'fields:%s:<%s>:<%s>:<%s>\n' "$#" "$1" "$2" "$3""#,
            "长度",
            "🙂 é",
            "",
            "3",
            "4",
            "5",
            "6",
            "7",
            "8",
            "9",
            "tenth",
            "11",
            "12",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::str::from_utf8(&output.stdout).unwrap(),
        "bytes:12:6:7:5:0:0\n\
         characters:5:2:3:0\n\
         arguments:12:12:12:2\n\
         status:3:127\n\
         nested:5\n\
         worker:5:12\n\
         here:5:12\n\
         fields:3:<_>:<_>:<2>\n",
        "{output:?}"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn scalar_substrings_use_arithmetic_offsets_and_preserve_quoting() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("match.txt"), b"").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"unset missing
value=0123456789; index=2
printf 'slices=<%s><%s><%s><%s><%s>\n' "${value:2}" "${value:2:3}" "${value: -3:2}" "${value:1:-2}" "${value: -5:-2}"
printf 'empty=<%s><%s><%s><%s><%s>\n' "${value:10}" "${value:50}" "${value: -50}" "${value:2:}" "${missing:1:2}"
printf 'arithmetic=<%s><%s><%s><%s>\n' "${value:index+1:2}" "${value:1 ? 2 : 3:2}" "${value:${missing:-3}:2}" "${value:$(printf 4):2}"
printf 'position=<%s>,name=<%s>,nargs=<%s>\n' "${1:2:2}" "${0:2:2}" "${#:0:1}"
printf 'default=<%s>,negative=<%s>\n' "${value:-3}" "${value: -3}"
side=0; printf 'lazy=<%s><%s>:%s\n' "${value:90:side=7}" "${missing:side=9}" "$side"
value='aé中🙂z'
LC_ALL=C.UTF-8; printf 'characters=<%s><%s>\n' "${value:1:3}" "${value: -2:1}"
LC_ALL=C; printf 'bytes=<%s><%s><%s>\n' "${value:1:5}" "${value:6:4}" "${value:2:0}"
IFS=,; value='xa,bz'; set -- ${value:1:3} "${value:1:3}"
printf 'fields:%s:<%s>:<%s>:<%s>\n' "$#" "$1" "$2" "$3"
value='x*.txtx'; printf 'glob=<%s><%s>\n' ${value:1:5} "${value:1:5}"
printf 'worker=<%s>\n' "${value:1:5}" | cat
cat <<EOF
here:<${value:1:5}>
EOF"#,
            "test-name",
            "abcd",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::str::from_utf8(&output.stdout).unwrap(),
        "slices=<23456789><234><78><1234567><567>\n\
         empty=<><><><><>\n\
         arithmetic=<34><23><34><45>\n\
         position=<cd>,name=<st>,nargs=<1>\n\
         default=<0123456789>,negative=<789>\n\
         lazy=<><>:0\n\
         characters=<é中🙂><🙂>\n\
         bytes=<é中><🙂><>\n\
         fields:3:<a>:<b>:<a,b>\n\
         glob=<match.txt><*.txt>\n\
         worker=<*.txt>\n\
         here:<*.txt>\n",
        "{output:?}"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn scalar_substring_errors_discard_only_the_current_input_unit() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"value=0123456789
printf 'before\n'; printf '<%s>\n' "${value:8:-4}"; printf 'skipped\n'
printf 'after:%s\n' "$?"
if false; then printf '%s\n' "${value:}"; fi
printf 'unreached:%s\n' "$?"
printf 'malformed-before\n'; printf '<%s>\n' "${value:}"; printf 'skipped\n'
printf 'malformed-after:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout, b"before\nafter:1\nunreached:0\nmalformed-before\nmalformed-after:1\n",
        "{output:?}"
    );
    assert_eq!(
        output.stderr, b"wbash: -4: substring expression < 0\nwbash: ${value:}: bad substitution\n",
        "{output:?}"
    );
}

#[test]
fn positional_substrings_preserve_quoted_arguments_and_apply_ifs() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"set -- 'a b' '' 'c,d' tail
printf 'whole:<%s>\n' "${@:0}"
printf 'prefix:<%s>\n' "left${@:1:3}right"
printf 'last:<%s>\n' "${@: -2}"
printf 'empty:<%s>\n' "${@:0:0}" after
printf 'outside:<%s>\n' "${@: -6:1}" after
printf 'name:<%s>\n' "${@: -5:1}"
IFS=,
printf 'star:<%s>\n' "${*:1:3}"
printf 'unquoted-at:<%s>\n' ${@:1:3}
printf 'unquoted-star:<%s>\n' ${*:1:3}
value="${@:1:3}"; printf 'assignment:<%s>\n' "$value"
value=${@:1:3}; printf 'assignment-unquoted:<%s>\n' "$value"
value="${*:1:3}"; printf 'assignment-star:<%s>\n' "$value"
printf 'worker:<%s>\n' "${@:2:2}" | cat
cat <<EOF
here:<${@:1:3}>:<${*:1:3}>
EOF
set --
printf 'zero:<%s>\n' "${@:0}" "${@:1}" "${*:0}" "${*:1}" after"#,
            "zero",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        std::str::from_utf8(&output.stdout).unwrap(),
        "whole:<zero>\nwhole:<a b>\nwhole:<>\nwhole:<c,d>\nwhole:<tail>\n\
         prefix:<lefta b>\nprefix:<>\nprefix:<c,dright>\n\
         last:<c,d>\nlast:<tail>\n\
         empty:<after>\noutside:<after>\nname:<zero>\n\
         star:<a b,,c,d>\n\
         unquoted-at:<a b>\nunquoted-at:<>\nunquoted-at:<c>\nunquoted-at:<d>\n\
         unquoted-star:<a b>\nunquoted-star:<>\nunquoted-star:<c>\nunquoted-star:<d>\n\
         assignment:<a b  c,d>\nassignment-unquoted:<a b  c d>\nassignment-star:<a b,,c,d>\n\
         worker:<>\nworker:<c,d>\n\
         here:<a b  c,d>:<a b  c,d>\n\
         zero:<zero>\nzero:<zero>\nzero:<>\nzero:<after>\n",
        "{output:?}"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
#[cfg(windows)]
fn parameter_length_and_substring_report_invalid_windows_unicode() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let argument = OsString::from_wide(&[0xD800]);
    for expression in ["${#1}", "${1:0:1}"] {
        let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args([
                "-c",
                &format!("printf '<%s>\\n' \"{expression}\""),
                "test-name",
            ])
            .arg(&argument)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(output.stderr, b"wbash: parameter 1 is not valid Unicode\n");
    }
}

#[test]
fn nounset_allows_default_values_and_stops_on_unbound_parameters() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"unset missing; set -u; printf 'fallback:<%s>\n' "${missing:-fallback}"; printf 'specials:<%s><%s>\n' "$@" "$*"; ( set +u; printf 'child:<%s>\n' "$missing" ); printf 'before\n'; printf '<%s>\n' "$missing"; printf 'after\n'"#,
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(127), "{output:?}");
    assert_eq!(
        output.stdout, b"fallback:<fallback>\nspecials:<><>\nchild:<>\nbefore\n",
        "{output:?}"
    );
    assert!(
        output.stderr.ends_with(b"missing: unbound variable\n"),
        "{output:?}"
    );
}

#[test]
fn nounset_rejects_unset_lengths_and_positionals_and_supports_option_forms() {
    for parameter in ["${#missing}", "$1", "${missing:0}", "${missing#*}"] {
        let script = format!("unset missing; set -u; printf '<%s>\\n' \"{parameter}\"");
        let output = Command::new(WBASH).args(["-c", &script]).output().unwrap();
        assert_eq!(output.status.code(), Some(127), "{parameter}: {output:?}");
        assert!(output.stdout.is_empty(), "{parameter}: {output:?}");
        assert!(
            output.stderr.ends_with(b"unbound variable\n"),
            "{parameter}: {output:?}"
        );
    }

    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"unset missing; set -o nounset; set +o nounset; printf '<%s>\n' "$missing"; set -u; set +u; printf '<%s>\n' "$missing""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"<>\n<>\n", "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn public_nounset_stops_on_unbound_arithmetic_reads() {
    for (expression, stdout) in [
        (r#"printf '<%s>\n' "$((missing))""#, ""),
        (r#"printf '<%s>\n' "$((missing += 1))""#, ""),
        (r#"value=abc; printf '<%s>\n' "${value:missing}""#, ""),
        (r#"value=abc; printf '<%s>\n' "${value:0:missing}""#, ""),
        (r#"ref=missing; printf '<%s>\n' "$((ref))""#, ""),
        (r#"export missing; printf '<%s>\n' "$((missing))""#, ""),
        ("((missing++))", ""),
        ("! let missing", ""),
        ("for ((missing; 0; 1)); do printf 'body\\n'; done", ""),
        ("for ((; missing; )); do printf 'body\\n'; done", ""),
        (
            "for ((index=0; index<1; missing)); do index=1; printf 'body\\n'; done",
            "body\n",
        ),
        (r#"case "$((missing))" in *) printf 'body\n';; esac"#, ""),
        (
            r#"case value in "$((missing))") printf 'body\n';; esac"#,
            "",
        ),
        (
            r#"for value in "$((missing))"; do printf 'body\n'; done"#,
            "",
        ),
    ] {
        let script =
            format!("unset missing\nset -u\n{expression}; printf 'same\\n'\nprintf 'next\\n'\n");
        let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", &script])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(127), "{expression}: {output:?}");
        assert_eq!(output.stdout, stdout.as_bytes(), "{expression}: {output:?}");
        assert_eq!(
            output.stderr, b"wbash: missing: unbound variable\n",
            "{expression}: {output:?}"
        );
    }
}

#[test]
fn required_parameter_expansion_keeps_script_diagnostic_context() {
    let directory = TestDirectory::new();
    let script_path = directory.path().join("required.sh");
    fs::write(
        &script_path,
        b"unset missing\nprintf '%s\\n' \"${missing:?parameter unset}\"\n",
    )
    .unwrap();

    let output = Command::new(WBASH).arg(&script_path).output().unwrap();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        output.stderr,
        format!(
            "{}: line 2: missing: parameter unset\n",
            script_path.display()
        )
        .as_bytes(),
        "{output:?}"
    );
}

#[test]
fn arithmetic_substring_closing_brace_reports_missing_operand() {
    let output = Command::new(WBASH)
        .args(["-c", r#"HOME=x; printf '%s\n' "${HOME:`echo }`}""#])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        output.stderr, b"wbash: HOME: }: syntax error: operand expected (error token is \"}\")\n",
        "{output:?}"
    );
}

#[test]
fn public_nounset_arithmetic_preserves_short_circuits_assignments_and_empty_values() {
    let script = r#"unset missing
set -u
printf 'skip:%s:%s:%s\n' "$((0 && missing))" "$((1 || missing))" "$((1 ? 4 : missing))"
printf 'assign:%s:%s\n' "$((missing = 7))" "$missing"
missing=
printf 'empty:%s\n' "$((missing))"
unset missing
set +u
printf 'disabled:%s\n' "$((missing))""#;
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout, b"skip:0:1:4\nassign:7:7\nempty:0\ndisabled:0\n",
        "{output:?}"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn public_nounset_arithmetic_uses_the_failing_command_scope() {
    let script = r#"unset missing
set -u
(let missing; printf 'child\n'); printf 'child:%s\n' "$?"
output=$(printf '<%s>\n' "$((missing))"; printf 'child\n'); printf 'subst:%s:<%s>\n' "$?" "$output"
printf '' | ((missing)); printf 'compound:%s\n' "$?"
printf '' | let missing; printf 'builtin:%s\n' "$?"
printf '' | printf '<%s>\n' "$((missing))"; printf 'expansion:%s\n' "$?"
printf '' | (printf '<%s>\n' "$((missing))"; printf 'child\n'); printf 'group:%s\n' "$?""#;
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout, b"child:1\nsubst:1:<>\ncompound:1\nbuiltin:1\nexpansion:127\ngroup:1\n",
        "{output:?}"
    );
    assert_eq!(
        output.stderr,
        b"wbash: missing: unbound variable\n".repeat(6),
        "{output:?}"
    );
}

#[test]
fn public_nounset_exits_script_and_stdin_modes_with_status_one() {
    let directory = TestDirectory::new();
    let script = b"unset missing\nset -u\nlet missing; printf 'same\\n'\nprintf 'next\\n'\n";
    let script_path = directory.path().join("nounset.sh");
    fs::write(&script_path, script).unwrap();
    let executable = env!("CARGO_BIN_EXE_wbash");
    let file_output = Command::new(executable).arg(script_path).output().unwrap();
    let mut child = Command::new(executable)
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(script).unwrap();
    let stdin_output = child.wait_with_output().unwrap();
    for output in [file_output, stdin_output] {
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(
            output.stderr, b"wbash: missing: unbound variable\n",
            "{output:?}"
        );
    }
}

#[test]
fn nounset_failures_in_workers_do_not_stop_the_parent_shell() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"unset missing; set -u; printf '<%s>\n' "$missing" | cat; ( printf '<%s>\n' "$missing" ); printf 'sub:<%s>\n' "$(printf '<%s>' "$missing")"; printf 'after\n'"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"sub:<>\nafter\n", "{output:?}");
    assert_eq!(
        std::str::from_utf8(&output.stderr)
            .unwrap()
            .matches("missing: unbound variable")
            .count(),
        3,
        "{output:?}"
    );
}

#[test]
fn parameter_pattern_removal_handles_shortest_and_longest_prefixes_and_suffixes() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "value=abcabc; pattern='a*'; printf '<%s>\\n' \"${value#a*c}\" \"${value##a*c}\" \"${value%c}\" \"${value%%b*c}\" \"${value#z*}\" \"${value#$pattern}\" \"${value#\"$pattern\"}\"; unset missing; printf 'unset=<%s> empty=<%s>\\n' \"${missing#*}\" \"${value%z*}\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<abc>\n<>\n<abcab>\n<a>\n<abcabc>\n<bcabc>\n<abcabc>\nunset=<> empty=<abcabc>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn parameter_pattern_removal_uses_case_sensitive_locale_matching() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "shopt -s nocasematch; value=ABC; printf 'nocase=<%s>\\n' \"${value#abc}\"; LC_ALL=C; value=éx; printf 'bytes=<%s>\\n' \"${value#??}\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, "nocase=<ABC>\nbytes=<x>\n".as_bytes());
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn parameter_pattern_replacement_updates_the_requested_matches() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"value=abcabc; replacement='two words'; values=(abcde abcfg abchi); printf '<%s>\n' "${value/b/X}" "${value//b/X}" "${value/#a/X}" "${value/%c/X}" "${value/z/X}" "${value/b/$replacement}" "${value/b*c/X}"; printf 'array:<%s>\n' "${values[*]//#abc/foo}" "${values[*]/#abc/foo}""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<aXcabc>\n<aXcaXc>\n<Xbcabc>\n<abcabX>\n<abcabc>\n<atwo wordscabc>\n<aX>\narray:<abcde abcfg abchi>\narray:<foode foofg foohi>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn parameter_pattern_replacement_keeps_a_leading_slash_in_the_pattern() {
    let output = Command::new(WBASH)
        .args(["-c", "a=/a; printf '<%s>\\n' \"/${a///a/}\""])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"</>\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn parameter_pattern_replacement_keeps_empty_patterns_distinct_from_slashes() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "empty=; value=abc; printf '<%s>\\n' \"${empty/#/x}\" \"${value/#/x}\" \"${empty//*/x}\" \"${value//*/x}\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"<x>\n<xabc>\n<x>\n<x>\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn parameter_pattern_replacement_honors_nocasematch() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "shopt -s nocasematch; value=abcd; printf '%s\\n' \"${value//A/z}\" \"${value//BC/x}\" \"${value//[BC]/x}\" \"${value//[bC]/x}\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"zbcd\naxd\naxxd\naxxd\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn parameter_patterns_keep_unquoted_metacharacters_in_assignments() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "value='a;b'; pattern='[^;]'; replaced=\"${value//$pattern}\"; value=abc; pattern='a*'; removed=\"${value#$pattern}\"; printf 'replaced=<%s> removed=<%s>\\n' \"$replaced\" \"$removed\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"replaced=<;> removed=<bc>\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn empty_parameter_replacement_patterns_leave_the_value_unchanged() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "value=endocrine; unset pattern; printf '%s\\n' \"${value/$pattern/*}\" \"${value//$pattern/*}\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"endocrine\nendocrine\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn empty_suffix_parameter_replacement_patterns_append_at_the_end() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "value=endocrine; unset pattern; printf '%s\\n' \"${value/%$pattern/x}\" \"${value//%$pattern/x}\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"endocrinex\nendocrinex\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn wildcard_parameter_replacement_matches_an_empty_value() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "value=; printf '%s\\n' \"${value/#/x}\" \"${value/*/x}\" \"${value//*/x}\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"x\nx\nx\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn export_updates_environment_for_later_commands_on_the_same_line() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"export WBASH_DYNAMIC_VALUE='first value'; printf '<%s>\n' $WBASH_DYNAMIC_VALUE; export WBASH_COPIED_VALUE=$WBASH_DYNAMIC_VALUE; printf '<%s>\n' "$WBASH_COPIED_VALUE"; export WBASH_DYNAMIC_VALUE=next; echo "$WBASH_DYNAMIC_VALUE""#,
        ])
        .env_remove("WBASH_DYNAMIC_VALUE")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"<first>\n<value>\n<first value>\nnext\n");
    assert!(output.stderr.is_empty());
}

#[test]
fn export_remembers_an_unset_variable_for_later_assignments() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "export WBASH_EXPORTED_LATER; WBASH_EXPORTED_LATER=visible; cmd.exe /d /c echo %WBASH_EXPORTED_LATER%",
        ])
        .env_remove("WBASH_EXPORTED_LATER")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"visible\r\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn unset_function_removes_a_defined_function() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            "temporary() { printf 'called\\n'; }; type -t temporary; unset -f temporary; type -t temporary || printf 'removed\\n'; unset -f missing; printf 'status:%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"function\nremoved\nstatus:0\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn unset_without_mode_prefers_variables_then_functions() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "f() { :; }; unset f; kind=$(type -t f); printf 'plain:%s:%s\\n' \"$kind\" \"$?\"; f() { :; }; f=scalar; unset f; kind=$(type -t f); printf 'variable:%s:%s\\n' \"$kind\" \"$?\"; unset -v f; kind=$(type -t f); printf 'explicit-variable:%s:%s\\n' \"$kind\" \"$?\"",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"plain::1\nvariable:function:0\nexplicit-variable:function:0\n"
    );
}

#[test]
fn bare_assignments_persist_without_splitting_or_leaking_from_pipelines() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("input"), b"present\n").unwrap();
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            r#"WBASH_BARE_VALUE='two words'; WBASH_BARE_COPY=$WBASH_BARE_VALUE; WBASH_BARE_EMPTY=; printf '<%s><%s><%s>\n' "$WBASH_BARE_VALUE" "$WBASH_BARE_COPY" "$WBASH_BARE_EMPTY"; printf 'sub=<%s>\n' "$(echo "$WBASH_BARE_VALUE")"; cmd.exe /c echo external=%WBASH_BARE_VALUE%; WBASH_BARE_PROMOTE=local; export WBASH_BARE_PROMOTE; WBASH_BARE_PROMOTE=updated; cmd.exe /c echo %WBASH_BARE_PROMOTE%; WBASH_BARE_STATUS=$(grep absent input); printf 'status=%s\n' "$?"; export WBASH_BARE_EXPORTED=$WBASH_BARE_VALUE; WBASH_BARE_EXPORTED=updated; cmd.exe /c echo %WBASH_BARE_EXPORTED%; WBASH_PIPE_VALUE=isolated | cat; printf 'pipe=<%s>\n' "$WBASH_PIPE_VALUE""#,
        ])
        .env_remove("WBASH_BARE_VALUE")
        .env_remove("WBASH_BARE_COPY")
        .env_remove("WBASH_BARE_EMPTY")
        .env_remove("WBASH_BARE_STATUS")
        .env_remove("WBASH_BARE_PROMOTE")
        .env_remove("WBASH_BARE_EXPORTED")
        .env_remove("WBASH_PIPE_VALUE")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<two words><two words><>\nsub=<two words>\nexternal=%WBASH_BARE_VALUE%\r\nupdated\r\nstatus=1\nupdated\r\npipe=<>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn conditional_operators_use_pipeline_status_and_evaluate_left_to_right() {
    let result = Command::new(WBASH)
        .args(["-c", "echo first || echo skipped && echo second; echo present | grep absent || echo fallback; echo a | grep a && exit; echo skipped"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"first\nsecond\nfallback\na\n");
}

#[test]
fn if_compound_selects_nested_multiline_branches_and_skips_unselected_expansions() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("input"), b"match\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "if grep -q absent input; then echo \"$(touch should-not-exist)\"; elif grep -q match input\nthen\n  if grep -q absent input; then echo wrong; else echo selected; fi\nelse\n  echo wrong\nfi\necho after",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"selected\nafter\n");
    assert!(!directory.path().join("should-not-exist").exists());
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn if_compound_returns_branch_status_and_zero_when_no_branch_matches() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("input"), b"match\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "if grep -q match input; then grep -q absent input; fi; printf '<%s>\\n' \"$?\"; if grep -q absent input; then echo wrong; fi; printf '[%s]\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<1>\n[0]\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn if_compound_runs_in_a_pipeline_stage_with_its_output_connected() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("input"), b"match\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "if grep -q match input; then printf selected; else printf wrong; fi | cat",
        ])
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"selected");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn if_compound_runs_on_the_right_side_of_a_pipeline() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "printf '' | if true; then printf ok; fi"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"ok");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn eval_runs_commands_in_the_current_shell_and_returns_the_last_status() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "eval 'WBASH_EVAL_VALUE=updated; false'; printf '<%s>:<%s>\\n' \"$WBASH_EVAL_VALUE\" \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<updated>:<1>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn brace_expansion_precedes_unbraced_parameter_expansion() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "WBASH_BRACE_VALUE=base; WBASH_BRACE_VALUE1=one; WBASH_BRACE_VALUE2=two; printf '<%s>\\n' $WBASH_BRACE_VALUE{1,2} ${WBASH_BRACE_VALUE}{1,2}; echo {1..f}; echo {a..A}",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<one>\n<two>\n<base1>\n<base2>\n{1..f}\na ` _ ^ ]  [ Z Y X W V U T S R Q P O N M L K J I H G F E D C B A\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn if_compound_redirections_apply_to_conditions_and_selected_branches() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "if printf condition | cat; then printf branch | cat; fi >output; cat output",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"conditionbranch");
    assert_eq!(
        fs::read(directory.path().join("output")).unwrap(),
        b"conditionbranch"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn for_in_loop_iterates_expanded_words_without_losing_empty_arguments() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"for item in alpha "two words" ""; do printf '<%s>\n' "$item"; done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<alpha>\n<two words>\n<>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn for_loop_treats_reserved_words_as_names_and_word_list_values_in_context() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "for if in if for done do; do printf '<%s>' \"$if\"; done",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<if><for><done><do>");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn for_loop_splits_expanded_words_and_expands_globs() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("a.txt"), b"").unwrap();
    fs::write(directory.path().join("b.txt"), b"").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "item='left::right'; IFS=:; for value in $item; do printf '<%s>\\n' \"$value\"; done; IFS=' '; pattern='*.txt'; for value in $pattern; do printf '[%s]\\n' \"$value\"; done",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<left>\n<>\n<right>\n[a.txt]\n[b.txt]\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn for_loop_supports_nested_multiline_bodies_and_positional_parameters() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "for outer in A B; do\n  for inner; do\n    printf '<%s:%s>\\n' \"$outer\" \"$inner\"\n  done\ndone",
            "script",
            "one",
            "two words",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<A:one>\n<A:two words>\n<B:one>\n<B:two words>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn for_loop_preserves_exported_variables_and_returns_the_last_body_status() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("input"), b"nothing here\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "export item=old; for item in first last; do printf '<%s>' \"$item\"; grep -q match input; done; exit $?",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    assert_eq!(result.stdout, b"<first><last>");
    assert!(result.stderr.is_empty(), "{result:?}");

    let empty = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "for item in; do exit 1; done"])
        .output()
        .unwrap();
    assert!(empty.status.success(), "{empty:?}");
    assert!(empty.stdout.is_empty());
    assert!(empty.stderr.is_empty(), "{empty:?}");
}

#[test]
fn for_loop_keeps_the_final_value_and_export_attribute() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "export WBASH_FOR_EXPORTED=old; for WBASH_FOR_EXPORTED in first last; do printf '<%s>' \"$WBASH_FOR_EXPORTED\"; done; printf '<%s>' \"$WBASH_FOR_EXPORTED\"; cmd.exe /d /c echo %WBASH_FOR_EXPORTED%",
        ])
        .env_remove("WBASH_FOR_EXPORTED")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<first><last><last>last\r\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn case_expands_subject_and_matches_quoted_and_unquoted_patterns() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"subject='a b/42'
pattern='a*[0-9][0-9]'
case $subject in
  "$pattern") printf wrong ;;
  (literal|$pattern) printf 'expanded\n' ;;
  *) printf wrong ;;
esac
case 'a*[0-9][0-9]' in "$pattern") printf 'quoted\n'; esac
case '.a/b' in *) printf 'slash\n'; esac
case in in in) printf 'reserved\n'; esac"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"expanded\nquoted\nslash\nreserved\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn arithmetic_for_loops_initialize_test_step_and_continue() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"sum=0
for (( index = 0; index < 5; index++ )); do
  if (( index == 2 )); then continue; fi
  (( sum += index ))
  printf '%s ' "$index"
done
printf 'sum:%s index:%s status:%s\n' "$sum" "$index" "$?"
for ((; index < 7; )); do (( index++ )); done
printf 'empty-init-step:%s\n' "$index"
for ((; "index < 9"; )); do ((index++)); done
printf 'quoted-condition:%s\n' "$index"
for ((index = 0; index < 8; index++)); do
  if ((index == 4)); then break; fi
done
printf 'break:%s status:%s\n' "$index" "$?"
for ((index = 0; index < 2; index++)) do printf '%s' "$index"; done
printf '\n'
index=0
for ((; ;)) do ((index++)); if ((index == 2)); then break; fi; done
printf 'empty-condition:%s\n' "$index"
index=88
for ((index = 0; index < 3; index++)); do printf '%s' "$index"; done | cat
printf '\npipeline-isolation:%s\n' "$index"
for ((outer = 0; outer < 3; outer++)); do
  for ((inner = 0; inner < 3; inner++)); do
    printf '%s:%s ' "$outer" "$inner"
    if ((inner == 1)); then continue 2; fi
  done
done
printf '\nnested:%s:%s\n' "$outer" "$inner"
for ((outer = 0; outer < 3; outer++)); do
  for ((inner = 0; inner < 3; inner++)); do break 2; done
done
printf 'nested-break:%s:%s:%s\n' "$outer" "$inner" "$?"
for ((index = 0; index < 2; index++)); do false; done
printf 'last-status:%s\n' "$?"
for ((index = 0; index < 0; index++)); do false; done
printf 'zero-status:%s\n' "$?"
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"0 1 3 4 sum:8 index:5 status:0\nempty-init-step:7\nquoted-condition:9\nbreak:4 status:0\n01\nempty-condition:2\n012\npipeline-isolation:88\n0:0 0:1 1:0 1:1 2:0 2:1 \nnested:3:1\nnested-break:0:0:0\nlast-status:1\nzero-status:0\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn arithmetic_for_loops_accept_brace_group_bodies() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            "for ((index = 0; index < 3; index++)) { printf '%s' \"$index\"; }; printf '\\n'",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"012\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn subshells_run_arithmetic_loops_without_leaking_state() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            "index=parent; ( for ((index = 0; index < 3; index++)); do printf '%s' \"$index\"; done ); printf ':%s\\n' \"$index\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"012:parent\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn syntax_error_runs_completed_commands_before_the_error() {
    let directory = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "touch marker; for ((index = 0; index < 3)); do printf wrong; done",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(directory.path().join("marker").exists());
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("syntax error"));
}

#[test]
fn script_recovers_after_each_malformed_arithmetic_for_header() {
    let directory = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash-test-driver"))
        .current_dir(directory.path())
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input
        .write_all(
            b"touch marker\nfor ((i = 0; i < 3))\ndo\nprintf wrong\nfor ((j = 0; j < 2; j++)); do printf wrong; done\ndone\necho first:$?\nfor ((i = 0; i < 3; i++; 7)); do printf wrong; done\necho second:$?\n",
        )
        .unwrap();
    drop(input);
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(directory.path().join("marker").exists());
    assert_eq!(result.stdout, b"first:2\nsecond:2\n");
    let errors = String::from_utf8_lossy(&result.stderr);
    assert_eq!(errors.matches("syntax error").count(), 4, "{errors}");
    assert!(errors.contains("wbash: line 2: syntax error: arithmetic expression required"));
    assert!(
        errors.contains("wbash: line 8: syntax error: `;' unexpected"),
        "{errors}"
    );
}

#[test]
fn shell_functions_keep_arguments_return_status_and_pipeline_isolation() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"sum()
{
    total=0
    for ((index = 0; index < 3; index++)); do
        ((total += index))
    done
    printf 'sum:%s args:%s:%s:%s\n' "$total" "$#" "$1" "$2"
    return 7
    printf wrong
}
sum "two words" ""
printf 'return:%s type:%s\n' "$?" "$(type -t sum)"
isolate() { function_value=child; printf 'pipe:%s\n' "$function_value"; }
function_value=parent
isolate | cat
printf 'parent:%s\n' "$function_value"
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"sum:3 args:2:two words:\nreturn:7 type:function\npipe:child\nparent:parent\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn function_keyword_defines_functions_with_optional_parentheses() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "function greet { printf 'greet:<%s>\\n' \"$1\"; }; function salute() { greet \"$1\"; }; greet 'one two'; salute three",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"greet:<one two>\ngreet:<three>\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn function_keyword_keeps_non_identifier_names_for_export_diagnostics() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"function foo=bar { printf 'equals\n'; }; foo\=bar; export -f 'foo=bar'; printf 'status:%s\n' "$?"; function /bin/echo { printf 'function\n'; }; /bin/echo; export -f '/bin/echo'; /bin/echo"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"equals\nstatus:1\nfunction\nfunction\n");
    assert_eq!(
        output.stderr,
        b"export: foo=bar: cannot export\nexport: /bin/echo: cannot export\n"
    );
}

#[test]
fn function_redirects_are_deferred_and_survive_export() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("WBASH_TEST_SHELL", env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"destination=first
write() { printf '%s\n' "$1"; } >"$destination"
destination=second
write parent
export -f write
destination=third "$WBASH_TEST_SHELL" -c 'write child'
printf 'done\n'"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"done\n");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(!directory.path().join("first").exists());
    assert_eq!(
        fs::read(directory.path().join("second")).unwrap(),
        b"parent\n"
    );
    assert_eq!(
        fs::read(directory.path().join("third")).unwrap(),
        b"child\n"
    );
}

#[test]
fn function_stack_and_nesting_limit_follow_bash_scope() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"FUNCNAME=7
inner() { printf '%s:%s\n' "$FUNCNAME" "${FUNCNAME[1]}"; }
outer() { inner; }
outer
FUNCNEST=3
recurse() { ((count++)); recurse; }
recurse
printf 'status:%s count:%s\n' "$?" "$count""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"inner:outer\nstatus:1 count:3\n");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("maximum function nesting level exceeded (3)")
    );
}

#[test]
fn functrace_short_options_toggle_the_shell_option() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "set -T; test -o functrace; printf '<%s>\\n' \"$?\"; set +T; test -o functrace; printf '<%s>\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<0>\n<1>\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn extdebug_toggles_function_and_error_tracing() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"set -T -E; shopt -s extdebug; [[ -o functrace ]]; printf 'T:%s\n' "$?"; [[ -o errtrace ]]; printf 'E:%s\n' "$?"; shopt -u extdebug; [[ -o functrace ]]; printf 'T:%s\n' "$?"; [[ -o errtrace ]]; printf 'E:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"T:0\nE:0\nT:1\nE:1\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn err_traps_report_the_last_command_of_failed_functions() {
    let cases = [
        (
            r#"trap 'printf "E:%s:%s\n" "$?" "$BASH_COMMAND"' ERR; f(){ false; }; f; printf 'A:%s\n' "$?""#,
            b"E:1:false\nA:1\n".as_slice(),
        ),
        (
            r#"trap 'printf "E:%s:%s\n" "$?" "$BASH_COMMAND"' ERR; set -E; f(){ false; return 3; }; f; printf 'A:%s\n' "$?""#,
            b"E:1:false\nE:3:return 3\nA:3\n".as_slice(),
        ),
        (
            r#"trap 'printf "E:%s:%s\n" "$?" "$BASH_COMMAND"' ERR; set -E; f(){ false; }; g(){ f; }; g; printf 'A:%s\n' "$?""#,
            b"E:1:false\nE:1:false\nE:1:false\nA:1\n".as_slice(),
        ),
    ];
    for (source, expected) in cases {
        let result = Command::new(WBASH).args(["-c", source]).output().unwrap();
        assert!(result.status.success(), "{source}: {result:?}");
        assert_eq!(result.stdout, expected, "{source}: {result:?}");
        assert!(result.stderr.is_empty(), "{source}: {result:?}");
    }
}

#[test]
fn debug_traps_preserve_status_and_only_skip_with_extdebug() {
    let cases = [
        (
            r#"trap '(exit 2)' DEBUG; false; printf 'after:%s\n' "$?""#,
            b"after:1\n".as_slice(),
        ),
        (
            r#"trap ':' DEBUG; (exit 2); printf 'after:%s\n' "$?""#,
            b"after:2\n".as_slice(),
        ),
        (
            r#"shopt -s extdebug; trap '' DEBUG; (exit 2); printf 'after:%s\n' "$?""#,
            b"after:2\n".as_slice(),
        ),
        (
            r#"shopt -s extdebug; trap 'if [[ $BASH_COMMAND == "printf skip" ]]; then false; else :; fi' DEBUG; false; printf skip; printf 'after:%s\n' "$?""#,
            b"after:0\n".as_slice(),
        ),
        (
            r#"shopt -s extdebug; f(){ printf before; printf skip; printf unreachable; }; trap 'if [[ $BASH_COMMAND == "printf skip" ]]; then (exit 2); else :; fi' DEBUG; f; printf 'after:%s\n' "$?""#,
            b"beforeafter:2\n".as_slice(),
        ),
        (
            r#"shopt -s extdebug; f(){ printf before; printf skip; printf end; }; trap 'if [[ $BASH_COMMAND == "printf skip" ]]; then false; else :; fi' DEBUG; f; printf 'after:%s\n' "$?""#,
            b"beforeendafter:0\n".as_slice(),
        ),
    ];
    for (source, expected) in cases {
        let result = Command::new(WBASH).args(["-c", source]).output().unwrap();
        assert!(result.status.success(), "{source}: {result:?}");
        assert_eq!(result.stdout, expected, "{source}: {result:?}");
        assert!(result.stderr.is_empty(), "{source}: {result:?}");
    }
}

#[test]
fn debug_trap_return_two_skips_the_current_command() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "shopt -s extdebug; debug_exit=0; print_trap() { printf 'debug:%s\\n' \"$1\"; if [ \"$debug_exit\" -eq 2 ]; then debug_exit=0; return 2; fi; }; trap 'print_trap $LINENO' DEBUG; x=1; debug_exit=2; x=2; printf 'x=%s\\n' \"$x\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"debug:1\ndebug:1\ndebug:1\ndebug:1\nx=1\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn debug_trap_runs_for_each_arithmetic_for_expression() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"trap 'case "$BASH_COMMAND" in \(\(*\)\)) echo for-debug;; esac' DEBUG; for ((index=0; index<2; index++)); do :; done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"for-debug\nfor-debug\nfor-debug\nfor-debug\nfor-debug\nfor-debug\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn arithmetic_for_debug_return_two_skips_the_loop() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"shopt -s extdebug; skip_for() { case "$BASH_COMMAND" in \(\(index=0\)\)) return 2;; esac; }; trap skip_for DEBUG; for ((index=0; index<2; index++)); do printf body; done; printf after"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"after");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn debug_trap_reports_arithmetic_for_conditions_before_the_body() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"trap 'echo debug' DEBUG; for ((index=0; index<2; index++)); do :; done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"debug\ndebug\ndebug\ndebug\ndebug\ndebug\ndebug\ndebug\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn debug_trap_reports_the_full_for_loop_header() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"trap 'printf "D:%s:%s\n" "$BASH_COMMAND" "$?"' DEBUG; for value in one two; do printf '%s\n' "$value"; done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"D:for value in one two:0\nD:printf '%s\\n' \"$value\":0\none\nD:for value in one two:0\nD:printf '%s\\n' \"$value\":0\ntwo\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn debug_trap_does_not_report_the_while_loop_header() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"trap 'printf "D:%s:%s\n" "$BASH_COMMAND" "$?"' DEBUG; while false; do printf no; done; printf done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"D:false:0\nD:printf done:0\ndone");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn debug_trap_reports_case_header_without_the_body() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"trap 'printf "D:%s\n" "$BASH_COMMAND"' DEBUG; case value in value) printf 'yes\n';; esac; printf done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"D:case value in \nD:printf 'yes\\n'\nyes\nD:printf done\ndone"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn executing_a_directory_reports_its_script_location() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("script.sh"),
        b"./\nprintf 'status:%s' \"$?\"\n",
    )
    .unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./script.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"status:126");
    assert!(String::from_utf8_lossy(&result.stderr).contains("line 1: ./: Is a directory"));
}

#[test]
fn script_invocation_rejects_binary_content_before_parsing() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("binary"), vec![0_u8; 512]).unwrap();
    let output = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./binary")
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(126), "{output:?}");
    assert_eq!(
        output.stderr,
        b"./binary: ./binary: cannot execute binary file\n"
    );
}

#[test]
fn sourcing_binary_files_returns_bash_binary_status() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("binary"), vec![0_u8; 512]).unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", ". ./binary; printf 'status:%s' \"$?\""])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"status:126");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("./binary: cannot execute binary file")
    );
}

#[test]
fn subshells_reset_caught_traps_but_preserve_ignored_signals() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"trap 'printf parent' USR1; trap '' USR2; value=$(trap ':' EXIT; trap -p USR1); [[ -z $value ]] || exit 1; ( trap ':' EXIT; value=$(trap -p USR2); [[ -n $value ]] ) || exit 2; printf ok"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"ok");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn subshell_can_install_the_same_exit_trap_as_its_parent() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"trap 'printf E' EXIT; (trap 'printf E' EXIT; :); printf M"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"EME");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn subshell_error_traps_follow_errtrace() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"trap 'printf E' ERR; (false; :); set -E; (false; :) ; printf done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"Edone");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn debug_trap_does_not_report_subshell_or_brace_wrappers() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"trap 'printf "D:%s\n" "$BASH_COMMAND"' DEBUG; ( printf 'sub\n' ); { printf 'body\n'; }; printf done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"sub\nD:printf 'body\\n'\nbody\nD:printf done\ndone"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn debug_trap_reports_each_pipeline_stage() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"trap 'printf "D:%s\n" "$BASH_COMMAND"' DEBUG; printf 'pipe\n' | cat; printf done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"D:printf 'pipe\\n'\nD:cat\npipe\nD:printf done\ndone"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn return_trap_runs_before_sourced_script_return_without_functrace() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("return-source.sh"),
        b"printf 'source-body\\n'\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"trap 'printf "return:%s\n" "$FUNCNAME"' RETURN; f() { printf 'function-body\n'; }; f; source ./return-source.sh; printf 'after\n'"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"function-body\nsource-body\nreturn:\nafter\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn return_trap_hides_sourced_frame_inside_traced_function() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("return-source.sh"),
        b"printf 'source-body\n'\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"set -T; trap 'printf "return:%s\n" "$FUNCNAME"' RETURN; f() { source ./return-source.sh; }; f"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"source-body\nreturn:f\nreturn:f\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn return_trap_runs_after_a_function_return_and_preserves_status() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"set -T; trap 'printf "return:%s:%s\n" "$FUNCNAME" "$?"' RETURN; f() { return 7; }; f; printf 'after:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"return:f:0\nafter:7\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn return_trap_sees_a_failed_function_status() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"set -T; trap 'printf "return:%s\n" "$?"' RETURN; f() { false; }; f; printf 'after:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"return:1\nafter:1\n", "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn return_trap_source_boundary_preserves_source_status() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("return-source.sh"), b"return 7\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"trap 'printf "return:%s:%s\n" "$FUNCNAME" "$?"' RETURN; source ./return-source.sh; printf 'after:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"return::0\nafter:7\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn return_trap_sees_a_failed_sourced_script_status() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("return-source.sh"), b"false\n").unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            r#"set -T; trap 'printf "return:%s:%s\n" "$FUNCNAME" "$?"' RETURN; source ./return-source.sh; printf 'after:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"return::1\nafter:1\n", "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn return_trap_preserves_status_when_source_return_propagates_from_function() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("return-source.sh"), b"return 7\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"set -T; trap 'printf "return:%s:%s\n" "$FUNCNAME" "$?"' RETURN; f() { source ./return-source.sh; }; f; printf 'after:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"return:f:0\nreturn:f:7\nafter:7\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn err_trap_hides_the_source_frame() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("err-source.sh"),
        b"false\nprintf after-source\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"set -E; trap 'printf "err:%s:%s\n" "$?" "$FUNCNAME"' ERR; source ./err-source.sh; printf 'after:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"err:1:\nafter-sourceafter:0\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn return_trap_actions_do_not_reenter_debug_traps() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"trap 'printf "return:%s\n" "$FUNCNAME"' RETURN; trap 'printf "debug:%s\n" "$BASH_COMMAND"' DEBUG; f() { :; }; declare -ft f; f"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.contains("return:f\n"), "{stdout}");
    assert!(
        !stdout.contains("debug:printf \"return:%s\\n\""),
        "{stdout}"
    );
}

#[test]
fn debug_trap_actions_do_not_trigger_return_traps() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"shopt -s extdebug; debug_action() { printf 'D\n'; }; return_action() { printf 'R\n'; }; trap 'debug_action' DEBUG; trap 'return_action' RETURN; f() { :; }; declare -ft f; f"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"D\nD\nD\nD\nD\nD\nD\nD\nR\n", "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn command_string_runs_exit_trap_and_preserves_or_overrides_status() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"trap 'printf "X:%s\n" "$?"' EXIT; false; printf 'body:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"body:1\nX:0\n", "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");

    let result = Command::new(WBASH)
        .args(["-c", r#"trap 'printf "X:%s\n" "$?"; exit 5' EXIT; exit 0"#])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(5), "{result:?}");
    assert_eq!(result.stdout, b"X:0\n", "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn exit_trap_remains_installed_while_it_runs() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"trap 'if [[ -n $(trap -p EXIT) ]]; then printf "installed\n"; else printf "missing\n"; fi' EXIT; exit 7"#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(7), "{result:?}");
    assert_eq!(result.stdout, b"installed\n", "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn extdebug_enables_return_tracing_until_functrace_is_disabled() {
    let output = Command::new(WBASH)
        .args([
            "-c",
            r#"shopt -s extdebug; trap 'printf "return:%s\n" "$FUNCNAME"' RETURN; f() { :; }; f; set +T; f"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"return:f\n", "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn caller_reports_nested_function_frames_and_source_arrays() {
    let directory = TestDirectory::new();
    let script = directory.path().join("caller-stack.sh");
    fs::write(
        &script,
        b"outer() { inner; }\ninner() { caller; caller 1; printf '%s|%s|%s|%s\n' \"${FUNCNAME[0]}\" \"${FUNCNAME[1]}\" \"${BASH_SOURCE[0]}\" \"${BASH_LINENO[0]}\"; }\nouter\n",
    )
    .unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./caller-stack.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"1 ./caller-stack.sh\n4 outer ./caller-stack.sh\ninner|outer|./caller-stack.sh|1\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn caller_distinguishes_implicit_and_explicit_zero_frames() {
    let output = Command::new(WBASH)
        .args(["-c", "f() { caller; caller 0; }; f"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"1 wbash\n1 f wbash\n", "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn source_contexts_extend_function_source_and_line_arrays() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("child.sh"),
        b"inner() { printf 'source:%s:%s:%s:%s:%s:%s\\n' \"${FUNCNAME[0]}\" \"${FUNCNAME[1]}\" \"${BASH_SOURCE[0]}\" \"${BASH_SOURCE[1]}\" \"${BASH_LINENO[0]}\" \"${BASH_LINENO[1]}\"; }; inner\n",
    )
    .unwrap();
    fs::write(directory.path().join("main.sh"), b"source ./child.sh\n").unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./main.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"source:inner:source:./child.sh:./main.sh:1:1\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn source_body_reports_current_and_caller_sources() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("child.sh"),
        b"printf 'source-body:%s:%s\n' \"${BASH_SOURCE[0]}\" \"${BASH_SOURCE[1]}\"\n",
    )
    .unwrap();
    fs::write(directory.path().join("main.sh"), b"source ./child.sh\n").unwrap();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./main.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"source-body:./child.sh:./main.sh\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn function_recursion_can_grow_beyond_a_fixed_stack_depth() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "depth=0; descend() { ((depth++)); if ((depth < 600)); then descend; fi; }; descend; printf '%s\\n' \"$depth\"",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"600\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn function_keyword_accepts_an_if_compound_body() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "function choose if [ \"$1\" = yes ]; then printf 'yes\\n'; else printf 'no\\n'; fi; choose yes; choose no",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"yes\nno\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn brace_group_runs_in_the_current_shell_and_accepts_redirection() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "value=before; { value=inside; printf 'group\\n'; } >group-output; printf 'parent:<%s>\\n' \"$value\"; cat group-output",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"parent:<inside>\ngroup\n");
    assert!(result.stderr.is_empty());
    assert_eq!(
        fs::read(directory.path().join("group-output")).unwrap(),
        b"group\n"
    );
}

#[test]
fn background_commands_expose_the_last_pid_and_wait_for_completion() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "printf 'background\\n' >background-output &\nprintf 'started:%s\\n' \"$?\"\npid=$!\nwait \"$pid\"\nprintf 'waited:%s\\n' \"$?\"\ncat background-output",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"started:0\nwaited:0\nbackground\n");
    assert!(result.stderr.is_empty());
}

#[test]
fn jobs_lists_background_commands_until_they_are_waited() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "printf 'background\\n' >background-output &\njobs\nwait",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.contains("[1]+ "), "{stdout:?}");
    assert!(stdout.contains("background-output"), "{stdout:?}");
    assert!(result.stderr.is_empty());
}

#[test]
fn disown_h_keeps_the_job_registered() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "sleep 3 &\ndisown -h %1\njobs -p >jobs\npid=$!\nkill -TERM $pid\nwait $pid || true",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(
        !fs::read_to_string(directory.path().join("jobs"))
            .unwrap()
            .trim()
            .is_empty()
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn kill_negative_pid_signals_a_managed_job_group() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "sleep 3 &\npid=$!\nkill -- -$pid\nprintf 'kill:%s\\n' \"$?\"\nwait $pid\nprintf 'wait:%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"kill:0\nwait:143\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn kill_negative_pid_signals_all_members_of_a_managed_job_group() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"
{
    trap 'printf trapped >leader-trap' USR1
    sleep 3 &
    child=$!
    printf '%s' "$child" >child-pid
    wait "$child"
    printf 'wait:%s\n' "$?" >leader-result
} &
leader=$!
for ((attempt=0; attempt<100; attempt++)); do
    [[ -f child-pid ]] && break
    sleep 0.05
done
[[ -f child-pid ]] || exit 90
read -r child <child-pid
kill -USR1 -- -"$leader" || exit 91
wait "$leader"
printf 'leader:%s\n' "$?" >wait-result
kill -0 "$child" 2>/dev/null
printf 'child:%s\n' "$?" >child-result
cat leader-trap leader-result wait-result child-result
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"trappedwait:138\nleader:0\nchild:1\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn kill_jobspec_signals_all_members_of_a_managed_job_group() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"
{
    trap 'printf trapped >leader-trap' USR1
    sleep 3 &
    child=$!
    printf '%s' "$child" >child-pid
    wait "$child"
    printf 'wait:%s\n' "$?" >leader-result
} &
leader=$!
for ((attempt=0; attempt<100; attempt++)); do
    [[ -f child-pid ]] && break
    sleep 0.05
done
[[ -f child-pid ]] || exit 90
read -r child <child-pid
kill -USR1 %1 || exit 91
wait "$leader"
printf 'leader:%s\n' "$?" >wait-result
kill -0 "$child" 2>/dev/null
printf 'child:%s\n' "$?" >child-result
cat leader-trap leader-result wait-result child-result
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"trappedwait:138\nleader:0\nchild:1\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
#[cfg(windows)]
fn shell_can_stop_itself_and_be_continued_externally() {
    assert_shell_stops_and_resumes(
        "printf 'ready\\n'; kill -STOP $$; printf 'resumed\\n'",
        false,
    );
}

#[test]
#[cfg(windows)]
fn suspend_builtin_stops_and_resumes_the_shell() {
    assert_shell_stops_and_resumes("printf 'ready\\n'; suspend; printf 'resumed\\n'", false);
    assert_shell_stops_and_resumes("printf 'ready\\n'; suspend -f; printf 'resumed\\n'", true);
}

#[test]
#[cfg(windows)]
fn login_shell_logout_uses_the_same_login_state_as_suspend() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-l",
            "-c",
            "shopt -q login_shell || exit 90; logout; printf unreachable",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(result.stdout.is_empty(), "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
#[cfg(windows)]
fn suspend_requires_force_in_a_login_shell() {
    use std::time::{Duration, Instant};

    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-l", "-c", "suspend"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("login shell unexpectedly suspended");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(result.stderr, b"suspend: cannot suspend a login shell\n");
}

#[cfg(windows)]
fn assert_shell_stops_and_resumes(script: &str, login: bool) {
    use std::io::{BufRead, BufReader, Read};
    use std::time::{Duration, Instant};

    let mut arguments = Vec::new();
    if login {
        arguments.push("-l");
    }
    arguments.extend(["-c", script]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    reader.read_line(&mut ready).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        child.try_wait().unwrap().is_none(),
        "shell exited before continuation"
    );
    let resumed = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", &format!("kill -CONT {}", child.id())])
        .output()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if !resumed.status.success() || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("shell did not resume: {resumed:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut remaining = String::new();
    reader.read_to_string(&mut remaining).unwrap();
    assert!(resumed.status.success(), "{resumed:?}");
    assert!(status.success());
    assert_eq!(ready, "ready\n");
    assert_eq!(remaining, "resumed\n");
}

#[test]
#[cfg(windows)]
fn kill_stop_and_cont_resume_a_non_job_pid() {
    use std::io::{BufRead, BufReader};
    use std::time::Duration;

    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "printf 'ready\\n'; read value; printf 'done:%s\\n' \"$value\"",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    reader.read_line(&mut ready).unwrap();
    let pid = child.id().to_string();
    let signal = |name: &str| {
        Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", &format!("kill -{name} {pid}")])
            .output()
            .unwrap()
    };
    let stopped = signal("STOP");
    if !stopped.status.success() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("{stopped:?}");
    }
    child.stdin.as_mut().unwrap().write_all(b"value\n").unwrap();
    drop(child.stdin.take());
    std::thread::sleep(Duration::from_millis(200));
    let exited_while_stopped = child.try_wait().unwrap().is_some();
    let resumed = signal("CONT");
    if !resumed.status.success() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    let mut remaining = String::new();
    std::io::Read::read_to_string(&mut reader, &mut remaining).unwrap();
    assert_eq!(ready, "ready\n");
    assert!(!exited_while_stopped);
    assert!(resumed.status.success(), "{resumed:?}");
    assert!(status.success());
    assert_eq!(remaining, "done:value\n");
}

#[test]
fn job_specification_substrings_are_case_sensitive() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "UpperMarker() { sleep 1; }; UpperMarker &\nkill -0 %?uppermarker 2>/dev/null\nprintf 'lower:%s\\n' \"$?\"\nkill -0 %?UpperMarker\nprintf 'exact:%s\\n' \"$?\"\nwait %1",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"lower:1\nexact:0\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn job_specs_are_shared_by_jobs_kill_and_wait() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "sleep 2.1 &\nfirst=$!\nsleep 2.2 &\nsecond=$!\njobs -p %1 %2\nprintf '%s\\n%s\\n' \"$first\" \"$second\"\nkill -0 %?2.1\nprintf 'unique:%s\\n' \"$?\"\nkill -0 %sleep 2>/dev/null\nprintf 'ambiguous:%s\\n' \"$?\"\nkill -0 %-\nprintf 'previous:%s\\n' \"$?\"\nwait %1\nprintf 'first:%s\\n' \"$?\"\nwait %2\nprintf 'second:%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let stdout = std::str::from_utf8(&result.stdout).unwrap();
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines.len(), 9, "{stdout:?}");
    assert_eq!(lines[0], lines[2]);
    assert_eq!(lines[1], lines[3]);
    assert_eq!(
        &lines[4..],
        [
            "unique:0",
            "ambiguous:1",
            "previous:0",
            "first:0",
            "second:0"
        ]
        .as_slice()
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn wait_returns_job_status_and_wait_without_ids_returns_success() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "(sleep 0.1; exit 7) &\nwait %1\nprintf 'job:%s\\n' \"$?\"\n(exit 9) &\nwait\nprintf 'all:%s\\n' \"$?\"\nwait -n\nprintf 'none:%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"job:7\nall:0\nnone:127\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn wait_n_returns_the_first_completed_job_after_listing() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "(sleep 2; exit 4) &\n(sleep 0.1; exit 7) &\njobs -r >/dev/null\nwait -n\nprintf 'next:%s\\n' \"$?\"\nwait %1\nprintf 'remaining:%s\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"next:7\nremaining:4\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn wait_n_only_considers_explicit_job_targets() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "(sleep 0.05; exit 3) &\n(sleep 0.2; exit 4) & slow=$!\n(sleep 0.3; exit 5) & fast=$!\nwait -n \"$slow\" \"$fast\"\nprintf 'selected:%s\\n' \"$?\"\nwait \"$slow\" \"$fast\" || true",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"selected:4\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn wait_n_returns_the_stop_status_for_an_explicit_stopped_job() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "(sleep 0.3; exit 7) &\nkill -STOP %1\nwait -n %1\nprintf 'stopped:%s\\n' \"$?\"\nkill -CONT %1\nwait %1 || true",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"stopped:147\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn wait_n_without_running_jobs_does_not_block_on_a_stopped_job() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "(sleep 0.1; exit 7) &\nkill -STOP %1\nwait -n\nprintf 'empty:%s\\n' \"$?\"\nkill -CONT %1\nwait %1 || true",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"empty:127\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn wait_n_without_targets_ignores_stopped_jobs() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "(sleep 0.3; exit 7) &\nkill -STOP %1\n(sleep 0.05; exit 4) &\nwait -n\nprintf 'completed:%s\\n' \"$?\"\nkill -CONT %1\nwait %1 || true",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"completed:4\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn wait_n_returns_the_stop_status_for_an_explicit_stopped_pid() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "(sleep 0.3; exit 7) &\npid=$!\nkill -STOP $pid\nwait -n $pid\nprintf 'stopped-pid:%s\\n' \"$?\"\nkill -CONT $pid\nwait $pid || true",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"stopped-pid:147\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn jobs_x_replaces_job_specs_and_wait_caches_pid_status() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "(sleep 0.1; exit 7) &\npid=$!\njobs -x printf '%s\\n' %1\nprintf '%s\\n' \"$pid\"\nwait \"$pid\"\nwait \"$pid\"\nprintf 'cached:%s\\n' \"$?\"\n(exit 0) &\njobs -p %1 >/dev/null\nwait",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let stdout = std::str::from_utf8(&result.stdout).unwrap();
    let lines: Vec<_> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{stdout:?}");
    assert_eq!(lines[0], lines[1]);
    assert_eq!(lines[2], "cached:7");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn self_signals_run_traps_and_preserve_the_previous_status() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "trap 'printf \"caught:%s\\n\" \"$?\"' USR1\nfalse\nkill -USR1 $$\nprintf 'after:%s\\n' \"$?\"\ntrap '' USR1\nkill -USR1 $$\nprintf 'ignored:%s\\n' \"$?\"\ntrap - USR1\nkill -USR1 $$\nprintf 'unreachable\\n'",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(138), "{result:?}");
    assert_eq!(result.stdout, b"caught:0\nafter:0\nignored:0\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn stopped_jobs_can_be_listed_resumed_and_foregrounded() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"
{ sleep 0.3; printf completed >finished; exit 7; } &
kill -STOP %1 || exit 90
jobs -s >stopped
jobs -r >running
wait %1
printf 'stopped:%s\n' "$?"
sleep 0.5
[[ ! -f finished ]] || exit 91
bg %1 >resumed || exit 92
kill -STOP %1 || exit 93
kill -CONT %1 || exit 94
fg %1 >foreground
printf 'foreground:%s\n' "$?"
kill -CONT $$
printf 'continue-self:%s\n' "$?"
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"stopped:147\nforeground:7\ncontinue-self:0\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
    let stopped = fs::read_to_string(directory.path().join("stopped")).unwrap();
    assert!(stopped.contains("Stopped"), "{stopped:?}");
    assert!(
        fs::read(directory.path().join("running"))
            .unwrap()
            .is_empty()
    );
    assert!(
        fs::read_to_string(directory.path().join("resumed"))
            .unwrap()
            .contains('&')
    );
    assert_eq!(
        fs::read(directory.path().join("finished")).unwrap(),
        b"completed"
    );
}

#[test]
fn foregrounding_and_terminating_stopped_jobs_preserves_wait_status() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"
(sleep 0.1; exit 4) &
kill -STOP %1 || exit 90
wait
printf 'all:%s\n' "$?"
fg >foreground
printf 'fg:%s\n' "$?"
(sleep 3; exit 5) &
kill -STOP %1 || exit 91
kill -KILL %1 || exit 92
wait %1
printf 'killed:%s\n' "$?"
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"all:0\nfg:4\nkilled:137\n");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert!(
        fs::read_to_string(directory.path().join("foreground"))
            .unwrap()
            .contains("sleep")
    );
}

#[test]
fn trapped_signal_interrupts_wait_in_a_background_shell() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"
{
    trap 'printf "caught:%s" "$?" >caught' USR1
    sleep 3 &
    child=$!
    printf ready >ready
    wait "$child"
    printf '%s' "$?" >wait-status
    wait "$child"
    exit 7
} &
for ((attempt=0; attempt<100; attempt++)); do
    [[ -f ready ]] && break
    sleep 0.05
done
[[ -f ready ]] || exit 90
kill -USR1 %1 || exit 91
wait %1
printf 'job:%s\n' "$?"
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"job:7\n");
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        fs::read(directory.path().join("caught")).unwrap(),
        b"caught:138"
    );
    assert_eq!(
        fs::read(directory.path().join("wait-status")).unwrap(),
        b"138"
    );
}

#[test]
fn chld_trap_follows_job_control_mode() {
    let cases = [
        (
            "trap 'printf C' CHLD; ( : ); value=$(printf x); printf '%s' \"$value\"",
            b"x".as_slice(),
        ),
        (
            "trap 'printf C' CHLD; (exit 7) & pid=$!; wait \"$pid\"; printf 'W:%s' \"$?\"",
            b"W:7".as_slice(),
        ),
        (
            "trap 'printf C' CHLD; set -m; ( : ); set +m; ( : ); printf done",
            b"Cdone".as_slice(),
        ),
    ];
    for (source, expected) in cases {
        let result = Command::new(WBASH).args(["-c", source]).output().unwrap();
        assert!(result.status.success(), "{source}: {result:?}");
        assert_eq!(result.stdout, expected, "{source}: {result:?}");
        assert!(result.stderr.is_empty(), "{source}: {result:?}");
    }
}

#[test]
fn subshell_chld_trap_runs_for_its_own_children() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"(set -m; trap 'printf C' CHLD; value=$(printf x); printf '%s' "$value")"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"Cx");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn chld_trap_runs_when_a_background_job_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "set -m\ntrap 'printf caught > chld' CHLD\n(sleep 0.05) &\nsleep 0.2\ntest -f chld\ncat chld",
        ])
        .env_remove("BASH_ENV")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"caught");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn chld_trap_runs_once_for_each_completed_background_job() {
    let directory = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"set -m
trap 'printf "chld:%s\n" "$?" >>chld' CHLD
(sleep 0.05) &
(sleep 0.10) &
(sleep 0.15) &
sleep 0.3
cat chld"#,
        ])
        .env_remove("BASH_ENV")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"chld:0\nchld:0\nchld:0\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn chld_trap_does_not_retrigger_for_its_own_foreground_children() {
    let binary = env!("CARGO_BIN_EXE_wbash").replace('\\', "/");
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .env("WBASH_PROBE", binary)
        .env_remove("BASH_ENV")
        .args([
            "-c",
            r#"set -m; trap '"$WBASH_PROBE" -c :; printf C' CHLD; "$WBASH_PROBE" -c :; :; :; printf done"#,
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"Cdone");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn chld_trap_runs_for_each_foreground_child_process() {
    let binary = env!("CARGO_BIN_EXE_wbash").replace('\\', "/");
    let directory = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            &format!("set -m\ntrap 'printf chld' CHLD\n'{binary}' -c :\n'{binary}' -c :"),
        ])
        .env_remove("BASH_ENV")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"chldchld");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn chld_trap_runs_after_command_substitution_child_exits() {
    let directory = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "set -m\ntrap 'printf chld' CHLD\nvalue=$(printf x)\nprintf 'value:%s' \"$value\"",
        ])
        .env_remove("BASH_ENV")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"chldvalue:x");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn ignored_chld_trap_does_not_run_for_foreground_child_processes() {
    let directory = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", "trap '' CHLD\nprintf done"])
        .env_remove("BASH_ENV")
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"done");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn terminating_a_job_stops_its_descendants_without_stopping_other_jobs() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"
{
    sleep 3 &
    printf '%s' "$!" >child-pid
    wait
} &
(sleep 0.2; exit 9) &
for ((attempt=0; attempt<100; attempt++)); do
    [[ -f child-pid ]] && break
    sleep 0.05
done
[[ -f child-pid ]] || exit 90
read -r child <child-pid
kill -TERM %1 || exit 91
wait %1
printf 'terminated:%s\n' "$?"
kill -0 "$child" 2>/dev/null
printf 'child:%s\n' "$?"
wait %2
printf 'other:%s\n' "$?"
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"terminated:143\nchild:1\nother:9\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn test_and_bracket_read_current_shell_options_and_variables() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"set +o allexport; test -o allexport; printf '%s\n' "$?"; set -o allexport; [ -o allexport ]; printf '%s\n' "$?"; unset absent; test -v absent; printf '%s\n' "$?"; present=; [ -v present ]; printf '%s\n' "$?"; values[3]=item; test -v 'values[3]'; printf '%s\n' "$?"; test -v 'values[2]'; printf '%s\n' "$?"; declare -n reference=present; test -R reference; printf '%s\n' "$?"; [[ -o allexport ]]; printf '%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"1\n0\n1\n0\n0\n1\n0\n0\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn test_diagnostics_in_scripts_use_builtin_names() {
    let directory = TestDirectory::new();
    let script = directory.path().join("diagnostics.sh");
    fs::write(&script, "test invalid -eq 3\n[\nexit status\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .arg(&script)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "test: invalid: integer expression expected\n[: missing `]'\n{}: line 3: exit: status: numeric argument required\n",
            script.display()
        )
    );
}

#[test]
fn nounset_subshell_keeps_script_location_for_braced_positionals() {
    let directory = TestDirectory::new();
    let script = directory.path().join("positional-sub.sh");
    fs::write(&script, "set -u\n( printf '<%s>\\n' \"${7}\" )\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .arg(&script)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        output.stderr,
        format!("{}: line 2: 7: unbound variable\n", script.display()).as_bytes()
    );
}

#[test]
fn posix_special_builtin_redirection_failure_exits() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "exec 9<missing-file || printf 'continued\\n'; set -o posix; exec 9<missing-file || printf 'continued\\n'",
        ])
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"continued\n");
}

#[test]
fn alias_diagnostics_in_scripts_include_location() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("aliases.sh"),
        "alias -x\nunalias missing\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("./aliases.sh")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        output.stderr,
        b"./aliases.sh: line 1: alias: -x: invalid option\n\
alias: usage: alias [-p] [name[=value] ... ]\n\
./aliases.sh: line 2: unalias: missing: not found\n"
    );
}

#[test]
fn shell_identity_matches_windows_token_projection() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"printf '%s:%s:%s\n' "$UID" "$EUID" "${GROUPS[0]}"; id -u; id -g"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = std::str::from_utf8(&output.stdout).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert_eq!(lines[0], format!("{}:{}:{}", lines[1], lines[1], lines[2]));
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn input_redirection_to_directory_reports_permission_denied() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["-c", "cat < ."])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stderr, b"wbash: .: Permission denied\n");
}

#[test]
fn device_descriptors_follow_shell_redirections() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"exec 3>data; test -w /dev/fd/3; printf '%s ' "$?"; test -r /dev/fd/3; printf '%s ' "$?"
printf 'first' >&3; printf ' second' > /dev/fd/3; exec 3>&-
test -e /dev/fd/3; printf '%s\n' "$?"; cat < /dev/stdin"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"0 1 1\n");
    assert_eq!(
        fs::read(directory.path().join("data")).unwrap(),
        b"first second"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn dynamic_fd_redirection_persists_until_explicit_close() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"exec {fd}>dynamic
printf 'allocated:%s\n' "$fd"
printf 'payload' >&$fd
test -e "/dev/fd/$fd"; printf 'open:%s\n' "$?"
exec {fd}>&-
test -e "/dev/fd/$fd"; printf 'closed:%s\n' "$?"
"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"allocated:10\nopen:0\nclosed:1\n");
    assert_eq!(
        fs::read(directory.path().join("dynamic")).unwrap(),
        b"payload"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn varredir_close_reclaims_dynamic_fd_after_the_command() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"shopt -s varredir_close
exec {fd}>dynamic
printf 'allocated:%s\n' "$fd"
test -e "/dev/fd/$fd"; printf 'open:%s\n' "$?"
"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"allocated:10\nopen:1\n");
    assert!(
        fs::read(directory.path().join("dynamic"))
            .unwrap()
            .is_empty()
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn dynamic_fd_is_inherited_by_a_nested_wbash() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("WBASH_TEST_SHELL", env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"exec {fd}>dynamic
"$WBASH_TEST_SHELL" -c 'printf child >&$1' child "$fd"
exec {fd}>&-
"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        fs::read(directory.path().join("dynamic")).unwrap(),
        b"child"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn test_variable_and_file_flags_follow_shell_and_windows_state() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("file"), b"content").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            r#"values[3]=present; declare -A mapping; mapping[key]=value
declare -n element='values[3]'; declare -n empty
for name in 'values[3]' 'values[2]' 'values[@]' 'mapping[key]' 'mapping[missing]' element; do
  test -v "$name"; printf '%s ' "$?"
done
test -R element; printf '%s ' "$?"; test -R empty; printf '%s\n' "$?"
for flag in -b -g -k -S -u -N; do test "$flag" missing; printf '%s ' "$?"; done
test -c /dev/null; printf '%s ' "$?"; test -p file; printf '%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"0 1 0 0 1 0 0 1\n1 1 1 1 1 1 0 1\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn exported_functions_are_inherited_updated_and_removed() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .env("WBASH_TEST_SHELL", env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"greet() { printf 'first\n'; }; foo-a() { printf 'hyphen\n'; }
export -f greet foo-a
"$WBASH_TEST_SHELL" -c 'greet; foo-a'
greet() { printf 'updated\n'; }; "$WBASH_TEST_SHELL" -c 'greet'
export -nf greet; "$WBASH_TEST_SHELL" -c 'type -t greet' || printf 'unexported\n'
unset -f foo-a; "$WBASH_TEST_SHELL" -c 'type -t foo-a' || printf 'removed\n'
declare -fx greet; "$WBASH_TEST_SHELL" -c 'greet'"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"first\nhyphen\nupdated\nunexported\nremoved\nupdated\n"
    );
}

#[test]
fn imported_function_environment_never_executes_trailing_commands() {
    let directory = TestDirectory::new();
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("BASH_FUNC_valid%%", "() { printf 'valid\\n'; }")
        .env("BASH_FUNC_invalid%%", "() { :; }; printf unsafe > marker")
        .args(["-c", "valid; type -t invalid || printf 'rejected\\n'"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"valid\nrejected\n");
    assert!(!directory.path().join("marker").exists());
}

#[test]
fn exported_functions_preserve_heredocs_in_child_shells() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .env("WBASH_TEST_SHELL", env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"render() {
cat <<'END'
}
literal $value
END
}
export -f render
"$WBASH_TEST_SHELL" -c render"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"}\nliteral $value\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn conditional_regex_captures_quotes_and_statuses() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"[[ abc123 =~ ([a-z]+)([0-9]+) ]]; printf '%s:%s:%s\n' "${BASH_REMATCH[0]}" "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"; [[ 'a.b' =~ "a.b" ]]; printf 'quoted:%s\n' "$?"; [[ axb =~ "a.b" ]]; printf 'literal:%s\n' "$?"; [[ x =~ [ ]]; printf 'invalid:%s\n' "$?"; [[ xyz =~ (abc) ]]; printf 'miss:%s:%s\n' "$?" "${#BASH_REMATCH[@]}"; shopt -s nocasematch; [[ ABC =~ (abc) ]]; printf 'case:%s:%s\n' "$?" "${BASH_REMATCH[1]}"; [[ ABC == a* ]]; printf 'glob:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"abc123:abc:123\nquoted:0\nliteral:1\ninvalid:2\nmiss:1:0\ncase:0:ABC\nglob:0\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn conditional_arithmetic_and_skipped_substitutions_follow_bash() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"unset missing; [[ 7 -gt $missing ]]; printf 'empty:%s\n' "$?"; value=4+3; [[ $value -eq 7 ]]; printf 'expression:%s\n' "$?"; [[ -n yes || x -ef ${H*} ]]; printf 'skipped:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"empty:0\nexpression:0\nskipped:0\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn conditional_patterns_handle_quoted_expansions_and_collating_elements() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"value=ABC; [[ "${value,,}" == a* ]]; printf 'quoted:%s\n' "$?"; [[ abc == @(abc|def) ]]; printf 'extended:%s\n' "$?"; [[ dog =~ ([[.d.][.D.]])o(.) ]]; printf 'collation:%s:%s:%s\n' "$?" "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"; [[ dog =~ [[=d=]].. ]]; printf 'equivalence:%s\n' "$?""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"quoted:0\nextended:0\ncollation:0:d:g\nequivalence:0\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn double_bracket_conditionals_match_patterns_regex_files_and_boolean_logic() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "value='two words'; pattern='two*'; if [[ $value == two* && 8 -gt 2 ]]; then printf 'pattern\\n'; fi; if [[ $value == $pattern ]]; then printf 'variable-pattern\\n'; fi; if [[ 'abc123' =~ ^abc[0-9]+$ ]]; then printf 'regex\\n'; fi; if [[ -e README.md && ! -e absent-file ]]; then printf 'file\\n'; fi; if [[ no == yes || yes == yes && -n \"$value\" ]]; then printf 'logic\\n'; fi; if [[ $value == 'two*' ]]; then printf 'quoted-wildcard-wrong\\n'; fi; empty=''; unset missing; array[3]=three; if [[ -v empty ]]; then printf 'empty-set\\n'; else printf 'empty-unset\\n'; fi; if [[ -v missing ]]; then printf 'missing-set\\n'; else printf 'missing-unset\\n'; fi; if [[ -v array ]]; then printf 'array-set\\n'; else printf 'array-unset\\n'; fi; if [[ -v array[3] ]]; then printf 'array3-set\\n'; else printf 'array3-unset\\n'; fi; if [[ -v array[4] ]]; then printf 'array4-set\\n'; else printf 'array4-unset\\n'; fi; if [[ -v WBASH_COND_PRESENT ]]; then printf 'environment-set\\n'; fi; if [[ ( no == yes || yes == yes ) && ! ( no == yes ) ]]; then printf 'grouping\\n'; fi",
        ])
        .env("WBASH_COND_PRESENT", "yes")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"pattern\nvariable-pattern\nregex\nfile\nlogic\nempty-set\nmissing-unset\narray-unset\narray3-set\narray4-unset\nenvironment-set\ngrouping\n"
    );
    assert!(result.stderr.is_empty());
}

#[test]
fn indirect_parameter_expansion_resolves_scalar_array_and_positional_targets() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "scalar_target='two words'; scalar_name=scalar_target; printf 'quoted:<%s>\\n' \"${!scalar_name}\"; printf 'split:<%s>\\n' ${!scalar_name}; environment_name=WBASH_INDIRECT_ENV; printf 'environment:<%s>\\n' \"${!environment_name}\"; array_name='values[3]'; values[3]='array item'; printf 'array:<%s>\\n' \"${!array_name}\"; positional_name=1; set -- first second; printf 'positional:<%s>\\n' \"${!positional_name}\"; unset missing; missing_name=missing; printf 'unset:<%s>\\n' \"${!missing_name}\"; bar=one; foo=bar; typeset -n foo; printf 'nameref-index:<%s>\\n' \"${!foo[0]}\"",
        ])
        .env("WBASH_INDIRECT_ENV", "via environment")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"quoted:<two words>\nsplit:<two>\nsplit:<words>\nenvironment:<via environment>\narray:<array item>\npositional:<first>\nunset:<>\nnameref-index:<>\n"
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn indirect_parameter_expansion_preserves_array_at_and_star_semantics() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"arrayA=(A B C); xx='arrayA[*]'; arrayB=( ${!xx} ); printf 'case05:%s:%s:%s:%s\n' "${#arrayB[@]}" "${arrayB[0]}" "${arrayB[1]}" "${arrayB[2]}"; arrayB=( "${!xx}" ); printf 'case06:%s:%s\n' "${#arrayB[@]}" "${arrayB[0]}"; xx='arrayA[@]'; arrayB=( ${!xx} ); printf 'case07:%s:%s:%s:%s\n' "${#arrayB[@]}" "${arrayB[0]}" "${arrayB[1]}" "${arrayB[2]}"; arrayB=( "${!xx}" ); printf 'case08:%s:%s:%s:%s\n' "${#arrayB[@]}" "${arrayB[0]}" "${arrayB[1]}" "${arrayB[2]}""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"case05:3:A:B:C\ncase06:1:A B C\ncase07:3:A:B:C\ncase08:3:A:B:C\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn indirect_parameter_expansion_preserves_positional_at_and_star_semantics() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"set -- a 'b c' d; foo=@; printf 'at:<%s>\n' ${!foo}; printf 'quoted-at:<%s>\n' "${!foo}"; foo=*; printf 'quoted-star:<%s>\n' "${!foo}""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"at:<a>\nat:<b>\nat:<c>\nat:<d>\nquoted-at:<a>\nquoted-at:<b c>\nquoted-at:<d>\nquoted-star:<a b c d>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn positional_parameter_default_assignment_reports_bash_diagnostic() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", r#"printf '%s\n' ${6="arg6"}"#])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("$6: cannot assign in this way"),
        "{output:?}"
    );
}

#[test]
fn indirect_default_expansion_and_nameref_declaration_preserve_bash_syntax() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"unset foo; printf '<%s>\n' "${!foo-unset}"; zero=0; x[0]=value; declare -n ref='x[$zero]'; declare -p ref"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"<unset>\ndeclare -n ref=\"x[\\$zero]\"\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn indirect_special_parameter_defaults_and_prefix_names_match_bash_rules() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"z=default; set a b c d e; a=; printf 'count-target:<%s>\n' "${!#}"; printf 'null-default:<%s>\n' "${!1:-$z}"; printf 'set-default:<%s>\n' "${!1-$z}"; _QONE=one; printf 'names:<%s>\n' "${!_Q*}"; printf 'invalid:<%s>\n' "${!_Q* }""#,
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.stdout,
        b"count-target:<e>\nnull-default:<default>\nset-default:<>\nnames:<_QONE>\n"
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("bad substitution"));
}

#[test]
fn special_parameter_default_expansion_is_not_mistaken_for_indirection() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", r#"echo ${!-posparams}; echo ${!?} >/dev/null"#])
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"posparams\n");
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("!: parameter not set"));
}

#[test]
fn temporary_assignment_updates_nameref_target_for_eval() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"foo=one; declare -n ref=foo; foo=two eval 'printf "<%s>\n" "$ref"'; printf 'after:<%s>\n' "$foo""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"<two>\nafter:<one>\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn function_keyword_compound_body_keeps_alias_source_offsets() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "shopt -s expand_aliases\nalias long=':'\nfunction run if true; then long; fi\nprintf 'done\\n'",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"done\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn function_keyword_accepts_nested_loop_arithmetic_and_subshell_bodies() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "function render case \"$1\" in go) for value in one two; do printf '<%s>' \"$value\"; done;; *) printf other;; esac; function setvalue ((WBASH_FUNCTION_ARITH=7)); function separate() (printf 'sub:<%s>\\n' \"$1\"); render go; render stop; printf '\\n'; setvalue; printf 'arith:<%s>\\n' \"$WBASH_FUNCTION_ARITH\"; separate argument",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<one><two>other\narith:<7>\nsub:<argument>\n"
    );
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn arithmetic_commands_evaluate_assignments_and_return_truth_status() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"count=0
(( count = 2 + (3 * 4) ))
printf 'set:%s:%s\n' "$count" "$?"
(( count++ ))
printf 'increment:%s:%s\n' "$count" "$?"
(( count = 0 ))
printf 'zero:%s:%s\n' "$count" "$?"
if (( count == 0 )); then printf 'if\n'; fi
(( count = count + 6 )) && printf 'and:%s\n' "$count"
! (( count != 0 )) || printf 'inverted:%s\n' "$count"
(( count = ${1} + $(printf 2) ))
printf 'expanded:%s\n' "$count"
(( count = 90 )) | cat
printf 'isolated:%s\n' "$count"
"#,
            "arithmetic",
            "5",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"set:14:0\nincrement:15:0\nzero:0:1\nif\nand:6\ninverted:6\nexpanded:7\nisolated:7\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn let_evaluates_arithmetic_operands_and_returns_the_last_value_status() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"count=2
let 'count += 3'
printf 'value:%s status:%s\n' "$count" "$?"
let 'count = 0'
printf 'zero:%s status:%s\n' "$count" "$?"
let 'count = 4' 'count - 1'
printf 'last:%s status:%s\n' "$count" "$?"
let 'count++' | cat
printf 'pipeline:%s\n' "$count"
type -t let"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"value:5 status:0\nzero:0 status:1\nlast:4 status:0\npipeline:4\nbuiltin\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn arithmetic_expansion_updates_shell_variables_and_case_patterns() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"count=2
expression='1+2'
printf '<%s>\n' "$((count++))" "$count" "$((++count + 2**3**2))" "$count"
printf '<%s>\n' "$((expression * 3))" "$(($expression * 3))" "$(( ${1} + $(printf 5) ))" "$(( "1 + 2" * 3 ))"
printf '<%s>\n' "$((0 && 1/0))" "$((1 ? 64#_ : (count=99)))" "$count" "$((0x7fffffffffffffff+1))"
x=0 y=1
case 1 in
  $((y=0))) printf wrong;;
  $((x=1))) ;&
  $((x=2))) printf '%s.%s\n' "$x" "$y";;
esac
printf '%s\n' "$((count=71))" | cat
printf 'isolated:%s\n' "$count""#,
            "arithmetic",
            "6",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<2>\n<3>\n<516>\n<4>\n<9>\n<7>\n<11>\n<7>\n<0>\n<63>\n<4>\n<-9223372036854775808>\n1.0\n71\nisolated:4\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn arithmetic_errors_abort_command_strings_before_later_commands() {
    for (source, diagnostic) in [
        (
            r#"printf before; printf '%s' "$((1/0))"; printf wrong"#,
            "division by 0",
        ),
        (
            "printf before; case 0 in $((1/0))) printf wrong;; esac; printf wrong",
            "division by 0",
        ),
        (
            r#"printf before; printf '%s' "$(((x)=2))"; printf wrong"#,
            "attempted assignment to non-variable",
        ),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", source])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{source}: {result:?}");
        assert_eq!(result.stdout, b"before", "{source}: {result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains(diagnostic));
    }
}

#[test]
fn basic_status_builtins_work_in_command_strings_and_pipelines() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#":; printf 'colon:%s\n' "$?"
true; printf 'true:%s\n' "$?"
false; printf 'false:%s\n' "$?"
! true; printf 'not-true:%s\n' "$?"
! false; printf 'not-false:%s\n' "$?"
false || printf 'or\n'
true && printf 'and\n'
! true | cat; printf 'pipeline:%s\n' "$?"
echo ! true
if ! false; then printf 'if-negated\n'; fi
type -t : true false
false | true; printf 'default:%s:%s\n' "$?" "${PIPESTATUS[*]}"
set -o pipefail
(exit 7) | (exit 3) | true; printf 'pipefail:%s:%s\n' "$?" "${PIPESTATUS[*]}"
! false | true; printf 'negated:%s:%s\n' "$?" "${PIPESTATUS[*]}"
shopt -s lastpipe
set -m
printf 'worker\n' | read value
printf 'monitor:<%s>\n' "$value"
set +m
printf 'parent\n' | read value
printf 'lastpipe:%s:%s:%s\n' "$value" "$?" "${PIPESTATUS[*]}"
(exit 7) | set +o pipefail; printf 'disable:%s:%s\n' "$?" "${PIPESTATUS[*]}"
(exit 5) | set -o pipefail; printf 'enable:%s:%s\n' "$?" "${PIPESTATUS[*]}"
( (exit 9) | exit 0 ); printf 'exit:%s:%s\n' "$?" "${PIPESTATUS[*]}"
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"colon:0\ntrue:0\nfalse:1\nnot-true:1\nnot-false:0\nor\nand\npipeline:1\n\
          ! true\nif-negated\nbuiltin\nbuiltin\nbuiltin\n\
          default:0:1 0\npipefail:3:7 3 0\nnegated:0:1 0\nmonitor:<>\n\
          lastpipe:parent:0:0 0\ndisable:7:7 0\nenable:0:5 0\nexit:0:0\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");

    let inherited = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .env("PIPESTATUS", "inherited")
        .args([
            "-c",
            r#"false | true
printf 'scalar:%s\n' "$PIPESTATUS"
unset PIPESTATUS
false | true
printf 'array:%s\n' "${PIPESTATUS[*]}""#,
        ])
        .output()
        .unwrap();
    assert!(inherited.status.success(), "{inherited:?}");
    assert_eq!(inherited.stdout, b"scalar:inherited\narray:1 0\n");
    assert!(inherited.stderr.is_empty(), "{inherited:?}");
}

#[test]
fn errexit_respects_conditions_and_subshell_boundaries() {
    let cases = [
        ("-ce", "(exit 17); echo wrong", 17, ""),
        ("-c", "set -o errexit; false; echo wrong", 1, ""),
        (
            "-c",
            "set -euo pipefail; (exit 7) | true; echo wrong",
            7,
            "",
        ),
        ("-ce", "false | true; echo ok", 0, "ok\n"),
        ("-ce", "false && false; ! true; echo ok", 0, "ok\n"),
        ("-ce", "false || false; echo wrong", 1, ""),
        (
            "-ce",
            "if false; then echo wrong; fi; while false; do :; done; echo ok",
            0,
            "ok\n",
        ),
        ("-ce", "{ false && true; }; echo ok", 0, "ok\n"),
        (
            "-ce",
            "f() { set -e; false; echo ok; }; f && true",
            0,
            "ok\n",
        ),
        ("-ce", "f() (false; echo ok); f && true", 0, "ok\n"),
        ("-ce", "f() (false; echo wrong); f; echo wrong", 1, ""),
        ("-ce", "! eval '(false; echo ok)'; echo $?", 0, "ok\n1\n"),
        ("-ce", "! { false; echo ok; } | cat; echo $?", 0, "ok\n1\n"),
        ("-ce", "{ false; echo wrong; } | cat; echo ok", 0, "ok\n"),
        ("-ce", "x=$(false; echo ok); echo \"$x\"", 0, "ok\n"),
        (
            "-ce",
            "shopt -s inherit_errexit; x=$(false; echo wrong); echo wrong",
            1,
            "",
        ),
        (
            "-ce",
            "set -o posix; x=$(false; echo wrong); echo wrong",
            1,
            "",
        ),
        (
            "-c",
            "set -e; echo \"$-\"; set +e; false; echo \"$-\"",
            0,
            "ehB\nhB\n",
        ),
    ];
    for (invocation, source, status, stdout) in cases {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args([invocation, source])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(status), "{source}: {result:?}");
        assert_eq!(result.stdout, stdout.as_bytes(), "{source}: {result:?}");
        assert!(result.stderr.is_empty(), "{source}: {result:?}");
    }
}

#[test]
fn null_device_redirections_work_in_pipelines_and_subshells() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"! (echo hello | grep h >/dev/null 2>&1); echo "$?"
! echo hello | grep h >/dev/null 2>&1; echo "$?"
cat </dev/null
echo discarded >>/dev/null
echo discarded 2>/dev/null >&2
echo done
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"1\n1\ndone\n", "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn backquoted_command_substitution_preserves_quoting_and_trims_newlines() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"value=`printf '  first\nsecond  \n\n'`
printf '<%s>\n' "$value" $value
printf '<%s>\n' "`printf '%s' '\x'`"
printf '<%s>\n' "`printf '%s' \`printf '%s' nested\``"
printf '<%s>\n' "$(printf '%s' "`printf '%s' ')'`")"
(printf '<%s>\n' `printf ')'`)
braces() { printf '<%s>\n' `printf '}'`; }; braces
(( number = `printf 3` )); printf '<%s>\n' "$number"
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<  first\nsecond  >\n<first>\n<second>\n<\\x>\n<nested>\n<)>\n<)>\n<}>\n<3>\n",
        "{result:?}"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn echo_handles_combined_options_and_stops_output_at_backslash_c() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"echo -ne 'a\nb'; echo -Ee '\0101\x42\q'; echo -eE '\n'; echo -ne '\1\"'; echo -e 'stop\cignored' ignored; echo -- -n"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"a\nbAB\\q\n\\n\n\\1\\\"stop-- -n\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn multiline_command_string_resumes_after_the_failed_input_unit() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"echo "$((1/0))"; echo wrong
echo "arithmetic:$?"
readonly count=1; count=2; echo wrong
echo "assignment:$?"
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"arithmetic:1\nassignment:1\n");
    let errors = String::from_utf8_lossy(&result.stderr);
    assert!(errors.contains("division by 0"), "{errors}");
    assert!(errors.contains("count: readonly variable"), "{errors}");
}

#[test]
fn readonly_assignment_stops_the_current_for_loop_but_not_the_script() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("readonly-loop.sh"),
        "set +e\nvar=foo\nreadonly var\nfor num in 1 2 3; do\n  if [ $num -eq 2 ]; then\n    var=bar\n  fi\n  printf '%s\\n' $num\ndone\nprintf 'after\\n'\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("readonly-loop.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"1\nafter\n");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("var: readonly variable"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn posix_readonly_assignment_aborts_the_script() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-o",
            "posix",
            "-c",
            "var=foo; readonly var; for num in 1 2 3; do if [ $num -eq 3 ]; then var=bar; fi; printf '%s\\n' $num; done; printf 'after\\n'",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(output.stdout, b"1\n2\n", "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("var: readonly variable"),
        "{output:?}"
    );
}

#[test]
fn posix_bad_substitution_aborts_following_commands() {
    let output = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-o", "posix", "-c", r#"printf '%s\n' "${x!y}"; echo after"#])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("bad substitution"),
        "{output:?}"
    );
}

#[test]
fn case_arithmetic_cannot_change_a_readonly_variable() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("case.sh"),
        r#"xx=old
unset xx
readonly xx=1
case 1 in $((xx++))) printf wrong;; *) printf wrong;; esac
printf '%s.%s\n' "$xx" "$?"
"#,
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("case.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"1.1\n");
    assert_eq!(result.stderr, b"case.sh: line 4: xx: readonly variable\n");
}

#[test]
fn script_recovers_from_arithmetic_errors_at_the_next_input_unit() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("recovery.sh"),
        r#"printf 'before\n'; printf '%s' "$((1/0))"; printf wrong
printf 'after:%s\n' "$?"
printf '%s' "$((1/0))" ||
    printf wrong;
printf 'after-or:%s\n' "$?"
if test yes; then
    printf '%s' "$((1/0))"
    printf wrong
fi; printf wrong
printf 'after-if:%s\n' "$?"
case 0 in
    $((1/0))) printf wrong;;
esac; printf wrong
printf 'after-case:%s\n' "$?"
echo "$((1/0))" | cat; echo "left:$?"
printf x | echo "$((1/0))" || echo "right:$?"
"#,
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("recovery.sh")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"before\nafter:1\nafter-or:1\nafter-if:1\nafter-case:1\nleft:0\nright:1\n"
    );
    let errors = String::from_utf8_lossy(&result.stderr);
    assert_eq!(errors.matches("division by 0").count(), 6, "{errors}");
}

#[test]
fn case_matches_c_locale_bracket_expressions_and_respects_quotes() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .env("LC_ALL", "C")
        .args([
            "-c",
            r#"case 7 in [[:digit:]]) printf 'digit\n';; esac
case é in [[:alpha:]]) printf wrong;; *) printf 'alpha-miss\n';; esac
case z in [[:unknown:]]|[![:digit:]]) printf 'negated\n';; esac
case a in [[=a=]]) printf 'equivalent\n';; esac
case a in [[.a.]]) printf 'collating\n';; esac
case . in [[.period.]]) printf 'named-symbol\n';; esac
case b in [[.a.]-[.c.]]) printf 'symbol-range\n';; esac
case z in [z[:unknown:]]) printf 'match-before-invalid\n';; esac
case z in [[:unknown:]z]|[![:unknown:]]) printf wrong;; esac
case 7 in [[":"digit:]]|[[:"digit":]]) printf wrong;; esac
class=digit
case 7 in [[:$class:]]) printf 'expanded\n';; esac
case 7 in [[:"$class":]]) printf wrong;; esac"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"digit\nalpha-miss\nnegated\nequivalent\ncollating\nnamed-symbol\nsymbol-range\nmatch-before-invalid\nexpanded\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn shell_patterns_follow_the_effective_character_locale() {
    let directory = TestDirectory::new();
    fs::write(directory.path().join("é.txt"), b"").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .env("LC_ALL", "C")
        .env_remove("LC_CTYPE")
        .env_remove("LANG")
        .args([
            "-c",
            r#"LANG=C; LC_CTYPE=C.UTF-8
case é in ?) printf 'one\n';; ??) printf 'two\n';; esac
printf 'glob:%s\n' ??.txt
LC_ALL=
case é in [[:alpha:]]) printf 'alpha\n';; esac
case ٣ in [[:digit:]]) printf 'digit\n';; [[:alpha:]]) printf 'non-ascii-alpha\n';; esac
case ² in [[:alnum:]]) printf 'alnum\n';; [[:punct:]]) printf 'punct\n';; esac
case ' ' in [[:space:]]) printf 'space\n';; [[:punct:]]) printf 'no-break\n';; esac
case Aé in [[:ascii:]]*) printf 'ascii-prefix\n';; esac
case '́' in [[:combining:]]) printf 'combining\n';; esac
case é in [[=é=]]) printf 'equivalent\n';; esac
case é in [[.é.]]) printf 'symbol\n';; esac
case é in [à-ê]) printf 'range\n';; esac
printf 'glob:%s\n' [[:alpha:]].txt
(case 中 in [[:alpha:]]) printf 'worker-alpha\n';; esac)
LC_CTYPE=C
case é in ?) printf 'one\n';; ??) printf 'two\n';; esac
unset LC_CTYPE
LANG=C.UTF-8
case é in [[:alpha:]]) printf 'lang-alpha\n';; esac | cat
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        "two\nglob:é.txt\nalpha\nnon-ascii-alpha\npunct\nno-break\nascii-prefix\ncombining\nequivalent\nsymbol\nrange\nglob:é.txt\nworker-alpha\ntwo\nlang-alpha\n"
            .as_bytes(),
        "{result:?}"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn case_fall_through_skips_pattern_expansion_and_preserves_last_body_status() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"case abc in
  a*) printf one ;&
  $(touch skipped)) printf two ;;&
  z*) printf wrong ;;
  *c) printf three ;;
esac
printf '\n'
case absent in found) printf wrong;; esac; printf 'unmatched:%s\n' "$?"
case x in x) test '' ;;& miss) printf wrong;; esac; printf 'retest:%s\n' "$?"
case x in x) test '' ;& other) ;; esac; printf 'empty:%s\n' "$?"
case esac in x|esac) printf 'alternative\n'; esac"#,
        ])
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"onetwothree\nunmatched:0\nretest:1\nempty:0\nalternative\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
    assert!(!directory.path().join("skipped").exists());
}

#[test]
fn case_runs_in_pipelines_loops_and_command_substitutions() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"printf input | case x in (x) cat;; esac > redirected
cat redirected
printf '<%s>\n' "$(if test yes; then case x in x) case y in (y) printf nested;; esac;; esac; fi)"
for value in first second; do
  case $value in first) continue;; second) printf 'second\n'; esac
done
p='a\*'
case 'a*' in $p) printf 'escaped\n'; esac
case 'a\*' in "$p") printf 'quoted\n'; esac
set -- a b
IFS=:
case "$@" in 'a b') printf 'at\n'; esac
case $* in 'a:b') printf 'star\n'; esac"#,
        ])
        .current_dir(directory.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"input<nested>\nsecond\nescaped\nquoted\nat\nstar\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
    assert_eq!(
        fs::read(directory.path().join("redirected")).unwrap(),
        b"input"
    );
}

#[test]
fn case_rejects_malformed_clauses_before_side_effects() {
    let directory = TestDirectory::new();
    for source in [
        "touch marker; case x x) printf wrong;; esac",
        "touch marker; case x in x) printf wrong;;",
        "touch marker; case x in a|\nx) printf wrong;; esac",
        "touch marker; case x in x\n) printf wrong;; esac",
        "touch marker; case x in x) ; printf wrong;; esac",
        "touch marker; case esac in (esac) printf wrong;; esac",
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", source])
            .current_dir(directory.path())
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{source}: {result:?}");
        assert!(result.stdout.is_empty(), "{source}: {result:?}");
        assert!(!result.stderr.is_empty(), "{source}: {result:?}");
        assert!(!directory.path().join("marker").exists(), "{source}");
    }
}

#[test]
fn loop_control_jumps_to_the_requested_enclosing_loop() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"for outer in first second third; do
  for inner in a b; do
    printf '%s:%s\n' "$outer" "$inner"
    if test "$outer" = first; then continue 2; fi
    break 2
    printf 'unreachable inner\n'
  done
  printf 'unreachable outer\n'
done
printf 'status:%s\n' "$?"
type -t break continue"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"first:a\nsecond:a\nstatus:0\nbuiltin\nbuiltin\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn pipeline_and_substitution_loop_control_stays_in_its_worker() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            r#"for item in first second; do
  printf ignored | break
  if test "$item" = first; then break; printf wrong; fi | cat
  printf '<%s>:%s\n' "$(continue; printf wrong)" "$item"
done
for item in "$(break; printf wrong)"; do printf '<%s>:header\n' "$item"; done"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<>:first\n<>:second\n<>:header\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn loop_control_in_conditions_and_iterations_preserves_bash_statuses() {
    let directory = TestDirectory::new();
    let script = directory.path().join("loop-control.sh");
    fs::write(
        &script,
        r#"test ''
for item in first second; do printf 'for:%s\n' "$?"; test ''; done
set -- first second
while if test "$#" -gt 0; then shift; continue; else test ''; fi; do printf wrong; done
printf 'while:%s\n' "$?"
for item in first second; do until continue 2; do printf wrong; done; printf wrong; done
printf 'until:%s\n' "$?"
for item in first second; do
  for nested in only; do
    if test ''; then printf wrong; else break "$?"; fi
    printf wrong
  done
  printf '%s\n' "$item"
  break 99
done"#,
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .arg(&script)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"for:1\nfor:1\nwhile:0\nuntil:0\nfirst\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn loop_control_reports_invalid_counts_and_stops_the_correct_commands() {
    for (command, status, stdout, stderr) in [
        (
            "break; printf '%s' \"$?\"; continue bad; printf '%s' \"$?\"",
            0,
            "00",
            "break: only meaningful in a `for', `while', or `until' loop\ncontinue: only meaningful in a `for', `while', or `until' loop\n",
        ),
        (
            "for item in a; do for nested in b; do continue 0; printf wrong; done; printf wrong; done; printf '%s' \"$?\"",
            0,
            "1",
            "continue: 0: loop count out of range\n",
        ),
        (
            "for item in a; do break 9223372036854775808; printf wrong; done; printf wrong",
            128,
            "",
            "break: 9223372036854775808: numeric argument required\n",
        ),
        (
            "for item in a; do continue 1 2; printf wrong; done; printf wrong",
            1,
            "",
            "continue: too many arguments\n",
        ),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .args(["-c", command])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(status), "{result:?}");
        assert_eq!(result.stdout, stdout.as_bytes(), "{result:?}");
        assert_eq!(result.stderr, stderr.as_bytes(), "{result:?}");
    }
}

#[test]
fn while_and_until_loops_repeat_conditions_and_return_the_last_body_status() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "set -- one two; while shift; do printf '<%s>\\n' \"$#\"; done; printf 'while=<%s>\\n' \"$?\"; set --; until shift; do set -- x; printf '[%s]\\n' \"$#\"; done; printf 'until=<%s>\\n' \"$?\"; set -- x; until shift; do printf bad; done; printf 'until-empty=<%s>\\n' \"$?\"; set --; until shift; do set -- x; shift 2; done; printf 'until-failure=<%s>\\n' \"$?\"; set -- x; while shift; do shift 2; done; printf 'while-failure=<%s>\\n' \"$?\"; set --; while shift; do echo wrong; done; printf 'empty=<%s>\\n' \"$?\"",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<1>\n<0>\nwhile=<0>\n[1]\nuntil=<0>\nuntil-empty=<0>\nuntil-failure=<1>\nwhile-failure=<1>\nempty=<0>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn while_loops_support_nested_for_bodies_across_lines() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "set -- outer; while shift; do\n  for inner in alpha beta; do\n    printf '<%s:%s>\\n' \"$#\" \"$inner\"\n  done\ndone\nfor outer in x; do\n  set -- inner\n  while shift; do printf '[%s:%s]\\n' \"$outer\" \"$#\"; done\ndone",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<0:alpha>\n<0:beta>\n[x:0]\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn while_loops_work_in_pipelines_and_with_compound_redirections() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "set -- one two; while shift; do printf '<%s>' \"$#\"; done | cat; set -- one two; while shift; do printf '[%s]' \"$#\"; done >output; cat output",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<1><0>[1][0]");
    assert_eq!(
        fs::read(directory.path().join("output")).unwrap(),
        b"[1][0]"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn until_loops_work_in_pipelines_and_with_compound_redirections() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "set --; until shift; do set -- x; printf '<%s>' \"$#\"; done | cat; set --; until shift; do set -- x; printf '[%s]' \"$#\"; done >output; cat output",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<1>[1]");
    assert_eq!(fs::read(directory.path().join("output")).unwrap(), b"[1]");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn while_conditions_can_contain_nested_loops_and_preserve_shell_state() {
    let directory = TestDirectory::new();
    fs::create_dir(directory.path().join("child")).unwrap();
    let nested = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "set -- x; while while shift; do set --; done; do printf nested; exit 7; done; echo wrong",
        ])
        .output()
        .unwrap();
    assert_eq!(nested.status.code(), Some(7), "{nested:?}");
    assert_eq!(nested.stdout, b"nested");
    assert!(nested.stderr.is_empty(), "{nested:?}");

    let state = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "set -- x; while shift; do value=$#; cd child; done; printf '<%s>\\n' \"$value\"; pwd",
        ])
        .output()
        .unwrap();
    assert!(state.status.success(), "{state:?}");
    assert_eq!(
        state.stdout,
        format!("<0>\n{}\\child\n", directory.path().display()).as_bytes()
    );
    assert!(state.stderr.is_empty(), "{state:?}");
}

#[test]
fn invalid_while_syntax_is_rejected_before_running_earlier_commands() {
    let directory = TestDirectory::new();
    for (source, status) in [
        ("touch marker; while shift; printf bad; done", 1),
        ("touch marker; while shift; do printf bad", 1),
        ("while shift; do\ndone", 1),
        ("touch marker; until ; do printf bad; done", 2),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .current_dir(directory.path())
            .args(["-c", source])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(status), "{source}: {result:?}");
        assert!(!directory.path().join("marker").exists(), "{source}");
        assert!(result.stdout.is_empty(), "{source}: {result:?}");
        assert!(!result.stderr.is_empty(), "{source}: {result:?}");
    }
    fs::write(
        directory.path().join("empty-loop.sh"),
        b"while shift; do\ndone\n",
    )
    .unwrap();
    let script = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .arg("empty-loop.sh")
        .output()
        .unwrap();
    assert_eq!(script.status.code(), Some(2), "{script:?}");
    assert!(script.stdout.is_empty(), "{script:?}");
    assert!(!script.stderr.is_empty(), "{script:?}");
}

#[test]
fn for_loop_supports_pipelines_and_overall_redirections() {
    let directory = TestDirectory::new();
    let piped = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "for item in alpha beta; do printf '<%s>' \"$item\"; done | cat",
        ])
        .output()
        .unwrap();
    assert!(piped.status.success(), "{piped:?}");
    assert_eq!(piped.stdout, b"<alpha><beta>");
    assert!(piped.stderr.is_empty(), "{piped:?}");

    let redirected = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "for item in alpha beta; do printf '<%s>' \"$item\"; done >output; cat output",
        ])
        .output()
        .unwrap();
    assert!(redirected.status.success(), "{redirected:?}");
    assert_eq!(redirected.stdout, b"<alpha><beta>");
    assert_eq!(
        fs::read(directory.path().join("output")).unwrap(),
        b"<alpha><beta>"
    );
    assert!(redirected.stderr.is_empty(), "{redirected:?}");
}

#[test]
fn invalid_for_syntax_is_rejected_before_running_earlier_commands() {
    let directory = TestDirectory::new();
    for (source, status) in [
        ("touch marker; for item in one; printf bad; done", 1),
        ("touch marker; for item in one; do printf bad", 1),
        (
            "touch marker; for item in one; do printf first; done extra",
            2,
        ),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .current_dir(directory.path())
            .args(["-c", source])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(status), "{source}: {result:?}");
        assert!(!directory.path().join("marker").exists(), "{source}");
        assert!(result.stdout.is_empty(), "{source}: {result:?}");
        assert!(!result.stderr.is_empty(), "{source}: {result:?}");
    }
}

#[test]
fn invalid_for_variable_reports_and_continues() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "touch marker; for 1item in one; do printf bad; done; printf after",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert!(directory.path().join("marker").exists());
    assert_eq!(result.stdout, b"after");
    assert!(String::from_utf8_lossy(&result.stderr).contains("`1item': not a valid identifier"));
}

#[test]
fn umask_supports_numeric_symbolic_and_print_modes() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["-c", "umask 022; umask; umask -S; umask -p; umask -p -S"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"0022\nu=rwx,g=rx,o=rx\numask 0022\numask -S u=rwx,g=rx,o=rx\n"
    );
}

#[test]
fn eval_prefix_assignments_are_temporary_except_in_posix_mode() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "AVAR='$BVAR'; BVAR=foo; AVAR=bar eval echo \\$AVAR; printf 'default:%s:%s\\n' \"$AVAR\" \"$BVAR\"; BVAR=xxx eval echo $AVAR; printf 'second:%s:%s\\n' \"$AVAR\" \"$BVAR\"; set -o posix; AVAR=posix eval echo \\$AVAR; printf 'posix:%s\\n' \"$AVAR\"",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"bar\ndefault:$BVAR:foo\nxxx\nsecond:$BVAR:foo\nposix\nposix:posix\n"
    );
}

#[test]
fn enable_can_disable_and_restore_a_builtin() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args([
            "-c",
            "enable -n test; type -t test; enable test; type -t test",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"file\nbuiltin\n");
}

#[test]
fn logout_reports_non_login_shell_without_exiting_script() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["-c", "logout; printf after"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"after");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("logout: not login shell: use `exit'"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn umask_rejects_invalid_modes_without_changing_value() {
    let directory = TestDirectory::new();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .args(["-c", "umask 022; umask 09; umask; umask g=u; umask"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"0022\n0022\n");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("09: octal number out of range"), "{stderr}");
    assert!(
        stderr.contains("`u': invalid symbolic mode character"),
        "{stderr}"
    );
}

#[test]
fn invalid_if_syntax_is_rejected_before_running_earlier_commands() {
    let directory = TestDirectory::new();
    for source in [
        "touch marker; if echo condition; then echo body",
        "touch marker; if true echo bad; fi",
        "touch marker; if ; then echo bad; fi",
        "touch marker; if true; then echo first; else echo second; else echo duplicate; fi",
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
            .current_dir(directory.path())
            .args(["-c", source])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2), "{source}: {result:?}");
        assert!(!directory.path().join("marker").exists(), "{source}");
        assert!(result.stdout.is_empty(), "{source}: {result:?}");
        assert!(!result.stderr.is_empty(), "{source}: {result:?}");
    }
}

#[test]
fn path_globs_expand_at_execution_and_preserve_quoted_or_unmatched_patterns() {
    let directory = TestDirectory::new();
    let child = directory.path().join("child folder");
    fs::create_dir(&child).unwrap();
    for name in ["b.txt", "a.txt", ".hidden.txt", "extra.md"] {
        fs::write(child.join(name), "").unwrap();
    }
    let source = r#"cd "child folder"; printf '<%s>\n' *.txt ?.txt "*.txt" \*.txt z*.txt .h*.txt"#;
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", source])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<a.txt>\n<b.txt>\n<a.txt>\n<b.txt>\n<*.txt>\n<*.txt>\n<z*.txt>\n<.hidden.txt>\n"
    );
    assert!(result.stderr.is_empty());

    let source = r#"printf '<%s>\n' "child folder/"?.txt"#;
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", source])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"<child folder/a.txt>\n<child folder/b.txt>\n"
    );

    #[cfg(windows)]
    {
        let path = child.to_str().unwrap().replace('\\', "/");
        let source = format!("printf '<%s>\\n' \"{path}/\"?.txt");
        let result = Command::new(WBASH).args(["-c", &source]).output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(
            result.stdout,
            format!("<{path}/a.txt>\n<{path}/b.txt>\n").as_bytes()
        );

        let source = r#"printf '<%s>\n' "child folder\\"?.txt"#;
        let result = Command::new(WBASH)
            .current_dir(directory.path())
            .args(["-c", source])
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(
            result.stdout,
            b"<child folder\\a.txt>\n<child folder\\b.txt>\n"
        );
    }

    let multi_component = Command::new(WBASH)
        .current_dir(directory.path())
        .args(["-c", r#"printf '<%s>\n' child*/?.txt child*/*.md/ child*/"#])
        .output()
        .unwrap();
    assert!(multi_component.status.success(), "{multi_component:?}");
    assert_eq!(
        multi_component.stdout,
        b"<child folder/a.txt>\n<child folder/b.txt>\n<child*/*.md/>\n<child folder/>\n"
    );

    let alias = Command::new(directory.entry("echo"))
        .current_dir(&child)
        .arg("*.txt")
        .output()
        .unwrap();
    assert!(alias.status.success(), "{alias:?}");
    assert_eq!(alias.stdout, b"*.txt\n");
}

#[test]
fn public_mapfile_reads_arrays_and_numeric_file_descriptors() {
    let directory = TestDirectory::new();
    let result = Command::new(WBASH)
        .current_dir(directory.path())
        .args([
            "-c",
            r#"printf 'alpha\nbeta\ngamma\n' > input.txt; mapfile -t lines < input.txt; printf 'lines:<%s>\n' "${lines[@]}"; mapfile -t -n 2 -O 1 -u 3 shifted 3< input.txt; printf 'shifted:<%s>\n' "${shifted[@]}"; mapfile -t -c 1 -C 'printf "callback:%s:%s\n"' -n 2 called < input.txt; printf 'called:<%s>\n' "${called[@]}""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"lines:<alpha>\nlines:<beta>\nlines:<gamma>\nshifted:<alpha>\nshifted:<beta>\ncallback:0:alpha\ncallback:1:beta\ncalled:<alpha>\ncalled:<beta>\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_command_substitution_heredoc_eof_reports_bash_diagnostics_and_recovers() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("eof0.sub"),
        b"foo=$(cat <<EOF\nhi\nEOF )\necho $foo\n",
    )
    .unwrap();
    let eof0 = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./eof0.sub")
        .output()
        .unwrap();
    assert_eq!(eof0.status.code(), Some(2), "{eof0:?}");
    assert!(eof0.stdout.is_empty(), "{eof0:?}");
    assert_eq!(
        eof0.stderr,
        b"./eof0.sub: line 1: unexpected EOF while looking for matching \x60)'\n./eof0.sub: line 5: syntax error: unexpected end of file\n"
    );

    fs::write(directory.path().join("eof2.sub"), b"cat <<EOF\nhi\n").unwrap();
    let eof2 = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./eof2.sub")
        .output()
        .unwrap();
    assert_eq!(eof2.status.code(), Some(0), "{eof2:?}");
    assert_eq!(eof2.stdout, b"hi\n", "{eof2:?}");
    assert_eq!(
        eof2.stderr,
        b"./eof2.sub: line 2: warning: here-document at line 1 delimited by end-of-file (wanted \x60EOF')\n"
    );

    fs::write(
        directory.path().join("eof4.sub"),
        b"e=$(cat <<EOF\ncontents\nEOF)\necho $e\n",
    )
    .unwrap();
    let eof4 = Command::new(WBASH)
        .current_dir(directory.path())
        .arg("./eof4.sub")
        .output()
        .unwrap();
    assert_eq!(eof4.status.code(), Some(0), "{eof4:?}");
    assert_eq!(eof4.stdout, b"contents\n", "{eof4:?}");
    assert_eq!(
        eof4.stderr,
        b"./eof4.sub: line 6: warning: here-document at line 4 delimited by end-of-file (wanted \x60EOF')\n"
    );
}

#[test]
fn mapfile_in_pipeline_does_not_modify_the_parent_array() {
    let result = Command::new(WBASH)
        .args([
            "-c",
            r#"printf 'alpha\nbeta\n' | mapfile -t lines; printf '%s:%s\n' "${#lines[@]}" "${lines[1]}""#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"0:\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}
#[test]
fn public_stdin_script_passes_buffered_input_to_read() {
    let directory = TestDirectory::new();
    fs::write(
        directory.path().join("input-line.sub"),
        "read line\necho line read by $0 was \\`$line\\'\n",
    )
    .unwrap();
    let path = directory.path().join("input-line.sh");
    fs::write(
        &path,
        "echo before calling input-line.sub\n./input-line.sub\nthis line for input-line.sub\necho finished with input-line.sub\n",
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .current_dir(directory.path())
        .stdin(Stdio::from(fs::File::open(&path).unwrap()))
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(
        result.stdout,
        b"before calling input-line.sub\nline read by ./input-line.sub was `this line for input-line.sub'\nfinished with input-line.sub\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_stdin_script_read_consumes_following_pipe_script_text() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let script = b"echo before\nread -r line\nprintf '%s\\n' \"$line\"\necho after\n";
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), script).unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"before\nafter\n");
    assert!(result.stderr.is_empty(), "{result:?}");
}

#[test]
fn public_lowercase_assignment_does_not_shadow_upper_case_environment() {
    // Windows compares environment names case-insensitively. Assigning the
    // shell variable `tmp` must not delete or rewrite `TMP`, or command
    // substitutions lose the temporary directory they snapshot into.
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args([
            "-c",
            "tmp=shadowed; printf '%s|' \"$(printf ok)\"; printf '%s' \"${TMP:+set}\"",
        ])
        .env("TMP", std::env::temp_dir())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(0), "{result:?}");
    assert_eq!(result.stdout, b"ok|set", "{result:?}");
    assert!(result.stderr.is_empty(), "{result:?}");
}
