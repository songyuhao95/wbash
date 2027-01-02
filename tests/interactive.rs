#![cfg(windows)]

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::mem::{size_of, size_of_val};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, GetProcessId,
    InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

struct Console(HPCON);

impl Drop for Console {
    fn drop(&mut self) {
        unsafe { ClosePseudoConsole(self.0) };
    }
}

struct Shell {
    process: OwnedHandle,
    _console: Console,
    input: io::PipeWriter,
    output: mpsc::Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

impl Shell {
    fn start(directory: &Path) -> Self {
        Self::with_history(directory, OsStr::new(""))
    }

    fn with_history(directory: &Path, history_path: &OsStr) -> Self {
        let (reader, input) = io::pipe().unwrap();
        let (mut output, writer) = io::pipe().unwrap();
        let mut console = 0;
        let result = unsafe {
            CreatePseudoConsole(
                COORD { X: 120, Y: 30 },
                reader.as_raw_handle(),
                writer.as_raw_handle(),
                0,
                &mut console,
            )
        };
        assert_eq!(result, 0);
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = output.read(&mut buffer) {
                if sender.send(buffer[..count].to_vec()).is_err() {
                    break;
                }
            }
        });
        let console = Console(console);
        drop(reader);
        drop(writer);

        let mut bytes = 0;
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        let attributes = storage.as_mut_ptr().cast();
        assert_ne!(
            unsafe { InitializeProcThreadAttributeList(attributes, 1, 0, &mut bytes) },
            0
        );
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.lpAttributeList = attributes;
        let binary = wide(Path::new(env!("CARGO_BIN_EXE_wbash")));
        let mut command = OsString::from("\"");
        command.push(env!("CARGO_BIN_EXE_wbash"));
        command.push("\" --wbash-terminal-session");
        let mut command: Vec<_> = command.encode_wide().chain([0]).collect();
        let directory = wide(directory);
        let mut variables: Vec<_> = std::env::vars_os()
            .filter(|(name, _)| {
                ![
                    "HISTFILE",
                    "HISTCONTROL",
                    "HISTIGNORE",
                    "HISTSIZE",
                    "HISTFILESIZE",
                ]
                .iter()
                .any(|variable| name.eq_ignore_ascii_case(variable))
            })
            .collect();
        variables.push(("HISTFILE".into(), history_path.to_owned()));
        variables.sort_by_cached_key(|(name, _)| name.to_ascii_uppercase());
        let environment: Vec<_> = variables
            .iter()
            .flat_map(|(name, value)| {
                name.encode_wide()
                    .chain([u16::from(b'=')])
                    .chain(value.encode_wide())
                    .chain([0])
            })
            .chain([0])
            .collect();
        let mut info = PROCESS_INFORMATION::default();
        let result = unsafe {
            let updated = UpdateProcThreadAttribute(
                attributes,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console.0 as *const _,
                size_of_val(&console.0),
                null_mut(),
                null_mut(),
            );
            let result = if updated == 0 {
                0
            } else {
                CreateProcessW(
                    binary.as_ptr(),
                    command.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    environment.as_ptr().cast(),
                    directory.as_ptr(),
                    &startup.StartupInfo,
                    &mut info,
                )
            };
            let error = io::Error::last_os_error();
            DeleteProcThreadAttributeList(attributes);
            (result, error)
        };
        assert_ne!(result.0, 0, "{}", result.1);
        drop(unsafe { OwnedHandle::from_raw_handle(info.hThread) });
        Self {
            process: unsafe { OwnedHandle::from_raw_handle(info.hProcess) },
            _console: console,
            input,
            output: receiver,
            pending: Vec::new(),
        }
    }

    fn send(&mut self, source: &str) {
        self.input.write_all(source.as_bytes()).unwrap();
    }

    #[track_caller]
    fn expect(&mut self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(offset) = self
                .pending
                .windows(text.len())
                .position(|window| window == text.as_bytes())
            {
                self.pending.drain(..offset + text.len());
                return;
            }
            match self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(bytes) => self.pending.extend(bytes),
                Err(error) => panic!(
                    "expected {text:?}: {error}; output: {:?}",
                    String::from_utf8_lossy(&self.pending)
                ),
            }
        }
    }

    fn collect_for(&mut self, duration: Duration) -> Vec<u8> {
        let deadline = Instant::now() + duration;
        while let Ok(bytes) = self
            .output
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            self.pending.extend(bytes);
            if Instant::now() >= deadline {
                break;
            }
        }
        self.pending.clone()
    }

    fn exit_code(&self) -> u32 {
        let process = self.process.as_raw_handle();
        let mut status = 0;
        assert_eq!(
            unsafe { WaitForSingleObject(process, 10_000) },
            WAIT_OBJECT_0
        );
        assert_ne!(unsafe { GetExitCodeProcess(process, &mut status) }, 0);
        status
    }

    fn pid(&self) -> u32 {
        let pid = unsafe { GetProcessId(self.process.as_raw_handle()) };
        assert_ne!(pid, 0);
        pid
    }
}

