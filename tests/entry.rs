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
fn public_command_string_maps_high_ansi_c_bytes_to_windows_unicode() {
    let result = Command::new(env!("CARGO_BIN_EXE_wbash"))
        .args(["-c", r#"printf '<%s>\n' $'\377' $'\xFF'"#])
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"<\xc3\xbf>\n<\xc3\xbf>\n");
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
            .args(arguments)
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
    let output = Command::new(WBASH)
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
    assert_eq!(
        result.stdout,
        b"declare -a BASH_ARGC=()\ndeclare -a BASH_ARGV=()\ndeclare -a BASH_LINENO=([0]=\"0\")\ndeclare -a BASH_SOURCE=([0]=\"./array-list.sh\")\ndeclare -ar BASH_VERSINFO=([0]=\"4\" [1]=\"4\" [2]=\"20\" [3]=\"1\" [4]=\"release\" [5]=\"x86_64-redhat-linux-gnu\")\ndeclare -a DIRSTACK=()\ndeclare -a FUNCNAME\ndeclare -a GROUPS=()\ncontext:<./array-list.sh><0><0><0><0><1><1>\n"
    );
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
    assert_eq!(result.stderr, b"declare: WBASH_PRINT_MISSING: not found\n");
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
        b"declare: WBASH_EMPTY_SUBSCRIPT[]: bad array subscript\n\
declare: `[]=value': not a valid identifier\n"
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
        b"declare: WBASH_DECL_PLUS_ARRAY: cannot destroy array variables in this way\n"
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
        b"unset: WBASH_UNSET_SCALAR: not an array variable\n"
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
            r#"value=abcabc; replacement='two words'; printf '<%s>\n' "${value/b/X}" "${value//b/X}" "${value/#a/X}" "${value/%c/X}" "${value/z/X}" "${value/b/$replacement}" "${value/b*c/X}""#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"<aXcabc>\n<aXcaXc>\n<Xbcabc>\n<abcabX>\n<abcabc>\n<atwo wordscabc>\n<aX>\n"
    );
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
            "scalar_target='two words'; scalar_name=scalar_target; printf 'quoted:<%s>\\n' \"${!scalar_name}\"; printf 'split:<%s>\\n' ${!scalar_name}; environment_name=WBASH_INDIRECT_ENV; printf 'environment:<%s>\\n' \"${!environment_name}\"; array_name='values[3]'; values[3]='array item'; printf 'array:<%s>\\n' \"${!array_name}\"; positional_name=1; set -- first second; printf 'positional:<%s>\\n' \"${!positional_name}\"; unset missing; missing_name=missing; printf 'unset:<%s>\\n' \"${!missing_name}\"",
        ])
        .env("WBASH_INDIRECT_ENV", "via environment")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"quoted:<two words>\nsplit:<two>\nsplit:<words>\nenvironment:<via environment>\narray:<array item>\npositional:<first>\nunset:<>\n"
    );
    assert!(output.stderr.is_empty());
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
            "arithmetic variable required",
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
"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        result.stdout,
        b"colon:0\ntrue:0\nfalse:1\nnot-true:1\nnot-false:0\nor\nand\npipeline:1\n! true\nif-negated\nbuiltin\nbuiltin\nbuiltin\n"
    );
    assert!(result.stderr.is_empty(), "{result:?}");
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
        ("touch marker; for 1item in one; do printf bad; done", 2),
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
