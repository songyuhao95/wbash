use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{
    aliases::Aliases,
    children::BackgroundJob,
    command_cache::CommandCache,
    glob::PatternLocale,
    history::History,
    job_control::{self, JobSpecError},
    shell::{UnboundParameter, valid_variable_name},
    shell_text,
};

pub(crate) const DEFAULT_IFS: &str = " \t\n";

/// Look up an inherited environment variable under its exact spelling.
///
/// Windows compares environment names case-insensitively, so
/// `std::env::var_os("tmp")` finds `TMP`. Shell variables are
/// case-sensitive, and letting the two names alias makes assignments like
/// `tmp=$(...)` destroy the temporary directory lookup.
fn inherited_environment(name: &str) -> Option<OsString> {
    if let Some((_, value)) = std::env::vars_os().find(|(key, _)| key == OsStr::new(name)) {
        return Some(value);
    }
    // Windows environment names are case-insensitive, and parents commonly
    // spell the search path `Path` while scripts ask for `$PATH`. Canonical
    // all-uppercase shell names therefore accept any Windows spelling, while
    // lowercase names stay exact so `tmp=...` does not alias `TMP`.
    let canonical = name.bytes().all(|byte| !byte.is_ascii_lowercase());
    if !canonical {
        return None;
    }
    std::env::vars_os()
        .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

fn valid_nameref_target(target: &str) -> bool {
    valid_variable_name(target) || crate::shell::array_parameter(target).is_some()
}

pub(crate) struct BuiltinDiagnostics<'a> {
    pub(crate) program: &'a str,
    pub(crate) location: Option<(&'a OsStr, usize)>,
    pub(crate) errors: &'a mut dyn Write,
    pub(crate) extra: &'a mut std::collections::BTreeMap<u32, std::fs::File>,
    pub(crate) read_handle: Option<usize>,
    pub(crate) terminals: BTreeSet<u32>,
    pub(crate) device_descriptors: std::collections::BTreeMap<u32, std::fs::File>,
    pub(crate) child_times: crate::children::CpuTimes,
}

impl BuiltinDiagnostics<'_> {
    fn report(&mut self, message: std::fmt::Arguments<'_>) {
        let program = self.program;
        self.report_runtime(format_args!("{program}: {message}"));
    }

    fn report_runtime(&mut self, message: std::fmt::Arguments<'_>) {
        if let Some((name, line)) = self.location {
            let _ = writeln!(
                self.errors,
                "{}: line {line}: {message}",
                shell_text::to_native(name).to_string_lossy()
            );
        } else {
            let _ = writeln!(self.errors, "{message}");
        }
    }
}

enum GetoptsOutcome<'a> {
    End,
    Invalid {
        option: char,
        silent: bool,
    },
    Missing {
        option: char,
        silent: bool,
    },
    Option {
        option: char,
        argument: Option<&'a str>,
    },
}

fn report_getopts(
    location: Option<(&OsStr, usize)>,
    errors: &mut dyn Write,
    message: std::fmt::Arguments<'_>,
) {
    if let Some((name, line)) = location.filter(|(_, line)| *line > 0) {
        let _ = writeln!(
            errors,
            "{}: line {line}: getopts: {message}",
            shell_text::to_native(name).to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "getopts: {message}");
    }
}

fn report_getopts_runtime(
    location: Option<(&OsStr, usize)>,
    errors: &mut dyn Write,
    message: std::fmt::Arguments<'_>,
) {
    if let Some((name, line)) = location {
        let _ = writeln!(
            errors,
            "{}: line {line}: {message}",
            shell_text::to_native(name).to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "{message}");
    }
}

fn report_builtin_runtime(
    program: &str,
    location: Option<(&OsStr, usize)>,
    errors: &mut dyn Write,
    message: std::fmt::Arguments<'_>,
) {
    if let Some((name, line)) = location.filter(|(_, line)| *line > 0) {
        let _ = writeln!(
            errors,
            "{}: line {line}: {program}: {message}",
            shell_text::to_native(name).to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "{program}: {message}");
    }
}

const SHOPT_OPTIONS: &[(&str, bool)] = &[
    ("autocd", false),
    ("cdable_vars", false),
    ("cdspell", false),
    ("checkhash", false),
    ("checkjobs", false),
    ("checkwinsize", false),
    ("cmdhist", true),
    ("compat31", false),
    ("compat32", false),
    ("compat40", false),
    ("compat41", false),
    ("compat42", false),
    ("compat43", false),
    ("complete_fullquote", true),
    ("direxpand", false),
    ("dirspell", false),
    ("dotglob", false),
    ("execfail", false),
    ("expand_aliases", false),
    ("extdebug", false),
    ("extglob", false),
    ("extquote", true),
    ("failglob", false),
    ("force_fignore", true),
    ("globasciiranges", false),
    ("globstar", false),
    ("gnu_errfmt", false),
    ("histappend", false),
    ("histreedit", false),
    ("histverify", false),
    ("hostcomplete", false),
    ("huponexit", false),
    ("inherit_errexit", false),
    ("interactive_comments", false),
    ("lastpipe", false),
    ("lithist", false),
    ("login_shell", false),
    ("mailwarn", false),
    ("no_empty_cmd_completion", false),
    ("nocaseglob", false),
    ("nocasematch", false),
    ("nullglob", false),
    ("progcomp", true),
    ("promptvars", true),
    ("restricted_shell", false),
    ("shift_verbose", false),
    ("sourcepath", true),
    ("syslog_history", false),
    ("varredir_close", false),
    ("xpg_echo", false),
];

const EXTENDED_SHOPT_OPTIONS: &[&str] = &["localvar_inherit", "localvar_unset"];

const SET_OPTIONS: &[(&str, bool)] = &[
    ("allexport", false),
    ("braceexpand", true),
    ("emacs", false),
    ("errexit", false),
    ("errtrace", false),
    ("functrace", false),
    ("hashall", true),
    ("histexpand", false),
    ("history", false),
    ("ignoreeof", false),
    ("interactive-comments", true),
    ("keyword", false),
    ("monitor", false),
    ("noclobber", false),
    ("noexec", false),
    ("noglob", false),
    ("nolog", false),
    ("notify", false),
    ("nounset", false),
    ("onecmd", false),
    ("physical", false),
    ("pipefail", false),
    ("posix", false),
    ("privileged", false),
    ("verbose", false),
    ("vi", false),
    ("xtrace", false),
];

const SIGNALS: &[(&str, i32)] = &[
    ("HUP", 1),
    ("INT", 2),
    ("QUIT", 3),
    ("ILL", 4),
    ("TRAP", 5),
    ("ABRT", 6),
    ("BUS", 7),
    ("FPE", 8),
    ("KILL", 9),
    ("USR1", 10),
    ("SEGV", 11),
    ("USR2", 12),
    ("PIPE", 13),
    ("ALRM", 14),
    ("TERM", 15),
    ("STKFLT", 16),
    ("CHLD", 17),
    ("CONT", 18),
    ("STOP", 19),
    ("TSTP", 20),
    ("TTIN", 21),
    ("TTOU", 22),
    ("URG", 23),
    ("XCPU", 24),
    ("XFSZ", 25),
    ("VTALRM", 26),
    ("PROF", 27),
    ("WINCH", 28),
    ("IO", 29),
    ("PWR", 30),
    ("SYS", 31),
];

pub(crate) fn signal_spec(specification: &str) -> Option<i32> {
    if let Ok(number) = specification.parse::<i32>() {
        return (0..=64).contains(&number).then_some(number);
    }
    let specification = specification.to_ascii_uppercase();
    let name = specification.strip_prefix("SIG").unwrap_or(&specification);
    SIGNALS
        .iter()
        .find(|(signal, _)| *signal == name)
        .map(|(_, number)| *number)
}

pub(crate) fn signal_name(number: i32) -> Option<&'static str> {
    SIGNALS
        .iter()
        .find(|(_, signal)| *signal == number)
        .map(|(name, _)| *name)
}

fn write_job_runtime_error(
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    message: std::fmt::Arguments<'_>,
) {
    if let Some((name, line)) = location {
        let _ = writeln!(
            errors,
            "{}: line {line}: {message}",
            shell_text::to_native(name).to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "{message}");
    }
}

fn write_job_error_at(
    errors: &mut dyn Write,
    builtin: &str,
    specification: &str,
    error: JobSpecError,
    location: Option<(&OsStr, usize)>,
) {
    let message = match error {
        JobSpecError::NotFound => "no such job",
        JobSpecError::Ambiguous => "ambiguous job spec",
    };
    write_job_runtime_error(
        errors,
        location,
        format_args!("{builtin}: {specification}: {message}"),
    );
}

fn write_signal_table(output: &mut dyn Write) {
    for chunk in SIGNALS.chunks(4) {
        for (index, (name, number)) in chunk.iter().enumerate() {
            let _ = write!(output, "{number:>2}) SIG{name:<8}");
            if index + 1 < chunk.len() {
                let _ = write!(output, "\t");
            }
        }
        let _ = writeln!(output);
    }
}

fn trap_signal_display(signal: &str) -> String {
    if matches!(signal, "EXIT" | "DEBUG" | "ERR" | "RETURN") {
        signal.to_owned()
    } else {
        format!("SIG{signal}")
    }
}

fn write_builtin_error(
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    program: &str,
    message: std::fmt::Arguments<'_>,
) -> io::Result<()> {
    if let Some((name, line)) = location {
        writeln!(
            errors,
            "{}: line {line}: {program}: {message}",
            shell_text::to_native(name).to_string_lossy()
        )
    } else {
        writeln!(errors, "{program}: {message}")
    }
}

fn update_read_character_count(byte: u8, characters_read: &mut usize, utf8_remaining: &mut usize) {
    if byte & 0xc0 == 0x80 {
        if *utf8_remaining > 0 {
            *utf8_remaining -= 1;
        }
    } else {
        *characters_read += 1;
        *utf8_remaining = match byte {
            0xc2..=0xdf => 1,
            0xe0..=0xef => 2,
            0xf0..=0xf4 => 3,
            _ => 0,
        };
    }
}