#[test]
fn history_is_listed_in_the_console_and_shared_across_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let history = directory.path().join("历史 文件");
    fs::write(&history, "echo previous\r\n").unwrap();
    let mut first = Shell::with_history(directory.path(), history.as_os_str());
    let mut second = Shell::with_history(directory.path(), history.as_os_str());
    first.expect("wbash$");
    second.expect("wbash$");
    first.send("echo 中文\r");
    first.expect("wbash$");
    first.send("history 3 | cat\r");
    first.expect("    1  echo previous");
    first.expect("    2  echo 中文");
    first.expect("    3  history 3 | cat");
    first.expect("wbash$");
    first.send("echo remembered\r");
    first.expect("remembered");
    first.expect("wbash$");
    first.send("!!\r");
    first.expect("remembered");
    first.expect("wbash$");
    first.send("!echo\r");
    first.expect("remembered");
    first.expect("wbash$");
    first.send("echo '!!'\r");
    first.expect("!!");
    first.expect("wbash$");
    second.send("echo second\r");
    second.expect("wbash$");
    first.send("shopt -s histappend\r");
    first.expect("wbash$");
    second.send("shopt -s histappend\r");
    second.expect("wbash$");
    first.send("exit\r");
    second.send("exit\r");
    assert_eq!(first.exit_code(), 0);
    assert_eq!(second.exit_code(), 0);

    let saved = fs::read_to_string(&history).unwrap();
    assert_eq!(
        saved
            .lines()
            .filter(|line| *line == "echo previous")
            .count(),
        1
    );
    assert!(saved.lines().any(|line| line == "echo 中文"));
    assert_eq!(
        saved
            .lines()
            .filter(|line| *line == "echo remembered")
            .count(),
        3
    );
    assert!(saved.lines().any(|line| line == "echo second"));
}

#[test]
fn histappend_disabled_replaces_history_on_exit() {
    let directory = tempfile::tempdir().unwrap();
    let history = directory.path().join("history");
    fs::write(&history, "echo seed\r\n").unwrap();
    let mut first = Shell::with_history(directory.path(), history.as_os_str());
    let mut second = Shell::with_history(directory.path(), history.as_os_str());
    first.expect("wbash$");
    second.expect("wbash$");
    first.send("echo first\r");
    first.expect("first");
    first.expect("wbash$");
    second.send("echo second\r");
    second.expect("second");
    second.expect("wbash$");
    first.send("exit\r");
    assert_eq!(first.exit_code(), 0);
    second.send("exit\r");
    assert_eq!(second.exit_code(), 0);

    let saved = fs::read_to_string(&history).unwrap();
    assert!(saved.lines().any(|line| line == "echo seed"));
    assert!(saved.lines().any(|line| line == "echo second"));
    assert!(!saved.lines().any(|line| line == "echo first"));
}

#[test]
fn multiline_history_honors_cmdhist_and_lithist() {
    let directory = tempfile::tempdir().unwrap();
    let history = directory.path().join("history");
    let mut shell = Shell::with_history(directory.path(), history.as_os_str());
    shell.expect("wbash$");
    shell.send("if true; then\r");
    shell.expect(">");
    shell.send("printf default\r");
    shell.expect(">");
    shell.send("fi\r");
    shell.expect("default");
    shell.expect("wbash$");
    shell.send("shopt -s lithist\r");
    shell.expect("wbash$");
    shell.send("if true; then\r");
    shell.expect(">");
    shell.send("printf literal\r");
    shell.expect(">");
    shell.send("fi\r");
    shell.expect("literal");
    shell.expect("wbash$");
    shell.send("shopt -u cmdhist\r");
    shell.expect("wbash$");
    shell.send("if true; then\r");
    shell.expect(">");
    shell.send("printf split\r");
    shell.expect(">");
    shell.send("fi\r");
    shell.expect("split");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);

    let saved = fs::read_to_string(history).unwrap();
    assert!(
        saved.contains("if true; then printf default; fi"),
        "{saved:?}"
    );
    assert!(
        saved.contains("if true; then\nprintf literal\nfi"),
        "{saved:?}"
    );
    assert!(
        saved.contains("if true; then\nprintf split\nfi"),
        "{saved:?}"
    );
}

#[test]
fn ignoreeof_requires_exit_after_the_configured_number_of_eofs() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("set -o ignoreeof; IGNOREEOF=2\r");
    shell.expect("wbash$");
    shell.send("\u{4}");
    shell.expect("Use \"exit\" to leave the shell.");
    shell.expect("wbash$");
    shell.send("\u{4}");
    shell.expect("Use \"exit\" to leave the shell.");
    shell.expect("wbash$");
    shell.send("\u{4}");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn checkwinsize_updates_columns_and_lines_after_a_command() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("shopt -s checkwinsize\r");
    shell.expect("wbash$");
    shell.send("printf 'size=%s:%s\\n' \"$COLUMNS\" \"$LINES\"\r");
    shell.expect("size=120:30");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

impl Drop for Shell {
    fn drop(&mut self) {
        unsafe { TerminateProcess(self.process.as_raw_handle(), 1) };
    }
}

#[test]
fn line_editor_completes_unicode_paths_commands_and_variables() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("日志 文件.txt"), b"").unwrap();
    fs::create_dir(directory.path().join("中文目录")).unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("prntf\u{01}\u{0b}printf\t '<%s>\\n' 日志\t\r");
    shell.expect("<日志 文件.txt>");
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' 中文\t\r");
    shell.expect("<中文目录/>");
    shell.expect("wbash$");
    shell.send("WBASH_COMPLETION_VAR=value\r");
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' $WBASH_COMPLETION_V\t\r");
    shell.expect("<value>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn line_editor_runs_completion_functions_with_context_and_options() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("tool() { printf 'arg:<%s>\\n' \"$1\"; }; suggest() { if [[ $COMP_CWORD == 1 ]]; then COMPREPLY=(start); compopt -o nospace; fi; }; complete -F suggest tool\r");
    shell.expect("wbash$");
    shell.send("tool sta\tED\r");
    shell.expect("arg:<startED>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn progcomp_option_disables_programmable_completion() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("tool() { printf '<%s>\\n' \"$1\"; }; complete -W custom tool; shopt -u progcomp\r");
    shell.expect("wbash$");
    shell.send("tool \t\r");
    shell.expect("<>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn line_editor_uses_custom_completion_wordbreaks() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("COMP_WORDBREAKS=' ;'; tool() { printf 'arg:<%s>\\n' \"$1\"; }; suggest() { COMPREPLY=(right); compopt -o nospace; }; complete -F suggest tool\r");
    shell.expect("wbash$");
    shell.send("tool left:r\t\r");
    shell.expect("arg:<right>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn no_empty_cmd_completion_skips_path_candidates() {
    let directory = tempfile::tempdir().unwrap();
    let marker = "zz_wbash_empty_completion_marker";
    fs::write(directory.path().join(format!("{marker}.exe")), b"").unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("PATH=.; shopt -s no_empty_cmd_completion\r");
    shell.expect("wbash$");
    shell.send("\t\t");
    let output = shell.collect_for(Duration::from_millis(200));
    assert!(!String::from_utf8_lossy(&output).contains(marker));
    shell.send("printf 'empty-completion-ok\\n'\r");
    shell.expect("empty-completion-ok");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn file_completion_honors_fignore_and_force_fignore() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("visible.txt"), b"").unwrap();
    fs::write(directory.path().join("visible.log"), b"").unwrap();
    fs::write(directory.path().join("only.txt"), b"").unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("FIGNORE=.txt\r");
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' vis\t\r");
    shell.expect("<visible.log>");
    shell.expect("wbash$");
    shell.send("shopt -u force_fignore\r");
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' only\t\r");
    shell.expect("<only.txt>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn directory_completion_honors_direxpand_and_dirspell() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("inside.txt"), b"").unwrap();
    fs::create_dir(directory.path().join("documents")).unwrap();
    fs::write(directory.path().join("documents").join("inside.txt"), b"").unwrap();
    let home_text = home.to_string_lossy().replace('\\', "/");
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send(&format!("HOME='{home_text}'; shopt -s direxpand\r"));
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' ~/ins\t\r");
    shell.expect(&format!("<{home_text}/inside.txt>"));
    shell.expect("wbash$");
    shell.send("shopt -s dirspell\r");
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' documens/ins\t\r");
    shell.expect("<documents/inside.txt>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn file_completion_honors_complete_fullquote() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("price$tag.txt"), b"").unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("unset tag\r");
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' pri\t\r");
    shell.expect("<price$tag.txt>");
    shell.expect("wbash$");
    shell.send("shopt -u complete_fullquote\r");
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' pri\t\r");
    shell.expect("<price.txt>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn line_editor_searches_history_and_edits_with_shortcuts() {
    let directory = tempfile::tempdir().unwrap();
    let history = directory.path().join("history");
    fs::write(&history, "printf selected > result\r\n").unwrap();
    let mut shell = Shell::with_history(directory.path(), history.as_os_str());
    shell.expect("wbash$");
    shell.send("\u{12}");
    shell.expect("reverse-i-search");
    shell.send("selected\r");
    shell.expect("wbash$");
    assert_eq!(
        fs::read(directory.path().join("result")).unwrap(),
        b"selected"
    );
    shell.send("printf 'wrong'\u{05}\u{15}printf 'edited' > shortcut\r");
    shell.expect("wbash$");
    assert_eq!(
        fs::read(directory.path().join("shortcut")).unwrap(),
        b"edited"
    );
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn line_editor_yanks_and_cycles_killed_text() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("printf '旧😀' > result\u{15}printf '新' > result\u{15}\u{19}\u{1b}y\r");
    shell.expect("wbash$");
    assert_eq!(
        fs::read(directory.path().join("result")).unwrap(),
        "旧😀".as_bytes()
    );
    shell.send("\u{19}\r");
    shell.expect("wbash$");
    assert_eq!(
        fs::read(directory.path().join("result")).unwrap(),
        "旧😀".as_bytes()
    );
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn history_search_does_not_wrap_and_can_change_direction() {
    let directory = tempfile::tempdir().unwrap();
    let history = directory.path().join("history");
    fs::write(
        &history,
        "printf old > result # selected\r\nprintf new > result # selected\r\n",
    )
    .unwrap();
    let mut shell = Shell::with_history(directory.path(), history.as_os_str());
    shell.expect("wbash$");
    shell.send("\u{12}selected");
    shell.expect("printf new > result");
    shell.send("\u{12}");
    shell.expect("old > result");
    shell.send("\u{12}");
    shell.expect("failing reverse-i-search");
    shell.send("\u{13}");
    shell.expect("orward-i-search");
    shell.send("\r");
    shell.expect("wbash$");
    assert_eq!(fs::read(directory.path().join("result")).unwrap(), b"new");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn history_histverify_reloads_expanded_command_for_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let history = directory.path().join("history");
    fs::write(&history, "printf 'from-history'\r\n").unwrap();
    let mut shell = Shell::with_history(directory.path(), history.as_os_str());
    shell.expect("wbash$");
    shell.send("shopt -s histverify\r");
    shell.expect("wbash$");
    shell.send("!printf\r");
    shell.send("\r");
    shell.expect("from-history");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn history_histreedit_reloads_failed_expansion_for_editing() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("shopt -s histreedit\r");
    shell.expect("wbash$");
    shell.send("echo !missing\r");
    shell.expect("event not found");
    shell.send("\u{15}printf 're-edited\\n'\r");
    shell.expect("re-edited");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn line_editor_transposes_characters_with_ctrl_t() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("printf body > resutl\u{14}\r");
    shell.expect("wbash$");
    shell.send("cat result\r");
    shell.expect("body");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn line_editor_moves_by_words_with_meta_b() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("printf '%s' one two\u{1b}b\u{17}\r");
    shell.expect("two");
    shell.expect("wbash$");
    shell.send("printf '%s' one two\u{1b}b\u{1b}f\u{17}\r");
    shell.expect("one");
    shell.expect("wbash$");
    shell.send("printf '%s' one two\u{1b}b\u{1b}d\r");
    shell.expect("one");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn loop_control_works_in_a_console_and_recovers_after_invalid_counts() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("for item in first second third; do if test \"$item\" = first; then continue; fi; printf 'kept:%s\\n' \"$item\"; break; done\r");
    shell.expect("kept:second");
    shell.expect("wbash$");
    shell.send("for item in once; do break bad; done\r");
    shell.expect("break: bad: numeric argument required");
    shell.expect("wbash$");
    shell.send("printf 'previous:%s\\n' \"$?\"\r");
    shell.expect("previous:128");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn case_selects_and_falls_through_in_a_console() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("touch marker; case x x) printf wrong;; esac\r");
    shell.expect("invalid 'case' command");
    shell.expect("wbash$");
    assert!(!directory.path().join("marker").exists());
    shell.send("case x in x) printf 'selected:%s\\n' x ;& skip) ;;& miss) printf wrong;; x) case y in y) printf 'nested:%s\\n' y;; esac;; esac\r");
    shell.expect("selected:x");
    shell.expect("nested:y");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn here_documents_read_body_lines_with_a_secondary_prompt() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("value='interactive body'\r");
    shell.expect("wbash$");
    shell.send("cat <<END\r");
    shell.expect(">");
    shell.send("$value\r");
    shell.expect(">");
    shell.send("END\r");
    shell.expect("interactive body");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn here_strings_expand_input_words_in_a_console() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("value='interactive here string'\r");
    shell.expect("wbash$");
    shell.send("cat <<< \"$value\"\r");
    shell.expect("interactive here string");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn read_prompts_on_console_input_and_sets_an_indexed_element() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("read -p \"$(printf 'value-%s> ' prompt)\" 'values[2]' > stdout.log\r");
    shell.expect("value-prompt>");
    shell.send("two words\r");
    shell.expect("wbash$");
    shell.send("printf 'stored:<%s>\\n' \"${values[2]}\"\r");
    shell.expect("stored:<two words>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
    assert!(
        fs::read(directory.path().join("stdout.log"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn ansi_c_quoted_words_expand_in_a_console() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' $'\\101'\r");
    shell.expect("<A>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn array_star_preserves_elements_when_ifs_is_empty_in_a_console() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send(
        "IFS=; values=(bob joe); set ${values[*]}; printf '%s:%s:%s\\n' \"$#\" \"$1\" \"$2\"\r",
    );
    shell.expect("2:bob:joe");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn function_keyword_definitions_work_in_a_console() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("function greet { printf '<%s>\\n' \"$1\"; }\r");
    shell.expect("wbash$");
    shell.send("greet 'two words'\r");
    shell.expect("<two words>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn function_keyword_if_bodies_work_in_a_console() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("function choose if [ \"$1\" = yes ]; then printf yes; else printf no; fi\r");
    shell.expect("wbash$");
    shell.send("choose yes; choose no\r");
    shell.expect("yesno");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn incomplete_commands_read_more_lines_with_a_secondary_prompt() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' 'continued\r");
    shell.expect(">");
    shell.send("quote'\r");
    shell.expect("quote>");
    shell.expect("wbash$");
    shell.send("printf 'pipeline'\r");
    shell.expect("wbash$");
    shell.send("printf 'left' |\r");
    shell.expect(">");
    shell.send("cat\r");
    shell.expect("left");
    shell.expect("wbash$");
    shell.send("if true; then\r");
    shell.expect(">");
    shell.send("printf 'compound'\r");
    shell.expect(">");
    shell.send("fi\r");
    shell.expect("compound");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn ps1_and_ps2_customize_interactive_prompts() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("PS1='main> '; PS2='cont> '\r");
    shell.expect("main>");
    shell.send("printf '<%s>\\n' 'continued\r");
    shell.expect("cont>");
    shell.send("quote'\r");
    shell.expect("<continued");
    shell.expect("quote>");
    shell.expect("main>");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn prompt_escapes_are_expanded_in_the_interactive_prompt() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("PS1='line\\n\\$> '\r");
    shell.expect("line");
    shell.expect("$>");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn dynamic_prompt_escapes_follow_shell_identity_and_directory() {
    let directory = tempfile::tempdir().unwrap();
    let directory_name = directory.path().file_name().unwrap().to_string_lossy();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("USERNAME=prompt-user COMPUTERNAME=prompt-host PS1='\\u@\\h> '\r");
    shell.expect("prompt-user@prompt-host>");
    shell.send("PS1='dir:\\W> '\r");
    let expected = format!("dir:{directory_name}>");
    shell.expect(&expected);
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn job_count_prompt_escape_tracks_visible_background_jobs() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("PS1='jobs:\\j> '\r");
    shell.expect("jobs:0>");
    shell.send("sleep 1 &\r");
    shell.expect("jobs:1>");
    shell.send("wait\r");
    shell.expect("jobs:0>");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn prompt_escapes_distinguish_short_and_full_host_and_version() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("COMPUTERNAME=prompt-host.example.test PS1='\\h|\\H|\\v|\\V> '\r");
    shell.expect("prompt-host|prompt-host.example.test|4.4|");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn prompt_time_and_shell_name_escapes_are_expanded() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("PS1='\\s|\\D{%Y}|\\A|\\t|end> '\r");
    let year = jiff::Zoned::now().strftime("%Y").to_string();
    shell.expect(&format!("wbash|{year}|"));
    shell.expect("|end>");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn promptvars_expands_prompt_words_and_can_be_disabled() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("label=ready; PS1='${label}:$?> '\r");
    shell.expect("ready:0>");
    shell.send("false\r");
    shell.expect("ready:1>");
    shell.send("shopt -u promptvars\r");
    shell.expect("${label}:$?>");
    shell.send("shopt -s promptvars; label=changed\r");
    shell.expect("changed:0>");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn prompt_numbers_follow_command_and_history_state() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("history -c; PS1='number:\\#:\\!> '\r");
    shell.expect("number:2:1>");
    shell.send(":\r");
    shell.expect("number:3:2>");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn working_directory_prompt_only_abbreviates_a_matching_home_prefix() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("HOME=/alpha PWD=/bravo/child PS1='path:\\w> '\r");
    shell.expect("path:/bravo/child>");
    shell.send("PWD=/alpha/child\r");
    shell.expect("path:~/child>");
    shell.send("PWD=/alphabet/child\r");
    shell.expect("path:/alphabet/child>");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn arithmetic_commands_update_variables_and_keep_the_console_usable() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("count=0; (( count++ )); printf 'increment:%s:%s\\n' \"$count\" \"$?\"\r");
    shell.expect("increment:1:1");
    shell.expect("wbash$");
    shell.send("(( 1/0 )); printf 'after:%s\\n' \"$?\"\r");
    shell.expect("division by 0");
    shell.expect("after:1");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn arithmetic_for_loops_run_in_the_console() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("total=0; for ((i=0; i<4; i++)); do ((total+=i)); done; printf 'loop:%s:%s\\n' \"$total\" \"$i\"\r");
    shell.expect("loop:6:4");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn test_builtins_work_in_an_interactive_shell() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("present"), b"content").unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("test -t 0 && printf 'terminal-stdin=true\\n'; test -t 1 && printf 'terminal-stdout=true\\n'; test -t 2 && printf 'terminal-stderr=true\\n'; if test -f present && [ value = value ]; then printf 'condition=true\\n'; fi\r");
    shell.expect("terminal-stdin=true");
    shell.expect("terminal-stdout=true");
    shell.expect("terminal-stderr=true");
    shell.expect("condition=true");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn terminal_tests_follow_redirected_descriptors_in_a_console() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("input"), b"content").unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("test -t 0 < input || printf 'input-redirected\\n'; [[ -t 1 ]] > output || printf 'output-redirected\\n'; exec 9> extra; test -t 9 || printf 'extra-redirected\\n'; exec 9>&-\r");
    shell.expect("input-redirected");
    shell.expect("output-redirected");
    shell.expect("extra-redirected");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn sourced_files_expand_interactive_aliases() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("alias.sh"), b"say\n").unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("alias say='printf \"%s-%s\\n\" alias expanded'\r");
    shell.expect("wbash$");
    shell.send("source alias.sh\r");
    shell.expect("alias-expanded");
    shell.expect("wbash$");
    shell.send("source alias.sh | cat\r");
    shell.expect("alias-expanded");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn expand_aliases_option_persists_across_interactive_commands() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("alias say='printf alias-enabled\\n'\r");
    shell.expect("wbash$");
    shell.send("shopt -u expand_aliases\r");
    shell.expect("wbash$");
    shell.send("say 2>/dev/null; printf 'disabled=%s\\n' \"$?\"\r");
    shell.expect("disabled=127");
    shell.expect("wbash$");
    shell.send("shopt -s expand_aliases\r");
    shell.expect("wbash$");
    shell.send("say\r");
    shell.expect("alias-enabled");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn globstar_option_persists_across_interactive_commands() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir_all(directory.path().join("tree/sub")).unwrap();
    fs::write(directory.path().join("tree/top.txt"), b"").unwrap();
    fs::write(directory.path().join("tree/sub/bottom.txt"), b"").unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("printf 'off=%s\\n' tree/**/*.txt\r");
    shell.expect("off=tree/sub/bottom.txt");
    shell.expect("wbash$");
    shell.send("shopt -s globstar\r");
    shell.expect("wbash$");
    shell.send("printf 'on=%s\\n' tree/**/*.txt | cat\r");
    shell.expect("on=tree/sub/bottom.txt");
    shell.expect("on=tree/top.txt");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn nounset_reports_unbound_parameters_and_keeps_the_console_usable() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("set -u\r");
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' \"$missing\"\r");
    shell.expect("missing: unbound variable");
    shell.expect("wbash$");
    shell.send("printf 'previous:%s\\n' \"$?\"\r");
    shell.expect("previous:1");
    shell.expect("wbash$");
    shell.send("let missing && printf 'unexpected\\n'\r");
    shell.expect("missing: unbound variable");
    shell.expect("wbash$");
    shell.send("printf 'after-let:%s\\n' \"$?\"\r");
    shell.expect("after-let:1");
    shell.expect("wbash$");
    shell.send("set +u; printf 'recovered:<%s>\\n' \"$missing\"\r");
    shell.expect("recovered:<>");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn sourced_files_expand_aliases_when_the_next_complete_command_is_read() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("alias.sh"),
        br#"say
alias say='printf "%s-%s\n" second alias'; say
if true; then
    alias say='printf "%s-%s\n" third alias'
    say
fi
say
"#,
    )
    .unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("alias say='printf \"%s-%s\\n\" first alias'\r");
    shell.expect("wbash$");
    shell.send("source alias.sh\r");
    shell.expect("first-alias");
    shell.expect("first-alias");
    shell.expect("second-alias");
    shell.expect("third-alias");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

#[test]
fn public_entry_reports_a_missing_command_string() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_wbash"))
        .arg("-c")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(result.stdout.is_empty());
    assert!(result.stderr.starts_with(b"usage: wbash [-c command "));
}

#[test]
fn more_pages_a_file_and_returns_to_the_shell() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("pager rows"),
        b"pager line one\npager line two\npager line three\npager line four\npager line five\n",
    )
    .unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("more -2 \"pager rows\"\r");
    shell.expect("pager line two");
    shell.send(" ");
    shell.expect("pager line four");
    shell.send("q");
    shell.expect("wbash$");
    shell.send("cat \"pager rows\" | more -2\r");
    shell.expect("pager line two");
    shell.send(" ");
    shell.expect("pager line four");
    shell.send("q");
    shell.expect("wbash$");
    shell.send("printf 'pager done %s\\n' ok\r");
    shell.expect("pager done ok");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn less_pages_searches_and_reads_piped_input() {
    let directory = tempfile::tempdir().unwrap();
    let rows: String = (1..=100)
        .map(|number| format!("pager row {number:03}\n"))
        .collect();
    fs::write(directory.path().join("pager rows"), rows).unwrap();
    fs::write(directory.path().join("next file"), b"second page file\n").unwrap();

    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("less -I \"pager rows\" \"next file\"\r");
    shell.expect("pager row 029");
    shell.send(" ");
    shell.expect("pager row 058");
    shell.send("b");
    shell.expect("pager row 001");
    shell.send("/PAGER ROW 090\r");
    shell.expect("pager row 090");
    shell.send(":n");
    shell.expect("second page file");
    shell.send(":p");
    shell.expect("pager row 090");
    shell.send("q");
    shell.expect("wbash$");

    shell.send("cat \"pager rows\" | less\r");
    shell.expect("pager row 029");
    shell.send("G");
    shell.expect("pager row 100");
    shell.send("g");
    shell.expect("pager row 001");
    shell.send("q");
    shell.expect("wbash$");
    shell.send("less +G \"pager rows\"\r");
    shell.expect("pager row 100");
    shell.send("q");
    shell.expect("wbash$");
    shell.send("less -F \"next file\"\r");
    shell.expect("second page file");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn compressed_pagers_read_gzip_in_the_console() {
    let directory = tempfile::tempdir().unwrap();
    let file = fs::File::create(directory.path().join("pager rows.gz")).unwrap();
    let mut gzip = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    for number in 1..=90 {
        writeln!(gzip, "compressed row {number:03}").unwrap();
    }
    gzip.finish().unwrap();

    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("zless \"pager rows.gz\"\r");
    shell.expect("compressed row 029");
    shell.send("/compressed row 080\r");
    shell.expect("compressed row 080");
    shell.send("q");
    shell.expect("wbash$");

    shell.send("cat \"pager rows.gz\" | zmore\r");
    shell.expect("compressed row 029");
    shell.send(" ");
    shell.expect("compressed row 058");
    shell.send("q");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn console_preserves_quotes_and_cwd_and_recovers_from_interruptions() {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let directory = std::env::temp_dir().join(format!(
        "wbash-console-{}-{}",
        std::process::id(),
        timestamp.as_nanos()
    ));
    let work = directory.join("child folder");
    let logs = work.join("日志");
    let log = logs.join("build log.txt");
    fs::create_dir_all(&logs).unwrap();
    fs::write(&log, b"first\nCentOS 8\n").unwrap();

    let mut shell = Shell::start(&directory);
    shell.expect("wbash$");
    shell.send("cd \"child folder\"\r");
    shell.expect("wbash$");
    shell.send("cat \"日志\\build log.txt\" | grep -n \"CentOS\"\r");
    shell.expect("2:CentOS 8");
    shell.expect("wbash$");
    shell.send(
        "tac \"日志/build log.txt\" | fgrep -n \"CentOS 8\" && printf '<%s>\\n' conditional\r",
    );
    shell.expect("1:CentOS 8");
    shell.expect("<conditional>");
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' \"$(head -n 1 \"日志\\build log.txt\")\"\r");
    shell.expect("<first>");
    shell.expect("wbash$");
    shell.send("alias show='cat \"日志\\build log.txt\"'\r");
    shell.expect("wbash$");
    shell.send("show | grep -n CentOS\r");
    shell.expect("2:CentOS 8");
    shell.expect("wbash$");
    shell.send("unalias show\r");
    shell.expect("wbash$");

    shell.send("echo \"discard this input");
    shell.expect("discard this input");
    shell.send("\u{3}");
    shell.expect("wbash$");
    shell.send("tail -n 1 -f \"日志\\build log.txt\" | cat\r");
    shell.expect("CentOS 8");
    shell.send("\u{3}");
    shell.expect("wbash$");
    shell.send(
        "printf '<%s>\\n' \"$(cat missing-substitution-marker; tail -n 1 -f \"日志\\build log.txt\")\"\r",
    );
    shell.expect("cat: missing-substitution-marker:");
    shell.send("\u{3}");
    shell.expect("wbash$");
    shell.send("printf '<%s>\\n' \"$?\" \"\"\r");
    shell.expect("<130>");
    shell.expect("<>");
    shell.expect("wbash$");
    shell.send("exit 1 2\r");
    shell.expect("exit: too many arguments");
    shell.expect("wbash$");
    shell.send("exit \"$?\"\r");
    assert_eq!(shell.exit_code(), 1);
    drop(shell);
    fs::remove_file(log).unwrap();
    fs::remove_dir(logs).unwrap();
    fs::remove_dir(work).unwrap();
    fs::remove_dir(directory).unwrap();
}

#[test]
fn console_interrupt_trap_preserves_background_jobs() {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let directory = std::env::temp_dir().join(format!(
        "wbash-signal-{}-{}",
        std::process::id(),
        timestamp.as_nanos()
    ));
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("marker"), b"foreground-ready\n").unwrap();
    let mut shell = Shell::start(&directory);
    shell.expect("wbash$");
    shell.send("trap 'printf \"%s%s\\n\" caught -INT' INT\r");
    shell.expect("wbash$");
    shell.send("{ sleep 3; printf done >background; } &\r");
    shell.expect("wbash$");
    shell.send("pid=$!\r");
    shell.expect("wbash$");
    shell.send("tail -n 1 -f marker; printf '%s%s\\n' con tinued\r");
    shell.expect("foreground-ready");
    shell.send("\u{3}");
    shell.expect("caught-INT");
    shell.expect("continued");
    shell.expect("wbash$");
    shell.send("wait \"$pid\"; printf '%s' \"$?\" >wait-result; printf '%s%s\\n' finish ed\r");
    shell.expect("finished");
    shell.expect("wbash$");
    assert_eq!(fs::read(directory.join("wait-result")).unwrap(), b"0");
    assert_eq!(fs::read(directory.join("background")).unwrap(), b"done");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
    drop(shell);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn foregrounded_background_job_receives_console_input() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("{ read value; printf 'foreground-value:%s\\n' \"$value\"; } &\r");
    shell.expect("wbash$");
    shell.send("fg %1\r");
    shell.expect("{ read value; printf 'foreground-value:%s\\n' \"$value\"; }");
    shell.send("from-foreground\r");
    shell.expect("foreground-value:from-foreground");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn foregrounded_job_receives_unicode_console_input() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("{ read value; printf 'unicode-value:%s\\n' \"$value\"; } &\r");
    shell.expect("wbash$");
    shell.send("fg %1\r");
    shell.expect("{ read value; printf 'unicode-value:%s\\n' \"$value\"; }");
    shell.send("中文😀\r");
    shell.expect("unicode-value:中文😀");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn line_editor_accepts_supplementary_unicode_characters() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("printf 'editor-value:%s\\n' '中文😀'\r");
    shell.expect("editor-value:中文😀");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn foregrounding_one_background_job_keeps_another_job_usable() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("{ read first; printf 'first:%s\\n' \"$first\"; } &\r");
    shell.expect("wbash$");
    shell.send("{ read second; printf 'second:%s\\n' \"$second\"; } &\r");
    shell.expect("wbash$");
    shell.send("fg %1\r");
    shell.expect("{ read first; printf 'first:%s\\n' \"$first\"; }");
    shell.send("one\r");
    shell.expect("first:one");
    shell.expect("wbash$");
    shell.send("fg %2\r");
    shell.expect("{ read second; printf 'second:%s\\n' \"$second\"; }");
    shell.send("two\r");
    shell.expect("second:two");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn ctrl_z_stops_a_direct_foreground_process_and_fg_resumes_it() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    let executable = env!("CARGO_BIN_EXE_wbash").replace('\\', "/");
    shell.send(&format!(
        "'{executable}' -c 'printf \"direct-%s\\\\n\" ready; read value; printf \"direct:%s\\\\n\" \"$value\"'\r"
    ));
    shell.expect("direct-ready");
    shell.send("\u{1a}");
    shell.expect("Stopped");
    shell.expect("wbash$");
    shell.send("fg %1\r");
    shell.expect("direct-%s");
    shell.send("resumed\r");
    shell.expect("direct:resumed");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn ctrl_z_stops_a_foregrounded_job_and_fg_resumes_it() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("{ read value; printf 'resumed:%s\\n' \"$value\"; } &\r");
    shell.expect("wbash$");
    shell.send("fg %1\r");
    shell.expect("{ read value; printf 'resumed:%s\\n' \"$value\"; }");
    shell.send("\u{1a}");
    shell.expect("Stopped");
    shell.expect("wbash$");
    shell.send("fg %1\r");
    shell.expect("{ read value; printf 'resumed:%s\\n' \"$value\"; }");
    shell.send("after-stop\r");
    shell.expect("resumed:after-stop");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn ctrl_z_preserves_input_after_the_stop_character() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("{ read value; printf 'resumed:%s\\n' \"$value\"; } &\r");
    shell.expect("wbash$");
    shell.send("fg %1\r");
    shell.expect("{ read value; printf 'resumed:%s\\n' \"$value\"; }");
    shell.send("before\u{1a}printf 'shell-after\\n'\r");
    shell.expect("Stopped");
    shell.expect("shell-after");
    shell.send("fg %1\r");
    shell.expect("{ read value; printf 'resumed:%s\\n' \"$value\"; }");
    shell.send("\r");
    shell.expect("resumed:before");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn huponexit_honors_disown_h() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("shopt -s huponexit\r");
    shell.expect("wbash$");
    shell.send("(sleep 1; printf kept >kept) &\r");
    shell.expect("wbash$");
    shell.send("(sleep 1; printf dropped >dropped) &\r");
    shell.expect("wbash$");
    shell.send("disown -h %1\r");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(fs::read(directory.path().join("kept")).unwrap(), b"kept");
    assert!(!directory.path().join("dropped").exists());
}

#[test]
fn checkjobs_defers_interactive_exit_until_confirmed() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("shopt -s checkjobs\r");
    shell.expect("wbash$");
    shell.send("sleep 3 &\r");
    shell.expect("wbash$");
    shell.send("exit\r");
    shell.expect("[1]+  Running");
    shell.expect("There are running jobs.");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn notify_reports_completed_background_jobs_without_a_new_command() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("set -o notify\r");
    shell.expect("wbash$");
    shell.send("sleep 1 &\r");
    shell.expect("wbash$");
    shell.expect("[1]+  Done");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn completed_background_jobs_are_reported_before_the_next_prompt() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("sleep 1 &\r");
    shell.expect("wbash$");
    std::thread::sleep(Duration::from_secs(2));
    shell.send(":\r");
    shell.expect("[1]+  Done");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn wait_n_consumes_a_job_after_prompt_notification() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("(sleep 0.1; exit 7) &\r");
    shell.expect("wbash$");
    shell.send("sleep 0.3\r");
    shell.expect("[1]+  Exit 7");
    shell.expect("wbash$");
    shell.send("wait -n; printf 'status:%s\\n' \"$?\"\r");
    shell.expect("status:7");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn kill_jobspec_signals_nested_members_of_an_inherited_job_group() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    let binary = env!("CARGO_BIN_EXE_wbash").replace('\\', "/");
    shell.expect("wbash$");
    shell.send(&format!(
        "{{ '{binary}' -c 'trap \"printf group >group-trap; exit 0\" USR1; printf ready >child-ready; while :; do sleep 0.05; done'; }} &\r"
    ));
    shell.expect("wbash$");
    shell.send("for ((attempt=0; attempt<100; attempt++)); do [[ -f child-ready ]] && break; sleep 0.05; done\r");
    shell.expect("wbash$");
    shell.send("test -f child-ready; printf 'ready:%s\\n' \"$?\"\r");
    shell.expect("ready:0");
    shell.expect("wbash$");
    shell.send("kill -USR1 %1; printf 'group-kill:%s\\n' \"$?\"\r");
    shell.expect("group-kill:0");
    shell.expect("wbash$");
    shell.send("sleep 2.2\r");
    shell.expect("wbash$");
    shell.send("test -f group-trap; printf 'group:%s\\n' \"$?\"\r");
    shell.expect("group:0");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
    assert_eq!(
        fs::read(directory.path().join("group-trap")).unwrap(),
        b"group"
    );
}

#[test]
fn asynchronous_traps_wake_the_line_editor() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("trap 'printf caught' USR1\r");
    shell.expect("wbash$");
    shell.send(&format!("(sleep 0.2; kill -USR1 {}) &\r", shell.pid()));
    shell.expect("wbash$");
    shell.expect("caught");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn asynchronous_sigchld_wakes_the_line_editor() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("trap 'printf chld' CHLD\r");
    shell.expect("wbash$");
    shell.send("(sleep 0.2) &\r");
    shell.expect("wbash$");
    shell.expect("chld");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}

#[test]
fn interrupting_a_foregrounded_job_releases_input_and_keeps_shell_usable() {
    let directory = tempfile::tempdir().unwrap();
    let mut shell = Shell::start(directory.path());
    shell.expect("wbash$");
    shell.send("{ read value; printf 'unexpected:%s\\n' \"$value\"; } &\r");
    shell.expect("wbash$");
    shell.send("fg %1\r");
    shell.expect("{ read value; printf 'unexpected:%s\\n' \"$value\"; }");
    shell.send("\u{3}");
    shell.expect("wbash$");
    shell.send("printf 'after-interrupt\\n'\r");
    shell.expect("after-interrupt");
    shell.expect("wbash$");
    shell.send("exit\r");
    assert_eq!(shell.exit_code(), 0);
}