fn wait_input_ready(handle: Option<usize>, milliseconds: u32, poll_only: bool) -> io::Result<bool> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;
        let Some(handle) = handle else {
            return Ok(true);
        };
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(u64::from(milliseconds));
        loop {
            let mut available = 0u32;
            let ok = unsafe {
                PeekNamedPipe(
                    handle as *mut core::ffi::c_void,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut available,
                    std::ptr::null_mut(),
                )
            };
            if ok != 0 {
                if available > 0 {
                    return Ok(true);
                }
                if poll_only {
                    return Ok(false);
                }
            } else {
                if poll_only {
                    use windows_sys::Win32::Storage::FileSystem::{
                        FILE_CURRENT, FILE_TYPE_DISK, GetFileSizeEx, GetFileType, SetFilePointerEx,
                    };
                    if unsafe { GetFileType(handle as *mut core::ffi::c_void) } == FILE_TYPE_DISK {
                        let mut size = 0i64;
                        let mut position = 0i64;
                        if unsafe {
                            GetFileSizeEx(handle as *mut core::ffi::c_void, &mut size) != 0
                                && SetFilePointerEx(
                                    handle as *mut core::ffi::c_void,
                                    0,
                                    &mut position,
                                    FILE_CURRENT,
                                ) != 0
                        } {
                            return Ok(position < size);
                        }
                    }
                    return Ok(false);
                }
                // Broken pipe means EOF is ready; non-pipe handles are left
                // for the caller's read to resolve.
                return Ok(true);
            }
            if poll_only || std::time::Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (handle, milliseconds);
        Ok(true)
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct OpenFileLimit {
    pub(crate) soft: u64,
    hard: u64,
}

impl Default for OpenFileLimit {
    fn default() -> Self {
        Self {
            soft: 1024,
            hard: 1_048_576,
        }
    }
}

impl OpenFileLimit {
    fn execute(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        let mut soft = false;
        let mut hard = false;
        let mut open_files = false;
        let mut remaining = arguments;
        while let Some((argument, rest)) = remaining.split_first() {
            if argument == "--" {
                remaining = rest;
                break;
            }
            let Some(flags) = argument
                .to_str()
                .and_then(|value| value.strip_prefix('-'))
                .filter(|flags| !flags.is_empty())
            else {
                break;
            };
            for flag in flags.chars() {
                match flag {
                    'S' => soft = true,
                    'H' => hard = true,
                    'n' => open_files = true,
                    _ => {
                        let _ = writeln!(errors, "ulimit: -{flag}: invalid option");
                        return 2;
                    }
                }
            }
            remaining = rest;
        }
        if !open_files || remaining.len() > 1 {
            let _ = writeln!(errors, "ulimit: usage: ulimit [-SH] -n [limit]");
            return 2;
        }
        if !soft && !hard {
            soft = true;
            hard = !remaining.is_empty();
        }
        let Some(value) = remaining.first() else {
            let limit = if hard && !soft { self.hard } else { self.soft };
            if limit == u64::MAX {
                let _ = writeln!(output, "unlimited");
            } else {
                let _ = writeln!(output, "{limit}");
            }
            return 0;
        };
        let limit = if value == "unlimited" {
            Some(u64::MAX)
        } else {
            value.to_str().and_then(|value| value.parse::<u64>().ok())
        };
        let Some(limit) = limit else {
            let _ = writeln!(
                errors,
                "ulimit: {}: invalid number",
                value.to_string_lossy()
            );
            return 1;
        };
        if limit > self.hard || (hard && !soft && limit < self.soft) {
            let _ = writeln!(
                errors,
                "ulimit: open files: cannot modify limit: Invalid argument"
            );
            return 1;
        }
        if soft {
            self.soft = limit;
        }
        if hard {
            self.hard = limit;
        }
        0
    }
}

fn default_umask() -> u32 {
    0o022
}

#[derive(Default, Deserialize, Serialize)]
pub struct ShellState {
    pub aliases: Aliases,
    pub history: History,
    #[serde(skip)]
    pub(crate) interactive_commands: usize,
    #[serde(skip)]
    pub(crate) readline_kill_ring: Vec<String>,
    #[serde(skip)]
    pub(crate) fc_command: Option<String>,
    #[serde(skip)]
    pub(crate) fc_history_command: Option<String>,
    #[serde(default)]
    pub(crate) commands: CommandCache,
    #[serde(default)]
    pub(crate) open_file_limit: OpenFileLimit,
    #[serde(default)]
    pub(crate) bindings: VariableBindings,
    #[serde(default)]
    pub(crate) functions: HashMap<String, ShellFunction>,
    #[serde(default)]
    pub(crate) exported_functions: BTreeSet<String>,
    #[serde(default)]
    pub(crate) completion_specs: BTreeMap<String, crate::completion::CompletionSpec>,
    #[serde(default)]
    pub(crate) active_completion: Option<BTreeSet<String>>,
    #[serde(default)]
    pub(crate) function_lines: HashMap<String, usize>,
    #[serde(default)]
    pub(crate) function_sources: HashMap<String, String>,
    #[serde(default)]
    pub(crate) function_stack: Vec<String>,
    #[serde(default)]
    pub(crate) call_stack: Vec<CallFrame>,
    #[serde(default)]
    pub(crate) getopts_states: BTreeMap<usize, (usize, usize)>,
    #[serde(default)]
    pub(crate) traps: HashMap<String, String>,
    #[serde(default)]
    pub(crate) subshell_trap_listing: Option<HashMap<String, String>>,
    #[serde(default)]
    pub(crate) debug_trap_owner: Option<String>,
    #[serde(default)]
    pub(crate) debug_trap_command: Option<String>,
    #[serde(default)]
    pub(crate) source_boundary_trap: bool,
    #[serde(default)]
    pub(crate) traced_functions: BTreeSet<String>,
    #[serde(default)]
    pub(crate) immutable_traps: BTreeSet<String>,
    #[serde(default)]
    pub(crate) err_trap_generation: usize,
    #[serde(default)]
    pub(crate) err_trap_command: Option<String>,
    #[serde(default)]
    pub(crate) suppressed_err_trap: Option<usize>,
    #[serde(default)]
    pub(crate) shopt: BTreeSet<String>,
    #[serde(default)]
    pub(crate) disabled_shopt: BTreeSet<String>,
    #[serde(default)]
    pub(crate) disabled_builtins: BTreeSet<String>,
    #[serde(default)]
    pub(crate) set_options: BTreeMap<String, bool>,
    #[serde(default)]
    pub(crate) ignore_errexit: bool,
    #[serde(default)]
    pub(crate) xtrace_depth: usize,
    #[serde(default)]
    pub(crate) nounset: bool,
    #[serde(default)]
    pub(crate) allexport: bool,
    /// `set -f`: disable pathname expansion for subsequent commands.
    #[serde(default)]
    pub(crate) noglob: bool,
    #[serde(default)]
    pub(crate) posix: bool,
    /// `set -r`: restricted shell mode.
    #[serde(default)]
    pub(crate) restricted: bool,
    #[serde(default = "default_umask")]
    pub(crate) umask: u32,
    #[serde(default)]
    pub(crate) bash_arrays_initialized: bool,
    #[serde(default)]
    pub invocation: Invocation,
    #[serde(default)]
    pub(crate) shell_pid: Option<u32>,
    #[serde(default)]
    pub(crate) shell_groups: Vec<u32>,
    #[serde(default)]
    pub(crate) background_context: bool,
    #[serde(default)]
    pub(crate) subshell_depth: usize,
    #[serde(default)]
    pub(crate) directory_stack: Vec<String>,
    #[serde(default)]
    pub last_background_pid: Option<u32>,
    #[serde(skip)]
    pub(crate) background_jobs: Vec<BackgroundJob>,
    #[serde(skip)]
    pub(crate) monitor_generation: u64,
    #[serde(skip)]
    pub(crate) job_activity: u64,
    #[serde(skip)]
    pub(crate) checkjobs_exit_pending: bool,
    #[serde(skip)]
    pub(crate) coprocesses: BTreeMap<u32, (String, Option<u32>, Option<u32>, bool)>,
    #[serde(skip)]
    pub(crate) descriptors: BTreeMap<u32, std::fs::File>,
    #[serde(skip)]
    pub(crate) completed_jobs: BTreeMap<u32, i32>,
    #[serde(skip)]
    pub(crate) pending_signals: Vec<i32>,
    #[serde(skip)]
    pub(crate) pending_background_chld: usize,
    #[serde(skip)]
    pub(crate) random_seed: Cell<i64>,
    #[serde(skip)]
    pub(crate) last_random_value: Cell<i32>,
    #[serde(skip)]
    pub(crate) temporary_assignments: BTreeMap<String, usize>,
    #[serde(skip)]
    pub(crate) default_command_path: Option<OsString>,
    #[serde(skip)]
    pub(crate) nameref_diagnostics: RefCell<Vec<String>>,
    #[serde(skip)]
    pub(crate) nameref_attribute_diagnostics: RefCell<Vec<String>>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct CallFrame {
    pub(crate) name: String,
    pub(crate) source: String,
    pub(crate) line: usize,
    #[serde(default)]
    pub(crate) caller_source: Option<String>,
    #[serde(default)]
    pub(crate) arguments: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct ShellFunction {
    pub(crate) body: String,
    pub(crate) redirects: String,
    #[serde(default)]
    pub(crate) readonly: bool,
}

impl ShellFunction {
    pub(crate) fn source(&self) -> String {
        if self.redirects.is_empty() {
            return self.body.clone();
        }
        let body = if crate::shell::is_complete_subshell(&self.body) {
            self.body.clone()
        } else {
            format!("{{\n{}\n}}", self.body)
        };
        format!("{body} {}", self.redirects)
    }
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct VariableBindings {
    global: HashMap<String, VariableBinding>,
    locals: Vec<HashMap<String, VariableBinding>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct VariableScope(usize);

impl VariableScope {
    const GLOBAL: Self = Self(0);
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct VariableBinding {
    scalar: Option<String>,
    indexed: Option<BTreeMap<usize, String>>,
    associative: Option<AssociativeArray>,
    array_assigned: bool,
    #[serde(default)]
    nameref: Option<String>,
    integer: bool,
    #[serde(default)]
    case: Option<AssignmentCase>,
    readonly: bool,
    exported: bool,
    declared: bool,
}

impl VariableBinding {
    pub(crate) fn declaration_flags(&self) -> String {
        let mut flags = String::from("-");
        if self.indexed.is_some() {
            flags.push('a');
        } else if self.associative.is_some() {
            flags.push('A');
        }
        if self.integer {
            flags.push('i');
        }
        if self.readonly {
            flags.push('r');
        }
        if self.exported {
            flags.push('x');
        }
        if let Some(case) = self.case {
            flags.push(case.flag());
        }
        if flags.len() == 1 {
            flags.push('-');
        }
        flags
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
enum AssignmentCase {
    Capitalize = 1,
    Lower = 2,
    Upper = 4,
}

impl AssignmentCase {
    fn flag(self) -> char {
        match self {
            Self::Capitalize => 'c',
            Self::Lower => 'l',
            Self::Upper => 'u',
        }
    }

    fn apply(self, value: &str, locale: PatternLocale) -> String {
        let bytes = shell_text::bytes(value);
        let mut result = Vec::with_capacity(bytes.len());
        if locale == PatternLocale::C {
            result.extend(bytes.iter().enumerate().map(|(index, byte)| {
                if self.uppercase(index) {
                    byte.to_ascii_uppercase()
                } else {
                    byte.to_ascii_lowercase()
                }
            }));
        } else {
            for chunk in bytes.utf8_chunks() {
                for character in chunk.valid().chars() {
                    let mapped = locale.map_case(character, self.uppercase(result.len()));
                    result.extend_from_slice(mapped.encode_utf8(&mut [0; 4]).as_bytes());
                }
                result.extend_from_slice(chunk.invalid());
            }
        }
        shell_text::from_bytes(&result).into_owned()
    }

    fn uppercase(self, position: usize) -> bool {
        matches!(self, Self::Upper) || matches!(self, Self::Capitalize) && position == 0
    }
}

#[derive(Default)]
pub(crate) struct CaseAttributes {
    enabled: u8,
    disabled: u8,
}

impl CaseAttributes {
    pub(crate) fn parse(&mut self, flag: u8, enabled: bool) -> bool {
        let attribute = match flag {
            b'c' => AssignmentCase::Capitalize,
            b'l' => AssignmentCase::Lower,
            b'u' => AssignmentCase::Upper,
            _ => return false,
        } as u8;
        if enabled {
            self.enabled |= attribute;
            let all = AssignmentCase::Capitalize as u8
                | AssignmentCase::Lower as u8
                | AssignmentCase::Upper as u8;
            self.disabled |= all & !attribute;
        } else {
            self.disabled |= attribute;
        }
        true
    }

    fn apply(&self, previous: Option<AssignmentCase>) -> Option<AssignmentCase> {
        let enabled =
            (self.enabled | previous.map_or(0, |attribute| attribute as u8)) & !self.disabled;
        match enabled {
            1 => Some(AssignmentCase::Capitalize),
            2 => Some(AssignmentCase::Lower),
            4 => Some(AssignmentCase::Upper),
            _ => None,
        }
    }

    fn matches(&self, case: Option<AssignmentCase>) -> bool {
        case.is_some_and(|attribute| self.enabled & attribute as u8 != 0)
    }
}

#[derive(Default)]
pub(crate) struct DeclarationOptions {
    pub(crate) indexed: bool,
    pub(crate) associative: bool,
    pub(crate) remove_indexed: bool,
    pub(crate) remove_associative: bool,
    readonly: bool,
    remove_readonly: bool,
    pub(crate) print: bool,
    pub(crate) global: bool,
    pub(crate) integer: Option<bool>,
    export: Option<bool>,
    pub(crate) case: CaseAttributes,
    function: bool,
    function_trace: bool,
    remove_function_trace: bool,
    function_names: bool,
    nameref: Option<bool>,
}

impl DeclarationOptions {
    pub(crate) fn parse(arguments: &[OsString]) -> Result<(Self, usize), &str> {
        let mut result = Self::default();
        let mut index = 0;
        while let Some(options) = arguments
            .get(index)
            .and_then(|option| option.to_str())
            .filter(|options| options.len() > 1 && options.starts_with(['-', '+']))
        {
            index += 1;
            if options == "--" {
                break;
            }
            let enabled = options.starts_with('-');
            for flag in options[1..].bytes() {
                match (flag, enabled) {
                    (b'a', enabled) => {
                        result.indexed = enabled;
                        result.remove_indexed = !enabled;
                    }
                    (b'A', enabled) => {
                        result.associative = enabled;
                        result.remove_associative = !enabled;
                    }
                    (b'i', enabled) => result.integer = Some(enabled),
                    (b'x', enabled) => result.export = Some(enabled),
                    (b'g', enabled) => result.global = enabled,
                    (b'r', true) => result.readonly = true,
                    (b'r', false) => result.remove_readonly = true,
                    (b'p', true) => result.print = true,
                    (b'f', true) => result.function = true,
                    (b't', true) => result.function_trace = true,
                    (b't', false) => result.remove_function_trace = true,
                    (b'F', true) => result.function_names = true,
                    (b'n', enabled) => result.nameref = Some(enabled),
                    (flag, enabled) if result.case.parse(flag, enabled) => {}
                    _ => return Err(options),
                }
            }
        }
        Ok((result, index))
    }
}

pub(crate) struct TemporaryAssignment {
    scope: VariableScope,
    name: String,
    previous: Option<VariableBinding>,
    environment: Option<OsString>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub struct Invocation {
    pub name: OsString,
    pub arguments: Vec<OsString>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct AssociativeArray {
    buckets: BTreeMap<u8, Vec<(String, String)>>,
    #[serde(default)]
    alias_table: bool,
    #[serde(default)]
    command_table: bool,
}

impl AssociativeArray {
    fn from_aliases(aliases: &Aliases) -> Self {
        let mut array = Self {
            alias_table: true,
            ..Self::default()
        };
        for (name, value) in aliases.newest_first() {
            array.insert(name, value.to_owned());
        }
        array
    }

    fn from_commands(commands: &CommandCache) -> Self {
        let mut array = Self {
            command_table: true,
            ..Self::default()
        };
        for (name, path, _) in commands.entries() {
            array.insert(name, path.to_owned());
        }
        array
    }

    fn bucket(&self, key: &str) -> u8 {
        let hash = shell_text::bytes(key).iter().fold(0u32, |hash, byte| {
            hash.wrapping_mul(16_777_619) ^ u32::from(*byte)
        });
        let mask = if self.alias_table || self.command_table {
            63
        } else {
            127
        };
        (hash & mask) as u8
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.buckets
            .get(&self.bucket(key))?
            .iter()
            .find(|(entry, _)| entry == key)
            .map(|(_, value)| value.as_str())
    }

    fn insert(&mut self, key: &str, value: String) {
        let bucket = self.buckets.entry(self.bucket(key)).or_default();
        if let Some((_, previous)) = bucket.iter_mut().find(|(entry, _)| entry == key) {
            *previous = value;
        } else {
            bucket.push((key.to_owned(), value));
        }
    }

    fn remove(&mut self, key: &str) -> bool {
        let bucket = self.bucket(key);
        let Some(entries) = self.buckets.get_mut(&bucket) else {
            return false;
        };
        let Some(index) = entries.iter().position(|(entry, _)| entry == key) else {
            return false;
        };
        entries.remove(index);
        if entries.is_empty() {
            self.buckets.remove(&bucket);
        }
        true
    }

    fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.buckets
            .values()
            .flat_map(|bucket| bucket.iter().rev())
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }
}

pub(crate) fn array_index(values: &BTreeMap<usize, String>, index: i64) -> Option<usize> {
    resolve_array_index(values.keys().next_back().copied(), index)
}

pub(crate) fn resolve_array_index(last: Option<usize>, index: i64) -> Option<usize> {
    if index < 0 {
        let last = i64::try_from(last?).ok()?;
        usize::try_from(last.checked_add(index + 1)?).ok()
    } else {
        usize::try_from(index).ok()
    }
}

#[derive(Debug)]
pub(crate) struct ReadonlyVariable(String);

impl std::fmt::Display for ReadonlyVariable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: readonly variable", self.0)
    }
}

impl std::error::Error for ReadonlyVariable {}

pub(crate) fn is_readonly_error(error: &io::Error) -> bool {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = cause {
        if error.is::<ReadonlyVariable>() {
            return true;
        }
        cause = if let Some(io_error) = error.downcast_ref::<io::Error>() {
            io_error
                .get_ref()
                .map(|cause| cause as &(dyn std::error::Error + 'static))
        } else {
            error.source()
        };
    }
    false
}

impl Invocation {
    pub fn new(name: &OsStr, arguments: &[OsString]) -> Self {
        Self {
            name: shell_text::from_native(name),
            arguments: arguments
                .iter()
                .map(|argument| shell_text::from_native(argument))
                .collect(),
        }
    }

    pub fn positional(&self, index: usize) -> Option<&OsStr> {
        match index.checked_sub(1) {
            Some(index) => self.arguments.get(index).map(OsString::as_os_str),
            None => Some(&self.name),
        }
    }
}

pub fn has_session_builtin(program: &str) -> bool {
    matches!(
        program,
        "alias"
            | "complete"
            | "compgen"
            | "compopt"
            | "cd"
            | "dirs"
            | "pushd"
            | "popd"
            | "declare"
            | "export"
            | "let"
            | "logout"
            | "read"
            | "readonly"
            | "set"
            | "shift"
            | "unalias"
            | "unset"
            | "hash"
            | "history"
            | "fc"
            | "getopts"
            | "mapfile"
            | "readarray"
            | "local"
            | "type"
            | "trap"
            | "kill"
            | "shopt"
            | "ulimit"
            | "umask"
            | "enable"
            | "caller"
            | "help"
            | "times"
            | "suspend"
            | "jobs"
            | "fg"
            | "bg"
            | "wait"
            | "disown"
            | "test"
            | "["
            | "typeset"
    )
}

pub(crate) const ENABLE_BUILTINS: &[&str] = &[
    ".",
    ":",
    "alias",
    "bg",
    "break",
    "builtin",
    "caller",
    "cd",
    "command",
    "compgen",
    "complete",
    "compopt",
    "continue",
    "declare",
    "dirs",
    "disown",
    "echo",
    "enable",
    "eval",
    "exec",
    "exit",
    "export",
    "fc",
    "fg",
    "getopts",
    "hash",
    "help",
    "history",
    "jobs",
    "kill",
    "let",
    "local",
    "logout",
    "mapfile",
    "popd",
    "printf",
    "pushd",
    "pwd",
    "read",
    "readarray",
    "readonly",
    "return",
    "set",
    "shift",
    "shopt",
    "source",
    "suspend",
    "test",
    "times",
    "trap",
    "type",
    "typeset",
    "ulimit",
    "umask",
    "unalias",
    "unset",
    "wait",
];

const SPECIAL_BUILTINS: &[&str] = &[
    ".", ":", "break", "continue", "eval", "exec", "exit", "export", "readonly", "return", "set",
    "shift", "source", "times", "trap", "unset",
];

pub fn session_builtin_required(program: &str, arguments: &[OsString]) -> bool {
    if program == "printf" {
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        return arguments.first().is_some_and(|argument| argument == "-v");
    }
    has_session_builtin(program)
}

impl ShellState {
    pub(crate) fn sync_history_configuration(&mut self) {
        let history_path = self.variable("HISTFILE");
        let history_control = self.variable("HISTCONTROL");
        let history_ignore = self.variable("HISTIGNORE");
        let history_size = self.variable("HISTSIZE");
        let history_file_size = self.variable("HISTFILESIZE");
        self.history.set_path(history_path.as_deref());
        self.history
            .set_filters(history_control.as_deref(), history_ignore.as_deref());
        self.history
            .set_limits(history_size.as_deref(), history_file_size.as_deref());
    }

    pub(crate) fn close_coprocess(&mut self, pid: u32) -> Option<String> {
        if let Some((name, read_fd, write_fd, assignment_failed)) = self.coprocesses.remove(&pid) {
            for fd in [read_fd, write_fd].into_iter().flatten() {
                self.descriptors.remove(&fd);
            }
            if assignment_failed {
                return self.cleanup_failed_coprocess(&name);
            }
            self.unset_variable(&format!("{name}_PID"));
        }
        None
    }

    pub(crate) fn mark_coprocess_descriptor_closed(&mut self, fd: u32) {
        let mut changed = Vec::new();
        for (name, read_fd, write_fd, _) in self.coprocesses.values_mut() {
            for (index, descriptor) in [(0, read_fd), (1, write_fd)] {
                if *descriptor == Some(fd) {
                    *descriptor = None;
                    changed.push((name.clone(), index));
                }
            }
        }
        for (name, index) in changed {
            let _ = self.assign_array_element(&name, index, "-1");
        }
    }

    pub(crate) fn completion_names(&self) -> (Vec<String>, Vec<String>) {
        let mut commands: Vec<_> = include_str!("commands.txt")
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        commands.extend("alias unalias declare export let read readonly set shift unset hash history fc getopts mapfile readarray local type trap kill shopt ulimit umask enable jobs fg bg wait disown typeset builtin break command continue eval exec return source test true false complete compgen compopt . [ :".split_whitespace().map(str::to_owned));
        commands.extend(self.aliases.newest_first().map(|(name, _)| name.to_owned()));
        commands.extend(self.functions.keys().cloned());
        let mut variables: Vec<_> = self
            .bindings
            .global
            .keys()
            .chain(self.bindings.locals.iter().flat_map(|scope| scope.keys()))
            .cloned()
            .collect();
        variables.extend(std::env::vars_os().filter_map(|(name, _)| {
            name.into_string()
                .ok()
                .filter(|name| valid_variable_name(name))
        }));
        variables.sort();
        variables.dedup();
        (commands, variables)
    }

    pub(crate) fn completion_action(&self, action: &str) -> Vec<String> {
        let (commands, variables) = self.completion_names();
        match action {
            "alias" => self.aliases.newest_first().map(|(name, _)| name.to_owned()).collect(),
            "function" => self.functions.keys().cloned().collect(),
            "variable" => variables,
            "arrayvar" | "export" => variables.into_iter().filter(|name| {
                self.binding(name).is_some_and(|binding| {
                    if action == "arrayvar" {
                        binding.indexed.is_some() || binding.associative.is_some()
                    } else {
                        binding.exported
                    }
                })
            }).collect(),
            "builtin" | "enabled" => commands.into_iter().filter(|name| crate::type_builtin::is_builtin(name)).collect(),
            "command" => {
                let mut result = commands;
                if let Some(path) = self.variable("PATH") {
                    for directory in std::env::split_paths(&path) {
                        let Ok(entries) = std::fs::read_dir(directory) else {
                            continue;
                        };
                        for entry in entries.flatten() {
                            let path = entry.path();
                            if path.extension().and_then(|extension| extension.to_str())
                                .is_some_and(|extension| ["exe", "com", "cmd", "bat"].iter().any(|value| extension.eq_ignore_ascii_case(value)))
                                && let Some(name) = path.file_stem().and_then(|name| name.to_str())
                            {
                                result.push(name.to_owned());
                            }
                        }
                    }
                }
                result
            }
            "keyword" => "if then else elif fi case esac while until for do done in function select time coproc ! [[ ]] { }".split_whitespace().map(str::to_owned).collect(),
            "setopt" => SET_OPTIONS.iter().map(|(name, _)| (*name).to_owned()).collect(),
            "shopt" => SHOPT_OPTIONS.iter().map(|(name, _)| *name).chain(EXTENDED_SHOPT_OPTIONS.iter().copied()).map(str::to_owned).collect(),
            "signal" => SIGNALS.iter().map(|(name, _)| (*name).to_owned()).collect(),
            "job" | "running" | "stopped" => self.background_jobs.iter()
                .filter(|job| !job.internal && (action == "job" || job.stop_signal.is_some() == (action == "stopped")))
                .map(|job| format!("%{}", job.id)).collect(),
            "helptopic" => include_str!("help_zh.txt").lines()
                .filter_map(|line| line.split('\t').next())
                .flat_map(str::split_whitespace).map(str::to_owned).collect(),
            "user" => self.variable("USERNAME").map(|value| value.to_string_lossy().into_owned()).into_iter().collect(),
            "hostname" => self.variable("COMPUTERNAME").map(|value| value.to_string_lossy().into_owned()).into_iter().collect(),
            _ => Vec::new(),
        }
    }

    fn scope_bindings(&self, scope: VariableScope) -> &HashMap<String, VariableBinding> {
        match scope {
            VariableScope::GLOBAL => &self.bindings.global,
            VariableScope(index) => &self.bindings.locals[index - 1],
        }
    }

    fn scope_bindings_mut(
        &mut self,
        scope: VariableScope,
    ) -> &mut HashMap<String, VariableBinding> {
        match scope {
            VariableScope::GLOBAL => &mut self.bindings.global,
            VariableScope(index) => &mut self.bindings.locals[index - 1],
        }
    }

    pub(crate) fn variable_scope(&self, name: &str) -> VariableScope {
        self.bindings
            .locals
            .iter()
            .rposition(|bindings| bindings.contains_key(name))
            .map_or(VariableScope::GLOBAL, |index| VariableScope(index + 1))
    }

    fn value_scope(&self, name: &str) -> VariableScope {
        let scope = self.variable_scope(name);
        if scope == VariableScope::GLOBAL
            || !self
                .binding_at(scope, name)
                .is_some_and(|binding| binding.nameref.as_deref() == Some(name))
        {
            return scope;
        }
        self.bindings.locals[..scope.0 - 1]
            .iter()
            .rposition(|bindings| bindings.contains_key(name))
            .map_or(VariableScope::GLOBAL, |index| VariableScope(index + 1))
    }

    fn binding_at(&self, scope: VariableScope, name: &str) -> Option<&VariableBinding> {
        self.scope_bindings(scope).get(name)
    }

    fn binding(&self, name: &str) -> Option<&VariableBinding> {
        self.binding_at(self.variable_scope(name), name)
    }

    fn binding_mut_at(&mut self, scope: VariableScope, name: &str) -> &mut VariableBinding {
        self.scope_bindings_mut(scope)
            .entry(name.to_owned())
            .or_insert_with(|| {
                let inherited = (scope == VariableScope::GLOBAL)
                    .then(|| inherited_environment(name))
                    .flatten();
                VariableBinding {
                    exported: inherited.is_some(),
                    scalar: inherited
                        .and_then(|value| shell_text::from_native(&value).into_string().ok()),
                    ..VariableBinding::default()
                }
            })
    }

    fn sync_environment(&self, name: &str) {
        let Some(binding) = self.binding(name) else {
            if inherited_environment(name).is_some() {
                unsafe { std::env::remove_var(name) };
            }
            return;
        };
        if binding.exported
            && let Some(target) = binding.nameref.as_deref()
        {
            unsafe { std::env::set_var(name, shell_text::to_native(OsStr::new(target))) };
        } else if binding.exported
            && binding.indexed.is_none()
            && binding.associative.is_none()
            && let Some(value) = &binding.scalar
        {
            unsafe { std::env::set_var(name, shell_text::to_native(OsStr::new(value))) };
        } else if inherited_environment(name).is_some() {
            // Only drop an entry that exists under this exact spelling: Windows
            // matches environment names case-insensitively, so removing `tmp`
            // would delete an unrelated `TMP`.
            unsafe { std::env::remove_var(name) };
        }
    }

    pub(crate) fn enter_function(&mut self) {
        self.bindings.locals.push(HashMap::new());
    }

    pub(crate) fn enter_named_function(
        &mut self,
        name: &str,
        source: &str,
        caller_source: &str,
        line: usize,
        arguments: &[OsString],
    ) {
        self.enter_function();
        self.function_stack.push(name.to_owned());
        self.call_stack.push(CallFrame {
            name: name.to_owned(),
            source: source.to_owned(),
            line: line.max(1),
            caller_source: Some(caller_source.to_owned()),
            arguments: arguments
                .iter()
                .map(|argument| shell_text::encode(&argument.to_string_lossy()).into_owned())
                .collect(),
        });
    }

    pub(crate) fn enter_source_context(&mut self, source: &str, caller_source: &str, line: usize) {
        self.call_stack.push(CallFrame {
            name: "source".to_owned(),
            source: source.to_owned(),
            line: line.max(1),
            caller_source: Some(caller_source.to_owned()),
            arguments: Vec::new(),
        });
    }

    pub(crate) fn leave_named_function(&mut self) {
        self.function_stack.pop();
        self.call_stack.pop();
        self.leave_function();
    }

    pub(crate) fn leave_source_context(&mut self) {
        if self
            .call_stack
            .last()
            .is_some_and(|frame| frame.name == "source")
        {
            self.call_stack.pop();
        }
    }

    fn caller(
        &self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let (index, explicit) = match arguments {
            [] => (0, false),
            [value] => match value.to_str().and_then(|value| value.parse::<usize>().ok()) {
                Some(index) => (index, true),
                None => {
                    if let Some((name, line)) = location {
                        let name = shell_text::to_native(name);
                        let _ = writeln!(
                            errors,
                            "{}: line {}: caller: {}: invalid number",
                            name.to_string_lossy(),
                            line.max(1),
                            value.to_string_lossy()
                        );
                    } else {
                        let _ = writeln!(
                            errors,
                            "caller: {}: invalid number",
                            value.to_string_lossy()
                        );
                    }
                    let _ = writeln!(errors, "caller: usage: caller [expr]");
                    return 1;
                }
            },
            _ => {
                if let Some((name, line)) = location {
                    let name = shell_text::to_native(name);
                    let _ = writeln!(
                        errors,
                        "{}: line {}: caller: too many arguments",
                        name.to_string_lossy(),
                        line.max(1)
                    );
                } else {
                    let _ = writeln!(errors, "caller: too many arguments");
                }
                let _ = writeln!(errors, "caller: usage: caller [expr]");
                return 1;
            }
        };
        let frames = self.call_stack.iter().rev().collect::<Vec<_>>();
        let Some(frame) = frames.get(index) else {
            return 1;
        };
        if !explicit {
            let _ = writeln!(output, "{} {}", frame.line, frame.source);
        } else {
            let name = if self.set_option_enabled("functrace") || self.shopt_enabled("extdebug") {
                frames
                    .get(index.saturating_add(1))
                    .map_or("main", |frame| frame.name.as_str())
            } else {
                frame.name.as_str()
            };
            let _ = writeln!(output, "{} {} {}", frame.line, name, frame.source);
        }
        0
    }

    pub(crate) fn completion_local(&mut self, name: &str, value: Option<String>) {
        let scope = VariableScope(self.bindings.locals.len());
        let binding = self.binding_mut_at(scope, name);
        binding.scalar = value;
        binding.declared = true;
    }

    pub(crate) fn in_function(&self) -> bool {
        !self.bindings.locals.is_empty()
    }

    pub(crate) fn leave_function(&mut self) {
        let scope = self.bindings.locals.len();
        self.getopts_states.remove(&scope);
        let bindings = self.bindings.locals.pop().unwrap();
        for name in bindings.keys() {
            self.sync_environment(name);
        }
    }

    pub(crate) fn declaration_scope(&self, global: bool) -> VariableScope {
        if global {
            VariableScope::GLOBAL
        } else {
            VariableScope(self.bindings.locals.len())
        }
    }

    pub(crate) fn prepare_declaration(
        &mut self,
        scope: VariableScope,
        name: &str,
    ) -> Result<(), ReadonlyVariable> {
        if scope != VariableScope::GLOBAL && self.binding_at(scope, name).is_none() {
            self.check_writable_at(VariableScope::GLOBAL, name)?;
            let inherited_binding = self
                .shopt_enabled("localvar_inherit")
                .then(|| self.binding(name).cloned())
                .flatten();
            let inherited_value = self
                .temporary_assignments
                .contains_key(name)
                .then(|| self.variable(name))
                .flatten()
                .and_then(|value| value.into_string().ok());
            self.binding_mut_at(VariableScope::GLOBAL, name);
            let exported = self.binding(name).is_some_and(|binding| binding.exported);
            let binding = self.binding_mut_at(scope, name);
            binding.exported = exported;
            binding.scalar = inherited_value;
            if let Some(mut inherited_binding) = inherited_binding {
                inherited_binding.nameref = None;
                *binding = inherited_binding;
            }
        }
        self.binding_mut_at(scope, name).declared = true;
        if scope == VariableScope::GLOBAL {
            self.sync_environment(name);
        }
        Ok(())
    }

    pub(crate) fn push_temporary_assignment(
        &mut self,
        name: String,
        value: String,
        append: bool,
    ) -> io::Result<TemporaryAssignment> {
        let name = self.resolve_reference(&name);
        let scope = self.variable_scope(&name);
        let value = if append {
            self.append_scalar_assignment_value(scope, &name, &value)?
        } else {
            value
        };
        let environment = std::env::var_os(&name);
        let previous = self.binding_at(scope, &name).cloned();
        let allexport = self.allexport;
        let binding = self.binding_mut_at(scope, &name);
        binding.exported |= allexport;
        binding.scalar = Some(value);
        binding.integer = false;
        binding.case = None;
        unsafe {
            std::env::set_var(
                &name,
                shell_text::to_native(OsStr::new(binding.scalar.as_ref().unwrap())),
            )
        };
        *self.temporary_assignments.entry(name.clone()).or_default() += 1;
        Ok(TemporaryAssignment {
            scope,
            name,
            previous,
            environment,
        })
    }

    pub(crate) fn pop_temporary_assignment(&mut self, saved: TemporaryAssignment) {
        if let Some(count) = self.temporary_assignments.get_mut(&saved.name) {
            *count -= 1;
            if *count == 0 {
                self.temporary_assignments.remove(&saved.name);
            }
        }
        let had_previous = saved.previous.is_some();
        let bindings = self.scope_bindings_mut(saved.scope);
        if let Some(previous) = saved.previous {
            bindings.insert(saved.name.clone(), previous);
        } else {
            bindings.remove(&saved.name);
        }
        if had_previous {
            self.sync_environment(&saved.name);
        } else {
            unsafe {
                if let Some(value) = saved.environment {
                    std::env::set_var(saved.name, value);
                } else {
                    std::env::remove_var(saved.name);
                }
            }
        }
    }

    pub(crate) fn temporary_assignment_is_exported(&self, saved: &TemporaryAssignment) -> bool {
        let was_exported = saved
            .previous
            .as_ref()
            .is_some_and(|binding| binding.exported)
            || saved.previous.is_none() && saved.environment.is_some();
        self.binding(&saved.name)
            .is_some_and(|binding| binding.exported && !was_exported)
    }

    pub(crate) fn export_temporary_assignment(&mut self, saved: &TemporaryAssignment) {
        self.set_export_attribute(saved.scope, &saved.name, true);
    }

    pub(crate) fn initialize_bash(&mut self, source: Option<&OsStr>) {
        if self.bash_arrays_initialized {
            return;
        }
        if self.umask == 0 {
            self.umask = default_umask();
        }
        self.bash_arrays_initialized = true;
        self.default_command_path = inherited_environment("PATH").filter(|path| !path.is_empty());
        self.import_functions();
        if let Some(value) = std::env::var_os("WBASH_IGNORED_TRAPS") {
            for signal in value
                .to_string_lossy()
                .split(',')
                .filter_map(|signal| signal_spec(signal).and_then(signal_name))
            {
                self.traps.insert(signal.to_owned(), String::new());
                self.immutable_traps.insert(signal.to_owned());
            }
        }
        if self.random_seed.get() == 0 {
            self.random_seed.set(1);
        }
        if std::env::var_os("POSIXLY_CORRECT").is_some() {
            self.posix = true;
        }
        self.shell_pid = Some(std::process::id());
        let bashpid = self.binding_mut_at(VariableScope::GLOBAL, "BASHPID");
        bashpid.scalar = Some(std::process::id().to_string());
        bashpid.integer = true;
        bashpid.readonly = true;
        bashpid.exported = false;
        self.sync_environment("BASHPID");
        let ppid = crate::children::parent_process_id(std::process::id()).unwrap_or(0);
        let parent_pid = self.binding_mut_at(VariableScope::GLOBAL, "PPID");
        parent_pid.scalar = Some(ppid.to_string());
        parent_pid.integer = true;
        parent_pid.readonly = true;
        parent_pid.exported = false;
        self.sync_environment("PPID");
        #[cfg(windows)]
        if let Ok((user, groups)) = crate::windows_identity::shell_ids() {
            for name in ["UID", "EUID"] {
                let binding = self.binding_mut_at(VariableScope::GLOBAL, name);
                binding.scalar = Some(user.to_string());
                binding.readonly = true;
            }
            self.shell_groups = groups;
        }
        self.initialize_directory_variables();
        self.binding_mut_at(VariableScope::GLOBAL, "IFS").scalar = Some(DEFAULT_IFS.to_owned());
        self.sync_environment("IFS");
        self.binding_mut_at(VariableScope::GLOBAL, "OPTIND").scalar = Some("1".to_owned());
        if inherited_environment("PS4").is_none() {
            self.binding_mut_at(VariableScope::GLOBAL, "PS4").scalar = Some("+ ".to_owned());
        }
        let aliases = AssociativeArray::from_aliases(&self.aliases);
        let binding = self.binding_mut_at(VariableScope::GLOBAL, "BASH_ALIASES");
        binding.scalar = None;
        binding.associative = Some(aliases);
        binding.array_assigned = true;
        self.sync_environment("BASH_ALIASES");
        let commands = AssociativeArray::from_commands(&self.commands);
        let binding = self.binding_mut_at(VariableScope::GLOBAL, "BASH_CMDS");
        binding.scalar = None;
        binding.associative = Some(commands);
        binding.array_assigned = true;
        self.sync_environment("BASH_CMDS");
        for name in ["BASH_ARGC", "BASH_ARGV", "DIRSTACK", "FUNCNAME"] {
            self.binding_mut_at(VariableScope::GLOBAL, name).indexed = Some(BTreeMap::new());
        }
        self.binding_mut_at(VariableScope::GLOBAL, "GROUPS")
            .indexed
            .get_or_insert_with(BTreeMap::new);
        let version = self.binding_mut_at(VariableScope::GLOBAL, "BASH_VERSINFO");
        version.indexed = Some(BTreeMap::from([
            (0, "4".to_owned()),
            (1, "4".to_owned()),
            (2, "20".to_owned()),
            (3, "1".to_owned()),
            (4, "release".to_owned()),
            (5, "x86_64-redhat-linux-gnu".to_owned()),
        ]));
        version.readonly = true;
        let bash_version = self.binding_mut_at(VariableScope::GLOBAL, "BASH_VERSION");
        bash_version.scalar = Some("4.4.20(1)-release".to_owned());
        bash_version.readonly = true;
        self.binding_mut_at(VariableScope::GLOBAL, "BASH_LINENO")
            .indexed = Some(BTreeMap::from([(0, "0".to_owned())]));
        let source_values = self
            .binding_mut_at(VariableScope::GLOBAL, "BASH_SOURCE")
            .indexed
            .get_or_insert_with(BTreeMap::new);
        if let Some(source) = source {
            source_values.insert(
                0,
                shell_text::encode(&source.to_string_lossy()).into_owned(),
            );
        }
    }

    pub(crate) fn default_command_path(&self) -> String {
        self.default_command_path
            .as_deref()
            .map(|path| shell_text::from_native(path).to_string_lossy().into_owned())
            .unwrap_or_else(|| "/usr/local/bin:/usr/GNU/bin:/usr/bin:/bin:.".to_owned())
    }

    pub(crate) fn shell_pid(&self) -> u32 {
        self.shell_pid.unwrap_or_else(std::process::id)
    }

    fn import_functions(&mut self) {
        for (key, value) in std::env::vars_os() {
            let Some(name) = key
                .to_str()
                .and_then(|key| key.strip_prefix("BASH_FUNC_"))
                .and_then(|key| key.strip_suffix("%%"))
            else {
                continue;
            };
            let value = shell_text::from_native(&value);
            if let Some((body, redirects)) = value
                .to_str()
                .and_then(|value| crate::shell::parse_exported_function(name, value))
            {
                self.functions.insert(
                    name.to_owned(),
                    ShellFunction {
                        body,
                        redirects,
                        readonly: false,
                    },
                );
                self.exported_functions.insert(name.to_owned());
            } else {
                unsafe { std::env::remove_var(&key) };
            }
        }
    }

    fn sync_function_environment(&self, name: &str) {
        let key = format!("BASH_FUNC_{name}%%");
        if self.exported_functions.contains(name)
            && let Some(body) = self.functions.get(name)
        {
            let exported_body = crate::type_builtin::normalize_function_for_export(&body.body);
            let definition = if crate::shell::is_complete_subshell(&exported_body) {
                exported_body
            } else {
                format!("{{\n{exported_body}\n}}")
            };
            let suffix = if body.redirects.is_empty() {
                String::new()
            } else {
                format!(" {}", body.redirects)
            };
            let value = format!("() {definition}{suffix}");
            unsafe { std::env::set_var(key, shell_text::to_native(OsStr::new(&value))) };
        } else {
            unsafe { std::env::remove_var(key) };
        }
    }

    pub(crate) fn define_function(
        &mut self,
        name: String,
        body: String,
        redirects: String,
        line: usize,
        source: Option<String>,
    ) -> bool {
        if self
            .functions
            .get(&name)
            .is_some_and(|function| function.readonly)
        {
            return false;
        }
        self.function_lines.insert(name.clone(), line);
        if let Some(source) = source {
            self.function_sources.insert(name.clone(), source);
        } else {
            self.function_sources.remove(&name);
        }
        self.functions.insert(
            name.clone(),
            ShellFunction {
                body,
                redirects,
                readonly: false,
            },
        );
        if self.exported_functions.contains(&name) {
            self.sync_function_environment(&name);
        }
        true
    }

    pub(crate) fn initialize_directory_variables(&mut self) {
        if cfg!(windows)
            && std::env::var_os("HOME").is_none()
            && let Some(profile) = std::env::var_os("USERPROFILE")
        {
            unsafe { std::env::set_var("HOME", profile) };
        }
        if let Ok(current) = std::env::current_dir() {
            let inherited = std::env::var_os("PWD").is_some_and(|value| {
                let path = crate::files::windows_path(&value);
                path.is_absolute()
                    && crate::file_management::same_file(&path, &current).unwrap_or(false)
            });
            if !inherited {
                unsafe { std::env::set_var("PWD", current) };
            }
            self.binding_mut_at(VariableScope::GLOBAL, "PWD").exported = true;
        }
        if std::env::var_os("OLDPWD")
            .is_some_and(|value| !crate::files::windows_path(&value).is_dir())
        {
            unsafe { std::env::remove_var("OLDPWD") };
        }
        self.binding_mut_at(VariableScope::GLOBAL, "OLDPWD")
            .exported = true;
    }

    pub(crate) fn directory_stack_values(&self) -> Vec<String> {
        let mut values = self.directory_stack.clone();
        if let Some(indexed) = self
            .binding_at(VariableScope::GLOBAL, "DIRSTACK")
            .and_then(|binding| binding.indexed.as_ref())
        {
            for (&index, value) in indexed {
                if values.len() <= index {
                    values.resize(index + 1, String::new());
                }
                values[index] = value.clone();
            }
        }
        if values.is_empty()
            && let Ok(current) = std::env::current_dir()
        {
            values.push(shell_text::encode(&current.to_string_lossy()).into_owned());
        }
        values
    }

    pub(crate) fn set_directory_stack(&mut self, values: Vec<String>) {
        self.directory_stack = values.clone();
        let binding = self.binding_mut_at(VariableScope::GLOBAL, "DIRSTACK");
        binding.indexed = Some(values.into_iter().enumerate().collect());
        binding.array_assigned = true;
    }

    pub(crate) fn sync_directory_stack_current(&mut self) {
        if self.directory_stack.is_empty()
            && self
                .binding_at(VariableScope::GLOBAL, "DIRSTACK")
                .and_then(|binding| binding.indexed.as_ref())
                .is_none()
        {
            return;
        }
        let current = std::env::current_dir()
            .ok()
            .map(|path| shell_text::encode(&path.to_string_lossy()).into_owned());
        let Some(current) = current else {
            return;
        };
        let mut values = self.directory_stack_values();
        if values.is_empty() {
            values.push(current);
        } else {
            values[0] = current;
        }
        self.set_directory_stack(values);
    }

    pub(crate) fn assign_oldpwd(&mut self, value: Option<&OsStr>) -> io::Result<()> {
        if let Some(value) = value {
            self.assign("OLDPWD", &value.to_string_lossy())
        } else {
            self.check_writable("OLDPWD").map_err(io::Error::other)?;
            let binding = self.binding_mut_at(self.variable_scope("OLDPWD"), "OLDPWD");
            binding.scalar = None;
            if let Some(array) = &mut binding.indexed {
                array.remove(&0);
            }
            self.sync_environment("OLDPWD");
            Ok(())
        }
    }

    fn resolve_reference(&self, name: &str) -> String {
        let mut current = name.to_owned();
        let mut seen = BTreeSet::new();
        for _ in 0..32 {
            let binding_name = crate::shell::array_parameter(&current)
                .map(|(name, _)| name)
                .unwrap_or(current.as_str());
            if !seen.insert(binding_name.to_owned()) {
                let mut diagnostics = self.nameref_diagnostics.borrow_mut();
                if !diagnostics.contains(&current) {
                    diagnostics.push(current.clone());
                }
                break;
            }
            let Some(target) = self
                .binding(binding_name)
                .and_then(|binding| binding.nameref.as_deref())
            else {
                break;
            };
            if target.is_empty() {
                break;
            }
            if target == binding_name {
                let mut diagnostics = self.nameref_diagnostics.borrow_mut();
                if !diagnostics.contains(&current) {
                    diagnostics.push(current.clone());
                }
                break;
            }
            current = if let Some((_, index)) = crate::shell::array_parameter(&current) {
                format!("{target}[{index}]")
            } else {
                target.to_owned()
            };
        }
        current
    }

    pub(crate) fn resolved_reference_name(&self, name: &str) -> String {
        self.resolve_reference(name)
    }

    pub(crate) fn take_nameref_diagnostics(&self) -> Vec<String> {
        std::mem::take(&mut *self.nameref_diagnostics.borrow_mut())
    }

    pub(crate) fn take_nameref_attribute_diagnostics(&self) -> Vec<String> {
        std::mem::take(&mut *self.nameref_attribute_diagnostics.borrow_mut())
    }

    fn brand_random(&self) -> i32 {
        let mut seed = self.random_seed.get();
        if seed == 0 {
            seed = 123_459_876;
        }
        let high = seed / 127_773;
        let low = seed % 127_773;
        seed = 16807 * low - 2836 * high;
        self.random_seed.set(seed);
        (seed & 32767) as i32
    }

    fn random_number(&self) -> i32 {
        loop {
            let value = self.brand_random();
            if value != self.last_random_value.get() {
                self.last_random_value.set(value);
                return value;
            }
        }
    }

    pub(crate) fn seed_random(&self, value: &str) {
        let digits: String = value
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        let seed = digits.parse::<u64>().unwrap_or(0);
        self.random_seed.set(seed as i64);
        self.last_random_value.set(0);
    }

    pub fn variable(&self, name: &str) -> Option<OsString> {
        let name = self.resolve_reference(name);
        if let Some((array_name, index)) = crate::shell::array_parameter(&name) {
            if matches!(index, "@" | "*") {
                return self.array_entries(array_name).map(|entries| {
                    OsString::from(
                        entries
                            .into_iter()
                            .map(|(_, value)| value.to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join(" "),
                    )
                });
            }
            if self.is_associative_array(array_name) {
                return self.associative_array_element(array_name, index);
            }
            let index = index.parse::<i64>().ok()?;
            return self.array_element(array_name, index);
        }
        let name = name.as_str();
        if name == "RANDOM" {
            return Some(OsString::from(self.random_number().to_string()));
        }
        if name == "BASH_SUBSHELL" {
            return Some(OsString::from(self.subshell_depth.to_string()));
        }
        if name == "BASHPID" {
            return Some(OsString::from(std::process::id().to_string()));
        }
        if name == "SHELLOPTS" {
            let value = SET_OPTIONS
                .iter()
                .filter(|(option, _)| self.set_option_enabled(option))
                .map(|(option, _)| *option)
                .collect::<Vec<_>>()
                .join(":");
            return Some(OsString::from(value));
        }
        if name == "BASHOPTS" {
            let mut options = SHOPT_OPTIONS
                .iter()
                .map(|(option, _)| *option)
                .chain(EXTENDED_SHOPT_OPTIONS.iter().copied())
                .filter(|option| self.shopt_enabled(option))
                .collect::<Vec<_>>();
            options.sort_unstable();
            let value = options.join(":");
            return Some(OsString::from(value));
        }
        match self.binding_at(self.value_scope(name), name) {
            Some(binding) => {
                if let Some(values) = &binding.associative {
                    return values.get("0").map(OsString::from);
                }
                binding
                    .scalar
                    .as_ref()
                    .map(OsString::from)
                    .or_else(|| self.array_element(name, 0))
            }
            None => inherited_environment(name).map(|value| shell_text::from_native(&value)),
        }
    }

    pub(crate) fn variable_names(&self, prefix: &str) -> Vec<String> {
        let mut names = self
            .bindings
            .global
            .keys()
            .chain(self.bindings.locals.iter().flat_map(|scope| scope.keys()))
            .filter(|name| name.starts_with(prefix))
            .cloned()
            .collect::<Vec<_>>();
        names.extend(
            std::env::vars_os()
                .filter_map(|(name, _)| name.into_string().ok())
                .filter(|name| name.starts_with(prefix)),
        );
        names.sort();
        names.dedup();
        names
    }

    pub(crate) fn pattern_locale(&self) -> PatternLocale {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .filter_map(|name| self.variable(name))
            .find(|value| !value.is_empty());
        match locale.as_deref().and_then(OsStr::to_str) {
            Some("C" | "POSIX") => PatternLocale::C,
            Some("C.UTF-8" | "C.utf8" | "C.UTF8") => PatternLocale::CUtf8,
            _ => PatternLocale::Native,
        }
    }

    pub(crate) fn variable_is_set(&self, name: &str) -> bool {
        let name = self.resolve_reference(name);
        if matches!(name.as_str(), "BASHOPTS" | "SHELLOPTS") {
            return true;
        }
        if let Some((array_name, index)) = crate::shell::array_parameter(&name) {
            let array_name = self.resolve_reference(array_name);
            if matches!(index, "@" | "*") {
                return self
                    .array_entries(&array_name)
                    .is_some_and(|entries| !entries.is_empty())
                    || self
                        .associative_array_entries(&array_name)
                        .is_some_and(|mut entries| entries.next().is_some())
                    || self.variable(&array_name).is_some();
            }
            if self.is_associative_array(&array_name) {
                return self.associative_array_element(&array_name, index).is_some();
            }
            let Ok(index) = index.parse::<i64>() else {
                return false;
            };
            if self.is_indexed_array(&array_name) {
                return self.array_element(&array_name, index).is_some();
            }
            return index == 0 && self.variable(&array_name).is_some();
        }
        self.variable(&name).is_some()
    }

    pub(crate) fn array_entries(&self, name: &str) -> Option<Vec<(usize, OsString)>> {
        let name = self.resolve_reference(name);
        let name = name.as_str();
        self.with_indexed_array(name, |values| {
            values
                .iter()
                .map(|(&index, value)| (index, OsString::from(value)))
                .collect()
        })
    }

    pub(crate) fn is_associative_array(&self, name: &str) -> bool {
        let name = self.resolve_reference(name);
        self.is_associative_array_at(self.variable_scope(&name), &name)
    }

    pub(crate) fn is_associative_array_at(&self, scope: VariableScope, name: &str) -> bool {
        self.binding_at(scope, name)
            .is_some_and(|binding| binding.associative.is_some())
    }

    pub(crate) fn is_indexed_array(&self, name: &str) -> bool {
        self.indexed_array(name).is_some()
    }

    fn indexed_array(&self, name: &str) -> Option<&BTreeMap<usize, String>> {
        let name = self.resolve_reference(name);
        self.binding(&name)?.indexed.as_ref()
    }

    fn is_array(&self, name: &str) -> bool {
        self.is_array_at(self.variable_scope(name), name)
    }

    pub(crate) fn is_array_at(&self, scope: VariableScope, name: &str) -> bool {
        self.binding_at(scope, name)
            .is_some_and(|binding| binding.indexed.is_some() || binding.associative.is_some())
    }

    pub(crate) fn associative_array_entries(
        &self,
        name: &str,
    ) -> Option<impl Iterator<Item = (&str, &str)>> {
        let name = self.resolve_reference(name);
        Some(self.binding(&name)?.associative.as_ref()?.entries())
    }

    pub(crate) fn associative_array_element(&self, name: &str, key: &str) -> Option<OsString> {
        let name = self.resolve_reference(name);
        self.binding(&name)?
            .associative
            .as_ref()?
            .get(key)
            .map(OsString::from)
    }

    pub(crate) fn array_element(&self, name: &str, index: i64) -> Option<OsString> {
        let name = self.resolve_reference(name);
        let name = name.as_str();
        let value = self
            .with_indexed_array(name, |values| {
                values.get(&array_index(values, index)?).map(OsString::from)
            })
            .flatten();
        if value.is_some() || self.is_indexed_array(name) || index != 0 {
            return value;
        }
        let binding = self.binding(name)?;
        if binding.nameref.is_some() {
            return None;
        }
        binding.scalar.as_ref().map(OsString::from)
    }

    pub(crate) fn invalid_negative_array_subscript(&self, name: &str, index: i64) -> bool {
        if index >= 0 {
            return false;
        }
        let Some(last) = self
            .array_entries(name)
            .and_then(|entries| entries.last().map(|(index, _)| *index))
        else {
            return true;
        };
        i128::try_from(last).is_ok_and(|last| last + i128::from(index) + 1 < 0)
    }

    fn with_indexed_array<T>(
        &self,
        name: &str,
        read: impl FnOnce(&BTreeMap<usize, String>) -> T,
    ) -> Option<T> {
        let values = self.indexed_array(name)?;
        if (values.is_empty()
            || name == "DIRSTACK"
            || (matches!(name, "BASH_SOURCE" | "BASH_LINENO") && !self.call_stack.is_empty()))
            && self.variable_scope(name) == VariableScope::GLOBAL
            && let Some(special_values) = self.dynamic_special_array(name)
        {
            return Some(read(&special_values));
        }
        Some(read(values))
    }

    fn dynamic_special_array(&self, name: &str) -> Option<BTreeMap<usize, String>> {
        match name {
            "FUNCNAME" => {
                let hide_source = self.source_boundary_trap;
                let mut values = self
                    .call_stack
                    .iter()
                    .rev()
                    .filter(|frame| !(hide_source && frame.name == "source"))
                    .enumerate()
                    .map(|(index, frame)| (index, frame.name.clone()))
                    .collect::<BTreeMap<_, _>>();
                if !values.is_empty() {
                    let index = values.len();
                    values.insert(index, "main".to_owned());
                }
                Some(values)
            }
            "DIRSTACK" => {
                let values = self.directory_stack_values();
                Some(values.into_iter().enumerate().collect())
            }
            "BASH_SOURCE" if !self.call_stack.is_empty() => {
                let mut values = self
                    .call_stack
                    .iter()
                    .rev()
                    .enumerate()
                    .map(|(index, frame)| {
                        let source = if index > 0 && frame.name == "source" {
                            if self.shopt_enabled("extdebug") {
                                frame.source.clone()
                            } else {
                                frame
                                    .caller_source
                                    .clone()
                                    .unwrap_or_else(|| frame.source.clone())
                            }
                        } else {
                            frame.source.clone()
                        };
                        (index, source)
                    })
                    .collect::<BTreeMap<_, _>>();
                let base = self
                    .call_stack
                    .first()?
                    .caller_source
                    .clone()
                    .unwrap_or_else(|| self.call_stack.first().unwrap().source.clone());
                values.insert(values.len(), base);
                Some(values)
            }
            "BASH_LINENO" if !self.call_stack.is_empty() => {
                let mut values = self
                    .call_stack
                    .iter()
                    .rev()
                    .map(|frame| frame.line.to_string())
                    .enumerate()
                    .collect::<BTreeMap<_, _>>();
                values.insert(values.len(), "0".to_owned());
                Some(values)
            }
            "BASH_ARGV" => Some(
                self.call_stack
                    .iter()
                    .rev()
                    .flat_map(|frame| frame.arguments.iter().rev())
                    .cloned()
                    .enumerate()
                    .collect(),
            ),
            "BASH_ARGC" => Some(
                self.call_stack
                    .iter()
                    .rev()
                    .map(|frame| frame.arguments.len().to_string())
                    .enumerate()
                    .collect(),
            ),
            "GROUPS" => Some(
                self.shell_groups
                    .iter()
                    .enumerate()
                    .map(|(index, group)| (index, group.to_string()))
                    .collect(),
            ),
            _ => None,
        }
    }

    pub(crate) fn check_writable(&self, name: &str) -> Result<(), ReadonlyVariable> {
        self.check_writable_at(self.variable_scope(name), name)
    }

    pub(crate) fn check_writable_at(
        &self,
        scope: VariableScope,
        name: &str,
    ) -> Result<(), ReadonlyVariable> {
        if matches!(name, "BASHOPTS" | "SHELLOPTS" | "BASHPID" | "PPID")
            || self
                .binding_at(scope, name)
                .is_some_and(|binding| binding.readonly)
        {
            return Err(ReadonlyVariable(name.to_owned()));
        }
        Ok(())
    }

    pub(crate) fn assign(&mut self, name: &str, value: &str) -> io::Result<()> {
        self.update_variable(name, value, false)
    }

    pub(crate) fn set_last_argument(&mut self, value: &OsStr) {
        let value = shell_text::from_native(value);
        let value = value.to_string_lossy();
        let _ = self.assign("_", &value);
    }

    pub(crate) fn assign_for_variable(&mut self, name: &str, value: &str) -> io::Result<()> {
        let scope = self.variable_scope(name);
        if self
            .binding_at(scope, name)
            .is_some_and(|binding| binding.nameref.is_some())
        {
            if !valid_nameref_target(value) {
                return Err(io::Error::other(format!(
                    "`{value}': not a valid identifier"
                )));
            }
            self.check_writable_at(scope, name)
                .map_err(io::Error::other)?;
            self.binding_mut_at(scope, name).nameref = Some(value.to_owned());
            self.sync_environment(name);
            Ok(())
        } else {
            self.assign(name, value)
        }
    }

    pub(crate) fn update_variable(
        &mut self,
        name: &str,
        value: &str,
        append: bool,
    ) -> io::Result<()> {
        let scope = self.variable_scope(name);
        if self
            .binding_at(scope, name)
            .and_then(|binding| binding.nameref.as_deref())
            .is_some_and(str::is_empty)
        {
            if !valid_nameref_target(value) {
                return Err(io::Error::other(format!(
                    "`{value}': not a valid identifier"
                )));
            }
            self.check_writable_at(scope, name)
                .map_err(io::Error::other)?;
            self.binding_mut_at(scope, name).nameref = Some(value.to_owned());
            self.sync_environment(name);
            return Ok(());
        }
        let original_name = name.to_owned();
        let name = self.resolve_reference(name);
        if let Some((array_name, index)) = crate::shell::array_parameter(&name) {
            if matches!(index, "@" | "*") {
                return Err(io::Error::other(format!("{name}: bad array subscript")));
            }
            if self.is_associative_array(array_name) {
                return self.assign_associative_element(array_name, index, value, append);
            }
            let index = crate::shell_arithmetic::evaluate(index, self)
                .map_err(|error| io::Error::other(error.to_string()))?;
            if array_name == original_name {
                return self.assign_cyclic_array_element(&original_name, index, value, append);
            }
            self.update_array_element(array_name, index, value, append)?;
            return Ok(());
        }
        let scope = self.value_scope(&name);
        if let Some(binding) = self.binding_at(scope, &name)
            && let Some(target) = binding.nameref.as_deref()
        {
            if target.is_empty() {
                return Err(io::Error::other(format!(
                    "`{value}': not a valid identifier"
                )));
            }
            return Ok(());
        }
        self.assign_at(scope, &name, value, append)
    }

    fn assign_at(
        &mut self,
        scope: VariableScope,
        name: &str,
        value: &str,
        append: bool,
    ) -> io::Result<()> {
        if name == "FUNCNAME"
            && scope == VariableScope::GLOBAL
            && self
                .binding_at(scope, name)
                .is_some_and(|binding| binding.indexed.as_ref().is_some_and(BTreeMap::is_empty))
        {
            return Ok(());
        }
        if self.is_command_array_at(scope, name) {
            return self.assign_associative_element_at(scope, name, "0", value, append);
        }
        if self.is_alias_array_at(scope, name) {
            return self.assign_associative_element_at(scope, name, "0", value, append);
        }
        self.check_writable_at(scope, name)
            .map_err(io::Error::other)?;
        let value = if append {
            self.append_scalar_assignment_value(scope, name, value)?
        } else {
            self.assignment_value(scope, name, value)?
        };
        let posix_enabled = name == "POSIXLY_CORRECT" && !value.is_empty();
        if name == "RANDOM" {
            self.seed_random(&value);
        }
        let allexport = self.allexport;
        let binding = self.binding_mut_at(scope, name);
        if let Some(values) = &mut binding.associative {
            values.insert("0", value);
            binding.array_assigned = true;
        } else if let Some(values) = &mut binding.indexed {
            values.insert(0, value);
            binding.array_assigned = true;
        } else {
            binding.scalar = Some(value);
            binding.exported |= allexport;
            self.sync_environment(name);
            if name == "PATH" {
                self.commands.clear();
                self.refresh_command_array();
            }
        }
        if posix_enabled {
            self.posix = true;
        }
        Ok(())
    }

    pub(crate) fn update_pipeline_status(&mut self, statuses: impl IntoIterator<Item = i32>) {
        let name = "PIPESTATUS";
        let scope = self.variable_scope(name);
        let new_binding = self.binding_at(scope, name).is_none();
        let binding = self.binding_mut_at(scope, name);
        if new_binding && binding.scalar.is_none() {
            binding.indexed = Some(BTreeMap::new());
        }
        if let Some(values) = &mut binding.indexed {
            *values = statuses
                .into_iter()
                .enumerate()
                .map(|(index, status)| (index, status.to_string()))
                .collect();
            binding.array_assigned = true;
        }
    }

    pub(crate) fn save_pipeline_status(&self) -> TemporaryAssignment {
        let name = "PIPESTATUS".to_owned();
        let scope = self.variable_scope(&name);
        TemporaryAssignment {
            scope,
            previous: self.binding_at(scope, &name).cloned(),
            environment: std::env::var_os(&name),
            name,
        }
    }

    pub(crate) fn assign_array(
        &mut self,
        name: &str,
        mut values: BTreeMap<usize, String>,
    ) -> io::Result<()> {
        let name = self.resolve_reference(name);
        if crate::shell::array_parameter(&name).is_some() {
            return Err(io::Error::other(format!(
                "`{name}': not a valid identifier"
            )));
        }
        let scope = self.variable_scope(&name);
        self.check_writable_at(scope, &name)
            .map_err(io::Error::other)?;
        for value in values.values_mut() {
            *value = self.assignment_value(scope, &name, value)?;
        }
        self.replace_indexed_array(scope, &name, values);
        Ok(())
    }

    pub(crate) fn prepare_indexed_initializer(
        &mut self,
        scope: VariableScope,
        name: &str,
        append: bool,
        report_nameref_attribute: bool,
    ) -> io::Result<Option<usize>> {
        self.declare_indexed_array_at_with_diagnostic(scope, name, report_nameref_attribute)
            .map_err(io::Error::other)?;
        let binding = self.binding_mut_at(scope, name);
        let values = binding.indexed.as_mut().unwrap();
        if !append {
            values.clear();
        }
        binding.array_assigned = true;
        Ok(values.keys().next_back().copied())
    }

    pub(crate) fn indexed_subscript_at(
        &self,
        scope: VariableScope,
        name: &str,
        index: i64,
    ) -> Option<usize> {
        array_index(self.binding_at(scope, name)?.indexed.as_ref()?, index)
    }

    fn replace_indexed_array(
        &mut self,
        scope: VariableScope,
        name: &str,
        values: BTreeMap<usize, String>,
    ) {
        let binding = self.binding_mut_at(scope, name);
        binding.scalar = None;
        binding.indexed = Some(values);
        binding.array_assigned = true;
        self.sync_environment(name);
    }

    fn declare_associative_array(&mut self, scope: VariableScope, name: &str) -> io::Result<()> {
        self.check_writable_at(scope, name)
            .map_err(io::Error::other)?;
        let removed_nameref = self
            .binding_at(scope, name)
            .and_then(|binding| binding.nameref.as_deref())
            .is_some_and(str::is_empty);
        let binding = self.binding_mut_at(scope, name);
        if removed_nameref {
            binding.nameref = None;
        }
        if binding.indexed.is_some() {
            return Err(io::Error::other(format!(
                "{name}: cannot convert indexed to associative array"
            )));
        }
        if binding.associative.is_none() {
            let mut values = AssociativeArray::default();
            if let Some(value) = binding.scalar.take() {
                values.insert("0", value);
            }
            binding.associative = Some(values);
        }
        if removed_nameref || binding.associative.is_some() {
            self.sync_environment(name);
        }
        Ok(())
    }

    pub(crate) fn prepare_associative_initializer(
        &mut self,
        scope: VariableScope,
        name: &str,
        append: bool,
    ) -> io::Result<()> {
        self.declare_associative_array(scope, name)?;
        let binding = self.binding_mut_at(scope, name);
        if !append && !binding.associative.as_ref().unwrap().alias_table {
            binding.associative = Some(AssociativeArray::default());
        }
        binding.array_assigned = true;
        Ok(())
    }

    pub(crate) fn assign_associative_element(
        &mut self,
        name: &str,
        key: &str,
        value: &str,
        append: bool,
    ) -> io::Result<()> {
        let name = self.resolve_reference(name);
        self.assign_associative_element_at(self.variable_scope(&name), &name, key, value, append)
    }

    pub(crate) fn assign_associative_element_at(
        &mut self,
        scope: VariableScope,
        name: &str,
        key: &str,
        value: &str,
        append: bool,
    ) -> io::Result<()> {
        self.check_writable_at(scope, name)
            .map_err(io::Error::other)?;
        let value = if append {
            let previous = self
                .binding_at(scope, name)
                .and_then(|binding| binding.associative.as_ref())
                .and_then(|values| values.get(key))
                .unwrap_or_default()
                .to_owned();
            self.append_assignment_value(scope, name, &previous, value)?
        } else {
            self.assignment_value(scope, name, value)?
        };
        if self.is_alias_array_at(scope, name) {
            self.aliases.define(key, value);
            self.refresh_alias_array();
            return Ok(());
        }
        if self.is_command_array_at(scope, name) {
            self.commands.insert(key, value, 0);
            self.refresh_command_array();
            return Ok(());
        }
        let binding = self.binding_mut_at(scope, name);
        binding.associative.as_mut().unwrap().insert(key, value);
        binding.array_assigned = true;
        Ok(())
    }

    fn is_alias_array_at(&self, scope: VariableScope, name: &str) -> bool {
        self.binding_at(scope, name)
            .and_then(|binding| binding.associative.as_ref())
            .is_some_and(|array| array.alias_table)
    }

    fn refresh_alias_array(&mut self) {
        if self.is_alias_array_at(VariableScope::GLOBAL, "BASH_ALIASES") {
            let aliases = AssociativeArray::from_aliases(&self.aliases);
            self.binding_mut_at(VariableScope::GLOBAL, "BASH_ALIASES")
                .associative = Some(aliases);
        }
    }

    fn is_command_array_at(&self, scope: VariableScope, name: &str) -> bool {
        self.binding_at(scope, name)
            .and_then(|binding| binding.associative.as_ref())
            .is_some_and(|array| array.command_table)
    }

    fn refresh_command_array(&mut self) {
        if self.is_command_array_at(VariableScope::GLOBAL, "BASH_CMDS") {
            let commands = AssociativeArray::from_commands(&self.commands);
            self.binding_mut_at(VariableScope::GLOBAL, "BASH_CMDS")
                .associative = Some(commands);
        }
    }

    /// Look up a command in the shared cache, counting the use like bash.
    pub(crate) fn cached_command(&mut self, name: &str) -> Option<PathBuf> {
        let path = self.commands.search(name)?;
        Some(crate::files::windows_path(OsStr::new(&path)))
    }

    pub(crate) fn forget_cached_command(&mut self, name: &str) {
        if self.commands.remove(name) {
            self.refresh_command_array();
        }
    }

    /// Record the location of an external command found through PATH.
    pub(crate) fn remember_command(&mut self, name: &str, path: &Path) {
        self.commands.insert(
            name,
            shell_text::encode(&path.to_string_lossy()).into_owned(),
            1,
        );
        self.refresh_command_array();
    }

    pub(crate) fn set_integer_attribute(
        &mut self,
        scope: VariableScope,
        name: &str,
        enabled: bool,
    ) -> Result<(), ReadonlyVariable> {
        self.check_writable_at(scope, name)?;
        self.binding_mut_at(scope, name).integer = enabled;
        Ok(())
    }

    pub(crate) fn set_case_attributes(
        &mut self,
        scope: VariableScope,
        name: &str,
        attributes: &CaseAttributes,
    ) {
        let binding = self.binding_mut_at(scope, name);
        binding.case = attributes.apply(binding.case);
    }

    fn assignment_value(
        &mut self,
        scope: VariableScope,
        name: &str,
        value: &str,
    ) -> io::Result<String> {
        if self.integer_at(scope, name) {
            crate::shell_arithmetic::evaluate(value, self).map(|value| value.to_string())
        } else {
            Ok(self.apply_assignment_case(scope, name, value))
        }
    }

    fn apply_assignment_case(&self, scope: VariableScope, name: &str, value: &str) -> String {
        self.binding_at(scope, name)
            .and_then(|binding| binding.case)
            .map_or_else(
                || value.to_owned(),
                |case| case.apply(value, self.pattern_locale()),
            )
    }

    fn integer_at(&self, scope: VariableScope, name: &str) -> bool {
        self.binding_at(scope, name)
            .is_some_and(|binding| binding.integer)
    }

    fn append_assignment_value(
        &mut self,
        scope: VariableScope,
        name: &str,
        previous: &str,
        value: &str,
    ) -> io::Result<String> {
        if self.integer_at(scope, name) {
            let previous = crate::shell_arithmetic::evaluate(previous, self)?;
            let value = crate::shell_arithmetic::evaluate(value, self)?;
            Ok(previous.wrapping_add(value).to_string())
        } else {
            let mut result = previous.to_owned();
            result.push_str(value);
            Ok(self.apply_assignment_case(scope, name, &result))
        }
    }

    fn append_scalar_assignment_value(
        &mut self,
        scope: VariableScope,
        name: &str,
        value: &str,
    ) -> io::Result<String> {
        let previous = self.binding_mut_at(scope, name);
        let previous = if let Some(values) = &previous.associative {
            values.get("0")
        } else if let Some(values) = &previous.indexed {
            values.get(&0).map(String::as_str)
        } else {
            previous.scalar.as_deref()
        };
        let previous = previous.unwrap_or_default().to_owned();
        self.append_assignment_value(scope, name, &previous, value)
    }

    fn declare_indexed_array_at(
        &mut self,
        scope: VariableScope,
        name: &str,
    ) -> Result<(), ReadonlyVariable> {
        self.declare_indexed_array_at_with_diagnostic(scope, name, false)
    }

    fn declare_indexed_array_at_with_diagnostic(
        &mut self,
        scope: VariableScope,
        name: &str,
        report_nameref_attribute: bool,
    ) -> Result<(), ReadonlyVariable> {
        self.check_writable_at(scope, name)?;
        let removed_nameref = self
            .binding_at(scope, name)
            .and_then(|binding| binding.nameref.as_deref())
            .is_some_and(str::is_empty);
        if removed_nameref && report_nameref_attribute {
            self.record_nameref_attribute_removal(name);
        }
        let binding = self.binding_mut_at(scope, name);
        if removed_nameref {
            binding.nameref = None;
        }
        if binding.indexed.is_none() {
            let values = binding.scalar.take().map(|value| (0, value));
            binding.indexed = Some(values.into_iter().collect());
        }
        if removed_nameref || binding.indexed.is_some() {
            self.sync_environment(name);
        }
        Ok(())
    }

    pub(crate) fn set_export_attribute(&mut self, scope: VariableScope, name: &str, enabled: bool) {
        self.binding_mut_at(scope, name).exported = enabled;
        self.sync_environment(name);
    }

    pub(crate) fn assign_array_element(
        &mut self,
        name: &str,
        index: i64,
        value: &str,
    ) -> io::Result<bool> {
        self.update_array_element(name, index, value, false)
    }

    pub(crate) fn update_array_element(
        &mut self,
        name: &str,
        index: i64,
        value: &str,
        append: bool,
    ) -> io::Result<bool> {
        let original_name = name.to_owned();
        if self
            .binding(name)
            .and_then(|binding| binding.nameref.as_deref())
            .is_some_and(str::is_empty)
        {
            return Err(io::Error::other("`': not a valid identifier"));
        }
        let name = self.resolve_reference(name);
        if let Some((array_name, target_index)) = crate::shell::array_parameter(&name) {
            if self.is_associative_array(array_name) {
                self.assign_associative_element(array_name, target_index, value, append)?;
                return Ok(true);
            }
            let target_index = crate::shell_arithmetic::evaluate(target_index, self)
                .map_err(|error| io::Error::other(error.to_string()))?;
            if array_name == original_name {
                return self
                    .assign_cyclic_array_element(&original_name, target_index, value, append)
                    .map(|()| true);
            }
            self.update_array_element(array_name, target_index, value, append)?;
            return Ok(true);
        }
        let name = name.as_str();
        let scope = self.variable_scope(name);
        let index = match self.indexed_array(name) {
            Some(values) => array_index(values, index),
            None if index == -1 && self.variable(name).is_some() => Some(0),
            None => usize::try_from(index).ok(),
        };
        let Some(index) = index else {
            return Ok(false);
        };
        self.assign_indexed_element_at(scope, name, index, value, append)?;
        Ok(true)
    }

    fn assign_cyclic_array_element(
        &mut self,
        name: &str,
        index: i64,
        value: &str,
        append: bool,
    ) -> io::Result<()> {
        let scope = self.variable_scope(name);
        self.nameref_diagnostics
            .borrow_mut()
            .retain(|diagnostic| diagnostic != name && diagnostic != &format!("{name}[{index}]"));
        self.check_writable_at(scope, name)
            .map_err(io::Error::other)?;
        let direct_target = self
            .binding_at(scope, name)
            .and_then(|binding| binding.nameref.as_deref())
            .unwrap_or_default();
        if crate::shell::array_parameter(direct_target)
            .is_some_and(|(target_name, _)| target_name == name)
        {
            return Err(io::Error::other(format!(
                "`{name}[{index}]': not a valid identifier"
            )));
        }
        let mut diagnostics = self.nameref_attribute_diagnostics.borrow_mut();
        if !diagnostics.iter().any(|diagnostic| diagnostic == name) {
            diagnostics.push(name.to_owned());
        }
        drop(diagnostics);
        let binding = self.binding_mut_at(scope, name);
        binding.nameref = None;
        binding.scalar = None;
        self.sync_environment(name);
        self.assign_indexed_element_at(
            scope,
            name,
            usize::try_from(index)
                .map_err(|_| io::Error::other(format!("{name}[{index}]: bad array subscript")))?,
            value,
            append,
        )
    }

    pub(crate) fn assign_indexed_element_at(
        &mut self,
        scope: VariableScope,
        name: &str,
        index: usize,
        value: &str,
        append: bool,
    ) -> io::Result<()> {
        self.check_writable_at(scope, name)
            .map_err(io::Error::other)?;
        let value = if append {
            let previous = match self
                .binding_at(scope, name)
                .and_then(|binding| binding.indexed.as_ref())
            {
                Some(values) => values.get(&index).cloned(),
                None if index == 0 => self
                    .variable(name)
                    .and_then(|value| value.into_string().ok()),
                None => None,
            };
            self.append_assignment_value(
                scope,
                name,
                previous.as_deref().unwrap_or_default(),
                value,
            )?
        } else {
            self.assignment_value(scope, name, value)?
        };
        self.declare_indexed_array_at(scope, name)
            .map_err(io::Error::other)?;
        let binding = self.binding_mut_at(scope, name);
        binding.indexed.as_mut().unwrap().insert(index, value);
        binding.array_assigned = true;
        Ok(())
    }

    pub(crate) fn unset_array_element(
        &mut self,
        name: &str,
        index: i64,
    ) -> Result<bool, ReadonlyVariable> {
        let name = self.resolve_reference(name);
        let name = name.as_str();
        self.check_writable(name)?;
        let Some(values) = self.indexed_array(name) else {
            return Ok(true);
        };
        let Some(index) = array_index(values, index) else {
            return Ok(false);
        };
        let binding = self.binding_mut_at(self.variable_scope(name), name);
        if binding.indexed.as_mut().unwrap().remove(&index).is_some() {
            binding.array_assigned = true;
        }
        Ok(true)
    }

    pub(crate) fn unset_associative_element(
        &mut self,
        name: &str,
        key: &str,
    ) -> Result<(), ReadonlyVariable> {
        let name = self.resolve_reference(name);
        let name = name.as_str();
        let scope = self.variable_scope(name);
        self.check_writable(name)?;
        if self.is_alias_array_at(scope, name) {
            // Bash 4.4 keeps the alias when an element of the dynamic
            // BASH_ALIASES array is unset; only the array view changes.
            let _ = key;
            self.refresh_alias_array();
            return Ok(());
        }
        if self.is_command_array_at(scope, name) {
            self.commands.remove(key);
            self.refresh_command_array();
            return Ok(());
        }
        if let Some(values) = self.binding_mut_at(scope, name).associative.as_mut() {
            values.remove(key);
        }
        Ok(())
    }

    fn unset_variable(&mut self, name: &str) {
        if name == "POSIXLY_CORRECT" {
            self.posix = false;
        }
        let scope = self.variable_scope(name);
        let keep_unset = scope != VariableScope::GLOBAL
            && (scope == self.declaration_scope(false) || self.shopt_enabled("localvar_unset"));
        if keep_unset {
            *self.binding_mut_at(scope, name) = VariableBinding::default();
        } else {
            self.scope_bindings_mut(scope).remove(name);
        }
        if self.binding(name).is_some() {
            self.sync_environment(name);
        } else {
            unsafe { std::env::remove_var(name) };
        }
    }

    pub(crate) fn execute(
        &mut self,
        arguments: &[OsString],
        input: &mut dyn Read,
        input_is_terminal: bool,
        output: &mut dyn Write,
        mut diagnostics: BuiltinDiagnostics<'_>,
    ) -> Result<i32, UnboundParameter> {
        let program = diagnostics.program;
        let location = diagnostics.location;
        let errors = &mut *diagnostics.errors;
        Ok(match program {
            "test" | "[" => crate::shell_builtins::test_in_session(
                self,
                program,
                arguments,
                &diagnostics.terminals,
                &diagnostics.device_descriptors,
                errors,
            ),
            "cd" => crate::shell_builtins::cd_in_session(self, arguments, output, errors, location),
            "dirs" => {
                crate::shell_builtins::dirs_in_session(self, arguments, output, errors, location)
            }
            "pushd" => {
                crate::shell_builtins::pushd_in_session(self, arguments, output, errors, location)
            }
            "popd" => {
                crate::shell_builtins::popd_in_session(self, arguments, output, errors, location)
            }
            "declare" | "local" | "typeset" => self.declare(arguments, output, &mut diagnostics),
            "read" => {
                let extra = &mut *diagnostics.extra;
                self.read(
                    arguments,
                    input,
                    input_is_terminal,
                    errors,
                    location,
                    extra,
                    diagnostics.read_handle,
                )
            }
            "let" => self.let_arithmetic(arguments, location, errors)?,
            "export" => self.export_with_location(arguments, output, errors, location),
            "readonly" => self.mark_readonly(arguments, output, &mut diagnostics),
            "unset" => self.unset(arguments, &mut diagnostics),
            "hash" => self.hash_builtin(arguments, output, errors, location),
            "getopts" => self.getopts(arguments, location, errors),
            "printf" => self.printf_builtin(arguments, input, output, errors, location),
            "history" => {
                self.sync_history_configuration();
                self.history.execute(arguments, output, errors, location)
            }
            "fc" => {
                self.fc_command = None;
                self.fc_history_command = None;
                let (status, command) = self.history.fc(arguments, output, errors, location);
                self.fc_history_command = command.clone();
                self.fc_command = command;
                status
            }
            "complete" => {
                crate::completion::complete(&mut self.completion_specs, arguments, output, errors)
            }
            "compopt" => crate::completion::compopt(
                &mut self.completion_specs,
                &mut self.active_completion,
                arguments,
                output,
                errors,
            ),
            "type" => {
                let disabled;
                let aliases = if self.shopt_enabled("expand_aliases") {
                    &self.aliases
                } else {
                    disabled = Aliases::default();
                    &disabled
                };
                let path_variable = self.variable("PATH");
                crate::type_builtin::execute_with_disabled_and_path(
                    arguments,
                    aliases,
                    &self.functions,
                    &mut self.commands,
                    output,
                    errors,
                    location,
                    &self.disabled_builtins,
                    path_variable.as_deref(),
                )
            }
            "trap" => self.trap(arguments, output, errors, location),
            "kill" => self.kill_builtin(arguments, output, errors, location),
            "shopt" => self.shopt(arguments, output, errors, location),
            "ulimit" => self.open_file_limit.execute(arguments, output, errors),
            "umask" => {
                crate::shell_builtins::umask_in_session(self, arguments, output, errors, location)
            }
            "enable" => self.enable_builtin(arguments, output, errors, location),
            "caller" => self.caller(arguments, output, errors, location),
            "help" => crate::shell_help::builtin_help(arguments, output, errors),
            "times" => {
                crate::shell_builtins::times(arguments, output, errors, diagnostics.child_times)
            }
            "suspend" => {
                crate::shell_builtins::suspend(arguments, self.shopt_enabled("login_shell"), errors)
            }
            "jobs" => self.jobs(arguments, output, errors, location),
            "fg" | "bg" => {
                self.foreground_background(program == "fg", arguments, output, errors, location)
            }
            "wait" => self.wait(arguments, output, errors, location),
            "disown" => self.disown(arguments, output, errors, location),
            "set" => set(self, arguments, output, errors, location),
            "shift" => {
                let verbose = self.shopt_enabled("shift_verbose");
                shift_positional(&mut self.invocation, arguments, errors, verbose, location)
            }
            _ => {
                let status = self
                    .aliases
                    .execute(program, arguments, output, errors, location);
                self.refresh_alias_array();
                status
            }
        })
    }

    fn enable_builtin(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let mut all = false;
        let mut disable = false;
        let mut print = false;
        let mut special = false;
        let mut index = 0;
        while let Some(argument) = arguments.get(index).and_then(|argument| argument.to_str()) {
            if argument == "--" {
                index += 1;
                break;
            }
            let Some(flags) = argument.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
                break;
            };
            for flag in flags.chars() {
                match flag {
                    'a' => all = true,
                    'n' => disable = true,
                    'p' => print = true,
                    's' => special = true,
                    _ => {
                        if let Some((name, line)) = location {
                            let _ = writeln!(
                                errors,
                                "{}: line {line}: enable: -{flag}: invalid option",
                                shell_text::to_native(name).to_string_lossy()
                            );
                        } else {
                            let _ = writeln!(errors, "wbash: enable: -{flag}: invalid option");
                        }
                        return 2;
                    }
                }
            }
            index += 1;
        }

        let names = &arguments[index..];
        let candidates = if special {
            SPECIAL_BUILTINS
        } else {
            ENABLE_BUILTINS
        };
        if names.is_empty() {
            if print || all || disable {
                for name in candidates {
                    let is_disabled = self.disabled_builtins.contains(*name);
                    if (disable && !is_disabled) || (!disable && !all && is_disabled) {
                        continue;
                    }
                    if is_disabled {
                        let _ = writeln!(output, "enable -n {name}");
                    } else {
                        let _ = writeln!(output, "enable {name}");
                    }
                }
            }
            return 0;
        }

        let mut status = 0;
        for argument in names {
            let Some(name) = argument.to_str() else {
                status = 1;
                continue;
            };
            if !ENABLE_BUILTINS.contains(&name) {
                if let Some((location_name, line)) = location {
                    let _ = writeln!(
                        errors,
                        "{}: line {line}: enable: {name}: not a shell builtin",
                        shell_text::to_native(location_name).to_string_lossy()
                    );
                } else {
                    let _ = writeln!(errors, "wbash: enable: {name}: not a shell builtin");
                }
                status = 1;
            } else if disable {
                self.disabled_builtins.insert(name.to_owned());
            } else {
                self.disabled_builtins.remove(name);
            }
        }
        status
    }

    pub(crate) fn builtin_enabled(&self, name: &str) -> bool {
        !self.disabled_builtins.contains(name)
    }

    fn printf_builtin(
        &mut self,
        arguments: &[OsString],
        input: &mut dyn Read,
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let arguments: Vec<OsString> = arguments
            .iter()
            .map(|argument| shell_text::to_native(argument).into_owned())
            .collect();
        let Some(target) = arguments.strip_prefix(&[OsString::from("-v")]) else {
            let mut assign = |name: &str, count: usize| {
                let _ = self.assign(name, &count.to_string());
            };
            let status = crate::printf::printf_with_location_and_assignment(
                &arguments,
                input,
                output,
                errors,
                location,
                &mut assign,
            );
            let _ = output.flush();
            return status;
        };
        let Some((target, format_arguments)) = target.split_first() else {
            let _ = writeln!(errors, "printf: -v: option requires an argument");
            return 2;
        };
        let target = shell_text::from_native(target)
            .to_string_lossy()
            .into_owned();
        let mut buffer = Vec::new();
        let status = {
            let mut assign = |name: &str, count: usize| {
                let _ = self.assign(name, &count.to_string());
            };
            crate::printf::printf_with_location_and_assignment(
                format_arguments,
                input,
                &mut buffer,
                errors,
                location,
                &mut assign,
            )
        };
        let value = shell_text::from_bytes(&buffer).into_owned();
        let assignment: io::Result<()> =
            if let Some((array, index)) = crate::shell::array_parameter(&target) {
                if self.is_associative_array(array) {
                    self.assign_associative_element(array, index, &value, false)
                } else {
                    let index = index.trim().parse::<i64>().unwrap_or(0);
                    self.assign_array_element(array, index, &value)
                        .and_then(|assigned| {
                            if assigned {
                                Ok(())
                            } else {
                                Err(io::Error::other(format!(
                                    "{array}[{index}]: bad array subscript"
                                )))
                            }
                        })
                }
            } else {
                self.assign(&target, &value)
            };
        if let Err(error) = assignment {
            let _ = write_builtin_error(errors, location, "printf", format_args!("{error}"));
            return 1;
        }
        status
    }

    fn getopts(
        &mut self,
        arguments: &[OsString],
        location: Option<(&OsStr, usize)>,
        errors: &mut dyn Write,
    ) -> i32 {
        // GNU getopts accepts no options of its own; only `--` is recognized.
        let mut operands = arguments;
        if let Some((first, rest)) = operands.split_first() {
            match first.to_str() {
                Some("--") => operands = rest,
                Some(text) if text.len() > 1 && text.starts_with('-') => {
                    let option = text.chars().nth(1).unwrap_or('-');
                    report_getopts(location, errors, format_args!("-{option}: invalid option"));
                    let _ = writeln!(errors, "getopts: usage: getopts optstring name [arg]");
                    return 2;
                }
                _ => {}
            }
        }
        let (Some(option_string), Some(name)) = (
            operands.first().and_then(|value| value.to_str()),
            operands.get(1).and_then(|value| value.to_str()),
        ) else {
            let _ = writeln!(errors, "getopts: usage: getopts optstring name [arg]");
            return 2;
        };
        let silent = option_string.starts_with(':');
        let option_string = option_string.strip_prefix(':').unwrap_or(option_string);
        let reporting = !silent && self.getopts_reporting_enabled();
        let values: Vec<String> = if operands.len() > 2 {
            operands[2..]
                .iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect()
        } else {
            self.invocation
                .arguments
                .iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect()
        };
        let scope = self.variable_scope("OPTIND").0;
        let mut index = self
            .variable("OPTIND")
            .and_then(|value| value.to_string_lossy().parse::<usize>().ok())
            .unwrap_or(1);
        if index == 0 {
            index = 1;
        }
        let mut offset = match self.getopts_states.get(&scope) {
            Some((last, offset)) if *last == index => *offset,
            _ => 0,
        };
        loop {
            if index > values.len() {
                return self.finish_getopts(
                    scope,
                    values.len() + 1,
                    0,
                    GetoptsOutcome::End,
                    name,
                    location,
                    errors,
                );
            }
            if offset == 0 {
                let argument = &values[index - 1];
                if argument == "--" {
                    return self.finish_getopts(
                        scope,
                        index + 1,
                        0,
                        GetoptsOutcome::End,
                        name,
                        location,
                        errors,
                    );
                }
                if !argument.starts_with('-') || argument == "-" {
                    return self.finish_getopts(
                        scope,
                        index,
                        0,
                        GetoptsOutcome::End,
                        name,
                        location,
                        errors,
                    );
                }
                offset = 1;
            }
            let argument = &values[index - 1];
            if offset >= argument.len() {
                index += 1;
                offset = 0;
                continue;
            }
            let option = argument[offset..].chars().next().unwrap();
            offset += option.len_utf8();
            let position = if option == ':' {
                None
            } else {
                option_string.find(option)
            };
            let Some(position) = position else {
                if offset >= argument.len() {
                    index += 1;
                    offset = 0;
                }
                if reporting {
                    let _ = writeln!(
                        errors,
                        "{}: illegal option -- {option}",
                        shell_text::to_native(&self.invocation.name).to_string_lossy()
                    );
                }
                return self.finish_getopts(
                    scope,
                    index,
                    offset,
                    GetoptsOutcome::Invalid { option, silent },
                    name,
                    location,
                    errors,
                );
            };
            let takes_argument = option_string[position + option.len_utf8()..].starts_with(':');
            if !takes_argument {
                if offset >= argument.len() {
                    index += 1;
                    offset = 0;
                }
                return self.finish_getopts(
                    scope,
                    index,
                    offset,
                    GetoptsOutcome::Option {
                        option,
                        argument: Some(""),
                    },
                    name,
                    location,
                    errors,
                );
            }
            if offset < argument.len() {
                let value = argument[offset..].to_owned();
                return self.finish_getopts(
                    scope,
                    index + 1,
                    0,
                    GetoptsOutcome::Option {
                        option,
                        argument: Some(&value),
                    },
                    name,
                    location,
                    errors,
                );
            }
            if index < values.len() {
                let value = values[index].clone();
                return self.finish_getopts(
                    scope,
                    index + 2,
                    0,
                    GetoptsOutcome::Option {
                        option,
                        argument: Some(&value),
                    },
                    name,
                    location,
                    errors,
                );
            }
            if reporting {
                let _ = writeln!(
                    errors,
                    "{}: option requires an argument -- {option}",
                    shell_text::to_native(&self.invocation.name).to_string_lossy()
                );
            }
            return self.finish_getopts(
                scope,
                index + 1,
                0,
                GetoptsOutcome::Missing { option, silent },
                name,
                location,
                errors,
            );
        }
    }

    fn getopts_reporting_enabled(&self) -> bool {
        match self.variable("OPTERR") {
            Some(value) => {
                let value = value.to_string_lossy();
                let value = value.trim_start();
                if value.is_empty() {
                    return true;
                }
                match value.parse::<i64>() {
                    Ok(number) => number != 0,
                    Err(_) => false,
                }
            }
            None => true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_getopts(
        &mut self,
        scope: usize,
        index: usize,
        offset: usize,
        outcome: GetoptsOutcome<'_>,
        name: &str,
        location: Option<(&OsStr, usize)>,
        errors: &mut dyn Write,
    ) -> i32 {
        self.bind_getopts_ignoring("OPTIND", &index.to_string(), location, errors);
        self.getopts_states.insert(scope, (index, offset));
        match outcome {
            GetoptsOutcome::End => {
                self.unbind_getopts("OPTARG");
                self.bind_getopts_ignoring(name, "?", location, errors);
                1
            }
            GetoptsOutcome::Invalid { option, silent } => {
                let status = self.bind_getopts(name, "?", location, errors);
                if silent {
                    self.bind_getopts_ignoring("OPTARG", &option.to_string(), location, errors);
                } else {
                    self.unbind_getopts("OPTARG");
                }
                i32::from(!status)
            }
            GetoptsOutcome::Missing { option, silent } => {
                let status =
                    self.bind_getopts(name, if silent { ":" } else { "?" }, location, errors);
                if silent {
                    self.bind_getopts_ignoring("OPTARG", &option.to_string(), location, errors);
                } else {
                    self.unbind_getopts("OPTARG");
                }
                i32::from(!status)
            }
            GetoptsOutcome::Option { option, argument } => {
                self.bind_getopts_ignoring("OPTARG", argument.unwrap_or(""), location, errors);
                let status = self.bind_getopts(name, &option.to_string(), location, errors);
                i32::from(!status)
            }
        }
    }

    fn bind_getopts(
        &mut self,
        name: &str,
        value: &str,
        location: Option<(&OsStr, usize)>,
        errors: &mut dyn Write,
    ) -> bool {
        if !valid_variable_name(name) {
            report_getopts(
                location,
                errors,
                format_args!("`{name}': not a valid identifier"),
            );
            return false;
        }
        match self.assign(name, value) {
            Ok(()) => true,
            Err(error) => {
                report_getopts(location, errors, format_args!("{error}"));
                false
            }
        }
    }

    fn bind_getopts_ignoring(
        &mut self,
        name: &str,
        value: &str,
        location: Option<(&OsStr, usize)>,
        errors: &mut dyn Write,
    ) {
        if let Err(error) = self.assign(name, value) {
            report_getopts_runtime(location, errors, format_args!("{error}"));
        }
    }

    fn unbind_getopts(&mut self, name: &str) {
        let scope = self.variable_scope(name);
        self.scope_bindings_mut(scope).remove(name);
        if self.binding(name).is_some() {
            self.sync_environment(name);
        } else {
            unsafe { std::env::remove_var(name) };
        }
    }

    fn hash_builtin(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let mut expunge = false;
        let mut delete = false;
        let mut list_portably = false;
        let mut list_targets = false;
        let mut pathname: Option<String> = None;
        let mut operands: Vec<&OsStr> = Vec::new();
        let mut index = 0;
        while index < arguments.len() {
            let argument = arguments[index].as_os_str();
            index += 1;
            let Some(text) = argument.to_str() else {
                operands.push(argument);
                continue;
            };
            if text == "--" {
                operands.extend(arguments[index..].iter().map(OsString::as_os_str));
                break;
            }
            if text.len() < 2 || !text.starts_with('-') {
                operands.push(argument);
                continue;
            }
            let bytes = text.as_bytes();
            let mut flag_index = 1;
            while flag_index < bytes.len() {
                let flag = bytes[flag_index];
                flag_index += 1;
                match flag {
                    b'd' => delete = true,
                    b'l' => list_portably = true,
                    b'r' => expunge = true,
                    b't' => list_targets = true,
                    b'p' => {
                        let rest = &text[flag_index..];
                        let value = if rest.is_empty() {
                            match arguments.get(index) {
                                Some(value) => {
                                    index += 1;
                                    value.clone()
                                }
                                None => {
                                    report_builtin_runtime(
                                        "hash",
                                        location,
                                        errors,
                                        format_args!("-p: option requires an argument"),
                                    );
                                    return 2;
                                }
                            }
                        } else {
                            OsString::from(rest)
                        };
                        pathname = Some(shell_text::encode(&value.to_string_lossy()).into_owned());
                        flag_index = bytes.len();
                    }
                    _ => {
                        report_builtin_runtime(
                            "hash",
                            location,
                            errors,
                            format_args!("-{}: invalid option", char::from(flag)),
                        );
                        let _ = writeln!(
                            errors,
                            "hash: usage: hash [-lr] [-p pathname] [-dt] [name ...]"
                        );
                        return 2;
                    }
                }
            }
        }
        if expunge {
            self.commands.clear();
            self.refresh_command_array();
            return 0;
        }
        if list_targets && operands.is_empty() {
            report_builtin_runtime(
                "hash",
                location,
                errors,
                format_args!("-t: option requires an argument"),
            );
            return 2;
        }
        if operands.is_empty() {
            if self.commands.is_empty() {
                if !self.posix {
                    let _ = writeln!(output, "hash: hash table empty");
                }
            } else if list_portably {
                for (name, path, _) in self.commands.entries() {
                    let _ = writeln!(output, "builtin hash -p {path} {name}");
                }
            } else {
                let _ = writeln!(output, "hits\tcommand");
                for (_, path, times_found) in self.commands.entries() {
                    let _ = writeln!(output, "{times_found:4}\t{path}");
                }
            }
            return 0;
        }
        let prefix_target = operands.len() > 1;
        let mut status = 0;
        for operand in operands {
            let name = shell_text::encode(&operand.to_string_lossy()).into_owned();
            if name.contains('/') {
                continue;
            }
            if let Some(path) = &pathname {
                if !self.set_option_enabled("hashall") {
                    report_builtin_runtime(
                        "hash",
                        location,
                        errors,
                        format_args!("hashing disabled"),
                    );
                    status = 1;
                    continue;
                }
                if crate::files::windows_path(OsStr::new(path)).is_dir() {
                    report_builtin_runtime(
                        "hash",
                        location,
                        errors,
                        format_args!("{path}: Is a directory"),
                    );
                    status = 1;
                    continue;
                }
                self.commands.insert(&name, path.clone(), 0);
                self.refresh_command_array();
                continue;
            }
            if delete {
                if self.commands.remove(&name) {
                    self.refresh_command_array();
                } else {
                    report_builtin_runtime(
                        "hash",
                        location,
                        errors,
                        format_args!("{name}: not found"),
                    );
                    status = 1;
                }
                continue;
            }
            if list_targets {
                let Some(path) = self.commands.search(&name) else {
                    report_builtin_runtime(
                        "hash",
                        location,
                        errors,
                        format_args!("{name}: not found"),
                    );
                    status = 1;
                    continue;
                };
                if list_portably {
                    let _ = writeln!(output, "builtin hash -p {path} {name}");
                } else if prefix_target {
                    let _ = writeln!(output, "{name}\t{path}");
                } else {
                    let _ = writeln!(output, "{path}");
                }
                continue;
            }
            if self.functions.contains_key(&name) || has_session_builtin(&name) {
                continue;
            }
            self.commands.remove(&name);
            let path_variable = self.variable("PATH").unwrap_or_default();
            match crate::external::search_shell_with_path(
                OsStr::new(&name),
                false,
                Some(&path_variable),
            ) {
                Ok(paths) => {
                    let path = &paths[0];
                    self.commands.insert(
                        &name,
                        shell_text::encode(&path.to_string_lossy()).into_owned(),
                        0,
                    );
                    self.refresh_command_array();
                }
                Err(_) => {
                    report_builtin_runtime(
                        "hash",
                        location,
                        errors,
                        format_args!("{name}: not found"),
                    );
                    status = 1;
                }
            }
        }
        status
    }

    fn kill_builtin(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let arguments: Vec<String> = arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        let mut index = 0;
        let mut signal = 15;
        if arguments.first().is_some_and(|argument| argument == "-l") {
            let report_invalid = |errors: &mut dyn Write, operand: &str| {
                if let Some((name, line)) = location {
                    let _ = writeln!(
                        errors,
                        "{}: line {line}: kill: {operand}: invalid signal specification",
                        shell_text::to_native(name).to_string_lossy()
                    );
                } else {
                    let _ = writeln!(errors, "kill: {operand}: invalid signal specification");
                }
            };
            let operands = &arguments[1..];
            if operands.is_empty() {
                write_signal_table(output);
                return 0;
            }
            let mut status = 0;
            for operand in operands {
                if let Ok(status_code) = operand.parse::<i32>() {
                    let signal_number = if status_code > 128 {
                        status_code - 128
                    } else {
                        status_code
                    };
                    if let Some((name, _)) =
                        SIGNALS.iter().find(|(_, number)| *number == signal_number)
                    {
                        let _ = writeln!(output, "{name}");
                    } else {
                        report_invalid(errors, operand);
                        status = 1;
                    }
                } else if let Some(number) = signal_spec(operand) {
                    let _ = writeln!(output, "{number}");
                } else {
                    report_invalid(errors, operand);
                    status = 1;
                }
            }
            return status;
        }
        while index < arguments.len() {
            let argument = arguments[index].as_str();
            if argument == "--" {
                index += 1;
                break;
            }
            if argument == "-s" || argument == "-n" {
                let Some(specification) = arguments.get(index + 1) else {
                    let _ = write_builtin_error(
                        errors,
                        location,
                        "kill",
                        format_args!("{argument}: option requires an argument"),
                    );
                    return 2;
                };
                let Some(number) = signal_spec(specification) else {
                    let _ = write_builtin_error(
                        errors,
                        location,
                        "kill",
                        format_args!("{specification}: invalid signal specification"),
                    );
                    return 1;
                };
                signal = number;
                index += 2;
                continue;
            }
            if let Some(specification) = argument.strip_prefix("-s")
                && !specification.is_empty()
            {
                let Some(number) = signal_spec(specification) else {
                    let _ = write_builtin_error(
                        errors,
                        location,
                        "kill",
                        format_args!("{specification}: invalid signal specification"),
                    );
                    return 1;
                };
                signal = number;
                index += 1;
                continue;
            }
            if let Some(specification) = argument.strip_prefix('-')
                && !specification.is_empty()
                && specification.chars().next().is_some_and(|character| {
                    character.is_ascii_digit() || character.is_ascii_alphabetic()
                })
                && let Some(number) = signal_spec(specification)
            {
                signal = number;
                index += 1;
                continue;
            }
            if let Some(specification) =
                argument.strip_prefix('-').filter(|value| !value.is_empty())
            {
                let _ = write_builtin_error(
                    errors,
                    location,
                    "kill",
                    format_args!("{specification}: invalid signal specification"),
                );
                return 1;
            }
            break;
        }
        let targets = &arguments[index..];
        if targets.is_empty() {
            let _ = writeln!(
                errors,
                "kill: usage: kill [-s sigspec | -n signum | -sigspec] pid | jobspec ... or kill -l [sigspec]"
            );
            return 1;
        }
        let exit_code = 128 + signal as u32;
        let mut status = 0;
        for target in targets {
            if target.starts_with('%') {
                let index = match job_control::resolve_job(&self.background_jobs, target) {
                    Ok(index) => index,
                    Err(error) => {
                        write_job_error_at(errors, "kill", target, error, location);
                        status = 1;
                        continue;
                    }
                };
                let terminated = {
                    let job = &mut self.background_jobs[index];
                    if job.status.is_none()
                        && let Ok(Some(status)) = job.try_wait()
                    {
                        job.status = Some(status);
                        job.notified = false;
                    }
                    job.status.is_some()
                };
                if terminated {
                    let _ = writeln!(errors, "kill: {target}: no such process");
                    status = 1;
                    continue;
                }
                let signal_result = {
                    let job = &mut self.background_jobs[index];
                    job.signal_group(signal)
                };
                if signal_result.is_ok() {
                    self.touch_job(index);
                }
                if let Err(error) = signal_result {
                    let _ = writeln!(errors, "kill: {target}: {error}");
                    status = 1;
                }
                continue;
            }
            let Ok(pid) = target.parse::<i32>() else {
                let _ = write_builtin_error(
                    errors,
                    location,
                    "kill",
                    format_args!("`{target}': not a pid or valid job spec"),
                );
                status = 1;
                continue;
            };
            if pid < 0 {
                let group_pid = pid.unsigned_abs();
                let Some(index) = self
                    .background_jobs
                    .iter()
                    .position(|job| !job.internal && job.pid == group_pid)
                else {
                    let _ = writeln!(
                        errors,
                        "kill: {target}: process groups are not supported on Windows"
                    );
                    status = 1;
                    continue;
                };
                if signal == 0 {
                    if !crate::children::process_exists(group_pid) {
                        let _ = writeln!(errors, "kill: ({group_pid}) - No such process");
                        status = 1;
                    }
                    continue;
                }
                let signal_result = {
                    let job = &mut self.background_jobs[index];
                    job.signal_group(signal)
                };
                if signal_result.is_ok() {
                    self.touch_job(index);
                }
                if let Err(error) = signal_result {
                    let _ = writeln!(errors, "kill: ({target}) - {error}");
                    status = 1;
                }
                continue;
            }
            if pid == 0 {
                let _ = writeln!(
                    errors,
                    "kill: {target}: process groups are not supported on Windows"
                );
                status = 1;
                continue;
            }
            let pid = pid as u32;
            if signal == 0 {
                if !crate::children::process_exists(pid) {
                    let _ = writeln!(errors, "kill: ({pid}) - No such process");
                    status = 1;
                }
                continue;
            }
            if let Some(job) = self
                .background_jobs
                .iter_mut()
                .find(|job| !job.internal && job.pid == pid)
            {
                if let Err(error) = job.signal(signal) {
                    let _ = writeln!(errors, "kill: ({pid}) - {error}");
                    status = 1;
                }
                continue;
            }
            if pid == std::process::id() && signal != 9 {
                let trapped = signal_name(signal).is_some_and(|name| self.traps.contains_key(name));
                if matches!(signal, 19..=22) && !trapped {
                    if let Err(error) = crate::children::set_process_suspended(pid, true) {
                        let _ = writeln!(errors, "kill: ({pid}) - {error}");
                        status = 1;
                    }
                } else if signal_name(signal).is_some() {
                    self.pending_signals.push(signal);
                } else {
                    let _ = writeln!(errors, "kill: ({pid}) - signal is not supported on Windows");
                    status = 1;
                }
                continue;
            }
            if signal == 18
                && let Err(error) = crate::children::set_process_suspended(pid, false)
            {
                let _ = writeln!(errors, "kill: ({pid}) - {error}");
                status = 1;
                continue;
            }
            if signal != 9 && signal != 19 {
                match crate::children::send_signal(pid, signal) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(error) => {
                        let _ = writeln!(errors, "kill: ({pid}) - {error}");
                        status = 1;
                        continue;
                    }
                }
            }
            if matches!(signal, 19..=22) {
                if let Err(error) = crate::children::set_process_suspended(pid, true) {
                    let _ = writeln!(errors, "kill: ({pid}) - {error}");
                    status = 1;
                }
                continue;
            }
            if signal == 18 {
                continue;
            }
            if matches!(signal, 17..=23 | 28 | 32..) {
                let _ = writeln!(
                    errors,
                    "kill: ({pid}) - signal is not supported for Windows processes"
                );
                status = 1;
                continue;
            }
            let exit_code = if crate::children::is_coprocess(pid) {
                crate::children::coprocess_signal_exit(signal)
            } else {
                exit_code
            };
            if let Err(error) = crate::children::terminate_process(pid, exit_code) {
                let _ = writeln!(errors, "kill: ({pid}) - {error}");
                status = 1;
            }
        }
        status
    }

    fn trap(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let mut list_signals = false;
        let mut print_traps = false;
        let mut first = 0;
        while let Some(argument) = arguments.get(first) {
            let value = argument.to_string_lossy();
            if value == "--" {
                first += 1;
                break;
            }
            if value == "-" || !value.starts_with('-') {
                break;
            }
            for flag in value[1..].chars() {
                match flag {
                    'l' => list_signals = true,
                    'p' => print_traps = true,
                    _ => {
                        report_builtin_runtime(
                            "trap",
                            location,
                            errors,
                            format_args!("-{flag}: invalid option"),
                        );
                        let _ = writeln!(errors, "trap: usage: trap [-lp] [[arg] signal_spec ...]");
                        return 2;
                    }
                }
            }
            first += 1;
        }
        if list_signals {
            write_signal_table(output);
            return 0;
        }
        if print_traps {
            let filters = &arguments[first..];
            for filter in filters {
                let text = filter.to_string_lossy();
                if text.starts_with('-') {
                    report_builtin_runtime(
                        "trap",
                        location,
                        errors,
                        format_args!("{text}: invalid option"),
                    );
                    let _ = writeln!(errors, "trap: usage: trap [-lp] [[arg] signal_spec ...]");
                    return 2;
                }
                let valid = text.eq_ignore_ascii_case("EXIT")
                    || text.eq_ignore_ascii_case("ERR")
                    || text.eq_ignore_ascii_case("DEBUG")
                    || text.eq_ignore_ascii_case("RETURN")
                    || signal_spec(&text).is_some();
                if !valid {
                    report_builtin_runtime(
                        "trap",
                        location,
                        errors,
                        format_args!("{text}: invalid signal specification"),
                    );
                    return 1;
                }
            }
            for (signal, action) in self.trap_entries() {
                if !filters.is_empty()
                    && !filters.iter().any(|filter| {
                        let text = filter.to_string_lossy();
                        let wanted = signal_spec(&text);
                        wanted.is_some_and(|number| {
                            (signal == "EXIT" && number == 0)
                                || SIGNALS
                                    .iter()
                                    .any(|(name, value)| *name == signal && *value == number)
                        }) || text.eq_ignore_ascii_case(signal)
                    })
                {
                    continue;
                }
                let _ = writeln!(
                    output,
                    "trap -- {} {}",
                    crate::shell::quote_reusable(action),
                    trap_signal_display(signal)
                );
            }
            return 0;
        }
        let arguments = &arguments[first..];
        let [action, signals @ ..] = arguments else {
            if arguments.is_empty() {
                for (signal, action) in self.trap_entries() {
                    let _ = writeln!(
                        output,
                        "trap -- {} {}",
                        crate::shell::quote_reusable(action),
                        trap_signal_display(signal)
                    );
                }
                return 0;
            }
            let _ = writeln!(errors, "trap: usage: trap [-lp] [[arg] signal_spec ...]");
            return 2;
        };
        if signals.is_empty() {
            if arguments.len() == 1 {
                let signal = action.to_string_lossy();
                let valid = matches!(
                    signal.to_ascii_uppercase().as_str(),
                    "EXIT" | "ERR" | "DEBUG" | "RETURN"
                ) || signal_spec(&signal).is_some();
                if !self.posix && valid {
                    return self.trap(
                        &[OsString::from("-"), action.clone()],
                        output,
                        errors,
                        location,
                    );
                }
            }
            let _ = writeln!(errors, "trap: usage: trap [-lp] [[arg] signal_spec ...]");
            return 2;
        }
        let action = action.to_string_lossy();
        self.subshell_trap_listing = None;
        for signal in signals {
            let signal = signal.to_string_lossy();
            let signal = if signal.eq_ignore_ascii_case("EXIT") || signal == "0" {
                "EXIT"
            } else if signal.eq_ignore_ascii_case("ERR") {
                "ERR"
            } else if signal.eq_ignore_ascii_case("DEBUG") {
                "DEBUG"
            } else if signal.eq_ignore_ascii_case("RETURN") {
                "RETURN"
            } else if let Some(name) = signal_spec(&signal).and_then(signal_name) {
                name
            } else {
                report_builtin_runtime(
                    "trap",
                    location,
                    errors,
                    format_args!("{signal}: invalid signal specification"),
                );
                return 1;
            };
            if matches!(signal, "KILL" | "STOP") {
                continue;
            }
            if action != "-" && !action.is_empty() && self.immutable_traps.contains(signal) {
                return 1;
            }
            let number = signal_spec(signal);
            if action != "-"
                && let Some(number) = number
                && let Err(error) = crate::children::subscribe_signal(number)
            {
                report_builtin_runtime("trap", location, errors, format_args!("{signal}: {error}"));
                return 1;
            }
            if signal == "ERR" {
                self.err_trap_generation += 1;
            }
            if signal == "DEBUG" {
                self.debug_trap_owner = if action == "-" {
                    None
                } else {
                    self.function_stack.last().cloned()
                };
            }
            if action == "-" {
                self.traps.remove(signal);
                self.immutable_traps.remove(signal);
                if let Some(number) = number {
                    crate::children::unsubscribe_signal(number);
                }
                self.sync_ignored_traps_environment();
            } else {
                self.traps.insert(signal.to_owned(), action.to_string());
                if action.is_empty() && number.is_some() {
                    self.sync_ignored_traps_environment();
                }
            }
        }
        0
    }

    fn trap_entries(&self) -> Vec<(&str, &str)> {
        let mut entries = Vec::new();
        let traps = self.subshell_trap_listing.as_ref().unwrap_or(&self.traps);
        for name in ["EXIT"]
            .into_iter()
            .chain(SIGNALS.iter().map(|(name, _)| *name))
            .chain(["DEBUG", "RETURN", "ERR"])
        {
            if let Some(action) = traps.get(name) {
                entries.push((name, action.as_str()));
            }
        }
        entries
    }

    pub(crate) fn reset_subshell_traps(&mut self) {
        if self.subshell_trap_listing.is_none() {
            self.subshell_trap_listing = Some(self.traps.clone());
        }
        let functrace = self.set_option_enabled("functrace");
        let errtrace = self.set_option_enabled("errtrace");
        self.traps.retain(|signal, action| match signal.as_str() {
            "EXIT" => false,
            "DEBUG" | "RETURN" => functrace,
            "ERR" => errtrace,
            _ => action.is_empty(),
        });
        self.immutable_traps
            .retain(|signal| self.traps.contains_key(signal));
        self.suppressed_err_trap = None;
    }

    pub(crate) fn debug_trap_allowed(&self) -> bool {
        if self.function_stack.is_empty() || self.set_option_enabled("functrace") {
            return true;
        }
        let Some(function) = self.function_stack.last() else {
            return false;
        };
        self.traced_functions.contains(function)
            || self.debug_trap_owner.as_deref() == Some(function.as_str())
    }

    fn sync_ignored_traps_environment(&self) {
        let value = self
            .traps
            .iter()
            .filter(|(signal, action)| {
                action.is_empty() && SIGNALS.iter().any(|(name, _)| *name == signal.as_str())
            })
            .map(|(signal, _)| signal.as_str())
            .collect::<Vec<_>>();
        if value.is_empty() {
            unsafe { std::env::remove_var("WBASH_IGNORED_TRAPS") };
        } else {
            unsafe { std::env::set_var("WBASH_IGNORED_TRAPS", value.join(",")) };
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn read(
        &mut self,
        arguments: &[OsString],
        input: &mut dyn Read,
        input_is_terminal: bool,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
        extra: &mut std::collections::BTreeMap<u32, std::fs::File>,
        read_handle: Option<usize>,
    ) -> i32 {
        let location = location.map(|(name, line)| (name, line.max(1)));
        let mut array = false;
        let mut raw = false;
        let mut prompt = None;
        let mut delimiter = b'\n';
        let mut count_limit: Option<usize> = None;
        let mut exact_count = false;
        let mut descriptor: Option<u32> = None;
        let mut timeout: Option<i64> = None;
        let mut names = Vec::new();
        let mut index = 0;
        while index < arguments.len() {
            let argument = arguments[index].to_string_lossy();
            if argument == "--" {
                names.extend_from_slice(&arguments[index + 1..]);
                break;
            }
            if argument == "-" || !argument.starts_with('-') {
                names.extend_from_slice(&arguments[index..]);
                break;
            }
            let flags: Vec<char> = argument[1..].chars().collect();
            let mut position = 0;
            let mut consumed_separate = false;
            while position < flags.len() {
                let flag = flags[position];
                position += 1;
                let needs_value = matches!(flag, 'a' | 'd' | 'p' | 'n' | 'N' | 't' | 'u' | 'i');
                let value = if needs_value {
                    let attached: String = flags[position..].iter().collect();
                    if attached.is_empty() {
                        index += 1;
                        consumed_separate = true;
                        let Some(value) = arguments.get(index) else {
                            let _ = writeln!(errors, "read: -{flag}: option requires an argument");
                            return 2;
                        };
                        value.to_string_lossy().into_owned()
                    } else {
                        position = flags.len();
                        attached
                    }
                } else {
                    String::new()
                };
                match flag {
                    'a' => {
                        array = true;
                        names.push(OsString::from(value));
                    }
                    'r' => raw = true,
                    's' => {}
                    'i' => {}
                    'd' => {
                        let native = shell_text::to_native(OsStr::new(&value));
                        delimiter = shell_text::native_bytes(&native)
                            .first()
                            .copied()
                            .unwrap_or(0);
                    }
                    'p' => prompt = Some(OsString::from(value)),
                    'n' | 'N' => {
                        exact_count = flag == 'N';
                        let Ok(limit) = value.trim().parse::<usize>() else {
                            let _ = write_builtin_error(
                                errors,
                                location,
                                "read",
                                format_args!("{}: invalid number", value.trim()),
                            );
                            return 1;
                        };
                        count_limit = Some(limit);
                    }
                    't' => {
                        let Ok(seconds) = value.trim().parse::<i64>() else {
                            let _ = write_builtin_error(
                                errors,
                                location,
                                "read",
                                format_args!("{}: invalid timeout specification", value.trim()),
                            );
                            return 1;
                        };
                        if seconds < 0 {
                            let _ = write_builtin_error(
                                errors,
                                location,
                                "read",
                                format_args!("{seconds}: invalid timeout specification"),
                            );
                            return 1;
                        }
                        timeout = Some(seconds);
                    }
                    'u' => {
                        let Ok(fd) = value.trim().parse::<u32>() else {
                            let _ = write_builtin_error(
                                errors,
                                location,
                                "read",
                                format_args!(
                                    "{}: invalid file descriptor specification",
                                    value.trim()
                                ),
                            );
                            return 1;
                        };
                        descriptor = Some(fd);
                    }
                    other => {
                        let _ = write_builtin_error(
                            errors,
                            location,
                            "read",
                            format_args!("-{other}: invalid option"),
                        );
                        let _ = writeln!(
                            errors,
                            "read: usage: read [-ers] [-a array] [-d delim] [-i text] [-n nchars] [-N nchars] [-p prompt] [-t timeout] [-u fd] [name ...]"
                        );
                        return 2;
                    }
                }
            }
            index += 1;
            if consumed_separate {
                // The value was read from the following argument.
                continue;
            }
        }
        let extra_input;
        let input: &mut dyn Read = if let Some(fd) = descriptor {
            match extra.get_mut(&fd) {
                Some(file) => {
                    extra_input = file;
                    extra_input
                }
                None => {
                    let _ = write_builtin_error(
                        errors,
                        location,
                        "read",
                        format_args!("{fd}: invalid file descriptor: Bad file descriptor"),
                    );
                    return 1;
                }
            }
        } else {
            input
        };
        for name in &names {
            let name = name.to_string_lossy();
            let element = array_reference_operand(&name);
            let resolved = self.resolve_reference(&name);
            if element.is_none() && !valid_variable_name(&name) {
                let _ = write_builtin_error(
                    errors,
                    location.filter(|(_, line)| *line > 0),
                    "read",
                    format_args!("`{name}': not a valid identifier"),
                );
                return 2;
            }
            if element.is_none()
                && self.nameref_target(&name).is_some()
                && crate::shell::array_parameter(&resolved).is_some()
            {
                let _ = write_builtin_error(
                    errors,
                    location.filter(|(_, line)| *line > 0),
                    "read",
                    format_args!("`{resolved}': not a valid identifier"),
                );
                return 2;
            }
            if array && element.is_none() {
                if !valid_variable_name(&resolved) {
                    let _ = write_builtin_error(
                        errors,
                        location.filter(|(_, line)| *line > 0),
                        "read",
                        format_args!("`{resolved}': not a valid identifier"),
                    );
                    return 2;
                }
                if self.check_writable(&resolved).is_err() {
                    write_job_runtime_error(
                        errors,
                        location.filter(|(_, line)| *line > 0),
                        format_args!("{resolved}: readonly variable"),
                    );
                    return 1;
                }
            } else if element.is_none() && self.check_writable(&name).is_err() {
                write_job_runtime_error(
                    errors,
                    location.filter(|(_, line)| *line > 0),
                    format_args!("{name}: readonly variable"),
                );
                return 1;
            }
        }
        if let Some(prompt) = prompt.filter(|_| input_is_terminal) {
            let _ = errors.write_all(prompt.as_encoded_bytes());
            let _ = errors.flush();
        }
        if timeout == Some(0) {
            return match wait_input_ready(read_handle, 0, true) {
                Ok(true) => 0,
                Ok(false) => 1,
                Err(error) => {
                    let _ = writeln!(errors, "read: {error}");
                    1
                }
            };
        }
        let deadline = timeout.map(|seconds| {
            std::time::Instant::now() + std::time::Duration::from_secs(seconds as u64)
        });

        let mut marked: Vec<(u8, bool)> = Vec::new();
        let mut byte = [0_u8; 1];
        let mut read_any = false;
        let mut characters_read = 0usize;
        let mut utf8_remaining = 0usize;
        loop {
            if count_limit.is_some_and(|limit| characters_read >= limit && utf8_remaining == 0) {
                read_any = true;
                break;
            }
            if let Some(deadline) = deadline {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let milliseconds = remaining.as_millis().min(u128::from(u32::MAX)) as u32;
                match wait_input_ready(read_handle, milliseconds, false) {
                    Ok(true) => {}
                    Ok(false) => {
                        if !array {
                            if names.is_empty() {
                                let _ = self.assign("REPLY", "");
                            } else {
                                for name in &names {
                                    let name = name.to_string_lossy();
                                    if valid_variable_name(&name) {
                                        let _ = self.assign(&name, "");
                                    }
                                }
                            }
                        }
                        return 142;
                    }
                    Err(error) => {
                        let _ = writeln!(errors, "read: {error}");
                        return 1;
                    }
                }
            }
            match input.read(&mut byte) {
                Ok(0) => break,
                Ok(_) if byte[0] == 0 => {}
                Ok(_) if !raw && byte[0] == b'\\' => {
                    let mut lookahead = [0_u8; 1];
                    loop {
                        match input.read(&mut lookahead) {
                            Ok(0) => {
                                marked.push((b'\\', false));
                                break;
                            }
                            Ok(_) if lookahead[0] == 0 => continue,
                            Ok(_) => break,
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                            Err(error) => {
                                let _ = writeln!(errors, "read: {error}");
                                return 1;
                            }
                        }
                    }
                    if lookahead[0] == b'\n' && !exact_count {
                        // A backslash-newline pair is a line continuation and
                        // contributes no bytes to the assembled line.
                        continue;
                    }
                    if lookahead[0] == 0 && marked.last() == Some(&(b'\\', false)) {
                        // EOF after a trailing backslash.
                        read_any = true;
                        break;
                    }
                    read_any = true;
                    marked.push((lookahead[0], true));
                    update_read_character_count(
                        lookahead[0],
                        &mut characters_read,
                        &mut utf8_remaining,
                    );
                }
                Ok(_) if byte[0] == delimiter && !exact_count => {
                    if delimiter == b'\n'
                        && cfg!(windows)
                        && input_is_terminal
                        && marked
                            .last()
                            .is_some_and(|(value, escaped)| *value == b'\r' && !*escaped)
                    {
                        marked.pop();
                    }
                    read_any = true;
                    break;
                }
                Ok(_) => {
                    read_any = true;
                    marked.push((byte[0], false));
                    update_read_character_count(byte[0], &mut characters_read, &mut utf8_remaining);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    let _ = write_builtin_error(errors, location, "read", format_args!("{error}"));
                    return 1;
                }
            }
        }
        if !read_any {
            return 1;
        }
        if exact_count
            && count_limit.is_some_and(|limit| characters_read >= limit)
            && marked.len() > 1
            && marked.last() == Some(&(delimiter, false))
        {
            marked.pop();
        }
        let plain: Vec<u8> = marked.iter().map(|(byte, _)| *byte).collect();
        let line = shell_text::from_bytes(&plain).into_owned();
        if !array && names.is_empty() {
            return match self.assign("REPLY", &line) {
                Ok(()) => 0,
                Err(error) => {
                    let _ = writeln!(errors, "read: {error}");
                    1
                }
            };
        }
        let value = self
            .variable("IFS")
            .and_then(|value| value.into_string().ok())
            .unwrap_or_else(|| DEFAULT_IFS.to_owned());
        let ifs_bytes = shell_text::bytes(&value);
        let is_ifs_ws =
            |byte: u8| ifs_bytes.contains(&byte) && matches!(byte, b' ' | b'\t' | b'\n');
        let is_ifs = |byte: u8| ifs_bytes.contains(&byte);
        let marked_bytes =
            |slice: &[(u8, bool)]| -> Vec<u8> { slice.iter().map(|(byte, _)| *byte).collect() };
        let skip_whitespace = |mut position: usize| {
            while position < marked.len() && !marked[position].1 && is_ifs_ws(marked[position].0) {
                position += 1;
            }
            position
        };
        let next_field = |start: usize| {
            let mut end = start;
            while end < marked.len() && (marked[end].1 || !is_ifs(marked[end].0)) {
                end += 1;
            }
            let mut next = end;
            if next < marked.len() {
                let whitespace = is_ifs_ws(marked[next].0);
                next = skip_whitespace(next + 1);
                if whitespace
                    && next < marked.len()
                    && !marked[next].1
                    && is_ifs(marked[next].0)
                    && !is_ifs_ws(marked[next].0)
                {
                    next = skip_whitespace(next + 1);
                }
            }
            (end, next)
        };
        let mut fields: Vec<String> = Vec::new();
        if ifs_bytes.is_empty() {
            fields.push(line.clone());
        } else {
            let mut position = skip_whitespace(0);
            while position < marked.len() {
                let (end, next) = next_field(position);
                fields.push(
                    shell_text::from_bytes(&marked_bytes(&marked[position..end])).into_owned(),
                );
                position = next;
            }
        }
        if array && self.pattern_locale() != PatternLocale::C && !value.is_ascii() {
            let ifs = shell_text::FieldSeparators::new(&value, false);
            let bytes = shell_text::bytes(&line);
            fields.clear();
            if ifs.is_empty() {
                fields.push(line.clone());
            } else if ifs.has_nonwhitespace() {
                let mut start = 0;
                for separator in ifs.ranges(&bytes) {
                    fields
                        .push(shell_text::from_bytes(&bytes[start..separator.start]).into_owned());
                    start = separator.end;
                }
                fields.push(shell_text::from_bytes(&bytes[start..]).into_owned());
            } else {
                let mut start = 0;
                for separator in ifs
                    .ranges(&bytes)
                    .into_iter()
                    .chain(std::iter::once(bytes.len()..bytes.len()))
                {
                    let field = &bytes[start..separator.start];
                    start = separator.end;
                    if !field.is_empty() {
                        fields.push(shell_text::from_bytes(field).into_owned());
                    }
                }
            }
        }
        let mut scalar_values: Vec<String> = Vec::new();
        if !array && !names.is_empty() {
            let mut position = skip_whitespace(0);
            for _ in 0..names.len() - 1 {
                let (end, next) = next_field(position);
                scalar_values.push(
                    shell_text::from_bytes(&marked_bytes(&marked[position..end])).into_owned(),
                );
                position = next;
            }
            let (field_end, next) = next_field(position);
            let end = if next == marked.len() {
                field_end
            } else {
                let mut end = marked.len();
                while end > position && is_ifs_ws(marked[end - 1].0) {
                    end -= 1;
                }
                end
            };
            scalar_values
                .push(shell_text::from_bytes(&marked_bytes(&marked[position..end])).into_owned());
        }

        if array {
            let Some(raw_name) = names.first().and_then(|name| name.to_str()) else {
                let _ = writeln!(errors, "read: -a: invalid array name");
                return 2;
            };
            let name = self.resolve_reference(raw_name);
            if !valid_variable_name(&name) {
                let _ = write_builtin_error(
                    errors,
                    location.filter(|(_, line)| *line > 0),
                    "read",
                    format_args!("`{name}': not a valid identifier"),
                );
                return 2;
            }
            let values = fields.into_iter().enumerate().collect();
            return match self.assign_array(&name, values) {
                Ok(()) => 0,
                Err(error) => {
                    let _ = writeln!(errors, "read: {error}");
                    1
                }
            };
        }

        for (position, name) in names.iter().enumerate() {
            let name = name.to_string_lossy();
            let element = array_reference_operand(&name);
            if element.is_none() && !valid_variable_name(&name) {
                let _ = write_builtin_error(
                    errors,
                    location.filter(|(_, line)| *line > 0),
                    "read",
                    format_args!("`{name}': not a valid identifier"),
                );
                return 2;
            }
            let value = scalar_values.get(position).cloned().unwrap_or_default();
            let assigned = match element {
                Some((_, "")) => Err(io::Error::other(format!("{name}: bad array subscript"))),
                Some((_, "@" | "*")) => {
                    Err(io::Error::other(format!("{name}: bad array subscript")))
                }
                Some((array, index)) => crate::shell::arithmetic_word(index)
                    .and_then(|word| crate::shell_arithmetic::evaluate(&word.text, self))
                    .and_then(|index| {
                        if self.assign_array_element(array, index, &value)? {
                            Ok(())
                        } else {
                            Err(io::Error::other(format!("{name}: bad array subscript")))
                        }
                    }),
                None => self.assign(&name, &value),
            };
            if let Err(error) = assigned {
                if error.to_string().ends_with("readonly variable") {
                    write_job_runtime_error(
                        errors,
                        location.filter(|(_, line)| *line > 0),
                        format_args!("{error}"),
                    );
                } else {
                    let _ = write_builtin_error(
                        errors,
                        location.filter(|(_, line)| *line > 0),
                        "read",
                        format_args!("{error}"),
                    );
                }
                return 1;
            }
        }
        0
    }

    pub(crate) fn refresh_background_jobs(&mut self) {
        let chld_trapped = self.set_option_enabled("monitor")
            && self
                .traps
                .get("CHLD")
                .is_some_and(|action| !action.is_empty());
        let mut completed = 0;
        for job in &mut self.background_jobs {
            if job.internal {
                continue;
            }
            if job.status.is_some() || job.suspension.is_some() {
                continue;
            }
            if let Ok(Some(status)) = job.try_wait() {
                job.status = Some(status);
                job.notified = false;
                completed += 1;
            }
        }
        if chld_trapped {
            self.pending_background_chld += completed;
        }
    }

    pub(crate) fn notify_background_jobs(&mut self, output: &mut dyn Write) {
        self.refresh_background_jobs();
        let (current, previous) = job_control::job_markers(&self.background_jobs);
        for (index, job) in self.background_jobs.iter_mut().enumerate() {
            if job.internal || job.notified || (job.status.is_none() && job.suspension.is_none()) {
                continue;
            }
            let marker = if Some(index) == current {
                '+'
            } else if Some(index) == previous {
                '-'
            } else {
                ' '
            };
            let label = match (job.suspension.is_some(), job.status) {
                (true, _) => "Stopped".to_owned(),
                (false, Some(0)) => "Done".to_owned(),
                (false, Some(status)) => format!("Exit {status}"),
                (false, None) => continue,
            };
            let _ = writeln!(output, "[{}]{marker}  {label:<23} {}", job.id, job.command);
            job.notified = true;
        }
    }

    pub(crate) fn clear_checkjobs_exit_pending(&mut self) {
        self.checkjobs_exit_pending = false;
    }

    pub(crate) fn defer_exit_for_jobs(
        &mut self,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> bool {
        if !self.shopt_enabled("checkjobs") {
            return false;
        }
        self.refresh_background_jobs();
        let running = self
            .background_jobs
            .iter()
            .any(|job| !job.internal && job.status.is_none() && job.suspension.is_none());
        let stopped = self
            .background_jobs
            .iter()
            .any(|job| !job.internal && job.status.is_none() && job.suspension.is_some());
        if !running && !stopped {
            self.checkjobs_exit_pending = false;
            return false;
        }
        if self.checkjobs_exit_pending {
            return false;
        }
        let mut job_output = Vec::new();
        if running {
            let arguments = [OsString::from("-r")];
            let _ = self.jobs(&arguments, &mut job_output, errors, location);
        }
        if stopped {
            let arguments = [OsString::from("-s")];
            let _ = self.jobs(&arguments, &mut job_output, errors, location);
        }
        let _ = errors.write_all(&job_output);
        let message = match (stopped, running) {
            (true, true) => "There are stopped and running jobs.",
            (true, false) => "There are stopped jobs.",
            (false, true) => "There are running jobs.",
            (false, false) => return false,
        };
        let _ = writeln!(errors, "{message}");
        self.checkjobs_exit_pending = true;
        true
    }

    fn wait(
        &mut self,
        arguments: &[OsString],
        _output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let mut first = 0;
        let mut any = false;
        while let Some(argument) = arguments.get(first).and_then(|argument| argument.to_str()) {
            if argument == "--" {
                first += 1;
                break;
            }
            if argument == "-n" {
                any = true;
                first += 1;
            } else if argument.starts_with('-') && argument.len() > 1 {
                write_job_runtime_error(
                    errors,
                    location,
                    format_args!("wait: {argument}: invalid option"),
                );
                return 2;
            } else {
                break;
            }
        }
        if any {
            #[derive(Clone, Copy)]
            enum WaitTarget {
                Pid(u32),
                Job(usize),
            }

            let mut targets = Vec::new();
            for argument in &arguments[first..] {
                let argument = argument.to_string_lossy();
                if let Ok(pid) = argument.parse::<u32>() {
                    if let Some(status) = self.completed_jobs.get(&pid) {
                        return *status;
                    }
                    if self.background_jobs.iter().any(|job| job.pid == pid) {
                        targets.push(WaitTarget::Pid(pid));
                    } else {
                        write_job_runtime_error(
                            errors,
                            location,
                            format_args!("wait: pid {pid} is not a child of this shell"),
                        );
                        return 127;
                    }
                } else if argument.starts_with('%') {
                    match job_control::resolve_job(&self.background_jobs, &argument) {
                        Ok(index) => targets.push(WaitTarget::Job(self.background_jobs[index].id)),
                        Err(error) => {
                            write_job_error_at(errors, "wait", &argument, error, location);
                            return 127;
                        }
                    }
                } else {
                    write_job_runtime_error(
                        errors,
                        location,
                        format_args!("wait: `{argument}': not a pid or valid job spec"),
                    );
                    return 1;
                }
            }
            loop {
                self.refresh_background_jobs();
                self.pending_signals
                    .extend(crate::children::take_pending_signals());
                if let Some(signal) = self
                    .pending_signals
                    .iter()
                    .copied()
                    .find(|signal| *signal != 17)
                {
                    return 128 + signal;
                }
                if let Some(index) = self.background_jobs.iter().position(|job| {
                    (targets.is_empty() || !job.internal)
                        && (job.status.is_some()
                            || (!targets.is_empty() && job.stop_signal.is_some()))
                        && (targets.is_empty()
                            || targets.iter().any(|target| match target {
                                WaitTarget::Pid(pid) => job.pid == *pid,
                                WaitTarget::Job(id) => job.id == *id,
                            }))
                }) {
                    return self.wait_job(index, errors, location);
                }
                if !targets.is_empty()
                    && targets.iter().all(|target| {
                        self.background_jobs
                            .iter()
                            .filter(|job| targets.is_empty() || !job.internal)
                            .all(|job| match target {
                                WaitTarget::Pid(pid) => job.pid != *pid,
                                WaitTarget::Job(id) => job.id != *id,
                            })
                    })
                {
                    return 127;
                }
                if !self.background_jobs.iter().any(|job| {
                    (targets.is_empty() || !job.internal)
                        && (job.status.is_none() && job.suspension.is_none()
                            || !targets.is_empty() && job.stop_signal.is_some())
                        && (targets.is_empty()
                            || targets.iter().any(|target| match target {
                                WaitTarget::Pid(pid) => job.pid == *pid,
                                WaitTarget::Job(id) => job.id == *id,
                            }))
                }) {
                    return 127;
                }
                if crate::children::interrupted() {
                    return 130;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        if first == arguments.len() {
            while let Some(index) = self
                .background_jobs
                .iter()
                .position(|job| !job.internal && job.suspension.is_none())
            {
                let status = self.wait_job(index, errors, location);
                if self.pending_signals.iter().any(|signal| *signal != 17)
                    || crate::children::interrupted()
                {
                    return status;
                }
            }
            self.completed_jobs.clear();
            return 0;
        }
        let mut status = 0;
        for argument in &arguments[first..] {
            let argument = argument.to_string_lossy();
            if let Ok(pid) = argument.parse::<u32>()
                && let Some(completed) = self.completed_jobs.get(&pid)
            {
                status = *completed;
                continue;
            }
            let job = if argument.starts_with('%') {
                match job_control::resolve_job(&self.background_jobs, &argument) {
                    Ok(index) => Some(index),
                    Err(error) => {
                        write_job_error_at(errors, "wait", &argument, error, location);
                        None
                    }
                }
            } else {
                match argument.parse::<u32>() {
                    Ok(pid) => {
                        let found = self.background_jobs.iter().position(|job| job.pid == pid);
                        if found.is_none() {
                            write_job_runtime_error(
                                errors,
                                location,
                                format_args!("wait: pid {pid} is not a child of this shell"),
                            );
                        }
                        found
                    }
                    Err(_) => {
                        write_job_runtime_error(
                            errors,
                            location,
                            format_args!("wait: `{argument}': not a pid or valid job spec"),
                        );
                        status = 1;
                        continue;
                    }
                }
            };
            status = job.map_or(127, |index| self.wait_job(index, errors, location));
            if self.pending_signals.iter().any(|signal| *signal != 17)
                || crate::children::interrupted()
            {
                return status;
            }
        }
        status
    }

    pub(crate) fn wait_job(
        &mut self,
        index: usize,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        if let Some(signal) = self.background_jobs[index].stop_signal {
            return 128 + signal;
        }
        let status = loop {
            self.refresh_background_jobs();
            self.pending_signals
                .extend(crate::children::take_pending_signals());
            #[cfg(windows)]
            let suspend_requested = self.background_jobs[index]
                .foreground_input
                .as_ref()
                .is_some_and(crate::children::ForegroundInput::take_suspend_request);
            #[cfg(windows)]
            if suspend_requested {
                if let Err(error) = self.background_jobs[index].stop(20) {
                    let pid = self.background_jobs[index].pid;
                    let _ = writeln!(errors, "fg: {pid}: {error}");
                    break 1;
                }
                break 148;
            }
            if let Some(signal) = self
                .pending_signals
                .iter()
                .copied()
                .find(|signal| *signal != 17)
            {
                return 128 + signal;
            }
            if crate::children::interrupted() {
                return 130;
            }
            let Some(status) = self.background_jobs[index].status else {
                match self.background_jobs[index].try_wait() {
                    Ok(Some(status)) => {
                        self.background_jobs[index].status = Some(status);
                        self.background_jobs[index].notified = false;
                        if self.set_option_enabled("monitor")
                            && self
                                .traps
                                .get("CHLD")
                                .is_some_and(|action| !action.is_empty())
                        {
                            self.pending_signals.push(17);
                        }
                        continue;
                    }
                    Ok(None) => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                        continue;
                    }
                    Err(error) => {
                        let pid = self.background_jobs[index].pid;
                        let _ = writeln!(errors, "wait: {pid}: {error}");
                        break 127;
                    }
                }
            };
            let job = &mut self.background_jobs[index];
            let pid = job.pid;
            if self.coprocesses.contains_key(&pid)
                && let Some(signal) = job.termination_signal
            {
                let description = match signal {
                    1 => "Hangup".to_owned(),
                    2 => "Interrupt".to_owned(),
                    3 => "Quit".to_owned(),
                    9 => "Killed".to_owned(),
                    15 => "Terminated".to_owned(),
                    _ => format!("Signal {signal}"),
                };
                let _ = writeln!(errors, "{description}\t\t{}", job.command);
                let _ = job.terminate(status as u32);
            }
            self.completed_jobs.insert(job.pid, status);
            if let Some(error) = self.close_coprocess(pid) {
                write_job_runtime_error(errors, location, format_args!("{error}"));
            }
            break status;
        };
        if self.background_jobs[index].suspension.is_none() {
            self.background_jobs.remove(index);
        }
        status
    }

    fn foreground_background(
        &mut self,
        foreground: bool,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let name = if foreground { "fg" } else { "bg" };
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        if let Some(option) = arguments.first().and_then(|argument| argument.to_str())
            && option.starts_with('-')
            && option != "-"
        {
            write_job_runtime_error(
                errors,
                location,
                format_args!("{name}: {option}: invalid option"),
            );
            let usage = if foreground {
                "fg: usage: fg [job_spec]"
            } else {
                "bg: usage: bg [job_spec ...]"
            };
            let _ = writeln!(errors, "{usage}");
            return 2;
        }
        if foreground && arguments.len() > 1 {
            write_job_runtime_error(errors, location, format_args!("fg: too many arguments"));
            return 1;
        }
        let default = OsString::from("%+");
        let arguments = if arguments.is_empty() {
            std::slice::from_ref(&default)
        } else {
            arguments
        };
        let mut status = 0;
        for argument in arguments {
            let specification = argument.to_string_lossy();
            if self.background_jobs.iter().all(|job| job.internal) && self.monitor_generation == 0 {
                write_job_runtime_error(errors, location, format_args!("{name}: no job control"));
                status = 1;
                continue;
            }
            let index = match job_control::resolve_job(&self.background_jobs, &specification) {
                Ok(index) => index,
                Err(error) => {
                    write_job_error_at(errors, name, &specification, error, location);
                    status = 1;
                    continue;
                }
            };
            let (current, previous) = job_control::job_markers(&self.background_jobs);
            let job = &mut self.background_jobs[index];
            if job.status.is_none() {
                job.status = job.try_wait().ok().flatten();
            }
            if foreground && !job.job_control && !job.was_stopped && job.suspension.is_none() {
                let message = if self.monitor_generation > job.monitor_generation {
                    format!("fg: job {} started without job control", job.id)
                } else {
                    "fg: no job control".to_owned()
                };
                write_job_runtime_error(errors, location, format_args!("{message}"));
                status = 1;
                continue;
            }
            if job.status.is_some() {
                write_job_runtime_error(
                    errors,
                    location,
                    format_args!("{name}: job {} has terminated", job.id),
                );
                status = 1;
                continue;
            }
            if !foreground && job.suspension.is_none() {
                write_job_runtime_error(
                    errors,
                    location,
                    format_args!("bg: job {} already in background", job.id),
                );
                continue;
            }
            if let Err(error) = job.resume() {
                write_job_runtime_error(
                    errors,
                    location,
                    format_args!("{name}: {specification}: {error}"),
                );
                status = 1;
                continue;
            }
            if foreground {
                let foreground_pid = job.pid;
                #[cfg(windows)]
                if let Some(input) = job.foreground_input.as_mut()
                    && let Err(error) = input.activate()
                {
                    write_job_runtime_error(
                        errors,
                        location,
                        format_args!("fg: {specification}: {error}"),
                    );
                    status = 1;
                    continue;
                }
                let _ = writeln!(output, "{}", job.command);
                status = self.wait_job(index, errors, location);
                #[cfg(windows)]
                if let Some(job) = self
                    .background_jobs
                    .iter_mut()
                    .find(|job| job.pid == foreground_pid)
                    && let Some(input) = job.foreground_input.as_mut()
                {
                    input.deactivate();
                }
                if crate::children::interrupted() {
                    let _ = self
                        .background_jobs
                        .get_mut(index)
                        .map(|job| job.terminate(130));
                }
                return status;
            }
            let marker = if Some(index) == current {
                '+'
            } else if Some(index) == previous {
                '-'
            } else {
                ' '
            };
            let _ = writeln!(output, "[{}]{marker} {} &", job.id, job.command);
            self.last_background_pid = Some(job.pid);
        }
        status
    }

    fn disown(
        &mut self,
        arguments: &[OsString],
        _output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let mut first = 0;
        let mut remove_all = false;
        let mut running_only = false;
        let mut keep_hup = false;
        while let Some(argument) = arguments.get(first).and_then(|argument| argument.to_str()) {
            if argument == "--" {
                first += 1;
                break;
            }
            let Some(flags) = argument.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
                break;
            };
            for flag in flags.chars() {
                match flag {
                    'a' => remove_all = true,
                    'r' => running_only = true,
                    'h' => keep_hup = true,
                    _ => {
                        write_job_runtime_error(
                            errors,
                            location,
                            format_args!("disown: -{flag}: invalid option"),
                        );
                        let _ = writeln!(
                            errors,
                            "disown: usage: disown [-h] [-ar] [jobspec ... | pid ...]"
                        );
                        return 2;
                    }
                }
            }
            first += 1;
        }
        if remove_all && first < arguments.len() {
            write_job_runtime_error(
                errors,
                location,
                format_args!("disown: arguments cannot be used with -a"),
            );
            return 2;
        }
        if remove_all {
            if keep_hup {
                for job in &mut self.background_jobs {
                    if !running_only || (job.status.is_none() && job.suspension.is_none()) {
                        job.hup_ignored = true;
                    }
                }
            } else {
                self.background_jobs.retain(|job| {
                    running_only && (job.status.is_some() || job.suspension.is_some())
                });
            }
            return 0;
        }
        let default = OsString::from("%+");
        let targets = if first == arguments.len() {
            std::slice::from_ref(&default)
        } else {
            &arguments[first..]
        };
        if targets.is_empty() {
            return 0;
        }
        let mut selected = Vec::new();
        let mut status = 0;
        for argument in targets {
            let specification = argument.to_string_lossy();
            let parsed_pid = specification.parse::<u32>().ok();
            let index = if let Some(pid) = parsed_pid {
                self.background_jobs
                    .iter()
                    .position(|job| !job.internal && job.pid == pid)
            } else {
                match job_control::resolve_job(&self.background_jobs, &specification) {
                    Ok(index) => Some(index),
                    Err(error) => {
                        write_job_error_at(errors, "disown", &specification, error, location);
                        status = 1;
                        None
                    }
                }
            };
            if let Some(index) = index {
                if !selected.contains(&index) {
                    selected.push(index);
                }
            } else if parsed_pid.is_some() {
                write_job_runtime_error(
                    errors,
                    location,
                    format_args!("disown: {specification}: no such job"),
                );
                status = 1;
            }
        }
        if keep_hup {
            for index in selected {
                self.background_jobs[index].hup_ignored = true;
            }
            return status;
        }
        selected.sort_unstable_by(|left, right| right.cmp(left));
        for index in selected {
            self.background_jobs.remove(index);
        }
        status
    }

    pub(crate) fn hangup_background_jobs(&mut self) {
        if !self.shopt_enabled("huponexit") {
            return;
        }
        for job in &mut self.background_jobs {
            if job.internal || job.hup_ignored || job.status.is_some() {
                continue;
            }
            let _ = job.signal_group(1);
        }
    }

    fn touch_job(&mut self, index: usize) {
        let activity = self.job_activity;
        self.job_activity = self.job_activity.wrapping_add(1);
        if let Some(job) = self.background_jobs.get_mut(index) {
            job.activity = activity;
        }
    }

    fn jobs(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let options = match job_control::jobs_options(arguments) {
            Ok(options) => options,
            Err(job_control::JobsOptionError::Invalid(option)) => {
                write_job_runtime_error(
                    errors,
                    location,
                    format_args!("jobs: -{option}: invalid option"),
                );
                return 2;
            }
            Err(job_control::JobsOptionError::ConflictingFormat) => {
                write_job_runtime_error(
                    errors,
                    location,
                    format_args!("jobs: no other options allowed with `-x'"),
                );
                return 1;
            }
        };
        let form = options.format;
        let state = options.state;
        let first = options.first_operand;
        for job in &mut self.background_jobs {
            if job.internal {
                continue;
            }
            if job.status.is_none() {
                match job.try_wait() {
                    Ok(Some(status)) => {
                        job.status = Some(status);
                        job.notified = false;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        write_job_runtime_error(
                            errors,
                            location,
                            format_args!("jobs: {}: {error}", job.pid),
                        );
                    }
                }
            }
        }
        let (current, previous) = job_control::job_markers(&self.background_jobs);
        let mut selected = Vec::new();
        let mut status = 0;
        if first == arguments.len() {
            selected.extend(
                self.background_jobs
                    .iter()
                    .enumerate()
                    .filter_map(|(index, job)| (!job.internal).then_some(index)),
            );
        } else {
            for argument in &arguments[first..] {
                let argument = argument.to_string_lossy();
                match job_control::resolve_job(&self.background_jobs, &argument) {
                    Ok(index) if !selected.contains(&index) => selected.push(index),
                    Ok(_) => {}
                    Err(error) => {
                        write_job_error_at(errors, "jobs", &argument, error, location);
                        status = 1;
                    }
                }
            }
        }
        for index in selected {
            let job = &mut self.background_jobs[index];
            if (job.status.is_some() && job.notified)
                || (state == 'r' && (job.status.is_some() || job.suspension.is_some()))
                || (state == 's' && job.suspension.is_none())
                || (form == 'n' && job.notified)
            {
                continue;
            }
            let marker = if Some(index) == current {
                '+'
            } else if Some(index) == previous {
                '-'
            } else {
                ' '
            };
            let result = if form == 'p' {
                writeln!(output, "{}", job.pid)
            } else {
                let running = job.suspension.is_none() && job.status.is_none();
                let label = match (job.suspension.is_some(), job.status) {
                    (true, _) => "Stopped".to_owned(),
                    (false, None) => "Running".to_owned(),
                    (false, Some(0)) => "Done".to_owned(),
                    (false, Some(status)) => format!("Exit {status}"),
                };
                if form == 'l' {
                    writeln!(
                        output,
                        "[{}]{marker} {:5} {label:<23} {}{}",
                        job.id,
                        job.pid,
                        job.command,
                        if running { " &" } else { "" }
                    )
                } else {
                    writeln!(
                        output,
                        "[{}]{marker}  {label:<23} {}{}",
                        job.id,
                        job.command,
                        if running { " &" } else { "" }
                    )
                }
            };
            if result.is_err() {
                return 1;
            }
            if form != 'p' {
                job.notified = true;
            }
        }
        status
    }

    pub(crate) fn shopt_enabled(&self, option: &str) -> bool {
        if self.disabled_shopt.contains(option) {
            return false;
        }
        if self.shopt.contains(option) {
            return true;
        }
        SHOPT_OPTIONS
            .iter()
            .find(|(name, _)| *name == option)
            .is_some_and(|(_, default)| *default)
    }

    pub(crate) fn set_option_enabled(&self, name: &str) -> bool {
        match name {
            "nounset" => return self.nounset,
            "allexport" => return self.allexport,
            "noglob" => return self.noglob,
            "posix" => return self.posix,
            "restricted" => return self.restricted,
            _ => {}
        }
        self.set_options.get(name).copied().unwrap_or_else(|| {
            SET_OPTIONS
                .iter()
                .find(|(option, _)| *option == name)
                .is_some_and(|(_, default)| *default)
        })
    }

    pub(crate) fn set_option(&mut self, name: &str, enabled: bool) {
        if name == "notify" {
            crate::children::set_async_job_notifications(enabled);
        }
        match name {
            "nounset" => self.nounset = enabled,
            "allexport" => self.allexport = enabled,
            "noglob" => self.noglob = enabled,
            "posix" => {
                self.posix = enabled;
                if enabled {
                    self.shopt.insert("inherit_errexit".to_owned());
                    self.disabled_shopt.remove("inherit_errexit");
                }
            }
            "ignoreeof" => {
                if enabled {
                    let _ = self.assign("IGNOREEOF", "10");
                } else if self
                    .binding("IGNOREEOF")
                    .is_none_or(|binding| !binding.readonly)
                {
                    self.unset_variable("IGNOREEOF");
                }
                self.set_options.insert(name.to_owned(), enabled);
            }
            _ => {
                if name == "monitor" && enabled && !self.set_option_enabled(name) {
                    self.monitor_generation = self.monitor_generation.wrapping_add(1);
                }
                self.set_options.insert(name.to_owned(), enabled);
            }
        }
    }

    fn write_option_table(&self, output: &mut dyn Write, options: &[(&str, bool)], set: bool) {
        for &(name, _) in options {
            let enabled = if set {
                self.set_option_enabled(name)
            } else {
                self.shopt_enabled(name)
            };
            let _ = writeln!(output, "{name:<15}\t{}", if enabled { "on" } else { "off" });
        }
    }

    fn shopt(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let mut mode = 'p';
        let mut print_flag = false;
        let mut set_options = false;
        let mut saw_set = false;
        let mut saw_unset = false;
        let mut operands = Vec::new();
        for argument in arguments {
            match argument.to_str() {
                Some("--") => continue,
                Some(option) if option.starts_with('-') => {
                    for flag in option[1..].chars() {
                        match flag {
                            's' => {
                                mode = 's';
                                saw_set = true;
                            }
                            'u' => {
                                mode = 'u';
                                saw_unset = true;
                            }
                            'q' => mode = 'q',
                            'p' => print_flag = true,
                            'o' => set_options = true,
                            _ => {
                                write_set_diagnostic(
                                    errors,
                                    location,
                                    format_args!("shopt: {option}: invalid option"),
                                );
                                let _ = writeln!(
                                    errors,
                                    "shopt: usage: shopt [-pqsu] [-o] [optname ...]"
                                );
                                return 2;
                            }
                        }
                    }
                }
                _ => operands.push(argument.to_string_lossy().into_owned()),
            }
        }
        if saw_set && saw_unset {
            write_set_diagnostic(
                errors,
                location,
                format_args!("shopt: cannot set and unset shell options simultaneously"),
            );
            return 2;
        }
        if set_options {
            return self.shopt_set_options(&operands, mode, print_flag, output, errors, location);
        }
        if operands.is_empty() {
            if mode == 's' || mode == 'u' {
                if print_flag {
                    for &(option, _) in SHOPT_OPTIONS {
                        let enabled = self.shopt_enabled(option);
                        if (mode == 's') == enabled {
                            let _ = writeln!(
                                output,
                                "shopt -{} {option}",
                                if enabled { 's' } else { 'u' }
                            );
                        }
                    }
                    return 0;
                }
                let selected = SHOPT_OPTIONS
                    .iter()
                    .copied()
                    .filter(|(option, _)| (mode == 's') == self.shopt_enabled(option))
                    .collect::<Vec<_>>();
                self.write_option_table(output, &selected, false);
                return 0;
            }
            if mode == 'p' {
                if print_flag {
                    for &(option, _) in SHOPT_OPTIONS {
                        let _ = writeln!(
                            output,
                            "shopt -{} {option}",
                            if self.shopt_enabled(option) { 's' } else { 'u' }
                        );
                    }
                } else {
                    self.write_option_table(output, SHOPT_OPTIONS, false);
                }
            }
            return 0;
        }
        let mut status = 0;
        for option in operands {
            if !SHOPT_OPTIONS.iter().any(|(name, _)| *name == option)
                && !EXTENDED_SHOPT_OPTIONS.contains(&option.as_str())
            {
                write_set_diagnostic(
                    errors,
                    location,
                    format_args!("shopt: {option}: invalid shell option name"),
                );
                status = 1;
                continue;
            }
            match mode {
                's' => {
                    self.disabled_shopt.remove(&option);
                    if option == "extdebug" {
                        self.set_option("functrace", true);
                        self.set_option("errtrace", true);
                    }
                    self.shopt.insert(option);
                }
                'u' => {
                    self.shopt.remove(&option);
                    if option == "extdebug" {
                        self.set_option("functrace", false);
                        self.set_option("errtrace", false);
                    }
                    self.disabled_shopt.insert(option);
                }
                'q' => status |= i32::from(!self.shopt_enabled(&option)),
                _ => {
                    if print_flag {
                        let _ = writeln!(
                            output,
                            "shopt -{} {option}",
                            if self.shopt_enabled(&option) {
                                's'
                            } else {
                                'u'
                            }
                        );
                    } else {
                        self.write_option_table(output, &[(option.as_str(), false)], false);
                    }
                }
            }
        }
        status
    }

    fn shopt_set_options(
        &mut self,
        operands: &[String],
        mode: char,
        print_flag: bool,
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let known = |name: &str| SET_OPTIONS.iter().any(|(option, _)| *option == name);
        if operands.is_empty() {
            match mode {
                's' if !print_flag => self.write_option_table(
                    output,
                    &SET_OPTIONS
                        .iter()
                        .copied()
                        .filter(|(name, _)| self.set_option_enabled(name))
                        .collect::<Vec<_>>(),
                    true,
                ),
                'u' if !print_flag => self.write_option_table(
                    output,
                    &SET_OPTIONS
                        .iter()
                        .copied()
                        .filter(|(name, _)| !self.set_option_enabled(name))
                        .collect::<Vec<_>>(),
                    true,
                ),
                's' | 'u' if print_flag => {
                    for &(name, _) in SET_OPTIONS {
                        let enabled = self.set_option_enabled(name);
                        if (mode == 's') == enabled {
                            let _ =
                                writeln!(output, "set {}o {name}", if enabled { '-' } else { '+' });
                        }
                    }
                }
                _ => {
                    for &(name, _) in SET_OPTIONS {
                        let _ = writeln!(
                            output,
                            "set {}o {name}",
                            if self.set_option_enabled(name) {
                                '-'
                            } else {
                                '+'
                            }
                        );
                    }
                }
            }
            return 0;
        }
        let mut status = 0;
        for option in operands {
            if !known(option) {
                write_set_diagnostic(
                    errors,
                    location,
                    format_args!("shopt: {option}: invalid option name"),
                );
                status = 1;
                continue;
            }
            if mode == 'p' || print_flag {
                let _ = writeln!(
                    output,
                    "set {}o {option}",
                    if self.set_option_enabled(option) {
                        '-'
                    } else {
                        '+'
                    }
                );
                continue;
            }
            if mode == 'q' {
                status |= i32::from(!self.set_option_enabled(option));
                continue;
            }
            self.set_option(option, mode == 's');
        }
        status
    }

    fn let_arithmetic(
        &mut self,
        arguments: &[OsString],
        location: Option<(&OsStr, usize)>,
        errors: &mut dyn Write,
    ) -> Result<i32, UnboundParameter> {
        if arguments.is_empty() {
            if let Some((name, line)) = location {
                let _ = writeln!(
                    errors,
                    "{}: line {line}: let: expression expected",
                    shell_text::to_native(name).to_string_lossy()
                );
            } else {
                let _ = writeln!(errors, "let: expression expected");
            }
            return Ok(1);
        }
        let mut result = 0;
        let prefix = location
            .map(|(name, line)| {
                format!(
                    "{}: line {line}: ",
                    shell_text::to_native(name).to_string_lossy()
                )
            })
            .unwrap_or_default();
        for argument in arguments {
            let Some(expression) = argument.to_str() else {
                let _ = writeln!(
                    errors,
                    "{prefix}let: arithmetic expression is not valid Unicode"
                );
                return Ok(1);
            };
            match crate::shell_arithmetic::evaluate(expression, self) {
                Ok(value) => result = value,
                Err(error) => match error.downcast::<UnboundParameter>() {
                    Ok(error) => return Err(error),
                    Err(error) => {
                        let _ = writeln!(errors, "{prefix}let: {error}");
                        return Ok(1);
                    }
                },
            }
        }
        Ok(i32::from(result == 0))
    }

    fn declare(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        diagnostics: &mut BuiltinDiagnostics<'_>,
    ) -> i32 {
        let local = diagnostics.program == "local";
        if local && !self.in_function() {
            diagnostics.report(format_args!("can only be used in a function"));
            return 1;
        }
        let (
            DeclarationOptions {
                indexed,
                associative,
                remove_indexed,
                remove_associative,
                readonly,
                remove_readonly,
                print,
                global,
                integer,
                export,
                case,
                function,
                function_trace,
                remove_function_trace,
                function_names,
                nameref,
            },
            option_index,
        ) = match DeclarationOptions::parse(arguments) {
            Ok(options) => options,
            Err(option) => {
                diagnostics.report(format_args!("{option}: invalid option"));
                let _ = writeln!(
                    diagnostics.errors,
                    "declare: usage: declare [-aAfFgilnrtux] [-p] [name[=value] ...]"
                );
                return 2;
            }
        };
        let operands = &arguments[option_index..];
        if nameref == Some(true) && operands.is_empty() {
            return self.print_namerefs(output);
        }
        if nameref.is_some() {
            if nameref == Some(true) && remove_readonly {
                let mut status = 0;
                for operand in operands {
                    let operand = operand.to_string_lossy();
                    let (name, _, _) = crate::shell::scalar_assignment(&operand)
                        .map_or((operand.as_ref(), None, false), |(name, value, append)| {
                            (name, Some(value), append)
                        });
                    if !valid_variable_name(name) {
                        diagnostics.report(format_args!("`{operand}': not a valid identifier"));
                        status = 1;
                        continue;
                    }
                    let scope = self.variable_scope(name);
                    if self
                        .binding_at(scope, name)
                        .is_some_and(|binding| binding.readonly)
                    {
                        diagnostics.report(format_args!("{name}: readonly variable"));
                        status = 1;
                    } else if let Some(binding) = self.scope_bindings_mut(scope).get_mut(name) {
                        binding.readonly = false;
                    }
                }
                return status;
            }
            let status = self.set_namerefs(operands, nameref == Some(true), diagnostics);
            if nameref == Some(true) {
                for operand in operands {
                    let operand = operand.to_string_lossy();
                    let (name, _) = crate::shell::scalar_assignment(&operand)
                        .map_or((operand.as_ref(), None), |(name, value, _)| {
                            (name, Some(value))
                        });
                    let target = self
                        .nameref_target(name)
                        .filter(|target| !target.is_empty())
                        .unwrap_or_else(|| name.to_owned());
                    let target = crate::shell::array_parameter(&target)
                        .map_or(target.as_str(), |(target, _)| target)
                        .to_owned();
                    let scope = self.variable_scope(&target);
                    if associative {
                        let _ = self.declare_associative_array(scope, &target);
                    } else if indexed {
                        let _ = self.declare_indexed_array_at(scope, &target);
                    }
                    if let Some(enabled) = integer {
                        let _ = self.set_integer_attribute(scope, &target, enabled);
                    }
                    if let Some(enabled) = export {
                        let name_scope = self.variable_scope(name);
                        self.set_export_attribute(name_scope, name, enabled);
                        self.set_export_attribute(scope, &target, enabled);
                    }
                    if readonly {
                        let scope = self.variable_scope(name);
                        self.binding_mut_at(scope, name).readonly = true;
                    }
                }
            }
            return status;
        }
        if remove_function_trace && !print && !operands.is_empty() {
            for operand in operands {
                self.traced_functions
                    .remove(&operand.to_string_lossy().into_owned());
            }
            if !function && !function_names && !function_trace {
                return 0;
            }
        }
        if function || function_names {
            if function
                && operands.iter().any(|operand| {
                    crate::shell::scalar_assignment(&operand.to_string_lossy()).is_some()
                })
            {
                diagnostics.report(format_args!("cannot use `-f' to make functions"));
                return 1;
            }
            if (readonly || remove_readonly) && !print {
                let mut status = 0;
                if operands.is_empty() && function_names {
                    let mut names = self.functions.keys().cloned().collect::<Vec<_>>();
                    names.sort();
                    for name in names {
                        let is_readonly = self
                            .functions
                            .get(&name)
                            .is_some_and(|function| function.readonly);
                        if readonly == is_readonly {
                            let flags = if is_readonly { "-fr" } else { "-f" };
                            let _ = writeln!(output, "declare {flags} {name}");
                        }
                    }
                    return 0;
                }
                for operand in operands {
                    let name = operand.to_string_lossy();
                    let Some(function_definition) = self.functions.get_mut(name.as_ref()) else {
                        diagnostics.report(format_args!("{name}: not found"));
                        status = 1;
                        continue;
                    };
                    if remove_readonly {
                        if function_definition.readonly {
                            diagnostics.report(format_args!("{name}: readonly function"));
                            status = 1;
                        }
                    } else if readonly {
                        function_definition.readonly = true;
                    }
                }
                if !function_names {
                    return status;
                }
            }
            if function_trace && !print && !operands.is_empty() {
                let mut status = 0;
                for operand in operands {
                    let name = operand.to_string_lossy();
                    if !self.functions.contains_key(name.as_ref()) {
                        diagnostics.report(format_args!("{name}: not a function"));
                        status = 1;
                    } else {
                        self.traced_functions.insert(name.into_owned());
                    }
                }
                if function && export.is_none() {
                    return status;
                }
            }
            if function
                && let Some(enabled) = export
                && !print
                && !operands.is_empty()
            {
                let mut status = 0;
                for operand in operands {
                    let name = operand.to_string_lossy();
                    if let Err(error) = self.set_function_export(&name, enabled) {
                        diagnostics.report(format_args!("{name}: {error}"));
                        status = 1;
                    }
                }
                return status;
            }
            return self.print_function_definitions(
                operands,
                function_names,
                export,
                !print,
                output,
                diagnostics,
            );
        }
        if operands.is_empty() && case.enabled != 0 && !local {
            let names = self
                .bound_names()
                .into_iter()
                .filter(|name| {
                    self.binding(name).is_some_and(|binding| {
                        (!indexed || binding.indexed.is_some())
                            && (!associative || binding.associative.is_some())
                            && (case.matches(binding.case)
                                || integer == Some(true) && binding.integer
                                || readonly && binding.readonly
                                || export == Some(true) && binding.exported)
                    })
                })
                .map(OsString::from)
                .collect::<Vec<_>>();
            return if names.is_empty() {
                0
            } else {
                self.print_declarations(&names, output, diagnostics)
            };
        }
        if print {
            return if local && operands.is_empty() {
                self.print_locals(output, diagnostics)
            } else if export == Some(true) && operands.is_empty() {
                self.print_exported(output, indexed, associative)
            } else if associative && operands.is_empty() {
                self.print_associative_arrays(output)
            } else if operands.is_empty() && integer == Some(true) {
                self.print_integer_declarations(indexed, readonly, output, diagnostics)
            } else if indexed && operands.is_empty() {
                self.print_indexed_arrays(output)
            } else {
                self.print_declarations(operands, output, diagnostics)
            };
        }
        if operands.is_empty() {
            return if export == Some(true) {
                self.print_exported(output, indexed, associative)
            } else if associative {
                self.print_associative_arrays(output)
            } else if integer == Some(true) {
                self.print_integer_declarations(indexed, readonly, output, diagnostics)
            } else if remove_indexed {
                0
            } else if indexed && readonly {
                self.print_readonly_arrays(output, false)
            } else if indexed {
                self.print_indexed_arrays(output)
            } else if readonly {
                self.print_readonly(output)
            } else if local {
                self.print_locals(output, diagnostics)
            } else {
                self.print_declarations(&[], output, diagnostics)
            };
        }
        let scope = self.declaration_scope(global);
        let mut status = 0;
        for operand in operands {
            let operand = operand.to_string_lossy();
            let (variable_name, mut array_element, value, append) = if let Some((
                name,
                key,
                value,
                append,
            )) =
                crate::shell::indexed_assignment(&operand)
            {
                (name, Some(key.to_owned()), Some(value), append)
            } else if let Some((name, value, append)) = crate::shell::scalar_assignment(&operand) {
                (name, None, Some(value), append)
            } else if let Some((name, value)) = operand.split_once('=') {
                (name, None, Some(value), false)
            } else if let Some((name, key)) = array_reference_operand(&operand) {
                (name, Some(key.to_owned()), None, false)
            } else {
                (operand.as_ref(), None, None, false)
            };
            if !valid_variable_name(variable_name) {
                diagnostics.report(format_args!("`{operand}': not a valid identifier"));
                status = 1;
                continue;
            }
            if array_element.as_deref() == Some("") {
                if value.is_some() {
                    diagnostics
                        .report_runtime(format_args!("{variable_name}[]: bad array subscript"));
                } else {
                    diagnostics.report(format_args!("`{operand}': not a valid identifier"));
                }
                status = 1;
                continue;
            }
            let resolved_name = if nameref.is_none() {
                self.resolve_reference(variable_name)
            } else {
                variable_name.to_owned()
            };
            let resolved_nameref_element = nameref.is_none()
                && array_element.is_none()
                && crate::shell::array_parameter(&resolved_name).is_some();
            if resolved_nameref_element && (indexed || associative) && value.is_some() {
                diagnostics
                    .report_runtime(format_args!("`{resolved_name}': not a valid identifier"));
                status = 1;
                continue;
            }
            let variable_name =
                if let Some((name, index)) = crate::shell::array_parameter(&resolved_name) {
                    if array_element.is_none() {
                        array_element = Some(index.to_owned());
                    }
                    name.to_owned()
                } else {
                    resolved_name
                };
            let balanced_subscript = |element: &str| {
                let mut depth = 0usize;
                for character in element.chars() {
                    match character {
                        '[' => depth += 1,
                        ']' => {
                            if depth == 0 {
                                return false;
                            }
                            depth -= 1;
                        }
                        _ => {}
                    }
                }
                depth == 0
            };
            if array_element.as_ref().is_some_and(|element| {
                element.contains('[')
                    && !(balanced_subscript(element)
                        && (associative || self.is_associative_array(&variable_name)))
            }) {
                let display = operand.replace(['\'', '"'], "");
                diagnostics.report(format_args!("`{display}': not a valid identifier"));
                status = 1;
                continue;
            }
            if remove_indexed || remove_associative {
                if self
                    .binding_at(scope, &variable_name)
                    .is_some_and(|binding| {
                        remove_indexed && binding.indexed.is_some()
                            || remove_associative && binding.associative.is_some()
                    })
                {
                    diagnostics.report(format_args!(
                        "{variable_name}: cannot destroy array variables in this way"
                    ));
                    status = 1;
                }
                continue;
            }
            if let Err(error) = self.prepare_declaration(scope, &variable_name) {
                diagnostics.report(format_args!("{error}"));
                status = 1;
                continue;
            }
            if remove_readonly {
                let target = self.resolve_reference(&variable_name);
                let target_scope = self.variable_scope(&target);
                let empty_nameref = self
                    .binding_at(scope, &variable_name)
                    .and_then(|binding| binding.nameref.as_deref())
                    .is_some_and(str::is_empty);
                if empty_nameref {
                    continue;
                }
                if self
                    .binding_at(target_scope, &target)
                    .is_some_and(|binding| binding.readonly)
                {
                    diagnostics.report(format_args!("{variable_name}: readonly variable"));
                    status = 1;
                    continue;
                }
                self.binding_mut_at(target_scope, &target).readonly = false;
            }
            if array_element.is_some()
                && !indexed
                && !associative
                && !self.is_array_at(scope, &variable_name)
                && value.is_some_and(|value| value.starts_with('(') && value.ends_with(')'))
            {
                diagnostics.report_runtime(format_args!(
                    "warning: {operand}: quoted compound array assignment deprecated"
                ));
            }
            if associative {
                if let Err(error) = self.declare_associative_array(scope, &variable_name) {
                    diagnostics.report(format_args!("{error}"));
                    status = 1;
                    continue;
                }
            } else if self.is_associative_array_at(scope, &variable_name) {
                if indexed {
                    diagnostics.report(format_args!(
                        "{variable_name}: cannot convert associative to indexed array"
                    ));
                    status = 1;
                    continue;
                }
            } else if (indexed || array_element.is_some())
                && let Err(error) = self.declare_indexed_array_at(scope, &variable_name)
            {
                diagnostics.report(format_args!("{error}"));
                status = 1;
                continue;
            }
            if let Some(enabled) = integer
                && let Err(error) = self.set_integer_attribute(scope, &variable_name, enabled)
            {
                diagnostics.report(format_args!("{error}"));
                status = 1;
                continue;
            }
            if let Some(enabled) = export {
                self.set_export_attribute(scope, &variable_name, enabled);
            }
            self.set_case_attributes(scope, &variable_name, &case);
            if let Some(value) = value {
                let empty_nameref = self
                    .binding_at(scope, &variable_name)
                    .and_then(|binding| binding.nameref.as_deref())
                    .is_some_and(str::is_empty);
                let assignment: Result<(), String> = if let Some(index) = array_element.as_ref()
                    && self.is_associative_array_at(scope, &variable_name)
                {
                    crate::shell::associative_key_word(index)
                        .and_then(|word| {
                            if word.text.is_empty() {
                                return Err(io::Error::other("bad array subscript"));
                            }
                            self.assign_associative_element_at(
                                scope,
                                &variable_name,
                                &word.text,
                                value,
                                append,
                            )
                        })
                        .map_err(|error| error.to_string())
                } else if let Some(index) = array_element.as_ref() {
                    let expression = crate::shell::arithmetic_word(index)
                        .map(|word| word.text)
                        .map_err(|error| error.to_string());
                    match expression.and_then(|expression| {
                        crate::shell_arithmetic::evaluate(&expression, self)
                            .map_err(|error| error.to_string())
                    }) {
                        Ok(index) => {
                            match self.update_array_element(&variable_name, index, value, append) {
                                Ok(true) => Ok(()),
                                Ok(false) => Err("bad array subscript".to_owned()),
                                Err(error) => Err(error.to_string()),
                            }
                        }
                        Err(error) => Err(error),
                    }
                } else {
                    let assignment = if empty_nameref {
                        let assignment = self.update_variable(&variable_name, value, append);
                        if assignment.is_err()
                            && scope == VariableScope::GLOBAL
                            && !valid_nameref_target(value)
                        {
                            self.unset_variable(&variable_name);
                        }
                        assignment
                    } else {
                        self.assign_at(scope, &variable_name, value, append)
                    };
                    assignment.map_err(|error| error.to_string())
                };
                if let Err(error) = assignment {
                    if empty_nameref
                        && scope != VariableScope::GLOBAL
                        && !valid_nameref_target(value)
                    {
                        diagnostics.report(format_args!(
                            "`{value}': invalid variable name for name reference"
                        ));
                    } else {
                        diagnostics.report(format_args!("{error}"));
                    }
                    status = 1;
                    continue;
                }
            }
            if readonly {
                self.binding_mut_at(scope, &variable_name).readonly = true;
            }
        }
        status
    }

    fn bound_names(&self) -> BTreeSet<&str> {
        std::iter::once(&self.bindings.global)
            .chain(&self.bindings.locals)
            .flat_map(|bindings| bindings.keys().map(String::as_str))
            .collect()
    }

    fn print_locals(
        &self,
        output: &mut dyn Write,
        diagnostics: &mut BuiltinDiagnostics<'_>,
    ) -> i32 {
        let names = self
            .bindings
            .locals
            .last()
            .unwrap()
            .iter()
            .filter(|(_, binding)| binding.declared)
            .map(|(name, _)| OsString::from(name))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if names.is_empty() {
            return 0;
        }
        for name in names {
            let name = name.to_string_lossy();
            if let Some(values) = self.indexed_array(&name) {
                let elements = values
                    .iter()
                    .map(|(index, value)| {
                        format!("[{index}]={}", quote_declaration_value(OsStr::new(value)))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                if write_declaration(output, format_args!("{name}=({elements})\n")).is_err() {
                    return 1;
                }
            } else if let Some(value) = self.variable(&name)
                && write_declaration(output, format_args!("{name}={}\n", quote_set_value(&value)))
                    .is_err()
            {
                return 1;
            }
        }
        let _ = diagnostics;
        0
    }

    pub(crate) fn nameref_target(&self, name: &str) -> Option<String> {
        let (binding_name, suffix) = crate::shell::array_parameter(name)
            .map(|(name, index)| (name, Some(index)))
            .unwrap_or((name, None));
        let target = self.binding(binding_name)?.nameref.clone()?;
        Some(match suffix {
            Some(index) => format!("{target}[{index}]"),
            None => target,
        })
    }

    pub(crate) fn declaration_binding(&self, name: &str) -> Option<&VariableBinding> {
        self.binding(name)
    }

    pub(crate) fn nameref_is_set(&self, name: &str) -> bool {
        self.binding(name)
            .and_then(|binding| binding.nameref.as_deref())
            .is_some_and(|target| !target.is_empty())
    }

    pub(crate) fn prepare_coprocess_variable(&mut self, name: &str) {
        let scope = self.variable_scope(name);
        let removable = self
            .binding_at(scope, name)
            .is_some_and(|binding| !binding.readonly && binding.nameref.as_deref() == Some(""));
        if !removable {
            return;
        }
        let mut diagnostics = self.nameref_attribute_diagnostics.borrow_mut();
        if !diagnostics.iter().any(|diagnostic| diagnostic == name) {
            diagnostics.push(name.to_owned());
        }
        drop(diagnostics);
        let binding = self.binding_mut_at(scope, name);
        binding.nameref = None;
        binding.scalar = None;
        self.sync_environment(name);
    }

    pub(crate) fn cleanup_failed_coprocess(&mut self, name: &str) -> Option<String> {
        let scope = self.variable_scope(name);
        let cleanup_error = self
            .binding_at(scope, name)
            .filter(|binding| binding.readonly)
            .map(|_| format!("{name}: cannot unset: readonly variable"));
        if cleanup_error.is_none() && self.binding_at(scope, name).is_some() {
            self.unset_variable(name);
        }
        let pid_name = format!("{name}_PID");
        if self.binding(&pid_name).is_some() {
            self.unset_variable(&pid_name);
        }
        cleanup_error
    }

    fn record_nameref_attribute_removal(&self, name: &str) {
        let mut diagnostics = self.nameref_attribute_diagnostics.borrow_mut();
        if !diagnostics.iter().any(|diagnostic| diagnostic == name) {
            diagnostics.push(name.to_owned());
        }
    }

    fn print_namerefs(&self, output: &mut dyn Write) -> i32 {
        let mut status = 0;
        for name in self.bound_names() {
            let Some(binding) = self.binding(name) else {
                continue;
            };
            let Some(target) = binding.nameref.clone() else {
                continue;
            };
            let flags = binding
                .declaration_flags()
                .chars()
                .filter(|flag| !matches!(flag, 'a' | 'A' | 'i'))
                .collect::<String>();
            let flags = if flags == "--" {
                "-n".to_owned()
            } else if let Some(stripped) = flags.strip_prefix('-') {
                format!("-n{stripped}")
            } else {
                "-n".to_owned()
            };
            let result = if target.is_empty() {
                write_declaration(output, format_args!("declare {flags} {name}\n"))
            } else {
                write_declaration(
                    output,
                    format_args!(
                        "declare {flags} {name}={}\n",
                        quote_declaration_value(OsStr::new(&target))
                    ),
                )
            };
            if result.is_err() {
                status = 1;
            }
        }
        status
    }

    fn set_namerefs(
        &mut self,
        operands: &[OsString],
        enabled: bool,
        diagnostics: &mut BuiltinDiagnostics<'_>,
    ) -> i32 {
        let mut status = 0;
        for operand in operands {
            let operand = operand.to_string_lossy();
            if enabled
                && let Some((left, _)) = operand.split_once('=')
                && crate::shell::array_parameter(left).is_some()
            {
                diagnostics.report(format_args!(
                    "{left}: reference variable cannot be an array"
                ));
                status = 1;
                continue;
            }
            let (name, value, append) = crate::shell::scalar_assignment(&operand)
                .map_or((operand.as_ref(), None, false), |(name, value, append)| {
                    (name, Some(value), append)
                });
            if !valid_variable_name(name) {
                diagnostics.report(format_args!("`{operand}': not a valid identifier"));
                status = 1;
                continue;
            }
            let scope = self.declaration_scope(false);
            if enabled {
                if let Err(error) = self.prepare_declaration(scope, name) {
                    diagnostics.report(format_args!("{error}"));
                    status = 1;
                    continue;
                }
                if self
                    .binding_at(scope, name)
                    .is_some_and(|binding| binding.readonly)
                {
                    diagnostics.report(format_args!("{name}: readonly variable"));
                    status = 1;
                    continue;
                }
                if self.binding_at(scope, name).is_some_and(|binding| {
                    binding.indexed.is_some() || binding.associative.is_some()
                }) {
                    diagnostics.report(format_args!(
                        "{name}: reference variable cannot be an array"
                    ));
                    status = 1;
                    continue;
                }
                let existing_nameref = self
                    .binding_at(scope, name)
                    .and_then(|binding| binding.nameref.clone());
                let existing_scalar = self
                    .binding_at(scope, name)
                    .and_then(|binding| binding.scalar.clone());
                let existing_target = existing_nameref.clone().or_else(|| existing_scalar.clone());
                let target = if append {
                    Some(format!(
                        "{}{}",
                        existing_target.unwrap_or_default(),
                        value.unwrap_or_default()
                    ))
                } else {
                    value.map(str::to_owned).or(existing_target)
                };
                if target.as_deref() == Some("") && (value.is_some() || existing_scalar.is_some()) {
                    if value.is_some() {
                        diagnostics.report(format_args!("`': not a valid identifier"));
                    } else {
                        diagnostics
                            .report(format_args!("`': invalid variable name for name reference"));
                    }
                    status = 1;
                    continue;
                }
                if let Some(target) = target.as_deref()
                    && !target.is_empty()
                    && !valid_nameref_target(target)
                {
                    diagnostics.report(format_args!(
                        "`{target}': invalid variable name for name reference"
                    ));
                    status = 1;
                    continue;
                }
                let circular_target = target.as_deref().is_some_and(|target| {
                    target == name
                        || crate::shell::array_parameter(target)
                            .is_some_and(|(target_name, _)| target_name == name)
                });
                if target.as_deref() == Some(name) && scope == VariableScope::GLOBAL {
                    if append {
                        diagnostics.report_runtime(format_args!(
                            "{name}: nameref variable self references not allowed"
                        ));
                    } else {
                        diagnostics.report(format_args!(
                            "{name}: nameref variable self references not allowed"
                        ));
                    }
                    status = 1;
                    continue;
                }
                if circular_target {
                    diagnostics.report(format_args!("warning: {name}: circular name reference"));
                    diagnostics
                        .report_runtime(format_args!("warning: {name}: circular name reference"));
                }
                let binding = self.binding_mut_at(scope, name);
                binding.nameref = Some(target.unwrap_or_default());
                binding.scalar = None;
                self.sync_environment(name);
            } else {
                let existing = self
                    .binding_at(scope, name)
                    .and_then(|binding| binding.nameref.clone());
                if let Some(target) = existing.as_deref()
                    && !target.is_empty()
                    && self
                        .binding_at(scope, name)
                        .is_some_and(|binding| binding.readonly)
                {
                    diagnostics.report(format_args!("{name}: readonly variable"));
                    status = 1;
                    continue;
                }
                if let Some(value) = value {
                    let assigned = if existing.is_some() {
                        self.update_variable(name, value, false)
                    } else {
                        self.assign_at(scope, name, value, false)
                    };
                    if let Err(error) = assigned {
                        diagnostics.report_runtime(format_args!("{error}"));
                        status = 1;
                        continue;
                    }
                }
                let binding = self.binding_mut_at(scope, name);
                binding.nameref = None;
                if let Some(target) = existing.filter(|target| !target.is_empty())
                    && binding.scalar.is_none()
                {
                    binding.scalar = Some(target);
                }
            }
        }
        status
    }

    fn print_function_definitions(
        &self,
        operands: &[OsString],
        names_only: bool,
        export: Option<bool>,
        silent_missing: bool,
        output: &mut dyn Write,
        diagnostics: &mut BuiltinDiagnostics<'_>,
    ) -> i32 {
        let names = if operands.is_empty() {
            self.functions
                .keys()
                .filter(|name| export != Some(true) || self.exported_functions.contains(*name))
                .cloned()
                .collect::<Vec<_>>()
        } else {
            operands
                .iter()
                .filter_map(|operand| operand.to_str().map(str::to_owned))
                .collect::<Vec<_>>()
        };
        let mut names = names;
        names.sort();
        let mut status = 0;
        for name in names {
            let Some(body) = self.functions.get(&name) else {
                if silent_missing {
                    continue;
                }
                diagnostics.report(format_args!("{name}: not found"));
                status = 1;
                continue;
            };
            if names_only {
                if operands.is_empty() {
                    let _ = writeln!(output, "declare -f {name}");
                } else {
                    let _ = writeln!(output, "{name}");
                }
                continue;
            }
            if write_function_definition(&name, body, output).is_err() {
                return 1;
            }
        }
        status
    }

    fn print_declarations(
        &self,
        operands: &[OsString],
        output: &mut dyn Write,
        diagnostics: &mut BuiltinDiagnostics<'_>,
    ) -> i32 {
        let names: Vec<String> = if operands.is_empty() {
            let mut names = self
                .bound_names()
                .into_iter()
                .map(str::to_owned)
                .collect::<BTreeSet<_>>();
            names.extend(std::env::vars_os().filter_map(|(name, _)| name.into_string().ok()));
            names.into_iter().collect()
        } else {
            operands
                .iter()
                .map(|name| name.to_string_lossy().into_owned())
                .collect()
        };
        let mut status = 0;
        for name in names {
            if let Some((array_name, _)) = crate::shell::array_parameter(&name)
                && self.binding(array_name).is_some()
            {
                diagnostics.report(format_args!("{name}: not found"));
                status = 1;
                continue;
            }
            if matches!(name.as_str(), "BASHOPTS" | "SHELLOPTS") {
                let value = quote_printed_scalar(&name, &self.variable(&name).unwrap());
                if write_declaration(output, format_args!("declare -r {name}={value}\n")).is_err() {
                    return 1;
                }
                continue;
            }
            if let Some(target) = self
                .binding(&name)
                .and_then(|binding| binding.nameref.clone())
            {
                let flags = self.binding(&name).map_or_else(
                    || "-n".to_owned(),
                    |binding| {
                        let flags = binding
                            .declaration_flags()
                            .chars()
                            .filter(|flag| !matches!(flag, 'a' | 'A' | 'i'))
                            .collect::<String>();
                        if flags == "--" {
                            "-n".to_owned()
                        } else {
                            format!("-n{}", &flags[1..])
                        }
                    },
                );
                let result = if target.is_empty() {
                    write_declaration(output, format_args!("declare {flags} {name}\n"))
                } else {
                    write_declaration(
                        output,
                        format_args!(
                            "declare {flags} {name}={}\n",
                            quote_declaration_value(OsStr::new(&target))
                        ),
                    )
                };
                if result.is_err() {
                    return 1;
                }
                continue;
            }
            if self.is_associative_array(&name) {
                if self
                    .write_associative_array_declaration(&name, output)
                    .is_err()
                {
                    return 1;
                }
                continue;
            }
            let binding = self.binding(&name);
            if let Some(values) = self.indexed_array(&name) {
                if self.write_array_declaration(&name, values, output).is_err() {
                    return 1;
                }
                continue;
            }
            let value = self.variable(&name);
            let flags = binding.map_or_else(
                || if value.is_some() { "-x" } else { "--" }.to_owned(),
                VariableBinding::declaration_flags,
            );
            if value.is_none() && flags == "--" && !binding.is_some_and(|binding| binding.declared)
            {
                if operands.is_empty() {
                    continue;
                }
                diagnostics.report(format_args!("{name}: not found"));
                status = 1;
                continue;
            }
            let result = if let Some(value) = value {
                let value = quote_printed_scalar(&name, &value);
                write_declaration(output, format_args!("declare {flags} {name}={value}\n"))
            } else {
                writeln!(output, "declare {flags} {name}")
            };
            if result.is_err() {
                return 1;
            }
        }
        status
    }

    fn print_associative_arrays(&self, output: &mut dyn Write) -> i32 {
        i32::from(
            self.bound_names()
                .into_iter()
                .filter(|name| self.is_associative_array(name))
                .any(|name| {
                    self.write_associative_array_declaration(name, output)
                        .is_err()
                }),
        )
    }

    fn print_indexed_arrays(&self, output: &mut dyn Write) -> i32 {
        for name in self.bound_names() {
            let Some(values) = self.indexed_array(name) else {
                continue;
            };
            if self.write_array_declaration(name, values, output).is_err() {
                return 1;
            }
        }
        0
    }

    fn print_integer_declarations(
        &self,
        indexed_only: bool,
        readonly_only: bool,
        output: &mut dyn Write,
        diagnostics: &mut BuiltinDiagnostics<'_>,
    ) -> i32 {
        let names = self
            .bound_names()
            .into_iter()
            .filter(|name| {
                self.binding(name).is_some_and(|binding| {
                    binding.integer
                        && (!indexed_only || binding.indexed.is_some())
                        && (!readonly_only || binding.readonly)
                })
            })
            .map(OsString::from)
            .collect::<Vec<_>>();
        if names.is_empty() {
            return 0;
        }
        self.print_declarations(&names, output, diagnostics)
    }

    fn print_readonly_arrays(&self, output: &mut dyn Write, readonly_command: bool) -> i32 {
        for name in self.bound_names() {
            let Some(values) = self.indexed_array(name) else {
                continue;
            };
            if !self.binding(name).unwrap().readonly {
                continue;
            }
            let result = if readonly_command {
                let elements = values
                    .iter()
                    .map(|(index, value)| {
                        format!("[{index}]={}", quote_declaration_value(OsStr::new(value)))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                if values.is_empty() && !self.array_has_value(name) {
                    writeln!(output, "readonly -a {name}")
                } else {
                    write_declaration(output, format_args!("readonly -a {name}=({elements})\n"))
                }
            } else {
                self.write_array_declaration(name, values, output)
            };
            if result.is_err() {
                return 1;
            }
        }
        0
    }

    fn write_array_declaration(
        &self,
        name: &str,
        values: &BTreeMap<usize, String>,
        output: &mut dyn Write,
    ) -> io::Result<()> {
        let flags = self.binding(name).unwrap().declaration_flags();
        if values.is_empty() {
            if self.array_has_value(name) {
                writeln!(output, "declare {flags} {name}=()")
            } else {
                writeln!(output, "declare {flags} {name}")
            }
        } else {
            let elements = values
                .iter()
                .map(|(index, value)| {
                    format!("[{index}]={}", quote_declaration_value(OsStr::new(value)))
                })
                .collect::<Vec<_>>()
                .join(" ");
            write_declaration(
                output,
                format_args!("declare {flags} {name}=({elements})\n"),
            )
        }
    }

    pub(crate) fn array_has_value(&self, name: &str) -> bool {
        let name = self.resolve_reference(name);
        let name = name.as_str();
        let Some(binding) = self.binding(name) else {
            return false;
        };
        if let Some(values) = &binding.associative {
            return !values.buckets.is_empty() || binding.array_assigned;
        }
        binding.indexed.as_ref().is_some_and(|values| {
            !values.is_empty()
                || binding.array_assigned
                || self.variable_scope(name) == VariableScope::GLOBAL
                    && matches!(name, "BASH_ARGC" | "BASH_ARGV" | "DIRSTACK" | "GROUPS")
        })
    }

    fn write_associative_array_declaration(
        &self,
        name: &str,
        output: &mut dyn Write,
    ) -> io::Result<()> {
        let binding = self.binding(name).unwrap();
        let flags = binding.declaration_flags();
        if !self.array_has_value(name) {
            return writeln!(output, "declare {flags} {name}");
        }
        let elements = self.associative_array_elements(name);
        write_declaration(
            output,
            format_args!("declare {flags} {name}=({elements})\n"),
        )
    }

    fn write_associative_array_assignment(
        &self,
        name: &str,
        output: &mut dyn Write,
    ) -> io::Result<()> {
        let elements = self.associative_array_elements(name);
        write_declaration(output, format_args!("{name}=({elements})\n"))
    }

    fn associative_array_elements(&self, name: &str) -> String {
        let mut elements = String::new();
        let Some(associative) = self
            .binding(name)
            .and_then(|binding| binding.associative.as_ref())
        else {
            return elements;
        };
        for (key, value) in associative.entries() {
            use std::fmt::Write as _;
            let key = if key.starts_with(['#', '~'])
                || key.contains([
                    ' ', '\t', '\n', '\'', '"', '\\', '|', '&', ';', '(', ')', '<', '>', '!', '{',
                    '}', '*', '[', '?', ']', '^', '$', '`',
                ])
                || key.contains("=~")
                || key.contains(":~")
                || key == "@"
            {
                quote_declaration_value(OsStr::new(key))
            } else {
                key.to_owned()
            };
            write!(
                elements,
                "[{key}]={} ",
                quote_declaration_value(OsStr::new(value))
            )
            .unwrap();
        }
        elements
    }

    fn print_set(&self, output: &mut dyn Write) -> i32 {
        let mut names = self
            .bound_names()
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        names.extend(std::env::vars_os().filter_map(|(name, _)| name.into_string().ok()));
        for name in names {
            let result = if self.is_associative_array(&name) {
                self.write_associative_array_assignment(&name, output)
            } else if let Some(values) = self.indexed_array(&name) {
                let elements = values
                    .iter()
                    .map(|(index, value)| {
                        format!("[{index}]={}", quote_declaration_value(OsStr::new(value)))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                write_declaration(output, format_args!("{name}=({elements})\n"))
            } else if let Some(value) = self.variable(&name) {
                write_declaration(output, format_args!("{name}={}\n", quote_set_value(&value)))
            } else if let Some(value) = std::env::var_os(&name) {
                write_declaration(output, format_args!("{name}={}\n", quote_set_value(&value)))
            } else {
                Ok(())
            };
            if result.is_err() {
                return 1;
            }
        }
        0
    }

    fn print_readonly(&self, output: &mut dyn Write) -> i32 {
        for name in ["BASHOPTS", "SHELLOPTS"] {
            if write_declaration(
                output,
                format_args!(
                    "declare -r {name}={}\n",
                    quote_printed_scalar(name, &self.variable(name).unwrap())
                ),
            )
            .is_err()
            {
                return 1;
            }
        }
        for name in self.bound_names() {
            let Some(binding) = self.binding(name).filter(|binding| binding.readonly) else {
                continue;
            };
            if let Some(values) = &binding.indexed {
                if self.write_array_declaration(name, values, output).is_err() {
                    return 1;
                }
                continue;
            }
            let flags = binding.declaration_flags();
            let result = if let Some(value) = self.variable(name) {
                let value = quote_printed_scalar(name, &value);
                write_declaration(output, format_args!("declare {flags} {name}={value}\n"))
            } else {
                writeln!(output, "declare {flags} {name}")
            };
            if result.is_err() {
                return 1;
            }
        }
        0
    }

    pub(crate) fn export(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
    ) -> i32 {
        self.export_with_location(arguments, output, errors, None)
    }

    fn export_with_location(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        errors: &mut dyn Write,
        location: Option<(&OsStr, usize)>,
    ) -> i32 {
        let mut index = 0;
        let mut functions = false;
        let mut enabled = true;
        while let Some(option) = arguments.get(index).and_then(|argument| argument.to_str()) {
            if option == "--" {
                index += 1;
                break;
            }
            if !option.starts_with('-')
                || option.len() < 2
                || !option[1..]
                    .bytes()
                    .all(|flag| matches!(flag, b'f' | b'n' | b'p'))
            {
                break;
            }
            functions |= option[1..].contains('f');
            enabled &= !option[1..].contains('n');
            index += 1;
        }
        if functions {
            let operands = &arguments[index..];
            if operands.is_empty() {
                for name in &self.exported_functions {
                    if let Some(body) = self.functions.get(name)
                        && (write_function_definition(name, body, output).is_err()
                            || writeln!(output, "declare -fx {name}").is_err())
                    {
                        return 1;
                    }
                }
                return 0;
            }
            let mut status = 0;
            for operand in operands {
                let name = operand.to_string_lossy();
                if let Err(error) = self.set_function_export(&name, enabled) {
                    report_builtin_runtime(
                        "export",
                        location,
                        errors,
                        format_args!("{name}: {error}"),
                    );
                    status = 1;
                }
            }
            return status;
        }
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        if arguments.is_empty() || arguments == ["-p"] {
            return self.print_exported(output, false, false);
        }
        if arguments.iter().any(|argument| argument == "-p") {
            report_builtin_runtime(
                "export",
                location,
                errors,
                format_args!("-p must be used without operands"),
            );
            return 2;
        }
        let mut status = 0;
        for argument in arguments {
            let operand = argument.to_string_lossy();
            let (name, value, append) = crate::shell::scalar_assignment(&operand)
                .map_or((operand.as_ref(), None, false), |(name, value, append)| {
                    (name, Some(value), append)
                });
            if !valid_variable_name(name) {
                report_builtin_runtime(
                    "export",
                    location,
                    errors,
                    format_args!("`{operand}': not a valid identifier"),
                );
                status = 1;
                continue;
            }
            if let Some(value) = value
                && let Err(error) = self.update_variable(name, value, append)
            {
                let _ = writeln!(errors, "{error}");
                status = 1;
                continue;
            }
            let target = self.resolve_reference(name);
            self.set_export_attribute(self.variable_scope(&target), &target, true);
        }
        status
    }

    fn set_function_export(&mut self, name: &str, enabled: bool) -> Result<(), &'static str> {
        if !crate::shell::valid_exported_function_name(name) {
            return Err("cannot export");
        }
        if !self.functions.contains_key(name) {
            return Err("not a function");
        }
        if enabled {
            self.exported_functions.insert(name.to_owned());
            self.sync_function_environment(name);
        } else if self.exported_functions.remove(name) {
            self.sync_function_environment(name);
        }
        Ok(())
    }

    fn print_exported(
        &self,
        output: &mut dyn Write,
        indexed_only: bool,
        associative_only: bool,
    ) -> i32 {
        let mut printed = BTreeSet::new();
        if !indexed_only && !associative_only {
            let mut variables = std::env::vars_os().collect::<Vec<_>>();
            variables.sort_by(|left, right| left.0.cmp(&right.0));
            for (name, value) in variables {
                let name = name.to_string_lossy();
                let value = quote_declaration_value(&shell_text::from_native(&value));
                let flags = self
                    .binding(&name)
                    .map_or_else(|| "-x".to_owned(), VariableBinding::declaration_flags);
                if write_declaration(
                    output,
                    format_args!("declare {flags} {}={value}\n", shell_text::encode(&name)),
                )
                .is_err()
                {
                    return 1;
                }
                printed.insert(name.into_owned());
            }
        }
        for name in self.bound_names() {
            let Some(binding) = self.binding(name).filter(|binding| binding.exported) else {
                continue;
            };
            let result =
                if let Some(values) = binding.indexed.as_ref().filter(|_| !associative_only) {
                    self.write_array_declaration(name, values, output)
                } else if !indexed_only && binding.associative.is_some() {
                    self.write_associative_array_declaration(name, output)
                } else if !indexed_only && !associative_only && !printed.contains(name) {
                    writeln!(output, "declare {} {name}", binding.declaration_flags())
                } else {
                    continue;
                };
            if result.is_err() {
                return 1;
            }
        }
        0
    }

    fn mark_readonly(
        &mut self,
        arguments: &[OsString],
        output: &mut dyn Write,
        diagnostics: &mut BuiltinDiagnostics<'_>,
    ) -> i32 {
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        if arguments.is_empty() || arguments == ["-p"] {
            return self.print_readonly(output);
        }
        let mut indexed = false;
        let mut associative = false;
        let mut function = false;
        let mut index = 0;
        while let Some(option) = arguments.get(index).and_then(|argument| argument.to_str()) {
            if option == "--" {
                index += 1;
                break;
            }
            let Some(flags) = option.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
                break;
            };
            for flag in flags.chars() {
                match flag {
                    'a' => indexed = true,
                    'A' => associative = true,
                    'f' => function = true,
                    'n' => {}
                    'p' if flags == "p" && index == 0 => return self.print_readonly(output),
                    _ => {
                        diagnostics.report(format_args!("-{flag}: invalid option"));
                        let _ = writeln!(
                            diagnostics.errors,
                            "readonly: usage: readonly [-aAf] [name[=value] ...] or readonly -p"
                        );
                        return 2;
                    }
                }
            }
            index += 1;
        }
        let operands = &arguments[index..];
        if function {
            if indexed || associative {
                diagnostics.report(format_args!("cannot combine -f with -a or -A"));
                return 2;
            }
            if operands.is_empty() {
                for name in self.functions.keys().filter(|name| {
                    self.functions
                        .get(*name)
                        .is_some_and(|function| function.readonly)
                }) {
                    let _ = writeln!(output, "declare -fr {name}");
                }
                return 0;
            }
            let mut status = 0;
            for operand in operands {
                let name = operand.to_string_lossy();
                if let Some(function) = self.functions.get_mut(name.as_ref()) {
                    function.readonly = true;
                } else {
                    diagnostics.report(format_args!("{name}: not a function"));
                    status = 1;
                }
            }
            return status;
        }
        if indexed && operands.is_empty() {
            return self.print_readonly_arrays(output, self.posix);
        }
        let mut status = 0;
        for argument in operands {
            let operand = argument.to_string_lossy();
            let (name, value, append) = crate::shell::scalar_assignment(&operand)
                .map_or((operand.as_ref(), None, false), |(name, value, append)| {
                    (name, Some(value), append)
                });
            if (indexed || associative) && valid_variable_name(name) {
                let scope = self.variable_scope(name);
                let declared = if indexed {
                    self.declare_indexed_array_at(scope, name)
                        .map_err(|error| error.to_string())
                } else {
                    self.declare_associative_array(scope, name)
                        .map_err(|error| error.to_string())
                };
                if let Err(error) = declared {
                    diagnostics.report(format_args!("{error}"));
                    status = 1;
                    continue;
                }
            } else if !valid_variable_name(name) {
                diagnostics.report(format_args!("`{operand}': not a valid identifier"));
                status = 1;
                continue;
            }
            if let Some(value) = value {
                let assigned = self.update_variable(name, value, append).map(|_| ());
                if let Err(error) = assigned {
                    diagnostics.report_runtime(format_args!("{error}"));
                    status = 1;
                    continue;
                }
            }
            let target = self.resolve_reference(name);
            if crate::shell::array_parameter(&target).is_some() {
                diagnostics.report(format_args!("`{target}': not a valid identifier"));
                status = 1;
                continue;
            }
            self.binding_mut_at(self.variable_scope(&target), &target)
                .readonly = true;
        }
        status
    }

    fn unset(&mut self, arguments: &[OsString], diagnostics: &mut BuiltinDiagnostics<'_>) -> i32 {
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        let mut function_mode = false;
        let mut variable_mode = false;
        let mut nameref_mode = false;
        let mut index = 0;
        while let Some(option) = arguments.get(index).and_then(|argument| argument.to_str()) {
            if option == "--" {
                index += 1;
                break;
            }
            let Some(flags) = option.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
                break;
            };
            for flag in flags.chars() {
                match flag {
                    'f' => function_mode = true,
                    'v' => variable_mode = true,
                    'n' => {
                        variable_mode = true;
                        nameref_mode = true;
                    }
                    _ => {
                        diagnostics.report(format_args!("-{flag}: invalid option"));
                        let _ = writeln!(
                            diagnostics.errors,
                            "unset: usage: unset [-f] [-v] [-n] [name ...]"
                        );
                        return 2;
                    }
                }
            }
            index += 1;
        }
        if function_mode && variable_mode {
            diagnostics.report(format_args!(
                "cannot simultaneously unset a function and a variable"
            ));
            return 2;
        }
        let arguments = &arguments[index..];
        let mut status = 0;
        for argument in arguments {
            let raw = argument.to_string_lossy();
            let nameref_target = (!nameref_mode && !function_mode)
                .then(|| self.nameref_target(&raw))
                .flatten();
            let name = if nameref_mode || function_mode {
                raw.into_owned()
            } else if let Some((array_name, index)) = crate::shell::array_parameter(&raw) {
                format!("{}[{index}]", self.resolve_reference(array_name))
            } else {
                self.resolve_reference(&raw)
            };
            if nameref_mode {
                let scope = self.variable_scope(&name);
                let Some(binding) = self.binding_at(scope, &name) else {
                    continue;
                };
                if binding.nameref.is_none() {
                    continue;
                }
                if binding.readonly {
                    diagnostics.report(format_args!("{name}: cannot unset: readonly variable"));
                    status = 1;
                    continue;
                }
                self.scope_bindings_mut(scope).remove(&name);
                self.sync_environment(&name);
                continue;
            }
            if function_mode {
                if self
                    .functions
                    .get(name.as_str())
                    .is_some_and(|function| function.readonly)
                {
                    diagnostics.report(format_args!("{name}: cannot unset: readonly function"));
                    status = 1;
                } else {
                    self.functions.remove(name.as_str());
                    self.function_lines.remove(name.as_str());
                    self.function_sources.remove(name.as_str());
                    if self.exported_functions.remove(name.as_str()) {
                        self.sync_function_environment(&name);
                    }
                }
            } else if let Some((array_name, index)) = crate::shell::array_parameter(&name) {
                if self.check_writable(array_name).is_err() {
                    diagnostics.report(format_args!(
                        "{array_name}: cannot unset: readonly variable"
                    ));
                    status = 1;
                } else if !self.is_array(array_name) && self.variable(array_name).is_some() {
                    if index.is_empty() {
                        diagnostics.report(format_args!("`{name}': not a valid identifier"));
                        status = 1;
                    } else if matches!(index, "@" | "*")
                        || !matches!(crate::shell_arithmetic::evaluate(index, self), Ok(0))
                    {
                        if nameref_target.is_some() {
                            self.unset_variable(array_name);
                        } else {
                            diagnostics.report(format_args!("{array_name}: not an array variable"));
                            status = 1;
                        }
                    } else {
                        self.unset_variable(array_name);
                    }
                } else if matches!(index, "@" | "*") {
                    self.unset_variable(array_name);
                } else if index.is_empty() {
                    diagnostics.report(format_args!("{name}: bad array subscript"));
                    status = 1;
                } else if self.is_associative_array(array_name) {
                    if let Err(error) = self.unset_associative_element(array_name, index) {
                        diagnostics.report(format_args!("{error}"));
                        status = 1;
                    }
                } else {
                    match crate::shell_arithmetic::evaluate(index, self) {
                        Ok(evaluated) => match self.unset_array_element(array_name, evaluated) {
                            Ok(true) => {}
                            Ok(false) => {
                                diagnostics.report(format_args!("[{index}]: bad array subscript"));
                                status = 1;
                            }
                            Err(error) => {
                                diagnostics.report(format_args!("{error}"));
                                status = 1;
                            }
                        },
                        Err(_) => {
                            diagnostics.report(format_args!("{name}: bad array subscript"));
                            status = 1;
                        }
                    }
                }
            } else if !valid_variable_name(&name) {
                diagnostics.report(format_args!("`{name}': not a valid identifier"));
                status = 1;
            } else if self.check_writable(&name).is_err() {
                diagnostics.report(format_args!("{name}: cannot unset: readonly variable"));
                status = 1;
            } else if !variable_mode
                && self.binding(&name).is_none()
                && !self.variable_is_set(&name)
            {
                self.functions.remove(name.as_str());
                self.function_lines.remove(name.as_str());
                self.function_sources.remove(name.as_str());
                if self.exported_functions.remove(name.as_str()) {
                    self.sync_function_environment(&name);
                }
            } else {
                self.unset_variable(&name);
            }
        }
        status
    }

    pub fn snapshot(&self) -> io::Result<Option<NamedTempFile>> {
        if self.aliases.is_empty()
            && self.history.is_empty()
            && self.bindings.global.is_empty()
            && self.bindings.locals.is_empty()
            && self.functions.is_empty()
            && self.traps.is_empty()
            && self.err_trap_command.is_none()
            && self.shopt.is_empty()
            && self.disabled_shopt.is_empty()
            && self.set_options.is_empty()
            && !self.ignore_errexit
            && !self.nounset
            && !self.bash_arrays_initialized
            && !self.background_context
            && self.subshell_depth == 0
            && self.invocation.name.is_empty()
            && self.invocation.arguments.is_empty()
        {
            return Ok(None);
        }
        let mut file = snapshot_temp_file()?;
        let mut output = BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut output, self)?;
        output.flush()?;
        drop(output);
        Ok(Some(file))
    }

    pub fn from_snapshot(path: &OsStr) -> io::Result<Self> {
        if path.is_empty() {
            return Ok(Self::default());
        }
        Ok(serde_json::from_reader(BufReader::new(File::open(path)?))?)
    }
}

fn snapshot_temp_file() -> io::Result<NamedTempFile> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        // Share the snapshot with the child processes that reload it. The
        // default tempfile flags (share_mode(0) and FILE_FLAG_DELETE_ON_CLOSE)
        // make the path unopenable from another process on Windows.
        const SHARE_ALL: u32 = 0x0000_0007;
        let directory = std::env::var_os("TMPDIR")
            .filter(|value| !value.is_empty())
            .map_or_else(std::env::temp_dir, PathBuf::from);
        let mut attempt = 0;
        loop {
            let path = directory.join(format!(".wbash-{}-{attempt}.tmp", std::process::id()));
            let created = std::fs::OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .share_mode(SHARE_ALL)
                .open(&path);
            match created {
                Ok(file) => {
                    return Ok(NamedTempFile::from_parts(
                        file,
                        tempfile::TempPath::try_from_path(path)?,
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && attempt < 100 => {
                    attempt += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }
    #[cfg(not(windows))]
    {
        NamedTempFile::new()
    }
}

fn write_declaration(output: &mut dyn Write, line: std::fmt::Arguments<'_>) -> io::Result<()> {
    output.write_all(&shell_text::bytes(&line.to_string()))
}

pub(crate) fn function_statements(body: &str) -> Option<Vec<String>> {
    let body = body.trim();
    let body = match body.strip_prefix('{') {
        Some(inner) => inner.trim_end().strip_suffix('}')?,
        None => body,
    };
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut depth = 0usize;
    let mut comment = false;
    let mut word_start = true;
    for character in body.chars() {
        if comment {
            if character == '\n' {
                comment = false;
                word_start = true;
            }
            continue;
        }
        if escaped {
            current.push(character);
            escaped = false;
            word_start = false;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            current.push(character);
            escaped = true;
            continue;
        }
        match (quote, character) {
            (None, '\'') | (None, '"') => {
                quote = Some(character);
                current.push(character);
                word_start = false;
                continue;
            }
            (Some(open), close) if open == close => {
                quote = None;
                current.push(character);
                word_start = false;
                continue;
            }
            (Some(_), _) => {
                current.push(character);
                continue;
            }
            (None, '#') if word_start => {
                comment = true;
                continue;
            }
            (None, '(' | '{') => depth += 1,
            (None, ')' | '}') => depth = depth.saturating_sub(1),
            _ => {}
        }
        if matches!(character, '\n' | ';') && depth == 0 {
            let statement = current.trim();
            if !statement.is_empty() {
                statements.push(statement.to_owned());
            }
            current.clear();
            word_start = true;
            continue;
        }
        if !character.is_whitespace() {
            word_start = false;
        }
        current.push(character);
    }
    let statement = current.trim();
    if !statement.is_empty() {
        statements.push(statement.to_owned());
    }
    statements
        .iter()
        .all(|statement| {
            let first = statement.split_whitespace().next().unwrap_or_default();
            !matches!(
                first,
                "if" | "for" | "while" | "until" | "case" | "select" | "function" | "{" | "("
            )
        })
        .then_some(statements)
}

pub(crate) fn write_function_definition(
    name: &str,
    function: &ShellFunction,
    output: &mut dyn Write,
) -> io::Result<()> {
    let body = &function.body;
    let suffix = if function.redirects.is_empty() {
        String::new()
    } else {
        format!(
            " {}",
            crate::type_builtin::normalize_function_redirects(&function.redirects)
        )
    };
    if !body.contains("<<")
        && function_statements(body).is_none()
        && !(crate::shell::is_complete_subshell(body) && !function.redirects.is_empty())
        && let Some(printed) = crate::function_print::body(body)
    {
        writeln!(output, "{name} () \n{{ ")?;
        writeln!(output, "{printed}")?;
        return writeln!(output, "}}{suffix}");
    }
    if body.contains("<<") || function_statements(body).is_none() {
        writeln!(output, "{name} () ")?;
        writeln!(output, "{{ ")?;
        if crate::shell::is_complete_subshell(body) {
            let inner = body
                .trim()
                .strip_prefix('(')
                .and_then(|body| body.strip_suffix(')'))
                .unwrap_or(body)
                .trim();
            let commands = function_statements(inner).unwrap_or_else(|| vec![inner.to_owned()]);
            let commands = commands
                .iter()
                .map(|command| {
                    crate::type_builtin::normalize_function_words(command.trim_end_matches(';'))
                })
                .collect::<Vec<_>>()
                .join("; ");
            writeln!(output, "    ( {commands} ){suffix}")?;
            return writeln!(output, "}}");
        } else {
            crate::type_builtin::write_function_body(output, body)?;
        }
        return writeln!(output, "}}{suffix}");
    }
    let mut text = format!("{name} () \n{{ \n");
    if let Some(statements) = function_statements(body) {
        for (position, statement) in statements.iter().enumerate() {
            text.push_str("    ");
            let statement = crate::type_builtin::normalize_function_words(statement);
            if statement == "time" {
                text.push_str("time ");
            } else {
                text.push_str(&statement);
            }
            if position + 1 != statements.len() {
                text.push(';');
            }
            text.push('\n');
        }
    } else {
        for line in body.trim().lines() {
            text.push_str("    ");
            text.push_str(line.trim_end());
            text.push('\n');
        }
    }
    text.push('}');
    text.push_str(&suffix);
    text.push('\n');
    output.write_all(&shell_text::bytes(&text))
}

pub(crate) fn quote_declaration_value(value: &OsStr) -> String {
    let lossy = value.to_string_lossy();
    let raw = shell_text::bytes(&lossy);
    if raw.iter().any(|byte| *byte < 0x20 || *byte == 0x7f) {
        let mut quoted = String::from("$'");
        for byte in raw.iter().copied() {
            match byte {
                b'\\' => quoted.push_str("\\\\"),
                b'\'' => quoted.push_str("\\'"),
                b'\n' => quoted.push_str("\\n"),
                b'\t' => quoted.push_str("\\t"),
                b'\r' => quoted.push_str("\\r"),
                0x07 => quoted.push_str("\\a"),
                0x08 => quoted.push_str("\\b"),
                0x0b => quoted.push_str("\\v"),
                0x0c => quoted.push_str("\\f"),
                byte if byte < 0x20 || byte == 0x7f => {
                    quoted.push_str(&format!("\\{byte:03o}"));
                }
                byte => quoted.push(char::from(byte)),
            }
        }
        quoted.push('\'');
        return quoted;
    }
    let value = value
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`");
    format!("\"{value}\"")
}

pub(crate) fn quote_parameter_assignment_value(value: &OsStr) -> String {
    let text = value.to_string_lossy();
    if !text
        .chars()
        .any(|character| shell_text::escaped_byte(character).is_some())
    {
        return quote_declaration_value(value);
    }
    let mut quoted = String::from("$'");
    for character in text.chars() {
        if let Some(byte) = shell_text::escaped_byte(character) {
            quoted.push_str(&format!("\\{byte:03o}"));
            continue;
        }
        match character {
            '\\' => quoted.push_str("\\\\"),
            '\'' => quoted.push_str("\\'"),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            '\x07' => quoted.push_str("\\a"),
            '\x08' => quoted.push_str("\\b"),
            '\x0b' => quoted.push_str("\\v"),
            '\x0c' => quoted.push_str("\\f"),
            control if control < '\u{20}' || control == '\x7f' => {
                quoted.push_str(&format!("\\{:03o}", control as u32));
            }
            character => quoted.push(character),
        }
    }
    quoted.push('\'');
    quoted
}

fn quote_scalar_declaration_value(value: &OsStr) -> String {
    let lossy = value.to_string_lossy();
    let raw = shell_text::bytes(&lossy);
    if raw.iter().any(|byte| *byte < 0x20 || *byte == 0x7f) {
        let mut quoted = String::from('"');
        for byte in raw.iter().copied() {
            match byte {
                b'\\' => quoted.push_str("\\\\"),
                b'"' => quoted.push_str("\\\""),
                b'$' => quoted.push_str("\\$"),
                b'`' => quoted.push_str("\\`"),
                byte => quoted.push(char::from(byte)),
            }
        }
        quoted.push('"');
        return quoted;
    }
    quote_declaration_value(value)
}

fn quote_printed_scalar(name: &str, value: &OsStr) -> String {
    if name == "IFS" {
        quote_declaration_value(value)
    } else {
        quote_scalar_declaration_value(value)
    }
}

pub(crate) fn quote_set_value(value: &OsStr) -> String {
    if value.to_string_lossy() == "'" {
        return "\\'".to_owned();
    }
    if shell_text::bytes(&value.to_string_lossy())
        .iter()
        .any(|byte| *byte < 0x20 || *byte == 0x7f)
    {
        return quote_declaration_value(value);
    }
    let text = value.to_string_lossy();
    let needs_quotes = text.starts_with(['#', '~'])
        || text.chars().any(|character| {
            matches!(
                character,
                ' ' | '\t'
                    | '\n'
                    | '"'
                    | '\''
                    | '\\'
                    | '$'
                    | '`'
                    | '&'
                    | ';'
                    | '('
                    | ')'
                    | '|'
                    | '<'
                    | '>'
                    | '*'
                    | '?'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '!'
                    | '^'
            )
        });
    if needs_quotes {
        format!("'{}'", text.replace('\'', "'\\''"))
    } else {
        text.into_owned()
    }
}

pub(crate) fn array_reference_operand(operand: &str) -> Option<(&str, &str)> {
    crate::shell::array_parameter(operand)
}

fn write_set_diagnostic(
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
    message: std::fmt::Arguments<'_>,
) {
    if let Some((name, line)) = location {
        let _ = writeln!(
            errors,
            "{}: line {line}: {message}",
            shell_text::to_native(name).to_string_lossy()
        );
    } else {
        let _ = writeln!(errors, "{message}");
    }
}

fn enable_restricted(state: &mut ShellState) {
    state.restricted = true;
    for name in ["PATH", "SHELL", "ENV", "BASH_ENV"] {
        state.binding_mut_at(VariableScope::GLOBAL, name).readonly = true;
    }
}

fn set(
    state: &mut ShellState,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
    location: Option<(&OsStr, usize)>,
) -> i32 {
    if arguments.is_empty() {
        return state.print_set(output);
    }
    let mut index = 0;
    while let Some(argument) = arguments.get(index) {
        if argument == "--" {
            state.invocation.arguments = arguments[index + 1..].to_vec();
            return 0;
        }
        if argument == "-" {
            index += 1;
            break;
        }
        let Some(option) = argument
            .to_str()
            .filter(|text| text.len() > 1 && text.starts_with(['-', '+']))
        else {
            break;
        };
        let enabled = option.starts_with('-');
        let letters = &option[1..];
        let short = letters.strip_suffix('o').unwrap_or(letters);
        if !enabled && short.contains('r') {
            write_set_diagnostic(
                errors,
                location,
                format_args!("set: {option}: invalid option"),
            );
            let _ = writeln!(
                errors,
                "set: usage: set [-abefhkmnptuvxBCHP] [-o option-name] [--] [arg ...]"
            );
            return 2;
        }
        if !short.bytes().all(|letter| {
            matches!(
                letter,
                b'u' | b'a'
                    | b'k'
                    | b'H'
                    | b'f'
                    | b'r'
                    | b'm'
                    | b'e'
                    | b'x'
                    | b'E'
                    | b'T'
                    | b'n'
                    | b'p'
            )
        }) {
            write_set_diagnostic(
                errors,
                location,
                format_args!("set: {option}: invalid option"),
            );
            let _ = writeln!(
                errors,
                "set: usage: set [-abefhkmnptuvxBCHP] [-o option-name] [--] [arg ...]"
            );
            return 2;
        }
        for letter in short.bytes() {
            let name = match letter {
                b'u' => "nounset",
                b'a' => "allexport",
                b'k' => "keyword",
                b'f' => "noglob",
                b'm' => "monitor",
                b'e' => "errexit",
                b'x' => "xtrace",
                b'E' => "errtrace",
                b'T' => "functrace",
                b'n' => "noexec",
                b'p' => continue,
                b'H' => {
                    state.set_option("histexpand", enabled);
                    continue;
                }
                b'r' => {
                    enable_restricted(state);
                    continue;
                }
                _ => unreachable!(),
            };
            state.set_option(name, enabled);
        }
        if letters.ends_with('o') {
            index += 1;
            let Some(name) = arguments.get(index).and_then(|name| name.to_str()) else {
                if enabled {
                    state.write_option_table(output, SET_OPTIONS, true);
                } else {
                    for &(name, _) in SET_OPTIONS {
                        let sign = if state.set_option_enabled(name) {
                            '-'
                        } else {
                            '+'
                        };
                        let _ = writeln!(output, "set {sign}o {name}");
                    }
                }
                return 0;
            };
            if name == "restricted" && enabled {
                enable_restricted(state);
            } else if name != "restricted" && SET_OPTIONS.iter().any(|(option, _)| *option == name)
            {
                state.set_option(name, enabled);
            } else {
                write_set_diagnostic(
                    errors,
                    location,
                    format_args!("set: {name}: invalid option name"),
                );
                return 2;
            }
        }
        index += 1;
    }
    if index == arguments.len() {
        return 0;
    }
    state.invocation.arguments = arguments[index..].to_vec();
    0
}

fn shift_positional(
    invocation: &mut Invocation,
    arguments: &[OsString],
    errors: &mut dyn Write,
    verbose: bool,
    location: Option<(&OsStr, usize)>,
) -> i32 {
    let prefix = location
        .filter(|(_, line)| *line > 0)
        .map(|(source, line)| {
            format!(
                "{}: line {line}: ",
                shell_text::to_native(source).to_string_lossy()
            )
        })
        .unwrap_or_default();
    let amount = match arguments {
        [] => 1,
        [amount] => match amount.to_str().and_then(|value| value.parse::<i64>().ok()) {
            Some(amount) if amount >= 0 => amount as usize,
            Some(_) => {
                let _ = writeln!(
                    errors,
                    "{prefix}shift: {}: shift count out of range",
                    arguments[0].to_string_lossy()
                );
                return 1;
            }
            None => {
                let _ = writeln!(
                    errors,
                    "{prefix}shift: {}: numeric argument required",
                    arguments[0].to_string_lossy()
                );
                return 2;
            }
        },
        _ => {
            let _ = writeln!(errors, "{prefix}shift: too many arguments");
            return 2;
        }
    };
    if amount > invocation.arguments.len() {
        if verbose {
            let _ = writeln!(errors, "{prefix}shift: {amount}: shift count out of range");
        }
        return 1;
    }
    invocation.arguments.drain(..amount);
    0
}
