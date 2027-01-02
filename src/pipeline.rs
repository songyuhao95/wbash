use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
#[cfg(windows)]
use std::sync::{Arc, atomic::Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tempfile::NamedTempFile;

use crate::children::{self, Group, Process};
use crate::files::windows_path;
use crate::shell::{
    self, CaseCommand, CaseTerminator, Condition, ConditionalCommand, ConditionalToken,
    ExpansionContext, ForCommand, IfCommand, Pipeline, Redirect, RedirectFd, RedirectFile,
    SelectCommand, Stage, UnboundParameter, WhileCommand, Word,
};
use crate::shell_state::{
    BuiltinDiagnostics, CaseAttributes, DeclarationOptions, ShellState, TemporaryAssignment,
    VariableScope, is_readonly_error, session_builtin_required,
};
use crate::{Utility, builtin, external, glob, grep, shell_text, upstream};

pub const BUILTIN_FLAG: &str = "--wbash-run-builtin";
pub const SUBSTITUTION_FLAG: &str = "--wbash-command-substitution";
pub const STAGE_FLAG: &str = "--wbash-run-stage";
pub const BACKGROUND_FLAG: &str = "--wbash-run-background";
pub const EXPANSION_STAGE_FLAG: &str = "--wbash-run-expansion-stage";
pub const SESSION_BUILTIN_FLAG: &str = "--wbash-run-session-builtin";
pub const SOURCE_FLAG: &str = "--wbash-run-source";
pub const ARGV0_FLAG: &str = "--wbash-argv0";
pub const SCRIPT_PATH_FLAG: &str = "--wbash-script-path";

#[derive(Debug)]
struct RestrictedRedirectError(String);

struct ProcessSubstitutionJob {
    pid: u32,
    #[cfg(windows)]
    connected: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(windows)]
    cancellation: children::ProcessSubstitutionCancellation,
    #[cfg(windows)]
    connection: Option<std::thread::JoinHandle<io::Result<()>>>,
}

#[derive(Debug)]
enum RedirectFailure {
    Located(String),
    Allocation {
        target: String,
        reason: &'static str,
    },
}

impl std::fmt::Display for RedirectFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Located(message) => formatter.write_str(message),
            Self::Allocation { target, reason } => write!(formatter, "{target}: {reason}"),
        }
    }
}

impl std::error::Error for RedirectFailure {}

#[derive(Debug)]
struct InvalidConditionalRegex;

impl std::fmt::Display for InvalidConditionalRegex {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("invalid conditional regular expression")
    }
}

impl std::error::Error for InvalidConditionalRegex {}

impl std::fmt::Display for RestrictedRedirectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for RestrictedRedirectError {}

#[derive(Default)]
struct Streams {
    input: Option<File>,
    output: Option<File>,
    errors: Option<File>,
    extra: BTreeMap<u32, File>,
    closed_extra: BTreeSet<u32>,
    changed_standard: [bool; 3],
    closed_standard: [bool; 3],
    changed_extra: BTreeSet<u32>,
    dynamic_descriptors: BTreeSet<u32>,
}

struct RedirectScope {
    streams: Streams,
    redirected: bool,
    generations: [u64; 3],
    local: [bool; 3],
    extra: BTreeMap<u32, Option<File>>,
}

impl RedirectScope {
    fn enter(session: &mut Session<'_>, streams: &Streams) -> io::Result<Option<Self>> {
        if !streams.changed_standard.iter().any(|changed| *changed)
            && streams.changed_extra.is_empty()
        {
            return Ok(None);
        }
        let mut local = streams.try_clone()?;
        let mut extra = BTreeMap::new();
        for fd in &streams.changed_extra {
            extra.insert(*fd, session.state.descriptors.remove(fd));
            if let Some(file) = local.extra.remove(fd) {
                session.state.descriptors.insert(*fd, file);
                local.closed_extra.remove(fd);
            } else {
                local.closed_extra.insert(*fd);
            }
        }
        let saved = std::mem::replace(&mut session.exec_streams, local);
        let redirected = std::mem::replace(&mut session.exec_redirected, true);
        Ok(Some(Self {
            streams: saved,
            redirected,
            generations: session.exec_generations,
            local: streams.changed_standard,
            extra,
        }))
    }

    fn leave(mut self, session: &mut Session<'_>) {
        for (fd, file) in self.extra {
            session.state.descriptors.remove(&fd);
            if let Some(file) = file {
                session.state.descriptors.insert(fd, file);
            }
        }
        std::mem::swap(&mut self.streams.extra, &mut session.exec_streams.extra);
        std::mem::swap(
            &mut self.streams.closed_extra,
            &mut session.exec_streams.closed_extra,
        );
        let mut persistent = false;
        for fd in 0..3 {
            if !self.local[fd] && self.generations[fd] != session.exec_generations[fd] {
                persistent = true;
                continue;
            }
            match fd {
                0 => std::mem::swap(&mut self.streams.input, &mut session.exec_streams.input),
                1 => std::mem::swap(&mut self.streams.output, &mut session.exec_streams.output),
                _ => std::mem::swap(&mut self.streams.errors, &mut session.exec_streams.errors),
            }
            std::mem::swap(
                &mut self.streams.closed_standard[fd],
                &mut session.exec_streams.closed_standard[fd],
            );
            session.exec_generations[fd] = self.generations[fd];
        }
        session.exec_redirected = self.redirected || persistent;
    }
}

struct DynamicDescriptorCleanup {
    descriptors: *mut BTreeMap<u32, File>,
    fds: BTreeSet<u32>,
}

impl DynamicDescriptorCleanup {
    fn new(state: &mut ShellState, fds: BTreeSet<u32>) -> Self {
        Self {
            descriptors: &mut state.descriptors,
            fds,
        }
    }
}

impl Drop for DynamicDescriptorCleanup {
    fn drop(&mut self) {
        for fd in &self.fds {
            unsafe {
                (*self.descriptors).remove(fd);
            }
        }
    }
}

#[cfg(not(windows))]
struct OutputProcessSubstitution {
    source: String,
    path: std::path::PathBuf,
    streams: Streams,
}

struct ClosedInput;

impl Read for ClosedInput {
    fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("read error: 0: Bad file descriptor"))
    }
}

fn here_document_file() -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        const SHARE_ALL: u32 = 0x0000_0007;
        let directory = std::env::var_os("TMPDIR")
            .filter(|value| !value.is_empty())
            .map_or_else(std::env::temp_dir, PathBuf::from);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for attempt in 0..100 {
            let path = directory.join(format!(
                ".wbash-heredoc-{}-{timestamp}-{attempt}.tmp",
                std::process::id()
            ));
            match OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .share_mode(SHARE_ALL)
                .open(&path)
            {
                Ok(file) => {
                    std::fs::remove_file(path)?;
                    return Ok(file);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "unable to allocate a here-document file",
        ))
    }
    #[cfg(not(windows))]
    {
        tempfile::tempfile()
    }
}

fn ambiguous_redirect(fd: &RedirectFd) -> io::Error {
    io::Error::other(RedirectFailure::Located(match fd {
        RedirectFd::Number(_) => "ambiguous redirect".to_owned(),
        RedirectFd::Variable(name) => format!("{name}: ambiguous redirect"),
    }))
}

enum DescriptorVariable<'a> {
    Scalar(&'a str),
    Indexed(&'a str, i64),
    Associative(&'a str, String),
}

impl DescriptorVariable<'_> {
    fn value(&self, state: &ShellState) -> Option<OsString> {
        match self {
            Self::Scalar(name) => state.variable(name),
            Self::Indexed(name, index) => state.array_element(name, *index),
            Self::Associative(name, key) => state.associative_array_element(name, key),
        }
    }

    fn assign(&self, state: &mut ShellState, value: &str) -> io::Result<()> {
        match self {
            Self::Scalar(name) => state.assign(name, value),
            Self::Indexed(name, index) => {
                if state.assign_array_element(name, *index, value)? {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "{name}[{index}]: bad array subscript"
                    )))
                }
            }
            Self::Associative(name, key) => {
                state.assign_associative_element(name, key, value, false)
            }
        }
    }
}

impl Streams {
    fn device_descriptors(&self, state: &ShellState) -> BTreeMap<u32, File> {
        (0..3)
            .chain(self.extra.keys().chain(state.descriptors.keys()).copied())
            .filter_map(|fd| self.duplicate(fd, "", state).ok().map(|file| (fd, file)))
            .collect()
    }

    fn terminal_descriptors(&self, state: &ShellState) -> BTreeSet<u32> {
        let mut terminals = BTreeSet::new();
        if self
            .input
            .as_ref()
            .map_or_else(|| io::stdin().is_terminal(), File::is_terminal)
        {
            terminals.insert(0);
        }
        if self
            .output
            .as_ref()
            .map_or_else(|| io::stdout().is_terminal(), File::is_terminal)
        {
            terminals.insert(1);
        }
        if self
            .errors
            .as_ref()
            .map_or_else(|| io::stderr().is_terminal(), File::is_terminal)
        {
            terminals.insert(2);
        }
        for fd in self.extra.keys().chain(state.descriptors.keys()) {
            if self.extra_file(*fd, state).is_some_and(File::is_terminal) {
                terminals.insert(*fd);
            }
        }
        terminals
    }

    fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            input: self.input.as_ref().map(File::try_clone).transpose()?,
            output: self.output.as_ref().map(File::try_clone).transpose()?,
            errors: self.errors.as_ref().map(File::try_clone).transpose()?,
            extra: self
                .extra
                .iter()
                .map(|(fd, file)| Ok((*fd, file.try_clone()?)))
                .collect::<io::Result<_>>()?,
            closed_extra: self.closed_extra.clone(),
            changed_standard: [false; 3],
            closed_standard: self.closed_standard,
            changed_extra: BTreeSet::new(),
            dynamic_descriptors: BTreeSet::new(),
        })
    }

    fn redirect_all(
        &mut self,
        redirects: Vec<Redirect>,
        session: &mut Session<'_>,
        substitution_status: &mut Option<i32>,
    ) -> io::Result<()> {
        for redirect in redirects {
            self.redirect(redirect, session, substitution_status)?;
        }
        Ok(())
    }

    fn redirect(
        &mut self,
        redirect: Redirect,
        session: &mut Session,
        substitution_status: &mut Option<i32>,
    ) -> io::Result<()> {
        match redirect {
            Redirect::File(fd, mode, words) => {
                let expand_pathnames =
                    !(session.state.posix && matches!(mode, RedirectFile::Input));
                let path = self.redirect_operand(
                    &fd,
                    words,
                    session,
                    substitution_status,
                    expand_pathnames,
                )?;
                let file = self.open(mode, &path, session)?;
                self.install_redirect(
                    fd,
                    file,
                    session,
                    substitution_status,
                    &path.to_string_lossy(),
                )?;
            }
            Redirect::AllOutput(mode, words) => {
                let path = self.redirect_operand(
                    &RedirectFd::Number(1),
                    words,
                    session,
                    substitution_status,
                    true,
                )?;
                let file = self.open(mode, &path, session)?;
                self.install(2, file.try_clone()?);
                self.install(1, file);
            }
            Redirect::HereDocument(fd, body, expand) => {
                let body = if expand {
                    let word = shell::arithmetic_word(&body)?;
                    session
                        .resolve_word(word, false, substitution_status, self)?
                        .text
                } else {
                    body
                };
                let mut file = here_document_file()?;
                file.write_all(&shell_text::bytes(&body))?;
                file.seek(SeekFrom::Start(0))?;
                self.install_redirect(fd, file, session, substitution_status, "here document")?;
            }
            Redirect::HereString(fd, word) => {
                let body = session.resolve_word(word, true, substitution_status, self)?;
                let mut file = here_document_file()?;
                file.write_all(&shell_text::bytes(&body.text))?;
                file.write_all(b"\n")?;
                file.seek(SeekFrom::Start(0))?;
                self.install_redirect(fd, file, session, substitution_status, "here string")?;
            }
            Redirect::Duplicate(fd, output, words) => {
                let label = words
                    .first()
                    .map(Word::redirection_text)
                    .unwrap_or_default();
                let operand =
                    self.redirect_operand(&fd, words, session, substitution_status, true)?;
                if operand == "-" {
                    let fd = match fd {
                        RedirectFd::Number(fd) => fd,
                        RedirectFd::Variable(name) => session
                            .descriptor_variable(&name, self, substitution_status)?
                            .value(session.state)
                            .and_then(|value| value.to_str()?.parse().ok())
                            .ok_or_else(|| {
                                io::Error::other(RedirectFailure::Located(format!(
                                    "{name}: ambiguous redirect"
                                )))
                            })?,
                    };
                    self.close(fd)?;
                    return Ok(());
                }
                let operand_text = operand.to_string_lossy();
                let moved = operand_text.ends_with('-');
                let target = operand_text.strip_suffix('-').unwrap_or(&operand_text);
                if !target.is_empty() && target.bytes().all(|byte| byte.is_ascii_digit()) {
                    let target = target.parse::<u32>().map_err(|_| {
                        io::Error::other(RedirectFailure::Located(format!(
                            "{label}: Bad file descriptor"
                        )))
                    })?;
                    let file = self.duplicate(target, &label, session.state)?;
                    self.install_redirect(fd, file, session, substitution_status, &label)?;
                    if moved {
                        self.close(target)?;
                    }
                } else if output && matches!(fd, RedirectFd::Number(1)) {
                    let file = self.open(RedirectFile::Output, &operand, session)?;
                    self.install(2, file.try_clone()?);
                    self.install(1, file);
                } else {
                    return Err(ambiguous_redirect(&fd));
                }
            }
        }
        Ok(())
    }

    fn redirect_operand(
        &self,
        fd: &RedirectFd,
        words: Vec<Word>,
        session: &mut Session<'_>,
        substitution_status: &mut Option<i32>,
        expand_pathnames: bool,
    ) -> io::Result<OsString> {
        let label = words
            .first()
            .map(Word::redirection_text)
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| match fd {
                RedirectFd::Number(_) => "ambiguous redirect".to_owned(),
                RedirectFd::Variable(name) => format!("{name}: ambiguous redirect"),
            });
        let mut paths = Vec::new();
        for word in words {
            let word = session.resolve_word(word, false, substitution_status, self)?;
            if expand_pathnames {
                paths.extend(session.expand_pathnames(word)?);
            } else {
                paths.extend(word.split().into_iter().map(|field| field.text.into()));
            }
        }
        if paths.len() != 1 {
            return Err(io::Error::other(RedirectFailure::Located(format!(
                "{label}: ambiguous redirect"
            ))));
        }
        Ok(paths.pop().unwrap())
    }

    fn open(&self, mode: RedirectFile, path: &OsStr, session: &Session<'_>) -> io::Result<File> {
        let path = shell_text::to_native(path);
        if session.state.restricted
            && matches!(
                mode,
                RedirectFile::ReadWrite
                    | RedirectFile::Output
                    | RedirectFile::Clobber
                    | RedirectFile::Append
            )
        {
            return Err(io::Error::other(RestrictedRedirectError(format!(
                "{}: restricted: cannot redirect output",
                path.to_string_lossy()
            ))));
        }
        let file = if let Some(fd) = crate::shell_devices::descriptor(&path) {
            self.duplicate(fd, &path.to_string_lossy(), session.state)
        } else if path.to_str() == Some("/dev/tty") {
            let mut options = OpenOptions::new();
            match mode {
                RedirectFile::Input => options.read(true).open("CONIN$"),
                RedirectFile::ReadWrite => options.read(true).write(true).open("CONIN$"),
                RedirectFile::Output | RedirectFile::Clobber | RedirectFile::Append => {
                    options.write(true).open("CONOUT$")
                }
            }
        } else {
            open_redirect(mode, &path, session.state.set_option_enabled("noclobber"))
        };
        file.map_err(|error| {
            let message = if cfg!(windows)
                && (error.kind() == io::ErrorKind::InvalidInput
                    || matches!(error.raw_os_error(), Some(123)))
            {
                "No such file or directory".to_owned()
            } else {
                display_launch_error(&error)
            };
            io::Error::other(RedirectFailure::Located(format!(
                "{}: {message}",
                path.to_string_lossy()
            )))
        })
    }

    fn extra_file<'a>(&'a self, fd: u32, state: &'a ShellState) -> Option<&'a File> {
        self.extra.get(&fd).or_else(|| {
            if self.closed_extra.contains(&fd) {
                None
            } else {
                state.descriptors.get(&fd)
            }
        })
    }

    fn duplicate(&self, fd: u32, label: &str, state: &ShellState) -> io::Result<File> {
        match fd {
            0 => self
                .input
                .as_ref()
                .map_or_else(clone_input, File::try_clone),
            1 => self
                .output
                .as_ref()
                .map_or_else(clone_output, File::try_clone),
            2 => self
                .errors
                .as_ref()
                .map_or_else(clone_errors, File::try_clone),
            _ => self
                .extra_file(fd, state)
                .ok_or_else(|| {
                    io::Error::other(RedirectFailure::Located(format!(
                        "{label}: Bad file descriptor"
                    )))
                })?
                .try_clone(),
        }
    }

    fn install_redirect(
        &mut self,
        fd: RedirectFd,
        file: File,
        session: &mut Session<'_>,
        substitution_status: &mut Option<i32>,
        target: &str,
    ) -> io::Result<()> {
        match fd {
            RedirectFd::Number(fd) => self.install(fd, file),
            RedirectFd::Variable(name) => {
                let limit = session.state.open_file_limit.soft.min(i32::MAX as u64) as u32;
                let fd = (10..limit)
                    .find(|fd| self.extra_file(*fd, session.state).is_none())
                    .ok_or_else(|| {
                        io::Error::other(RedirectFailure::Allocation {
                            target: target.to_owned(),
                            reason: if limit <= 10 {
                                "Invalid argument"
                            } else {
                                "Too many open files"
                            },
                        })
                    })?;
                let variable = session.descriptor_variable(&name, self, substitution_status)?;
                if let Err(error) = variable.assign(session.state, &fd.to_string()) {
                    if session.exec_context && !is_readonly_error(&error) {
                        session.runtime_diagnostic(self, &format_args!("exec: {error}"));
                    } else {
                        session.runtime_diagnostic(self, &error);
                    }
                    return Err(io::Error::other(RedirectFailure::Located(format!(
                        "{name}: cannot assign fd to variable"
                    ))));
                }
                self.closed_extra.remove(&fd);
                session.state.descriptors.insert(fd, file);
                if session.state.shopt_enabled("varredir_close") {
                    self.dynamic_descriptors.insert(fd);
                }
            }
        }
        Ok(())
    }

    fn close_dynamic_descriptors(&mut self, state: &mut ShellState) {
        for fd in std::mem::take(&mut self.dynamic_descriptors) {
            state.descriptors.remove(&fd);
            self.extra.remove(&fd);
            self.closed_extra.insert(fd);
            self.changed_extra.insert(fd);
        }
    }

    fn install(&mut self, fd: u32, file: File) {
        if fd < 3 {
            self.changed_standard[fd as usize] = true;
            self.closed_standard[fd as usize] = false;
        }
        match fd {
            0 => self.input = Some(file),
            1 => self.output = Some(file),
            2 => self.errors = Some(file),
            _ => {
                self.changed_extra.insert(fd);
                self.closed_extra.remove(&fd);
                self.extra.insert(fd, file);
            }
        }
    }

    fn error(&mut self, message: std::fmt::Arguments<'_>) {
        self.diagnostic(format_args!("wbash: {message}"));
    }

    fn diagnostic(&mut self, message: std::fmt::Arguments<'_>) {
        match &mut self.errors {
            Some(file) => {
                let _ = writeln!(file, "{message}");
            }
            None => {
                let _ = writeln!(io::stderr().lock(), "{message}");
            }
        }
    }

    fn diagnostic_text(&mut self, message: &str) {
        match &mut self.errors {
            Some(file) => {
                let _ = file.write_all(message.as_bytes());
            }
            None => {
                let _ = io::stderr().lock().write_all(message.as_bytes());
            }
        }
    }

    fn diagnostic_shared(&self, message: std::fmt::Arguments<'_>) {
        match &self.errors {
            Some(file) => {
                if let Ok(mut file) = file.try_clone() {
                    let _ = writeln!(file, "{message}");
                }
            }
            None => {
                let _ = writeln!(io::stderr().lock(), "{message}");
            }
        }
    }

    fn close(&mut self, fd: u32) -> io::Result<()> {
        if fd < 3 {
            let mode = if fd == 0 {
                RedirectFile::Input
            } else {
                RedirectFile::Output
            };
            self.install(fd, open_redirect(mode, OsStr::new("/dev/null"), false)?);
            self.closed_standard[fd as usize] = true;
        } else {
            self.changed_extra.insert(fd);
            self.extra.remove(&fd);
            self.closed_extra.insert(fd);
        }
        Ok(())
    }

    fn utility(
        self,
        utility: impl FnOnce(&[OsString], &mut dyn Read, &mut dyn Write, &mut dyn Write) -> i32,
        arguments: &[OsString],
    ) -> i32 {
        self.with_io(|file, input, output, errors, _| {
            let input = file.map_or(input, |file| file);
            utility(arguments, input, output, errors)
        })
    }

    fn utility_with_location(
        self,
        utility: impl FnOnce(&[OsString], &mut dyn Read, &mut dyn Write, &mut dyn Write) -> i32,
        arguments: &[OsString],
        location: (OsString, usize),
    ) -> i32 {
        self.with_io(|file, input, output, errors, _| {
            let input = file.map_or(input, |file| file);
            let mut captured_errors = Vec::new();
            let status = utility(arguments, input, output, &mut captured_errors);
            let native_name = shell_text::to_native(&location.0);
            let name = native_name.to_string_lossy();
            for message in captured_errors.split(|byte| *byte == b'\n') {
                if !message.is_empty() {
                    let _ = writeln!(
                        errors,
                        "{name}: line {}: {}",
                        location.1,
                        String::from_utf8_lossy(message)
                    );
                }
            }
            status
        })
    }

    fn grep(self, program: &str, arguments: &[OsString]) -> i32 {
        self.with_io(|file, input, output, errors, _| {
            let mut inherited = None;
            let file = file.or_else(|| {
                inherited = clone_input()
                    .ok()
                    .filter(|file| file.metadata().is_ok_and(|metadata| metadata.is_file()));
                inherited.as_mut()
            });
            let input = file.map_or(grep::Input::Stream(input), grep::Input::File);
            grep::grep_input(program, arguments, input, output, errors, None)
        })
    }

    fn session_builtin(
        mut self,
        program: &str,
        arguments: &[OsString],
        session: &mut Session<'_>,
    ) -> i32 {
        let terminals = if matches!(program, "test" | "[") {
            self.terminal_descriptors(session.state)
        } else {
            BTreeSet::new()
        };
        let device_descriptors = if matches!(program, "test" | "[") {
            self.device_descriptors(session.state)
        } else {
            BTreeMap::new()
        };
        let closed_extra = std::mem::take(&mut self.closed_extra);
        for (fd, file) in &session.state.descriptors {
            if !closed_extra.contains(fd)
                && let std::collections::btree_map::Entry::Vacant(entry) = self.extra.entry(*fd)
            {
                match file.try_clone() {
                    Ok(file) => {
                        entry.insert(file);
                    }
                    Err(error) => {
                        self.error(format_args!("cannot duplicate descriptor {fd}: {error}"));
                        return 1;
                    }
                }
            }
        }
        // The read builtin must consume exactly the bytes it needs: stdio
        // buffering would steal input from child processes that share the
        // shell's standard input (bash reads fd 0 unbuffered as well).
        let raw_input = if program == "read" && self.input.is_none() && !self.closed_standard[0] {
            clone_input().ok()
        } else {
            None
        };
        let closed_input = program == "read" && self.closed_standard[0];
        self.with_io(move |file, input, output, errors, extra| {
            let mut closed_reader = ClosedInput;
            let read_handle = if program == "read" {
                use std::os::windows::io::AsRawHandle;
                if closed_input {
                    None
                } else if let Some(file) = file.as_deref() {
                    Some(file.as_raw_handle() as usize)
                } else if let Some(raw) = raw_input.as_ref() {
                    Some(raw.as_raw_handle() as usize)
                } else {
                    Some(io::stdin().as_raw_handle() as usize)
                }
            } else {
                None
            };
            let input_is_terminal = program == "read"
                && file
                    .as_deref()
                    .map_or_else(|| io::stdin().is_terminal(), File::is_terminal);
            let mut raw_input = raw_input;
            let input: &mut dyn Read = if closed_input {
                &mut closed_reader
            } else {
                match file {
                    Some(file) => file,
                    None => match raw_input.as_mut() {
                        Some(raw) => raw,
                        None => input,
                    },
                }
            };
            let location = matches!(
                program,
                "alias"
                    | "unalias"
                    | "cd"
                    | "set"
                    | "declare"
                    | "local"
                    | "typeset"
                    | "readonly"
                    | "unset"
                    | "getopts"
                    | "let"
                    | "shopt"
                    | "type"
                    | "printf"
                    | "echo"
                    | "read"
                    | "kill"
                    | "jobs"
                    | "fg"
                    | "bg"
                    | "wait"
                    | "disown"
                    | "dirs"
                    | "pushd"
                    | "popd"
                    | "history"
                    | "fc"
                    | "hash"
                    | "umask"
                    | "enable"
                    | "trap"
                    | "source"
                    | "."
                    | "eval"
                    | "command"
                    | "exec"
                    | "builtin"
                    | "caller"
                    | "export"
                    | "break"
                    | "continue"
                    | "shift"
                    | "return"
                    | "logout"
            )
            .then(|| {
                session
                    .diagnostic_location()
                    .map(|(name, line)| (name.to_owned(), line))
            })
            .flatten();
            let previous = session.state.variable("BASH_XTRACEFD");
            let capture_echo_errors = program == "echo" && location.is_some();
            let mut captured_errors = Vec::new();
            let error_sink: &mut dyn Write = if capture_echo_errors {
                &mut captured_errors
            } else {
                errors
            };
            let mut child_times = session
                .group
                .as_ref()
                .and_then(|group| group.cpu_times().ok())
                .unwrap_or_default();
            for job in &session.state.background_jobs {
                if let Ok(times) = job.group.cpu_times() {
                    child_times.user = child_times.user.saturating_add(times.user);
                    child_times.system = child_times.system.saturating_add(times.system);
                }
            }
            let diagnostics = BuiltinDiagnostics {
                program,
                location: location
                    .as_ref()
                    .map(|(name, line)| (name.as_os_str(), *line)),
                errors: error_sink,
                extra,
                read_handle,
                terminals,
                device_descriptors,
                child_times,
            };
            let result =
                session
                    .state
                    .execute(arguments, input, input_is_terminal, output, diagnostics);
            session.flush_nameref_diagnostics_to(errors);
            if capture_echo_errors && let Some((name, line)) = location.as_ref() {
                let name = shell_text::to_native(name).to_string_lossy().into_owned();
                for message in captured_errors.split(|byte| *byte == b'\n') {
                    if !message.is_empty() {
                        let _ = writeln!(
                            errors,
                            "{name}: line {line}: {}",
                            String::from_utf8_lossy(message)
                        );
                    }
                }
            }
            if let Some(message) = session.update_xtrace_fd(previous, extra, &closed_extra) {
                let _ = writeln!(errors, "{message}");
            }
            match result {
                Ok(status) => status,
                Err(error) => {
                    let _ = writeln!(errors, "wbash: {error}");
                    session.fail_unbound()
                }
            }
        })
    }

    fn with_io(
        self,
        utility: impl FnOnce(
            Option<&mut File>,
            &mut dyn Read,
            &mut dyn Write,
            &mut dyn Write,
            &mut BTreeMap<u32, File>,
        ) -> i32,
    ) -> i32 {
        let input = io::stdin();
        let output = io::stdout();
        let errors = io::stderr();
        let mut input_lock = input.lock();
        let mut output_lock = output.lock();
        let mut error_lock = errors.lock();

        let mut redirected_input = self.input;
        let mut redirected_output = self.output.or_else(|| {
            (!output_lock.is_terminal())
                .then(|| clone_output().ok())
                .flatten()
        });
        let mut redirected_errors = self.errors;
        let mut extra = self.extra;
        let output = redirected_output
            .as_mut()
            .map_or(&mut output_lock as &mut dyn Write, |file| file);
        let errors = redirected_errors
            .as_mut()
            .map_or(&mut error_lock as &mut dyn Write, |file| file);
        utility(
            redirected_input.as_mut(),
            &mut input_lock,
            output,
            errors,
            &mut extra,
        )
    }
}

fn open_redirect(mode: RedirectFile, path: &OsStr, noclobber: bool) -> io::Result<File> {
    #[cfg(windows)]
    if path == OsStr::new("/dev/null") {
        let mut options = OpenOptions::new();
        return match mode {
            RedirectFile::Input => options.read(true),
            RedirectFile::ReadWrite => options.read(true).write(true),
            RedirectFile::Output | RedirectFile::Clobber | RedirectFile::Append => {
                options.write(true)
            }
        }
        .open(r"\\.\NUL");
    }
    let path = windows_path(path);
    let mut options = OpenOptions::new();
    #[cfg(windows)]
    let named_pipe = path.to_string_lossy().starts_with(r"\\.\pipe\");
    match mode {
        RedirectFile::Input => options.read(true),
        RedirectFile::ReadWrite => {
            options.read(true).write(true);
            #[cfg(windows)]
            if !named_pipe {
                options.create(true);
            }
            #[cfg(not(windows))]
            options.create(true);
            &mut options
        }
        RedirectFile::Output => {
            options.write(true);
            #[cfg(windows)]
            if named_pipe {
                return options.open(path);
            }
            options.create(true);
            if noclobber && path.exists() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "cannot overwrite existing file",
                ));
            }
            options.truncate(true);
            &mut options
        }
        RedirectFile::Clobber => {
            options.write(true);
            #[cfg(windows)]
            if !named_pipe {
                options.create(true).truncate(true);
            }
            #[cfg(not(windows))]
            options.create(true).truncate(true);
            &mut options
        }
        RedirectFile::Append => {
            #[cfg(windows)]
            if named_pipe {
                options.write(true);
            } else {
                options.append(true).create(true);
            }
            #[cfg(not(windows))]
            options.append(true).create(true);
            &mut options
        }
    };
    options.open(path)
}

#[cfg(windows)]
fn open_null_input() -> io::Result<File> {
    File::open(r"\\.\NUL")
}

#[cfg(not(windows))]
fn open_null_input() -> io::Result<File> {
    File::open("/dev/null")
}

#[cfg(windows)]
fn clone_output() -> io::Result<File> {
    use std::os::windows::io::AsHandle;
    io::stdout()
        .as_handle()
        .try_clone_to_owned()
        .map(File::from)
}

#[cfg(unix)]
fn clone_output() -> io::Result<File> {
    use std::os::fd::AsFd;
    io::stdout().as_fd().try_clone_to_owned().map(File::from)
}

#[cfg(windows)]
fn clone_errors() -> io::Result<File> {
    use std::os::windows::io::AsHandle;
    io::stderr()
        .as_handle()
        .try_clone_to_owned()
        .map(File::from)
}

#[cfg(unix)]
fn clone_errors() -> io::Result<File> {
    use std::os::fd::AsFd;
    io::stderr().as_fd().try_clone_to_owned().map(File::from)
}

#[cfg(windows)]
fn clone_input() -> io::Result<File> {
    use std::os::windows::io::AsHandle;
    io::stdin().as_handle().try_clone_to_owned().map(File::from)
}

#[cfg(unix)]
fn clone_input() -> io::Result<File> {
    use std::os::fd::AsFd;
    io::stdin().as_fd().try_clone_to_owned().map(File::from)
}

pub fn utility(
    utility: impl FnOnce(&[OsString], &mut dyn Read, &mut dyn Write, &mut dyn Write) -> i32,
    arguments: &[OsString],
) -> i32 {
    Streams::default().utility(utility, arguments)
}

pub fn grep(program: &str, arguments: &[OsString]) -> i32 {
    Streams::default().grep(program, arguments)
}

pub fn run_session_builtin_worker(
    program: &str,
    arguments: &[OsString],
    state: &mut ShellState,
) -> i32 {
    let mut session = Session::new(0, state, RunMode::Worker, 0);
    if program == "compgen" {
        return run_compgen(arguments, Streams::default(), &mut session);
    }
    if matches!(program, "mapfile" | "readarray") {
        let mut streams = Streams::default();
        return run_mapfile(program, arguments, &mut streams, &mut session)
            .wait()
            .unwrap_or(126);
    }
    Streams::default().session_builtin(program, arguments, &mut session)
}

fn completion_matches(
    spec: &crate::completion::CompletionSpec,
    word: &str,
    context: Option<(&str, &str, usize, &[String])>,
    streams: &Streams,
    session: &mut Session<'_>,
) -> (Vec<String>, BTreeSet<String>) {
    let mut matches = crate::completion::generate(session.state, spec, word);
    if let Some(words) = &spec.words {
        let source = format!("({words})");
        if let Ok(Some(elements)) = shell::array_initializer_words(
            &source,
            &crate::aliases::Aliases::default(),
            session.state.shopt_enabled("extglob"),
        ) {
            for (element, _) in elements
                .into_iter()
                .flat_map(|element| element.word.expand_array_initializer())
            {
                if let Ok(expanded) = session.resolve_word(element, false, &mut None, streams) {
                    matches.extend(
                        expanded
                            .split()
                            .into_iter()
                            .map(|field| field.text)
                            .filter(|candidate| candidate.starts_with(word)),
                    );
                }
            }
        }
    }
    if let Some(pattern) = &spec.glob {
        let mut pattern = shell::Word::literal(pattern);
        pattern.wildcards = pattern
            .text
            .char_indices()
            .filter_map(|(index, character)| matches!(character, '*' | '?' | '[').then_some(index))
            .collect();
        if let Ok(paths) = glob::expand(
            pattern,
            glob::PathnameOptions {
                locale: session.state.pattern_locale(),
                ascii_ranges: session.state.shopt_enabled("globasciiranges"),
                case_insensitive: false,
                nullglob: true,
                dotglob: false,
                failglob: false,
                extglob: session.state.shopt_enabled("extglob"),
                globstar: session.state.shopt_enabled("globstar"),
                globignore: Vec::new(),
            },
        ) {
            matches.extend(paths.into_iter().map(|path| {
                shell_text::from_native(&path)
                    .to_string_lossy()
                    .into_owned()
            }));
        }
    }
    let completion_wordbreaks = session
        .state
        .variable("COMP_WORDBREAKS")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| crate::completion::DEFAULT_COMP_WORDBREAKS.to_owned());
    let previous_options = session
        .state
        .active_completion
        .replace(spec.options.clone());
    session.state.enter_function();
    for name in [
        "COMP_LINE",
        "COMP_POINT",
        "COMP_CWORD",
        "COMP_KEY",
        "COMP_TYPE",
        "COMP_WORDBREAKS",
        "COMPREPLY",
        "COMP_WORDS",
    ] {
        session.state.completion_local(name, None);
    }
    let _ = session
        .state
        .assign("COMP_WORDBREAKS", &completion_wordbreaks);
    let (command, previous) = if let Some((command, line, point, words)) = context {
        let _ = session.state.assign("COMP_LINE", line);
        let _ = session
            .state
            .assign("COMP_POINT", &line[..point].chars().count().to_string());
        let _ = session
            .state
            .assign("COMP_CWORD", &words.len().saturating_sub(1).to_string());
        let _ = session.state.assign("COMP_KEY", "9");
        let _ = session.state.assign("COMP_TYPE", "9");
        let _ = session
            .state
            .assign_array("COMP_WORDS", words.iter().cloned().enumerate().collect());
        (
            command,
            words.iter().rev().nth(1).map_or("", String::as_str),
        )
    } else {
        ("", "")
    };
    let _ = session.state.assign_array("COMPREPLY", BTreeMap::new());
    if let Some(function) = &spec.function {
        let arguments = [command.into(), word.into(), previous.into()];
        if session.state.functions.contains_key(function) {
            if let Ok(streams) = streams.try_clone() {
                let _ = execute_prepared(
                    &function.into(),
                    &arguments,
                    Vec::new(),
                    false,
                    streams,
                    session,
                )
                .wait();
            }
        } else {
            eprintln!("wbash: {function}: completion function not found");
        }
        matches.extend(
            session
                .state
                .array_entries("COMPREPLY")
                .unwrap_or_default()
                .into_iter()
                .map(|(_, value)| value.to_string_lossy().into_owned()),
        );
    }
    if let Some(command_spec) = &spec.command {
        let scope = session.state.declaration_scope(false);
        for name in ["COMP_LINE", "COMP_POINT", "COMP_KEY", "COMP_TYPE"] {
            session.state.set_export_attribute(scope, name, true);
        }
        let source = format!(
            "{command_spec} {} {} {}",
            crate::shell::quote_reusable(command),
            crate::shell::quote_reusable(word),
            crate::shell::quote_reusable(previous)
        );
        if let Ok((output, _)) = session.substitute(&source, streams, session.status) {
            matches.extend(output.lines().map(str::to_owned));
        }
    }
    session.state.leave_function();
    let options = session.state.active_completion.take().unwrap_or_default();
    session.state.active_completion = previous_options;
    if options.contains("plusdirs") || options.contains("dirnames") && matches.is_empty() {
        matches.extend(crate::completion::file_matches(session.state, word, true));
    }
    (crate::completion::finish(spec, matches, word), options)
}

fn run_compgen(arguments: &[OsString], streams: Streams, session: &mut Session<'_>) -> i32 {
    let mut errors = Vec::new();
    let parsed = match crate::completion::parse("compgen", arguments, &mut errors) {
        Ok(parsed) => parsed,
        Err(status) => {
            return streams.utility(
                |_, _, _, output| {
                    let _ = output.write_all(&errors);
                    status
                },
                &[],
            );
        }
    };
    if parsed.names.len() > 1 {
        return streams.utility(
            |_, _, _, errors| {
                let _ = writeln!(errors, "compgen: too many arguments");
                2
            },
            &[],
        );
    }
    if arguments.is_empty() {
        return 0;
    }
    if !arguments[0].to_string_lossy().starts_with('-') {
        return 0;
    }
    let word = parsed.names.first().map_or("", String::as_str);
    let (matches, _) = completion_matches(&parsed.spec, word, None, &streams, session);
    streams.utility(
        |_, _, output, _| {
            for candidate in &matches {
                if writeln!(output, "{candidate}").is_err() {
                    return 1;
                }
            }
            i32::from(matches.is_empty())
        },
        &[],
    )
}

#[cfg(windows)]
pub(crate) fn complete_line(
    state: &mut ShellState,
    line: &str,
    cursor: usize,
    words: &[String],
) -> Option<(Vec<String>, BTreeSet<String>)> {
    if !state.shopt_enabled("progcomp") {
        return None;
    }
    let command = if words.len() > 1 {
        words.first().map(String::as_str)
    } else if line[..cursor].trim().is_empty() {
        None
    } else {
        return None;
    };
    let spec = crate::completion::lookup(&state.completion_specs, command)?.clone();
    let mut session = Session::new(0, state, RunMode::Interactive, 0);
    let word = words.last().map_or("", String::as_str);
    let context = (command.unwrap_or(""), line, cursor, words);
    Some(completion_matches(
        &spec,
        word,
        Some(context),
        &Streams::default(),
        &mut session,
    ))
}

enum StageResult {
    Child {
        process: Process,
        report_chld: bool,
    },
    #[cfg(windows)]
    Foreground(Box<crate::children::BackgroundJob>),
    Status(i32),
    CompoundStatus(i32),
}

impl StageResult {
    fn wait(self) -> Option<i32> {
        match self {
            Self::Status(status) | Self::CompoundStatus(status) => Some(status),
            #[cfg(windows)]
            Self::Foreground(_) => unreachable!(),
            Self::Child { mut process, .. } => match process.wait() {
                Ok(status) => status,
                Err(error) => {
                    eprintln!("wbash: cannot wait for child: {error}");
                    Some(1)
                }
            },
        }
    }

    fn wait_with_chld_trap(self, session: &mut Session<'_>) -> Option<i32> {
        #[cfg(windows)]
        if let Self::Foreground(job) = self {
            return Some(session.wait_foreground(*job));
        }
        let report_chld = matches!(
            &self,
            Self::Child {
                report_chld: true,
                ..
            }
        );
        let status = self.wait();
        if report_chld {
            session.record_child_completion();
        }
        status
    }
}

struct Session<'a> {
    group: Option<Group>,
    inherited_job: bool,
    abort_sequence: bool,
    unbound_status: Option<i32>,
    discard_input: bool,
    exit_requested: bool,
    function_depth: usize,
    source_depth: usize,
    return_requested: bool,
    return_propagated_from_source: bool,
    positionals_set: bool,
    loop_depth: usize,
    loop_headers: Vec<usize>,
    sequence_first_line: usize,
    command_line: usize,
    expansion_in_pipeline: bool,
    loop_jump: Option<LoopJump>,
    status: i32,
    last_command: Option<String>,
    function_failure_command: Option<String>,
    line: usize,
    mode: RunMode,
    source_file: Option<OsString>,
    worker_origin: Option<(OsString, usize, bool)>,
    state: &'a mut ShellState,
    snapshots: Vec<NamedTempFile>,
    #[cfg(not(windows))]
    process_substitution_paths: Vec<std::path::PathBuf>,
    process_substitution_pids: Vec<ProcessSubstitutionJob>,
    #[cfg(not(windows))]
    output_process_substitutions: Vec<OutputProcessSubstitution>,
    exec_streams: Streams,
    exec_redirected: bool,
    exec_generations: [u64; 3],
    exec_context: bool,
    #[cfg(windows)]
    foreground_command: Option<String>,
    xtrace_fd: Option<u32>,
    active_signals: BTreeSet<i32>,
    debug_trap_active: bool,
    return_trap_active: bool,
    return_trap_depth: Option<usize>,
}

struct LoopJump {
    remaining: usize,
    resume: bool,
}

pub struct Outcome {
    pub status: i32,
    pub exit: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    Interactive,
    CommandString,
    Script,
    Worker,
}

pub(crate) fn expand_prompt(source: &str, status: i32, state: &mut ShellState) -> String {
    if !(state.posix || state.shopt_enabled("promptvars")) {
        return source.to_owned();
    }
    let Ok(word) = shell::prompt_word(source) else {
        return source.to_owned();
    };
    let mut session = Session::new(status, state, RunMode::Worker, 0);
    session
        .resolve_word(word, true, &mut None, &Streams::default())
        .map_or_else(|_| source.to_owned(), |word| word.text)
}

impl RunMode {
    fn is_command_string(self) -> bool {
        matches!(self, Self::CommandString | Self::Worker)
    }
}

pub fn run(
    commands: Vec<Pipeline>,
    status: i32,
    state: &mut ShellState,
    mode: RunMode,
    loop_depth: usize,
) -> Outcome {
    let finished = |status| Outcome {
        status,
        exit: false,
    };
    if let Err(error) = children::attach_interrupt() {
        eprintln!("wbash: cannot handle interrupt: {error}");
        return finished(1);
    }
    let exit_trap_baseline = state.traps.get("EXIT").cloned();
    let mut session = Session::new(status, state, mode, loop_depth);
    if commands.is_empty() && children::interrupted() {
        if !session.handle_console_interrupt(None) {
            session.status = session.interrupt();
        }
    } else {
        run_sequence(commands, &mut session, None);
    }
    if mode == RunMode::CommandString || (mode == RunMode::Interactive && session.exit_requested) {
        run_exit_trap(&mut session, exit_trap_baseline.as_deref());
    }
    Outcome {
        status: session.finish(session.status),
        exit: session.exit_requested,
    }
}

pub fn run_at(
    commands: Vec<Pipeline>,
    status: i32,
    state: &mut ShellState,
    mode: RunMode,
    loop_depth: usize,
    first_line: usize,
    worker_origin: Option<(OsString, usize, bool)>,
) -> Outcome {
    let finished = |status| Outcome {
        status,
        exit: false,
    };
    if let Err(error) = children::attach_interrupt() {
        eprintln!("wbash: cannot handle interrupt: {error}");
        return finished(1);
    }
    let exit_trap_baseline = state.traps.get("EXIT").cloned();
    let mut session = Session::new(status, state, mode, loop_depth);
    session.worker_origin = worker_origin;
    if commands.is_empty() && children::interrupted() {
        if !session.handle_console_interrupt(None) {
            session.status = session.interrupt();
        }
    } else {
        run_sequence_at(commands, &mut session, None, Some(first_line));
    }
    if mode == RunMode::CommandString || (mode == RunMode::Interactive && session.exit_requested) {
        run_exit_trap(&mut session, exit_trap_baseline.as_deref());
    }
    Outcome {
        status: session.finish(session.status),
        exit: session.exit_requested,
    }
}

pub fn run_script(
    source: &str,
    status: i32,
    state: &mut ShellState,
    mode: RunMode,
    loop_depth: usize,
    source_file: Option<&OsStr>,
) -> i32 {
    if let Err(error) = children::attach_interrupt() {
        eprintln!("wbash: cannot handle interrupt: {error}");
        return 1;
    }
    let exit_trap_baseline = state.traps.get("EXIT").cloned();
    if mode == RunMode::Worker {
        state.immutable_traps = state
            .traps
            .iter()
            .filter(|(_, action)| action.is_empty())
            .map(|(signal, _)| signal.clone())
            .collect();
    }
    let mut session = Session::new(status, state, mode, loop_depth);
    session.source_file = source_file.map(shell_text::from_native);
    run_script_inputs(source, &mut session, &mut Streams::default(), None);
    run_exit_trap(&mut session, exit_trap_baseline.as_deref());
    session.finish(session.status)
}

pub(crate) fn run_script_at(
    source: &str,
    status: i32,
    state: &mut ShellState,
    mode: RunMode,
    loop_depth: usize,
    worker_origin: Option<(OsString, usize, bool)>,
) -> i32 {
    if let Err(error) = children::attach_interrupt() {
        eprintln!("wbash: cannot handle interrupt: {error}");
        return 1;
    }
    let exit_trap_baseline = state.traps.get("EXIT").cloned();
    if mode == RunMode::Worker {
        state.immutable_traps = state
            .traps
            .iter()
            .filter(|(_, action)| action.is_empty())
            .map(|(signal, _)| signal.clone())
            .collect();
    }
    let mut session = Session::new(status, state, mode, loop_depth);
    session.worker_origin = worker_origin;
    session.inherited_job = session.worker_origin.is_some();
    let mut streams = Streams::default();
    if mode == RunMode::Worker {
        streams.input = children::standard_input().ok();
    }
    run_script_inputs(source, &mut session, &mut streams, None);
    run_exit_trap(&mut session, exit_trap_baseline.as_deref());
    session.finish(session.status)
}

fn run_exit_trap(session: &mut Session<'_>, baseline: Option<&str>) {
    if session.mode == RunMode::Worker
        && session.state.traps.get("EXIT").map(String::as_str) == baseline
    {
        return;
    }
    let Some(action) = session.state.traps.get("EXIT").cloned() else {
        return;
    };
    if action.is_empty() {
        return;
    }
    let previous_status = session.status;
    let previous_exit = session.exit_requested;
    let previous_abort = session.abort_sequence;
    let previous_discard = session.discard_input;
    let previous_unbound = session.unbound_status;
    session.exit_requested = false;
    session.abort_sequence = false;
    session.discard_input = false;
    session.unbound_status = None;
    shell::set_parser_options(session.state.posix, session.state.shopt_enabled("extquote"));
    match shell::script_commands_with_extglob(&action, session.state.shopt_enabled("extglob")) {
        Ok(commands) => run_sequence(commands, session, None),
        Err(error) => eprintln!("wbash: trap: {error}"),
    }
    if !session.exit_requested {
        session.status = previous_status;
        session.exit_requested = previous_exit;
    }
    session.abort_sequence = previous_abort;
    session.discard_input = previous_discard;
    session.unbound_status = previous_unbound;
}

const STDIN_SCRIPT_BUFFER: usize = 8192;

struct StdinScript {
    file: File,
    seekable: bool,
    chunk: usize,
    eof: bool,
    carry: Vec<u8>,
}

impl StdinScript {
    fn new() -> io::Result<Self> {
        let mut file = clone_input()?;
        let seekable = stdin_is_seekable(&file) && file.stream_position().is_ok();
        let chunk = if seekable { STDIN_SCRIPT_BUFFER } else { 1 };
        Ok(Self {
            file,
            seekable,
            chunk,
            eof: false,
            carry: Vec::new(),
        })
    }

    fn read(&mut self, text: &mut String) -> io::Result<()> {
        let mut buffer = vec![0_u8; self.chunk];
        let count = self.file.read(&mut buffer)?;
        if count == 0 {
            self.eof = true;
            if !self.carry.is_empty() {
                return Err(invalid_script_utf8());
            }
            return Ok(());
        }
        self.carry.extend_from_slice(&buffer[..count]);
        match std::str::from_utf8(&self.carry) {
            Ok(decoded) => {
                text.push_str(decoded);
                self.carry.clear();
            }
            Err(error) if error.error_len().is_none() => {
                let valid = error.valid_up_to();
                let decoded = std::str::from_utf8(&self.carry[..valid])
                    .unwrap()
                    .to_owned();
                text.push_str(&decoded);
                self.carry.drain(..valid);
            }
            Err(_) => return Err(invalid_script_utf8()),
        }
        Ok(())
    }

    fn seek_to(&mut self, offset: u64) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(offset))?;
        Ok(())
    }

    fn position(&mut self) -> u64 {
        self.file.stream_position().unwrap_or(0)
    }
}

#[cfg(windows)]
fn stdin_is_seekable(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType};

    // Windows pipe handles accept SetFilePointerEx without moving the pipe
    // position, so the file type has to decide, not the seek result.
    unsafe { GetFileType(file.as_raw_handle()) == FILE_TYPE_DISK }
}

#[cfg(not(windows))]
fn stdin_is_seekable(file: &File) -> bool {
    file.metadata()
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

fn invalid_script_utf8() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "stream did not contain valid UTF-8",
    )
}

/// Run the script that standard input supplies, the way bash does when it is
/// started without a script argument and standard input is not a terminal (or
/// with -s). Script text is consumed incrementally: before a command runs, the
/// unused part of the read-ahead buffer is pushed back onto the underlying
/// file descriptor so child processes and the read builtin see the bytes that
/// follow the command, exactly like the buffered input bash uses for scripts.
pub fn run_stdin_script(state: &mut ShellState) -> i32 {
    if let Err(error) = children::attach_interrupt() {
        eprintln!("wbash: cannot handle interrupt: {error}");
        return 1;
    }
    let mut session = Session::new(0, state, RunMode::Script, 0);
    run_stdin_inputs(&mut session);
    run_exit_trap(&mut session, None);
    session.finish(session.status)
}

fn run_stdin_inputs(session: &mut Session<'_>) {
    let mut streams = Streams::default();
    let mut script = match StdinScript::new() {
        Ok(script) => script,
        Err(error) => {
            streams.error(format_args!("wbash: {error}"));
            session.status = 2;
            return;
        }
    };
    let mut pending = String::new();
    let mut pending_offset = if script.seekable {
        script.position()
    } else {
        0
    };
    let mut first_line = 1_usize;
    let no_aliases = crate::aliases::Aliases::default();
    loop {
        session.discard_input = false;
        if session.sequence_stopped() || children::interrupted() {
            return;
        }
        if pending.is_empty() {
            if script.eof {
                return;
            }
            if let Err(error) = script.read(&mut pending) {
                streams.error(format_args!("wbash: {error}"));
                session.status = 2;
                return;
            }
            continue;
        }
        shell::clear_comsub_failure_line();
        let total = pending.len();
        let parsed = {
            let mut remaining: &str = &pending;
            let aliases = if session.state.shopt_enabled("expand_aliases") {
                &session.state.aliases
            } else {
                &no_aliases
            };
            shell::set_parser_options(session.state.posix, session.state.shopt_enabled("extquote"));
            shell::next_script_input_incremental(
                &mut remaining,
                aliases,
                session.state.shopt_enabled("extglob"),
                script.eof,
            )
            .map(|input| (input, total - remaining.len()))
        };
        let Some((input, consumed)) = parsed else {
            continue;
        };
        match input {
            shell::ScriptInput::NeedMore => {
                if let Err(error) = script.read(&mut pending) {
                    streams.error(format_args!("wbash: {error}"));
                    session.status = 2;
                    return;
                }
            }
            shell::ScriptInput::Command(commands) => {
                let unit = pending[..consumed].to_owned();
                session.state.sync_history_configuration();
                let record_history = session.state.set_option_enabled("history");
                let cmdhist = session.state.shopt_enabled("cmdhist");
                let lithist = session.state.shopt_enabled("lithist");
                if let Err(error) = session.state.history.ensure_loaded() {
                    streams.error(format_args!("cannot read history: {error}"));
                }
                let (unit, history_print_only, history_expanded) =
                    match expand_history_unit(&unit, session, None, first_line, &mut streams) {
                        Some(expanded) => expanded,
                        None => {
                            session.status = 1;
                            if script.seekable {
                                pending_offset += consumed as u64;
                                pending.clear();
                            } else {
                                pending.drain(..consumed);
                            }
                            first_line += unit.matches('\n').count();
                            continue;
                        }
                    };
                let commands = if unit == pending[..consumed] {
                    commands
                } else {
                    let aliases = if session.state.shopt_enabled("expand_aliases") {
                        &session.state.aliases
                    } else {
                        &no_aliases
                    };
                    match shell::commands_with_extglob(
                        &crate::shell_text::encode(&unit),
                        aliases,
                        session.state.shopt_enabled("extglob"),
                    ) {
                        Ok(commands) => commands,
                        Err(error) => {
                            session.status = script_syntax_error(
                                error,
                                unit.trim_end_matches(['\r', '\n']),
                                first_line,
                                session,
                                &mut streams,
                                None,
                            );
                            return;
                        }
                    }
                };
                if script.seekable {
                    if let Err(error) = script.seek_to(pending_offset + consumed as u64) {
                        streams.error(format_args!("wbash: {error}"));
                        session.status = 2;
                        return;
                    }
                    pending.clear();
                    pending_offset += consumed as u64;
                } else {
                    pending.drain(..consumed);
                }
                for (line, message) in shell::heredoc_eof_warnings(&unit, first_line) {
                    streams.diagnostic(format_args!(
                        "{}: line {line}: {message}",
                        diagnostic_name(session, None)
                    ));
                }
                if history_expanded {
                    write_history_expansion(&mut streams, &unit);
                }
                let preserve_history_newline = contains_here_document(&commands);
                let pre_recorded_history = record_history
                    && !unit.trim().is_empty()
                    && starts_with_history_builtin(&commands, session.state);
                if pre_recorded_history {
                    session.state.history.record_script_command(
                        &history_record_text(&unit, false),
                        cmdhist,
                        lithist,
                    );
                }
                if !history_print_only {
                    run_sequence_at(commands, session, None, Some(first_line));
                }
                let suppress_history_record = session.state.history.take_record_suppression();
                if record_history
                    && !unit.trim().is_empty()
                    && !suppress_history_record
                    && !pre_recorded_history
                {
                    let command =
                        session.state.fc_history_command.take().unwrap_or_else(|| {
                            history_record_text(&unit, preserve_history_newline)
                        });
                    session.state.history.record_script_command(
                        &command,
                        cmdhist,
                        lithist || preserve_history_newline,
                    );
                } else if !record_history {
                    session.state.history.cancel_record_suppression();
                }
                if let Some(input) = session.exec_streams.input.as_ref()
                    && let Ok(file) = input.try_clone()
                {
                    script.file = file;
                    script.seekable = stdin_is_seekable(&script.file);
                    script.eof = false;
                    pending_offset = script.position();
                }
                first_line += unit.matches('\n').count();
                if session.sequence_stopped() || children::interrupted() {
                    return;
                }
                if script.seekable {
                    pending_offset = script.position();
                }
            }
            shell::ScriptInput::Error(error) => {
                let unread = pending.clone();
                let unit = unread[..consumed].to_owned();
                let last_line = unit.trim_end_matches(['\r', '\n']);
                let line = first_line + last_line.matches('\n').count();
                let last_line = last_line.rsplit('\n').next().unwrap_or_default();
                if error == shell::UNEXPECTED_EOF_COMSUB {
                    let name = diagnostic_name(session, None);
                    let start_line = first_line + shell::comsub_failure_line().unwrap_or(1) - 1;
                    let end_line = first_line + unit.matches('\n').count();
                    if consumed < pending.len() {
                        streams.diagnostic(format_args!(
                            "{name}: command substitution: line {start_line}: syntax error near unexpected token `)'"
                        ));
                        streams.diagnostic(format_args!(
                            "{name}: command substitution: line {start_line}: `{}`'",
                            unit.trim_end_matches(['\r', '\n'])
                        ));
                        session.status = 2;
                        first_line += unit.matches('\n').count();
                        pending = pending[consumed..].to_owned();
                        continue;
                    }
                    streams.diagnostic(format_args!(
                        "{name}: line {start_line}: unexpected EOF while looking for matching \u{60})'"
                    ));
                    streams.diagnostic(format_args!(
                        "{name}: line {end_line}: syntax error: unexpected end of file"
                    ));
                    session.status = 2;
                    return;
                }
                if shell::array_operator_token(error).is_some() && session.mode == RunMode::Script {
                    session.status =
                        script_syntax_error(error, last_line, line, session, &mut streams, None);
                } else if is_arithmetic_for_syntax_error(error) {
                    let commands = shell::script_prefix_commands(&unit);
                    run_sequence_at(commands, session, None, Some(first_line));
                    if session.sequence_stopped() && !session.discard_input {
                        return;
                    }
                    write_arithmetic_for_diagnostic(
                        &diagnostic_name(session, None),
                        line,
                        error,
                        last_line,
                    );
                    let recovery_end = loop {
                        if let Some(end) = shell::arithmetic_for_recovery_end(&pending, consumed) {
                            break end;
                        }
                        if script.eof {
                            break consumed;
                        }
                        if let Err(error) = script.read(&mut pending) {
                            streams.error(format_args!("wbash: {error}"));
                            session.status = 2;
                            return;
                        }
                    };
                    if script.seekable {
                        pending_offset += recovery_end as u64;
                    }
                    if recovery_end < pending.len() || !script.eof {
                        session.status = 2;
                    }
                    first_line += pending[..recovery_end].matches('\n').count();
                    pending = pending[recovery_end..].to_owned();
                    continue;
                } else {
                    session.status =
                        script_syntax_error(error, last_line, line, session, &mut streams, None);
                    return;
                }
                first_line += unit.matches('\n').count();
            }
        }
    }
}

fn run_script_inputs(
    source: &str,
    session: &mut Session<'_>,
    streams: &mut Streams,
    source_file: Option<&OsStr>,
) {
    let mut input = source;
    let mut first_line = 1;
    let no_aliases = crate::aliases::Aliases::default();
    let mut ran_command = false;
    while !input.is_empty() {
        session.discard_input = false;
        if session.sequence_stopped() || children::interrupted() {
            return;
        }
        let unread = input;
        let aliases = if session.state.shopt_enabled("expand_aliases") {
            &session.state.aliases
        } else {
            &no_aliases
        };
        shell::clear_comsub_failure_line();
        shell::set_parser_options(session.state.posix, session.state.shopt_enabled("extquote"));
        let parsed =
            shell::next_script_input(&mut input, aliases, session.state.shopt_enabled("extglob"))
                .unwrap();
        let unit = &unread[..unread.len() - input.len()];
        match parsed {
            Ok(commands) => {
                session.state.sync_history_configuration();
                let record_history = session.state.set_option_enabled("history");
                let cmdhist = session.state.shopt_enabled("cmdhist");
                let lithist = session.state.shopt_enabled("lithist");
                if let Err(error) = session.state.history.ensure_loaded() {
                    streams.error(format_args!("cannot read history: {error}"));
                }
                let (unit, history_print_only, history_expanded) =
                    match expand_history_unit(unit, session, source_file, first_line, streams) {
                        Some(expanded) => expanded,
                        None => {
                            session.status = 1;
                            first_line += unit.matches('\n').count();
                            continue;
                        }
                    };
                let commands = if unit == unread[..unread.len() - input.len()] {
                    commands
                } else {
                    let aliases = if session.state.shopt_enabled("expand_aliases") {
                        &session.state.aliases
                    } else {
                        &no_aliases
                    };
                    match shell::commands_with_extglob(
                        &crate::shell_text::encode(&unit),
                        aliases,
                        session.state.shopt_enabled("extglob"),
                    ) {
                        Ok(commands) => commands,
                        Err(error) => {
                            session.status = script_syntax_error(
                                error,
                                unit.trim_end_matches(['\r', '\n']),
                                first_line,
                                session,
                                streams,
                                source_file,
                            );
                            return;
                        }
                    }
                };
                for (line, message) in shell::heredoc_eof_warnings(&unit, first_line) {
                    streams.diagnostic(format_args!(
                        "{}: line {line}: {message}",
                        diagnostic_name(session, source_file)
                    ));
                }
                ran_command |= !commands.is_empty();
                if history_expanded {
                    write_history_expansion(streams, &unit);
                }
                let preserve_history_newline = contains_here_document(&commands);
                let pre_recorded_history = record_history
                    && !unit.trim().is_empty()
                    && starts_with_history_builtin(&commands, session.state);
                if pre_recorded_history {
                    session.state.history.record_script_command(
                        &history_record_text(&unit, false),
                        cmdhist,
                        lithist,
                    );
                }
                let inherited =
                    (source_file.is_some() || session.mode == RunMode::Worker).then_some(&*streams);
                if !history_print_only {
                    run_sequence_at(commands, session, inherited, Some(first_line));
                }
                let suppress_history_record = session.state.history.take_record_suppression();
                if record_history
                    && !unit.trim().is_empty()
                    && !suppress_history_record
                    && !pre_recorded_history
                {
                    let command =
                        session.state.fc_history_command.take().unwrap_or_else(|| {
                            history_record_text(&unit, preserve_history_newline)
                        });
                    session.state.history.record_script_command(
                        &command,
                        cmdhist,
                        lithist || preserve_history_newline,
                    );
                } else if !record_history {
                    session.state.history.cancel_record_suppression();
                }
            }
            Err(error) => {
                if matches!(
                    error,
                    shell::INCOMPLETE_COMPOUND_COMMAND | "expected here-document terminator"
                ) && session.mode == RunMode::Script
                {
                    let name = diagnostic_name(session, source_file);
                    for (line, message) in shell::heredoc_eof_warnings(unit, first_line) {
                        streams.diagnostic(format_args!("{name}: line {line}: {message}"));
                    }
                    let end_line = first_line + unit.matches('\n').count();
                    streams.diagnostic(format_args!(
                        "{name}: line {end_line}: syntax error: unexpected end of file"
                    ));
                    session.status = 2;
                    return;
                }
                if error == "unterminated variable expansion" {
                    let name = diagnostic_name(session, source_file);
                    let start_line =
                        first_line + unit.trim_end_matches(['\r', '\n']).matches('\n').count();
                    streams.diagnostic(format_args!(
                        "{name}: line {start_line}: unexpected EOF while looking for matching \u{60}}}'"
                    ));
                    streams.diagnostic(format_args!(
                        "{name}: line {}: syntax error: unexpected end of file",
                        start_line + 1
                    ));
                    session.status = 2;
                    return;
                }
                if error == shell::UNEXPECTED_EOF_COMSUB {
                    let name = diagnostic_name(session, source_file);
                    let start_line = first_line + shell::comsub_failure_line().unwrap_or(1) - 1;
                    let end_line = first_line + unit.matches('\n').count();
                    if !input.is_empty() {
                        streams.diagnostic(format_args!(
                            "{name}: command substitution: line {start_line}: syntax error near unexpected token `)'"
                        ));
                        streams.diagnostic(format_args!(
                            "{name}: command substitution: line {start_line}: `{}`'",
                            unit.trim_end_matches(['\r', '\n'])
                        ));
                        session.status = 2;
                        first_line += unit.matches('\n').count();
                        continue;
                    }
                    streams.diagnostic(format_args!(
                        "{name}: line {start_line}: unexpected EOF while looking for matching \u{60})'"
                    ));
                    streams.diagnostic(format_args!(
                        "{name}: line {end_line}: syntax error: unexpected end of file"
                    ));
                    session.status = 2;
                    return;
                }
                let last_line = unit.trim_end_matches(['\r', '\n']);
                let line = first_line + last_line.matches('\n').count();
                let last_line = last_line.rsplit('\n').next().unwrap_or_default();
                if shell::array_operator_token(error).is_some() && session.mode == RunMode::Script {
                    session.status =
                        script_syntax_error(error, last_line, line, session, streams, source_file);
                } else if source_file.is_none() && is_arithmetic_for_syntax_error(error) {
                    let commands = shell::script_prefix_commands(unit);
                    run_sequence_at(commands, session, None, Some(first_line));
                    if session.sequence_stopped() && !session.discard_input {
                        return;
                    }
                    if session.mode.is_command_string() {
                        eprintln!("wbash: -c: syntax error: {error}");
                    } else {
                        write_arithmetic_for_diagnostic(
                            shell_text::to_native(&session.state.invocation.name)
                                .to_string_lossy()
                                .as_ref(),
                            line,
                            error,
                            last_line,
                        );
                    }
                    if let Some(recovery_end) =
                        shell::arithmetic_for_recovery_end(unread, unit.len())
                    {
                        input = &unread[recovery_end..];
                    }
                    if !input.is_empty() && session.mode == RunMode::Script {
                        session.status = 2;
                    }
                } else {
                    let syntax_line = if error == "maximum here-document count exceeded" {
                        first_line
                    } else {
                        line
                    };
                    session.status = script_syntax_error(
                        error,
                        last_line,
                        syntax_line,
                        session,
                        streams,
                        source_file,
                    );
                    return;
                }
            }
        }
        first_line += unread[..unread.len() - input.len()].matches('\n').count();
    }
    if source_file.is_some() && !ran_command {
        session.status = 0;
    }
}

fn script_syntax_error(
    error: &str,
    text: &str,
    line: usize,
    session: &Session<'_>,
    streams: &mut Streams,
    source_file: Option<&OsStr>,
) -> i32 {
    let line = if error == "maximum here-document count exceeded" {
        line.saturating_sub(text.matches('\n').count())
    } else {
        line
    };
    let array_operator = shell::array_operator_token(error);
    let unexpected_token = match error {
        shell::UNEXPECTED_LEFT_PAREN => Some("("),
        shell::UNEXPECTED_RIGHT_PAREN => Some(")"),
        _ => array_operator,
    };
    if let Some(token) = unexpected_token {
        let location = if let Some(file) = source_file {
            format!(
                "{}: line {line}",
                shell_text::to_native(file).to_string_lossy()
            )
        } else if session.mode.is_command_string() {
            format!("wbash: -c: line {}", line - 1)
        } else {
            format!(
                "{}: line {line}",
                shell_text::to_native(&session.state.invocation.name).to_string_lossy()
            )
        };
        streams.diagnostic(format_args!(
            "{location}: syntax error near unexpected token `{token}'"
        ));
        streams.diagnostic(format_args!("{location}: `{text}'"));
        return if array_operator.is_none()
            && source_file.is_none()
            && session.mode == RunMode::Script
        {
            2
        } else {
            1
        };
    }
    if let Some(file) = source_file {
        streams.error(format_args!("source: {}: {error}", file.to_string_lossy()));
        return 1;
    }
    if session.mode.is_command_string() {
        streams.error(format_args!("-c: {error}"));
        return if matches!(
            error,
            shell::MISSING_PIPELINE_COMMAND
                | shell::INCOMPLETE_COMPOUND_COMMAND
                | shell::MISSING_FOR_DO
                | shell::EMPTY_LOOP_BODY
                | shell::INVALID_CASE
        ) {
            1
        } else {
            2
        };
    }
    if session.mode == RunMode::Script {
        streams.diagnostic(format_args!(
            "{}: line {line}: {error}",
            shell_text::to_native(&session.state.invocation.name).to_string_lossy()
        ));
        return 2;
    }
    streams.error(format_args!(
        "{}: {error}",
        shell_text::to_native(&session.state.invocation.name).to_string_lossy()
    ));
    if matches!(
        error,
        shell::INCOMPLETE_COMPOUND_COMMAND | shell::MISSING_FOR_DO
    ) {
        1
    } else {
        2
    }
}

fn diagnostic_name(session: &Session<'_>, source_file: Option<&OsStr>) -> String {
    match source_file {
        Some(file) => shell_text::to_native(file).to_string_lossy().into_owned(),
        None => shell_text::to_native(&session.state.invocation.name)
            .to_string_lossy()
            .into_owned(),
    }
}

fn expand_history_unit(
    unit: &str,
    session: &mut Session<'_>,
    source_file: Option<&OsStr>,
    first_line: usize,
    streams: &mut Streams,
) -> Option<(String, bool, bool)> {
    if !session.state.set_option_enabled("histexpand") {
        return Some((unit.to_owned(), false, false));
    }
    match session
        .state
        .history
        .expand_command_with_posix(unit, session.state.posix)
    {
        Ok(expansion) => Some((expansion.command, expansion.print_only, expansion.expanded)),
        Err(event) => {
            let name = diagnostic_name(session, source_file);
            streams.diagnostic(format_args!(
                "{name}: line {first_line}: {event}: {}",
                if event == "!'" {
                    "event not found"
                } else {
                    "history expansion failed"
                }
            ));
            None
        }
    }
}

fn write_history_expansion(streams: &mut Streams, command: &str) {
    let command = command.trim_end_matches(['\r', '\n']);
    match streams.output.as_mut() {
        Some(output) => {
            let _ = writeln!(output, "{command}");
        }
        None => {
            let _ = writeln!(io::stdout().lock(), "{command}");
        }
    }
}

fn is_arithmetic_for_syntax_error(error: &str) -> bool {
    matches!(
        error,
        "arithmetic for loop requires three expressions"
            | "arithmetic for loop accepts exactly three expressions"
    )
}

fn write_arithmetic_for_diagnostic(name: &str, line: usize, error: &str, source: &str) {
    let header = source
        .find("((")
        .and_then(|start| source.rfind("))").map(|end| &source[start..end + 2]))
        .unwrap_or("(( ))");
    if error == "arithmetic for loop requires three expressions" {
        eprintln!("{name}: line {line}: syntax error: arithmetic expression required");
    } else {
        eprintln!("{name}: line {line}: syntax error: `;' unexpected");
    }
    eprintln!("{name}: line {line}: syntax error: `{header}'");
}

fn run_sequence(commands: Vec<Pipeline>, session: &mut Session<'_>, inherited: Option<&Streams>) {
    run_sequence_at(
        commands,
        session,
        inherited,
        inherited.is_none().then_some(1),
    );
}

fn starts_with_history_builtin(commands: &[Pipeline], state: &ShellState) -> bool {
    let Some(stage) = commands
        .first()
        .and_then(|pipeline| pipeline.stages.first())
    else {
        return false;
    };
    let prefix = stage
        .words
        .iter()
        .take_while(|word| word.is_assignment())
        .count();
    stage
        .words
        .get(prefix)
        .is_some_and(|word| word.text == "history" && !state.functions.contains_key("history"))
}

fn contains_here_document(commands: &[Pipeline]) -> bool {
    commands.iter().any(|pipeline| {
        pipeline.stages.iter().any(|stage| {
            stage
                .redirects
                .iter()
                .any(|redirect| matches!(redirect, Redirect::HereDocument(..)))
        })
    })
}

fn history_record_text(unit: &str, preserve_trailing_newline: bool) -> String {
    let trimmed = unit.trim_end();
    if preserve_trailing_newline && !trimmed.is_empty() {
        format!("{trimmed}\n")
    } else {
        trimmed.to_owned()
    }
}

fn run_sequence_at(
    commands: Vec<Pipeline>,
    session: &mut Session<'_>,
    inherited: Option<&Streams>,
    first_line: Option<usize>,
) {
    run_sequence_at_impl(commands, session, inherited, first_line, true);
}

fn run_sequence_at_nested(
    commands: Vec<Pipeline>,
    session: &mut Session<'_>,
    inherited: Option<&Streams>,
    first_line: Option<usize>,
) {
    run_sequence_at_impl(commands, session, inherited, first_line, false);
}

fn run_sequence_at_impl(
    commands: Vec<Pipeline>,
    session: &mut Session<'_>,
    inherited: Option<&Streams>,
    first_line: Option<usize>,
    reset_discard: bool,
) {
    let mut previous_input_end = false;
    let mut commands = commands.into_iter().peekable();
    while let Some(Pipeline {
        condition,
        stages,
        input_end,
        inverted,
        background,
        source,
    }) = commands.next()
    {
        if children::interrupted() && !session.handle_console_interrupt(inherited) {
            session.status = session.interrupt();
            return;
        }
        if let Some(first_line) = first_line {
            session.sequence_first_line = first_line;
            if reset_discard && previous_input_end && session.loop_depth == 0 {
                session.discard_input = false;
            }
            previous_input_end = input_end;
            if session.discard_input {
                continue;
            }
            if let Some(stage) = stages.last() {
                session.line = first_line + stage.line - 1;
            }
        }
        if session.sequence_stopped() {
            return;
        }
        match condition {
            Condition::OnSuccess if session.status != 0 => continue,
            Condition::OnFailure if session.status == 0 => continue,
            _ => {}
        }
        let debug_command = stages
            .iter()
            .filter_map(|stage| stage.source.as_deref())
            .map(str::trim)
            .filter(|source| !source.is_empty())
            .collect::<Vec<_>>()
            .join(" | ");
        let function_definition = stages.iter().any(|stage| {
            stage.compound.as_ref().is_some_and(|compound| {
                matches!(compound, shell::CompoundCommand::FunctionDefinition { .. })
            })
        });
        let arithmetic_for = stages.iter().any(|stage| {
            stage.compound.as_ref().is_some_and(|compound| {
                matches!(compound, shell::CompoundCommand::ArithmeticFor(..))
            })
        });
        let saved_line = session.line;
        if let Some(stage) = stages.last()
            && let Some(first_line) = first_line
        {
            session.line = first_line + stage.start_line.max(1) - 1;
        }
        let command_line = session.line;
        session.command_line = command_line;
        if let Some(header_line) = stages.iter().find_map(|stage| {
            stage.compound.as_ref().and_then(|compound| match compound {
                shell::CompoundCommand::ArithmeticFor(compound) => Some(compound.header_line),
                _ => None,
            })
        }) {
            session.line = session
                .sequence_first_line
                .saturating_add(header_line)
                .saturating_sub(1);
        }
        let compound_debug = stages.iter().any(|stage| {
            stage.compound.as_ref().is_some_and(|compound| {
                matches!(
                    compound,
                    shell::CompoundCommand::Group(_)
                        | shell::CompoundCommand::Subshell { .. }
                        | shell::CompoundCommand::Case(_)
                )
            })
        });
        if stages.len() == 1
            && !debug_command.is_empty()
            && !function_definition
            && !arithmetic_for
            && !compound_debug
            && !stages.iter().any(|stage| {
                stage.compound.as_ref().is_some_and(|compound| {
                    matches!(
                        compound,
                        shell::CompoundCommand::If(_)
                            | shell::CompoundCommand::For(_)
                            | shell::CompoundCommand::While(_)
                    )
                })
            })
            && session.run_debug_trap(&debug_command, inherited)
        {
            session.line = saved_line;
            continue;
        }
        session.line = saved_line;
        if session.sequence_stopped() {
            return;
        }
        let result = if background {
            match source
                .as_deref()
                .ok_or_else(|| io::Error::other("background command source is missing"))
                .and_then(|source| session.start_background(source, inherited))
            {
                Ok(()) => {
                    #[cfg(windows)]
                    if let Err(error) = session.watch_background_child() {
                        eprintln!("wbash: cannot monitor background job: {error}");
                    }
                    Some(0)
                }
                Err(error) => {
                    eprintln!("wbash: cannot start background job: {error}");
                    Some(1)
                }
            }
        } else {
            let tested = inverted
                || commands
                    .peek()
                    .is_some_and(|next| !matches!(next.condition, Condition::Always));
            session.with_errexit_ignored(tested, |session| {
                run_pipeline(stages, inverted, session, inherited)
            })
        };
        if children::interrupted() && session.handle_console_interrupt(inherited) {
            continue;
        }
        if let Some(result) = result {
            session.status = if let Some(status) = session.unbound_status {
                status
            } else if inverted && !session.exit_requested && !session.return_requested {
                i32::from(result == 0)
            } else {
                result
            };
            session.dispatch_signals(inherited);
        } else {
            session.status = session.interrupt();
            return;
        }
    }
}

fn run_if(compound: IfCommand, streams: &Streams, session: &mut Session<'_>) -> i32 {
    let sequence_first_line = session
        .command_line
        .saturating_sub(compound.start_line)
        .saturating_add(1);
    for (index, (condition, body)) in compound.branches.into_iter().enumerate() {
        session.line = session.command_line;
        session.with_errexit_ignored(true, |session| {
            run_sequence(condition, session, Some(streams));
        });
        if session.sequence_stopped() || children::interrupted() {
            return session.status;
        }
        if session.status == 0 {
            let first_line = compound
                .branch_line_starts
                .get(index)
                .map_or(sequence_first_line, |line| {
                    sequence_first_line + line.saturating_sub(1)
                });
            run_sequence_at_nested(body, session, Some(streams), Some(first_line));
            return session.status;
        }
    }
    if let Some(fallback) = compound.fallback {
        let first_line = compound
            .fallback_line_start
            .map_or(sequence_first_line, |line| {
                sequence_first_line + line.saturating_sub(1)
            });
        run_sequence_at_nested(fallback, session, Some(streams), Some(first_line));
        session.status
    } else {
        0
    }
}

fn run_conditional(
    compound: ConditionalCommand,
    streams: &mut Streams,
    session: &mut Session<'_>,
) -> i32 {
    if validate_conditional(&compound.tokens).is_err() {
        streams.error(format_args!("conditional expression expected"));
        return 2;
    }
    match evaluate_conditional_or(&compound.tokens, streams, session) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(error)
            if error
                .get_ref()
                .is_some_and(|source| source.is::<InvalidConditionalRegex>()) =>
        {
            2
        }
        Err(error) => {
            streams.error(format_args!("{error}"));
            2
        }
    }
}

fn validate_conditional(tokens: &[ConditionalToken]) -> Result<(), ()> {
    if tokens.is_empty() {
        return Err(());
    }
    let mut start = 0;
    while start < tokens.len() {
        let end = tokens[start..]
            .iter()
            .position(|token| matches!(token, ConditionalToken::Or))
            .map_or(tokens.len(), |index| start + index);
        if end == start {
            return Err(());
        }
        let mut and_start = start;
        while and_start < end {
            let and_end = tokens[and_start..end]
                .iter()
                .position(|token| matches!(token, ConditionalToken::And))
                .map_or(end, |index| and_start + index);
            if and_end == and_start {
                return Err(());
            }
            let mut term_start = and_start;
            while matches!(tokens.get(term_start), Some(ConditionalToken::Not)) {
                term_start += 1;
            }
            let terms = tokens[term_start..and_end]
                .iter()
                .filter(|token| {
                    matches!(
                        token,
                        ConditionalToken::Word(_)
                            | ConditionalToken::Less
                            | ConditionalToken::Greater
                            | ConditionalToken::Group(_)
                    )
                })
                .count();
            if terms == 0 || terms > 3 {
                return Err(());
            }
            for token in &tokens[term_start..and_end] {
                if let ConditionalToken::Group(tokens) = token {
                    validate_conditional(tokens)?;
                }
            }
            and_start = and_end + 1;
        }
        start = end + 1;
    }
    if matches!(
        tokens.last(),
        Some(ConditionalToken::And | ConditionalToken::Or)
    ) {
        Err(())
    } else {
        Ok(())
    }
}

fn evaluate_conditional_or(
    tokens: &[ConditionalToken],
    streams: &Streams,
    session: &mut Session<'_>,
) -> io::Result<bool> {
    let mut start = 0;
    let mut result = false;
    while start < tokens.len() {
        let end = tokens[start..]
            .iter()
            .position(|token| matches!(token, ConditionalToken::Or))
            .map_or(tokens.len(), |index| start + index);
        if !result {
            result = evaluate_conditional_and(&tokens[start..end], streams, session)?;
        }
        start = end + 1;
    }
    Ok(result)
}

fn evaluate_conditional_and(
    tokens: &[ConditionalToken],
    streams: &Streams,
    session: &mut Session<'_>,
) -> io::Result<bool> {
    let mut start = 0;
    let mut result = true;
    while start < tokens.len() {
        let end = tokens[start..]
            .iter()
            .position(|token| matches!(token, ConditionalToken::And))
            .map_or(tokens.len(), |index| start + index);
        if result {
            result = evaluate_conditional_term(&tokens[start..end], streams, session)?;
        }
        start = end + 1;
    }
    Ok(result)
}

fn evaluate_conditional_term(
    tokens: &[ConditionalToken],
    streams: &Streams,
    session: &mut Session<'_>,
) -> io::Result<bool> {
    let mut negate = false;
    let mut start = 0;
    while matches!(tokens.get(start), Some(ConditionalToken::Not)) {
        negate = !negate;
        start += 1;
    }
    let operands = &tokens[start..];
    let inversion = if negate { "! " } else { "" };
    if let [ConditionalToken::Group(tokens)] = operands {
        return Ok(evaluate_conditional_or(tokens, streams, session)? ^ negate);
    }
    if let [
        ConditionalToken::Word(operator),
        ConditionalToken::Word(parameter),
    ] = operands
        && operator.text == "-v"
    {
        let mut substitution_status = None;
        let parameter = session
            .resolve_word(parameter.clone(), false, &mut substitution_status, streams)?
            .join_conditional_fields();
        session.trace(
            streams,
            format_args!(
                "[[ {inversion}-v {} ]]",
                conditional_trace_operand(&parameter.text)
            ),
        );
        let matched = conditional_parameter_is_set(session, &parameter.text);
        return Ok(matched ^ negate);
    }
    let resolved = if operands.len() == 3 {
        let ConditionalToken::Word(left) = &operands[0] else {
            return Err(io::Error::other("conditional expression expected"));
        };
        let ConditionalToken::Word(right) = &operands[2] else {
            return Err(io::Error::other("conditional expression expected"));
        };
        let mut substitution_status = None;
        let left = session
            .resolve_word(left.clone(), false, &mut substitution_status, streams)?
            .join_conditional_fields();
        let right_pattern = session
            .resolve_word(right.clone(), false, &mut substitution_status, streams)?
            .join_conditional_fields();
        let operator = match &operands[1] {
            ConditionalToken::Word(word) => word.text.as_str(),
            ConditionalToken::Less => "<",
            ConditionalToken::Greater => ">",
            _ => return Err(io::Error::other("conditional expression expected")),
        };
        if session.state.set_option_enabled("xtrace") {
            let mut pattern = String::new();
            for (position, character) in right_pattern.text.char_indices() {
                if matches!(operator, "=" | "==" | "!=" | "=~")
                    && right_pattern.pattern_literals.contains(&position)
                {
                    pattern.push('\\');
                }
                pattern.push(character);
            }
            session.trace(
                streams,
                format_args!(
                    "[[ {inversion}{} {operator} {} ]]",
                    conditional_trace_operand(&left.text),
                    conditional_trace_operand(&pattern)
                ),
            );
        }
        if matches!(operator, "=" | "==" | "!=") {
            let locale = session.pattern_locale();
            let matched = if session.state.shopt_enabled("nocasematch") {
                glob::matches_word_case_insensitive(
                    &right_pattern,
                    &left.text,
                    locale,
                    true,
                    session.state.shopt_enabled("globasciiranges"),
                )
            } else {
                glob::matches_word(
                    &right_pattern,
                    &left.text,
                    locale,
                    true,
                    session.state.shopt_enabled("globasciiranges"),
                )
            };
            return Ok(matched ^ (operator == "!=") ^ negate);
        }
        if operator == "=~" {
            let pattern = conditional_regex_pattern(&right_pattern);
            let mut builder = fancy_regex::RegexBuilder::new(&pattern);
            builder
                .case_insensitive(session.state.shopt_enabled("nocasematch"))
                .leftmost_longest(true);
            let regex = builder
                .build()
                .map_err(|_| io::Error::other(InvalidConditionalRegex))?;
            let captures = regex.captures(&left.text).map_err(io::Error::other)?;
            let matched = captures.is_some();
            let values = captures
                .as_ref()
                .map(|captures| {
                    (0..captures.len())
                        .map(|index| {
                            (
                                index,
                                captures
                                    .get(index)
                                    .map_or("", |value| value.as_str())
                                    .to_owned(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            session.state.assign_array("BASH_REMATCH", values)?;
            return Ok(matched ^ negate);
        }
        if matches!(operator, "-eq" | "-ne" | "-gt" | "-ge" | "-lt" | "-le") {
            let left_value = crate::shell_arithmetic::evaluate(&left.text, session.state);
            let right_value = left_value
                .as_ref()
                .ok()
                .map(|_| crate::shell_arithmetic::evaluate(&right_pattern.text, session.state));
            let values = match (left_value, right_value) {
                (Ok(left), Some(Ok(right))) => (left, right),
                (Err(error), _) | (_, Some(Err(error))) => {
                    session.runtime_diagnostic_shared(streams, &format_args!("[[: {error}"));
                    return Ok(false);
                }
                _ => unreachable!(),
            };
            let matched = match operator {
                "-eq" => values.0 == values.1,
                "-ne" => values.0 != values.1,
                "-gt" => values.0 > values.1,
                "-ge" => values.0 >= values.1,
                "-lt" => values.0 < values.1,
                "-le" => values.0 <= values.1,
                _ => unreachable!(),
            };
            return Ok(matched ^ negate);
        }
        vec![
            OsString::from(left.text),
            OsString::from(operator),
            OsString::from(right_pattern.text),
        ]
    } else {
        let mut resolved = Vec::with_capacity(operands.len());
        let mut substitution_status = None;
        for operand in operands {
            match operand {
                ConditionalToken::Word(word) => resolved.push(OsString::from(
                    session
                        .resolve_word(word.clone(), false, &mut substitution_status, streams)?
                        .join_conditional_fields()
                        .text,
                )),
                ConditionalToken::Less => resolved.push("<".into()),
                ConditionalToken::Greater => resolved.push(">".into()),
                ConditionalToken::Group(_) => {
                    return Err(io::Error::other("conditional expression expected"));
                }
                _ => return Err(io::Error::other("conditional expression expected")),
            }
        }
        if session.state.set_option_enabled("xtrace") {
            let operands = resolved
                .iter()
                .map(|operand| conditional_trace_operand(operand.to_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(" ");
            let unary = if resolved.len() == 1 { "-n " } else { "" };
            session.trace(streams, format_args!("[[ {inversion}{unary}{operands} ]]"));
        }
        resolved
    };
    let resolved = resolved
        .iter()
        .map(|argument| shell_text::to_native(argument).into_owned())
        .collect::<Vec<_>>();
    let terminals = streams.terminal_descriptors(session.state);
    let descriptors = streams.device_descriptors(session.state);
    let matched = crate::shell_builtins::evaluate_conditional_test(
        &resolved,
        session.state,
        &terminals,
        &descriptors,
    )
    .map_err(io::Error::other)?;
    Ok(matched ^ negate)
}

fn conditional_regex_pattern(word: &Word) -> String {
    let mut pattern = String::new();
    let mut bracket = false;
    let mut bracket_element = None;
    let mut characters = word.text.char_indices().peekable();
    while let Some((position, character)) = characters.next() {
        let quoted = word.pattern_literals.binary_search(&position).is_ok();
        if bracket {
            if character == '\\' {
                pattern.push('\\');
            }
            pattern.push(character);
            if let Some(element) = bracket_element {
                if character == element && characters.peek().is_some_and(|(_, next)| *next == ']') {
                    bracket_element = None;
                }
            } else if !quoted && character == '[' {
                bracket_element = characters
                    .peek()
                    .map(|(_, next)| *next)
                    .filter(|next| matches!(next, ':' | '.' | '='));
            } else if !quoted && character == ']' {
                bracket = false;
            }
        } else if quoted {
            pattern.push_str(&fancy_regex::escape(&character.to_string()));
        } else {
            pattern.push(character);
            bracket = character == '[';
        }
    }
    conditional_collating_elements(&pattern)
}

fn conditional_collating_elements(pattern: &str) -> String {
    let mut result = String::with_capacity(pattern.len());
    let mut characters = pattern.char_indices().peekable();
    let mut bracket = false;
    while let Some((position, character)) = characters.next() {
        if character == '\\' {
            if let Some((_, escaped)) = characters.next() {
                if !escaped.is_ascii_alphanumeric()
                    || matches!(escaped, 'b' | 'B' | 'w' | 'W' | 's' | 'S')
                {
                    result.push(character);
                }
                result.push(escaped);
            }
            continue;
        }
        if bracket
            && character == '['
            && let Some(kind @ ('.' | '=')) = characters.peek().map(|(_, next)| *next)
            && let Some(end) = pattern[position + 2..].find(&format!("{kind}]"))
        {
            let start = position + 2;
            let end = start + end;
            let mut element = pattern[start..end].chars();
            if let Some(value) = element.next()
                && element.next().is_none()
            {
                if matches!(value, '[' | ']' | '-' | '^' | '\\') {
                    result.push('\\');
                }
                result.push(value);
                while characters
                    .peek()
                    .is_some_and(|(offset, _)| *offset < end + 2)
                {
                    characters.next();
                }
                continue;
            }
        }
        if character == '[' && !bracket {
            bracket = true;
        } else if character == ']' {
            bracket = false;
        }
        result.push(character);
    }
    result
}

fn conditional_trace_operand(operand: &str) -> &str {
    if operand.is_empty() { "''" } else { operand }
}

fn conditional_parameter_is_set(session: &Session<'_>, parameter: &str) -> bool {
    match parameter {
        "#" | "?" | "$" | "0" => true,
        "!" => session.state.last_background_pid.is_some(),
        _ if parameter.bytes().all(|byte| byte.is_ascii_digit()) => parameter
            .parse::<usize>()
            .is_ok_and(|index| index == 0 || index <= session.state.invocation.arguments.len()),
        "@" | "*" => !session.state.invocation.arguments.is_empty(),
        _ => session.state.variable_is_set(parameter),
    }
}

fn run_case(compound: CaseCommand, streams: &mut Streams, session: &mut Session<'_>) -> i32 {
    let sequence_first_line = session
        .command_line
        .saturating_sub(compound.start_line)
        .saturating_add(1);
    let debug_command = format!("case {} in ", compound.subject_source);
    let saved_line = session.line;
    session.line = sequence_first_line;
    if session.run_debug_trap(&debug_command, Some(streams)) {
        session.line = saved_line;
        return session.status;
    }
    session.line = saved_line;
    let result = (|| -> io::Result<i32> {
        session.trace(streams, format_args!("case {} in", compound.subject_source));
        let subject = session.resolve_case_word(compound.subject, streams)?;
        let mut fall_through = false;
        let mut status = 0;
        for (index, clause) in compound.clauses.into_iter().enumerate() {
            let mut matched = fall_through;
            if !matched {
                for pattern in clause.patterns {
                    let pattern = session.resolve_case_word(pattern, streams)?;
                    let pattern_matches = if session.state.shopt_enabled("nocasematch") {
                        glob::matches_word_case_insensitive(
                            &pattern,
                            &subject.text,
                            session.pattern_locale(),
                            session.state.shopt_enabled("extglob"),
                            session.state.shopt_enabled("globasciiranges"),
                        )
                    } else {
                        glob::matches_word(
                            &pattern,
                            &subject.text,
                            session.pattern_locale(),
                            session.state.shopt_enabled("extglob"),
                            session.state.shopt_enabled("globasciiranges"),
                        )
                    };
                    if pattern_matches {
                        matched = true;
                        break;
                    }
                }
            }
            if !matched {
                continue;
            }
            status = if clause.commands.is_empty() {
                0
            } else {
                let first_line = compound
                    .clause_line_starts
                    .get(index)
                    .map_or(sequence_first_line, |line| {
                        sequence_first_line + line.saturating_sub(1)
                    });
                run_sequence_at_nested(clause.commands, session, Some(streams), Some(first_line));
                session.status
            };
            if session.sequence_stopped()
                || children::interrupted()
                || matches!(clause.terminator, CaseTerminator::Stop)
            {
                break;
            }
            fall_through = matches!(clause.terminator, CaseTerminator::FallThrough);
        }
        Ok(status)
    })();
    match result {
        Ok(status) => status,
        Err(error)
            if UnboundParameter::is(&error)
                || crate::shell_arithmetic::ArithmeticSyntaxError::is(&error) =>
        {
            session.expansion_error(streams, &error)
        }
        Err(error) => {
            if is_readonly_error(&error) {
                session.runtime_diagnostic(streams, &error);
            } else {
                streams.error(format_args!("case: {error}"));
            }
            1
        }
    }
}

fn run_for(compound: ForCommand, streams: &mut Streams, session: &mut Session<'_>) -> i32 {
    if !compound.variable_valid {
        let message = format!("`{}': not a valid identifier", compound.variable);
        session.runtime_diagnostic(streams, &message);
        return 1;
    }
    let values = if let Some(words) = compound.words {
        let mut values = Vec::new();
        for word in words {
            let mut substitution_status = None;
            let resolved =
                match session.resolve_word(word, false, &mut substitution_status, streams) {
                    Ok(resolved) => resolved,
                    Err(error) => return session.expansion_error(streams, &error),
                };
            match session.expand_pathnames(resolved) {
                Ok(paths) => values.extend(paths),
                Err(error) => {
                    streams.error(format_args!("{error}"));
                    return 1;
                }
            }
        }
        values
    } else {
        session.state.invocation.arguments.to_vec()
    };

    if values.is_empty() {
        return 0;
    }

    let mut status = 0;
    let header_line = session.command_line;
    session.loop_headers.push(
        session
            .sequence_first_line
            .saturating_add(compound.header_line)
            .saturating_sub(2),
    );
    let body_line = session.line.saturating_sub(compound.line_offset);
    for value in values {
        let control_outer_line = session.line;
        session.line = header_line;
        let stopped = session.run_debug_trap(&compound.debug_command, Some(streams));
        session.line = control_outer_line;
        if stopped {
            status = session.status;
            break;
        }
        session.trace(
            streams,
            format_args!("for {} in {}", compound.variable, compound.trace_words),
        );
        let Some(value) = value.to_str() else {
            streams.error(format_args!(
                "for: positional word for '{}' is not valid Unicode",
                compound.variable
            ));
            status = 1;
            break;
        };
        if let Err(error) = session.state.assign_for_variable(&compound.variable, value) {
            session.runtime_diagnostic(streams, &error);
            if session.state.posix {
                session.abort_sequence = true;
            }
            session.loop_headers.pop();
            return 1;
        }
        run_sequence_at_nested(
            compound.body.clone(),
            session,
            Some(streams),
            Some(body_line),
        );
        status = session.status;
        if session.discard_input {
            session.discard_input = false;
            break;
        }
        if session.loop_should_stop() {
            break;
        }
    }
    session.loop_headers.pop();
    status
}

fn run_select(compound: SelectCommand, streams: &mut Streams, session: &mut Session<'_>) -> i32 {
    if !compound.variable_valid {
        session.runtime_diagnostic(
            streams,
            &format_args!("`{}': not a valid identifier", compound.variable),
        );
        return 1;
    }
    let values = if let Some(words) = compound.words {
        let mut values = Vec::new();
        for word in words {
            let mut substitution_status = None;
            let resolved =
                match session.resolve_word(word, false, &mut substitution_status, streams) {
                    Ok(resolved) => resolved,
                    Err(error) => return session.expansion_error(streams, &error),
                };
            match session.expand_pathnames(resolved) {
                Ok(paths) => values.extend(paths),
                Err(error) => {
                    streams.error(format_args!("{error}"));
                    return 1;
                }
            }
        }
        values
    } else {
        session.state.invocation.arguments.to_vec()
    };
    let menu = values
        .iter()
        .enumerate()
        .map(|(index, value)| format!("{}) {}", index + 1, value.to_string_lossy()))
        .collect::<Vec<_>>();
    let prompt = session
        .state
        .variable("PS3")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "#? ".to_owned());
    let mut input = match streams.input.as_ref() {
        Some(file) => match file.try_clone() {
            Ok(file) => file,
            Err(error) => {
                session.runtime_diagnostic(streams, &error);
                return 1;
            }
        },
        None => match clone_input() {
            Ok(file) => file,
            Err(error) => {
                session.runtime_diagnostic(streams, &error);
                return 1;
            }
        },
    };
    let mut status = 0;
    loop {
        for line in &menu {
            match &mut streams.output {
                Some(file) => {
                    let _ = writeln!(file, "{line}");
                }
                None => {
                    let _ = writeln!(io::stdout().lock(), "{line}");
                }
            }
        }
        streams.diagnostic_text(&prompt);
        let mut line = Vec::new();
        loop {
            let mut byte = [0_u8; 1];
            match input.read(&mut byte) {
                Ok(0) if line.is_empty() => return status,
                Ok(0) => break,
                Ok(1) if byte[0] == b'\n' => break,
                Ok(1) if byte[0] != b'\r' => line.push(byte[0]),
                Ok(_) => {}
                Err(error) => {
                    session.runtime_diagnostic(streams, &error);
                    return 1;
                }
            }
        }
        let reply = String::from_utf8_lossy(&line).into_owned();
        if let Err(error) = session.state.assign("REPLY", &reply) {
            session.runtime_diagnostic(streams, &error);
            return 1;
        }
        let selected = reply
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| values.get(index));
        let selected_value = selected.map(|value| value.to_string_lossy().into_owned());
        let value = selected_value.as_deref().unwrap_or("");
        let assignment = if session.state.nameref_is_set(&compound.variable) {
            session.state.assign(&compound.variable, value)
        } else {
            session.state.assign_for_variable(&compound.variable, value)
        };
        if let Err(error) = assignment {
            session.runtime_diagnostic(streams, &error);
            return 1;
        }
        run_sequence_at_nested(compound.body.clone(), session, Some(streams), None);
        status = session.status;
        if session.discard_input || session.loop_should_stop() {
            session.discard_input = false;
            break;
        }
    }
    status
}

fn run_while(compound: WhileCommand, streams: &mut Streams, session: &mut Session<'_>) -> i32 {
    let mut body_status = 0;
    let outer_line = session.line;
    loop {
        session.line = outer_line.saturating_sub(compound.line_offset);
        session.with_errexit_ignored(true, |session| {
            run_sequence(compound.condition.clone(), session, Some(streams));
        });
        session.line = outer_line;
        if session.shell_stopped() {
            break;
        }
        let condition_succeeded = session.status == 0;
        if condition_succeeded == compound.until {
            session.consume_loop_jump();
            session.status = body_status;
            break;
        }
        run_sequence(compound.body.clone(), session, Some(streams));
        body_status = session.status;
        if session.loop_should_stop() {
            break;
        }
    }
    session.status
}

fn run_arithmetic_for(
    compound: crate::shell::ArithmeticForCommand,
    streams: &mut Streams,
    session: &mut Session<'_>,
) -> i32 {
    let header_line = session
        .sequence_first_line
        .saturating_add(compound.header_line)
        .saturating_sub(1);
    if !compound.initializer.is_empty()
        && let Err(status) =
            evaluate_arithmetic_for(&compound.initializer, streams, session, header_line)
    {
        return status;
    }
    let mut status = 0;
    let body_line = session.line.saturating_sub(compound.line_offset);
    loop {
        if !compound.condition.is_empty() {
            match evaluate_arithmetic_for(&compound.condition, streams, session, header_line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(status) => return status,
            }
        }
        run_sequence_at_nested(
            compound.body.clone(),
            session,
            Some(streams),
            Some(body_line),
        );
        status = session.status;
        if session.loop_should_stop() {
            return status;
        }
        if !compound.step.is_empty()
            && let Err(status) =
                evaluate_arithmetic_for(&compound.step, streams, session, header_line)
        {
            return status;
        }
    }
    status
}

fn evaluate_arithmetic_for(
    expression: &str,
    streams: &mut Streams,
    session: &mut Session<'_>,
    debug_line: usize,
) -> Result<i64, i32> {
    let previous_line = session.line;
    session.line = debug_line;
    let debug_command = format!("(({expression}))");
    let stopped = session.run_debug_trap(&debug_command, Some(streams));
    session.line = previous_line;
    if stopped {
        return Err(session.status);
    }
    let result = crate::shell::arithmetic_word(expression)
        .and_then(|word| session.resolve_word(word, true, &mut None, streams))
        .and_then(|word| {
            session.trace(streams, format_args!("(( {} ))", word.text));
            crate::shell_arithmetic::evaluate(&word.text, session.state)
        });
    match result {
        Ok(value) => Ok(value),
        Err(error) if is_readonly_error(&error) => {
            session.runtime_diagnostic(streams, &error);
            Err(1)
        }
        Err(error) => Err(session.expansion_error(streams, &error)),
    }
}

pub fn standalone(program: &str, utility_fn: Utility, arguments: &[OsString]) -> i32 {
    if !(matches!(program, "tail" | "xargs") || find_exec(program, arguments))
        || !children::has_console()
    {
        return utility(utility_fn, arguments);
    }
    if let Err(error) = children::attach_interrupt() {
        eprintln!("wbash: cannot handle interrupt: {error}");
        return 1;
    }
    let mut state = ShellState::default();
    let mut session = Session::new(0, &mut state, RunMode::Script, 0);
    let mut streams = Streams::default();
    let result = start_builtin(&mut session, &mut streams, program, arguments).wait();
    session.finish(result.unwrap_or(130))
}

fn find_exec(program: &str, arguments: &[OsString]) -> bool {
    program == "find" && arguments.iter().any(|argument| argument == "-exec")
}

impl<'a> Session<'a> {
    #[cfg(windows)]
    fn wait_foreground(&mut self, job: crate::children::BackgroundJob) -> i32 {
        let pid = job.pid;
        let id = job.id;
        self.state.background_jobs.push(job);
        let index = self.state.background_jobs.len() - 1;
        let status = self.state.wait_job(index, &mut io::stderr(), None);
        if let Some(job) = self
            .state
            .background_jobs
            .iter_mut()
            .find(|job| job.pid == pid)
        {
            if let Some(input) = job.foreground_input.as_mut() {
                input.deactivate();
            }
            if job.stop_signal.is_some() {
                eprintln!("\n[{id}]+  Stopped\t{}", job.command);
            } else {
                let _ = job.terminate(status as u32);
                self.state.background_jobs.retain(|job| job.pid != pid);
            }
        }
        status
    }

    fn record_child_completion(&mut self) {
        if self.state.set_option_enabled("monitor")
            && self
                .state
                .traps
                .get("CHLD")
                .is_some_and(|action| !action.is_empty())
        {
            self.state.pending_signals.push(17);
        }
    }

    fn new(status: i32, state: &'a mut ShellState, mode: RunMode, loop_depth: usize) -> Self {
        if mode == RunMode::Interactive {
            state
                .set_options
                .entry("monitor".to_owned())
                .or_insert(true);
        }
        if mode == RunMode::Interactive
            && !state.shopt.contains("expand_aliases")
            && !state.disabled_shopt.contains("expand_aliases")
        {
            state.shopt.insert("expand_aliases".to_owned());
        }
        let xtrace_fd = state
            .variable("BASH_XTRACEFD")
            .and_then(|value| value.to_str()?.parse::<u32>().ok())
            .filter(|fd| *fd < 3 || state.descriptors.contains_key(fd));
        Self {
            group: None,
            inherited_job: false,
            abort_sequence: false,
            unbound_status: None,
            discard_input: false,
            exit_requested: false,
            function_depth: state.function_stack.len(),
            source_depth: 0,
            return_requested: false,
            return_propagated_from_source: false,
            positionals_set: false,
            loop_depth,
            loop_headers: Vec::new(),
            sequence_first_line: 1,
            command_line: 1,
            expansion_in_pipeline: false,
            loop_jump: None,
            status,
            last_command: None,
            function_failure_command: None,
            line: 1,
            mode,
            source_file: None,
            worker_origin: None,
            state,
            snapshots: Vec::new(),
            #[cfg(not(windows))]
            process_substitution_paths: Vec::new(),
            process_substitution_pids: Vec::new(),
            #[cfg(not(windows))]
            output_process_substitutions: Vec::new(),
            exec_streams: Streams::default(),
            exec_redirected: false,
            exec_generations: [0; 3],
            exec_context: false,
            #[cfg(windows)]
            foreground_command: None,
            xtrace_fd,
            active_signals: BTreeSet::new(),
            debug_trap_active: false,
            return_trap_active: false,
            return_trap_depth: None,
        }
    }

    fn shell_stopped(&self) -> bool {
        self.abort_sequence
            || self.unbound_status.is_some()
            || self.discard_input
            || self.exit_requested
            || self.return_requested
            || children::interrupted()
    }

    fn runtime_diagnostic(&self, streams: &mut Streams, message: &dyn std::fmt::Display) {
        streams.diagnostic(format_args!("{}", self.runtime_diagnostic_message(message)));
    }

    fn flush_nameref_diagnostics(&mut self, streams: &mut Streams) {
        for name in self.state.take_nameref_diagnostics() {
            self.runtime_diagnostic(
                streams,
                &format_args!("warning: {name}: circular name reference"),
            );
        }
        for name in self.state.take_nameref_attribute_diagnostics() {
            self.runtime_diagnostic(
                streams,
                &format_args!("warning: {name}: removing nameref attribute"),
            );
        }
    }

    fn flush_nameref_diagnostics_to(&mut self, errors: &mut dyn Write) {
        for name in self.state.take_nameref_diagnostics() {
            let message = self.runtime_diagnostic_message(&format_args!(
                "warning: {name}: circular name reference"
            ));
            let _ = writeln!(errors, "{message}");
        }
        for name in self.state.take_nameref_attribute_diagnostics() {
            let message = self.runtime_diagnostic_message(&format_args!(
                "warning: {name}: removing nameref attribute"
            ));
            let _ = writeln!(errors, "{message}");
        }
    }

    fn runtime_diagnostic_at_line(
        &self,
        streams: &mut Streams,
        line: usize,
        message: &dyn std::fmt::Display,
    ) {
        if let Some((name, _)) = self.diagnostic_location() {
            streams.diagnostic(format_args!(
                "{}: line {}: {message}",
                shell_text::to_native(name).to_string_lossy(),
                line.max(1),
            ));
        } else {
            self.runtime_diagnostic(streams, message);
        }
    }

    fn runtime_diagnostic_shared(&self, streams: &Streams, message: &dyn std::fmt::Display) {
        streams.diagnostic_shared(format_args!("{}", self.runtime_diagnostic_message(message)));
    }

    fn expansion_diagnostic(&self, streams: &Streams, message: &dyn std::fmt::Display) {
        if let Some((name, 0)) = self.diagnostic_location() {
            streams.diagnostic_shared(format_args!(
                "{}: {message}",
                shell_text::to_native(name).to_string_lossy()
            ));
        } else {
            self.runtime_diagnostic_shared(streams, message);
        }
    }

    fn diagnostic_location(&self) -> Option<(&OsStr, usize)> {
        let invocation_name = self.state.invocation.name.as_os_str();
        let (name, line) = match (self.source_file.as_deref(), self.mode) {
            (Some(file), _) => (file, self.line),
            (None, RunMode::Script) => (invocation_name, self.line),
            (None, RunMode::CommandString) => (invocation_name, self.line.saturating_sub(1)),
            (None, RunMode::Worker) => self.worker_origin.as_ref().map_or(
                (invocation_name, self.line),
                |(file, first_line, _)| {
                    (file.as_os_str(), first_line + self.line.saturating_sub(1))
                },
            ),
            (None, RunMode::Interactive) => return None,
        };
        let name = if name.is_empty() {
            OsStr::new("wbash")
        } else {
            name
        };
        Some((name, line))
    }

    fn runtime_diagnostic_message(&self, message: &dyn std::fmt::Display) -> String {
        if let Some((name, line)) = self.diagnostic_location() {
            format!(
                "{}: line {}: {message}",
                shell_text::to_native(name).to_string_lossy(),
                line.max(1)
            )
        } else {
            format!("wbash: {message}")
        }
    }

    fn resolve_assignment_index(
        &mut self,
        index: &str,
        substitution_status: &mut Option<i32>,
        streams: &Streams,
    ) -> io::Result<i64> {
        let word = shell::arithmetic_word(index)?;
        let expression = self.resolve_word(word, true, substitution_status, streams)?;
        crate::shell_arithmetic::evaluate(&expression.text, self.state)
    }

    fn update_variable(
        &mut self,
        name: &str,
        value: &str,
        append: bool,
        substitution_status: &mut Option<i32>,
        streams: &Streams,
    ) -> io::Result<()> {
        let mut target = name.to_owned();
        let mut seen = BTreeSet::new();
        for _ in 0..32 {
            if !seen.insert(target.clone()) {
                break;
            }
            let Some(reference) = self.state.nameref_target(&target) else {
                break;
            };
            if shell::array_parameter(&target).is_some()
                && shell::array_parameter(&reference).is_some()
            {
                return Err(io::Error::other(format!(
                    "`{reference}': not a valid identifier"
                )));
            }
            let Some((array, subscript)) = shell::array_parameter(&reference) else {
                target = reference;
                continue;
            };
            if append && value.starts_with('(') && value.ends_with(')') {
                return Err(io::Error::other(format!(
                    "`{reference}': not a valid identifier"
                )));
            }
            if matches!(subscript, "@" | "*") {
                return Err(io::Error::other(format!(
                    "{reference}: bad array subscript"
                )));
            }
            if self.state.is_associative_array(array) {
                let key = self.resolve_associative_key(subscript, substitution_status, streams)?;
                return self
                    .state
                    .assign_associative_element(array, &key, value, append);
            }
            let index = self.resolve_assignment_index(subscript, substitution_status, streams)?;
            return self
                .state
                .update_array_element(array, index, value, append)?
                .then_some(())
                .ok_or_else(|| io::Error::other(format!("{array}[{index}]: bad array subscript")));
        }
        self.state.update_variable(name, value, append)
    }

    fn resolve_associative_key(
        &mut self,
        key: &str,
        substitution_status: &mut Option<i32>,
        streams: &Streams,
    ) -> io::Result<String> {
        self.resolve_word(
            shell::associative_key_word(key)?,
            true,
            substitution_status,
            streams,
        )
        .map(|word| word.text)
    }

    fn descriptor_variable<'name>(
        &mut self,
        name: &'name str,
        streams: &Streams,
        substitution_status: &mut Option<i32>,
    ) -> io::Result<DescriptorVariable<'name>> {
        let Some((array, index)) = shell::array_parameter(name) else {
            return Ok(DescriptorVariable::Scalar(name));
        };
        if self.state.is_associative_array(array) {
            let key = self.resolve_associative_key(index, substitution_status, streams)?;
            Ok(DescriptorVariable::Associative(array, key))
        } else {
            let index = self.resolve_assignment_index(index, substitution_status, streams)?;
            Ok(DescriptorVariable::Indexed(array, index))
        }
    }

    fn assign_associative_initializer(
        &mut self,
        scope: VariableScope,
        name: &str,
        words: Vec<shell::ArrayInitializerWord>,
        append: bool,
        substitution_status: &mut Option<i32>,
        streams: &Streams,
    ) -> io::Result<()> {
        self.state
            .prepare_associative_initializer(scope, name, append)?;
        for shell::ArrayInitializerWord { word, source } in words {
            let Some((key, value, append)) = word.associative_initializer_element() else {
                self.expansion_diagnostic(
                    streams,
                    &format_args!(
                        "{name}: {source}: must use subscript when assigning associative array"
                    ),
                );
                continue;
            };
            if matches!(key, "@" | "*") {
                self.expansion_diagnostic(
                    streams,
                    &format_args!("{source}: invalid associative array key"),
                );
                continue;
            }
            let key = self.resolve_associative_key(key, substitution_status, streams)?;
            if key.is_empty() {
                self.expansion_diagnostic(streams, &format_args!("{source}: bad array subscript"));
                continue;
            }
            let value = self.resolve_word(value, true, substitution_status, streams)?;
            self.state
                .assign_associative_element_at(scope, name, &key, &value.text, append)?;
        }
        Ok(())
    }

    fn assign_indexed_initializer(
        &mut self,
        scope: VariableScope,
        name: &str,
        words: Vec<shell::ArrayInitializerWord>,
        append: bool,
        substitution_status: &mut Option<i32>,
        streams: &Streams,
    ) -> io::Result<()> {
        let mut expanded = Vec::new();
        for (value, explicit_index) in words
            .into_iter()
            .flat_map(|element| element.word.expand_array_initializer())
        {
            let value = if explicit_index {
                value.without_splitting_or_globbing()
            } else {
                value
            };
            let word = self.resolve_word(value, explicit_index, substitution_status, streams)?;
            let paths = self.expand_pathnames(word)?;
            expanded.extend(paths.into_iter().map(|path| (path, explicit_index)));
        }
        let last = self
            .state
            .prepare_indexed_initializer(scope, name, append, false)?;
        let mut next_index = last.map_or(0, |index| index + 1);
        for (path, explicit_index) in expanded {
            let value = path.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "array element is not valid Unicode",
                )
            })?;
            let (index, element, append) = if explicit_index
                && let Some((index, element, append)) = shell::array_element_assignment(value)
            {
                if matches!(index, "" | "@" | "*") {
                    let message = if index.is_empty() {
                        "bad array subscript"
                    } else {
                        "cannot assign to non-numeric index"
                    };
                    self.runtime_diagnostic_shared(streams, &format_args!("{value}: {message}"));
                    continue;
                }
                let index = self
                    .resolve_assignment_index(index, substitution_status, streams)
                    .inspect_err(|error| {
                        self.abort_sequence |= self.mode.is_command_string()
                            && crate::shell_arithmetic::ArithmeticSyntaxError::is(error);
                    })?;
                let Some(index) = self.state.indexed_subscript_at(scope, name, index) else {
                    self.runtime_diagnostic_shared(
                        streams,
                        &format_args!("{value}: bad array subscript"),
                    );
                    continue;
                };
                (index, element, append)
            } else {
                (next_index, value, false)
            };
            self.state
                .assign_indexed_element_at(scope, name, index, element, append)?;
            next_index = index
                .checked_add(1)
                .ok_or_else(|| io::Error::other("array index is too large"))?;
        }
        Ok(())
    }

    fn resolve_case_word(&mut self, word: Word, streams: &Streams) -> io::Result<Word> {
        self.resolve_word(word.without_field_splitting(), false, &mut None, streams)
    }

    fn expand_pathnames(&self, word: Word) -> io::Result<Vec<OsString>> {
        if self.state.noglob {
            // `set -f` only disables pathname expansion; word splitting and
            // quote removal still apply.
            return Ok(word
                .split()
                .into_iter()
                .map(|field| field.text.into())
                .collect());
        }
        let locale = if word.wildcards.is_empty() {
            glob::PatternLocale::Native
        } else {
            self.pattern_locale()
        };
        glob::expand(
            word,
            glob::PathnameOptions {
                locale,
                ascii_ranges: self.state.shopt_enabled("globasciiranges"),
                case_insensitive: self.state.shopt_enabled("nocaseglob"),
                nullglob: self.state.shopt_enabled("nullglob"),
                dotglob: self.state.shopt_enabled("dotglob"),
                failglob: self.state.shopt_enabled("failglob"),
                extglob: self.state.shopt_enabled("extglob"),
                globstar: self.state.shopt_enabled("globstar"),
                globignore: self
                    .state
                    .variable("GLOBIGNORE")
                    .map(|value| {
                        value
                            .to_string_lossy()
                            .split(':')
                            .filter(|pattern| !pattern.is_empty())
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
            },
        )
    }

    fn pattern_locale(&self) -> glob::PatternLocale {
        self.state.pattern_locale()
    }

    fn resolve_word(
        &mut self,
        word: Word,
        assignment: bool,
        substitution_status: &mut Option<i32>,
        streams: &Streams,
    ) -> io::Result<Word> {
        let invocation = self.state.invocation.clone();
        word.resolve(
            assignment,
            self.status,
            substitution_status,
            &invocation,
            &mut SessionExpansion {
                session: self,
                streams,
            },
        )
    }

    fn update_xtrace_fd(
        &mut self,
        previous: Option<OsString>,
        extra: &BTreeMap<u32, File>,
        closed_extra: &BTreeSet<u32>,
    ) -> Option<String> {
        let value = self.state.variable("BASH_XTRACEFD");
        if value == previous {
            return None;
        }
        let Some(value) = value.as_deref().filter(|value| !value.is_empty()) else {
            if let Some(fd) = self.xtrace_fd.take() {
                if fd < 3 {
                    let _ = self.exec_streams.close(fd);
                    self.exec_redirected = true;
                } else {
                    self.state.descriptors.remove(&fd);
                }
            }
            return None;
        };
        if let Some(fd) = value
            .to_str()
            .and_then(|value| value.trim_start().parse::<u32>().ok())
            .filter(|fd| {
                *fd < 3
                    || extra.contains_key(fd)
                    || !closed_extra.contains(fd) && self.state.descriptors.contains_key(fd)
            })
        {
            self.xtrace_fd = Some(fd);
            None
        } else {
            Some(self.runtime_diagnostic_message(&format_args!(
                "BASH_XTRACEFD: {}: invalid value for trace file descriptor",
                value.to_string_lossy()
            )))
        }
    }

    fn trace(&mut self, streams: &Streams, command: std::fmt::Arguments<'_>) {
        if !self.state.set_option_enabled("xtrace") {
            return;
        }
        let prompt = self.state.variable("PS4").unwrap_or_default();
        let mut prefix = prompt.to_string_lossy().into_owned();
        if !prefix.is_empty() {
            if (self.state.posix || self.state.shopt_enabled("promptvars"))
                && let Ok(word) = shell::prompt_word(&prefix)
            {
                let abort_sequence = self.abort_sequence;
                self.state.set_option("xtrace", false);
                let resolved = self.resolve_word(word, true, &mut None, streams);
                self.state.set_option("xtrace", true);
                self.abort_sequence = abort_sequence;
                if let Ok(word) = resolved {
                    prefix = word.text;
                }
            }
            if let Some(first) = prefix.chars().next() {
                prefix.insert_str(0, &first.to_string().repeat(self.state.xtrace_depth));
            }
        }
        let mut line = format!("{prefix}{command}");
        line.push('\n');
        let line = shell_text::bytes(&line);
        match self.xtrace_fd {
            Some(0) => {
                if let Some(mut file) = streams.input.as_ref() {
                    let _ = file.write_all(&line);
                }
            }
            Some(1) => {
                if let Some(mut file) = streams.output.as_ref() {
                    let _ = file.write_all(&line);
                } else {
                    let _ = io::stdout().lock().write_all(&line);
                }
            }
            Some(fd) if fd > 2 => {
                if let Some(mut file) = streams.extra_file(fd, self.state) {
                    let _ = file.write_all(&line);
                }
            }
            _ => {
                if let Some(mut file) = streams.errors.as_ref() {
                    let _ = file.write_all(&line);
                } else {
                    let _ = io::stderr().lock().write_all(&line);
                }
            }
        }
    }

    fn sequence_stopped(&self) -> bool {
        self.abort_sequence
            || self.unbound_status.is_some()
            || self.discard_input
            || self.exit_requested
            || self.return_requested
            || self.loop_jump.is_some()
    }

    fn with_errexit_ignored<T>(&mut self, ignore: bool, run: impl FnOnce(&mut Self) -> T) -> T {
        let previous = self.state.ignore_errexit;
        self.state.ignore_errexit |= ignore;
        let result = run(self);
        self.state.ignore_errexit = previous;
        result
    }

    fn handle_failure(
        &mut self,
        status: i32,
        command: Option<&str>,
        inherited: Option<&Streams>,
    ) -> i32 {
        if status == 0 || self.state.ignore_errexit || self.sequence_stopped() {
            return status;
        }
        if self.state.err_trap_command.is_none()
            && self.state.suppressed_err_trap != Some(self.state.err_trap_generation)
            && let Some(action) = self
                .state
                .traps
                .get("ERR")
                .filter(|action| !action.is_empty())
        {
            let action = action.clone();
            let pipeline_status = self.state.save_pipeline_status();
            let line = self.line;
            let previous_source_boundary_trap = self.state.source_boundary_trap;
            if self
                .state
                .call_stack
                .last()
                .is_some_and(|frame| frame.name == "source")
            {
                self.state.source_boundary_trap = true;
            }
            self.status = status;
            let last_command = self.last_command.clone();
            let function_failure_command = self.function_failure_command.take();
            self.state.err_trap_command = Some(command.unwrap_or_default().trim().to_owned());
            shell::set_parser_options(self.state.posix, self.state.shopt_enabled("extquote"));
            self.state.xtrace_depth += 1;
            match shell::script_commands_with_extglob(&action, self.state.shopt_enabled("extglob"))
            {
                Ok(commands) => run_sequence_at(commands, self, inherited, None),
                Err(error) => eprintln!("wbash: trap: {error}"),
            }
            self.state.xtrace_depth = self.state.xtrace_depth.saturating_sub(1);
            self.state.err_trap_command = None;
            self.last_command = last_command;
            self.function_failure_command = function_failure_command;
            self.state.pop_temporary_assignment(pipeline_status);
            self.state.source_boundary_trap = previous_source_boundary_trap;
            self.line = line;
            if self.sequence_stopped() {
                return self.status;
            }
            self.status = status;
        }
        if self.state.set_option_enabled("errexit") {
            self.exit_requested = true;
        }
        status
    }

    fn run_debug_trap(&mut self, command: &str, inherited: Option<&Streams>) -> bool {
        if self.debug_trap_active
            || (self.mode == RunMode::Worker && !self.state.set_option_enabled("functrace"))
            || (self.source_depth > 0 && !self.state.set_option_enabled("functrace"))
            || (self.return_trap_active && !self.state.set_option_enabled("functrace"))
            || !self.state.debug_trap_allowed()
        {
            return false;
        }
        let Some(action) = self
            .state
            .traps
            .get("DEBUG")
            .filter(|action| !action.is_empty())
            .cloned()
        else {
            return false;
        };
        let streams = inherited
            .map(Streams::try_clone)
            .transpose()
            .ok()
            .flatten()
            .unwrap_or_default();
        let previous_command = self.state.debug_trap_command.replace(command.to_owned());
        let previous_status = self.status;
        let last_command = self.last_command.clone();
        let function_failure_command = self.function_failure_command.take();
        let pipeline_status = self.state.save_pipeline_status();
        let previous_command_line = self.command_line;
        self.debug_trap_active = true;
        shell::set_parser_options(self.state.posix, self.state.shopt_enabled("extquote"));
        if let Ok(commands) =
            shell::script_commands_with_extglob(&action, self.state.shopt_enabled("extglob"))
        {
            run_sequence_at(commands, self, Some(&streams), None);
        }
        self.state.pop_temporary_assignment(pipeline_status);
        self.state.debug_trap_command = previous_command;
        self.last_command = last_command;
        self.function_failure_command = function_failure_command;
        self.command_line = previous_command_line;
        self.debug_trap_active = false;
        if self.sequence_stopped() {
            return true;
        }
        let skip = self.state.shopt_enabled("extdebug") && self.status != 0;
        if skip {
            if self.status == 2 && (self.function_depth > 0 || self.source_depth > 0) {
                self.return_requested = true;
            } else {
                self.status = 0;
            }
        } else {
            self.status = previous_status;
        }
        skip
    }

    fn run_return_trap(&mut self, inherited: Option<&Streams>) {
        if self.return_trap_active || self.debug_trap_active {
            return;
        }
        let Some(action) = self.state.traps.get("RETURN").cloned() else {
            return;
        };
        if action.is_empty() {
            return;
        }
        let streams = inherited
            .map(Streams::try_clone)
            .transpose()
            .ok()
            .flatten()
            .unwrap_or_default();
        let previous_status = self.status;
        let previous_return = self.return_requested;
        let pipeline_status = self.state.save_pipeline_status();
        let previous_debug_trap_active = self.debug_trap_active;
        let previous_return_trap_active = self.return_trap_active;
        let previous_return_trap_depth = self.return_trap_depth;
        self.debug_trap_active = false;
        self.return_trap_active = true;
        self.return_trap_depth = Some(self.function_depth);
        self.return_requested = false;
        shell::set_parser_options(self.state.posix, self.state.shopt_enabled("extquote"));
        if let Ok(commands) =
            shell::script_commands_with_extglob(&action, self.state.shopt_enabled("extglob"))
        {
            run_sequence_at(commands, self, Some(&streams), None);
        }
        self.debug_trap_active = previous_debug_trap_active;
        self.return_trap_active = previous_return_trap_active;
        self.return_trap_depth = previous_return_trap_depth;
        self.state.pop_temporary_assignment(pipeline_status);
        if !self.exit_requested {
            self.status = previous_status;
            self.return_requested = previous_return;
        }
    }

    fn dispatch_signals(&mut self, inherited: Option<&Streams>) {
        self.state.refresh_background_jobs();
        if !self.active_signals.contains(&17) {
            let completed = std::mem::take(&mut self.state.pending_background_chld);
            self.state
                .pending_signals
                .extend((0..completed).map(|_| 17));
        }
        self.state
            .pending_signals
            .extend(children::take_pending_signals());
        let pending = std::mem::take(&mut self.state.pending_signals);
        for signal in pending {
            if !self.active_signals.insert(signal) {
                continue;
            }
            let action = crate::shell_state::signal_name(signal)
                .and_then(|name| self.state.traps.get(name))
                .cloned();
            match action {
                Some(action) if !action.is_empty() => {
                    let status = self.status;
                    let line = self.line;
                    let pipeline_status = self.state.save_pipeline_status();
                    shell::set_parser_options(
                        self.state.posix,
                        self.state.shopt_enabled("extquote"),
                    );
                    match shell::script_commands_with_extglob(
                        &action,
                        self.state.shopt_enabled("extglob"),
                    ) {
                        Ok(commands) => run_sequence_at(commands, self, inherited, None),
                        Err(error) => eprintln!("wbash: trap: {error}"),
                    }
                    self.state.pop_temporary_assignment(pipeline_status);
                    self.line = line;
                    if !self.sequence_stopped() {
                        self.status = status;
                    }
                }
                Some(_) => {}
                None if matches!(signal, 17 | 18 | 23 | 28) => {}
                None => {
                    self.status = 128 + signal;
                    self.exit_requested = true;
                }
            }
            self.active_signals.remove(&signal);
            if self.sequence_stopped() {
                break;
            }
        }
        if self.state.pending_background_chld > 0
            && !self.active_signals.contains(&17)
            && !self.sequence_stopped()
        {
            self.dispatch_signals(inherited);
        }
    }

    fn handle_console_interrupt(&mut self, inherited: Option<&Streams>) -> bool {
        let signal = children::console_signal();
        let Some(name) = crate::shell_state::signal_name(signal) else {
            return false;
        };
        if !self.state.traps.contains_key(name) {
            if signal == 1 {
                self.status = self.interrupt();
                children::clear_interrupt();
                self.exit_requested = true;
                return true;
            }
            return false;
        }
        self.status = self.interrupt();
        children::clear_interrupt();
        self.state.pending_signals.push(signal);
        self.dispatch_signals(inherited);
        true
    }

    fn fail_unbound(&mut self) -> i32 {
        if self.expansion_in_pipeline {
            return 127;
        }
        let status = if self.mode == RunMode::CommandString {
            127
        } else {
            1
        };
        self.unbound_status = Some(status);
        status
    }

    fn expansion_error(&mut self, streams: &mut Streams, error: &io::Error) -> i32 {
        if error.kind() == io::ErrorKind::Interrupted {
            return 130;
        }
        let error_text = error.to_string();
        let (token, source) =
            if let Some(source) = error_text.strip_prefix("command substitution syntax token:") {
                let Some((token, source)) = source.split_once(':') else {
                    return 1;
                };
                (token, source)
            } else if let Some(source) = error_text.strip_prefix("command substitution syntax:") {
                (")", source)
            } else {
                ("", "")
            };
        if !source.is_empty() {
            let name = self.diagnostic_location().map_or_else(
                || "wbash".into(),
                |(name, _)| shell_text::to_native(name).to_string_lossy().into_owned(),
            );
            let line = self
                .diagnostic_location()
                .map_or(1, |(_, line)| line.max(1).saturating_add(1));
            let source = source.trim_end_matches(['\r', '\n']);
            let source = if source.ends_with(char::is_whitespace) {
                source.to_owned()
            } else {
                format!("{source} ")
            };
            streams.diagnostic(format_args!(
                "{name}: command substitution: line {line}: syntax error near unexpected token `{token}'"
            ));
            streams.diagnostic(format_args!(
                "{name}: command substitution: line {line}: `{})'",
                source
            ));
            return 1;
        }
        if let Some(failure) = error
            .get_ref()
            .and_then(|error| error.downcast_ref::<RedirectFailure>())
        {
            match failure {
                RedirectFailure::Located(_)
                    if self.source_file.is_some()
                        || self.mode == RunMode::Script
                        || self
                            .worker_origin
                            .as_ref()
                            .is_some_and(|(_, _, script)| *script) =>
                {
                    self.runtime_diagnostic(streams, failure);
                }
                RedirectFailure::Located(_) => streams.error(format_args!("{failure}")),
                RedirectFailure::Allocation { reason, .. } => {
                    let name = self.diagnostic_location().map_or_else(
                        || "wbash".into(),
                        |(name, _)| shell_text::to_native(name).to_string_lossy().into_owned(),
                    );
                    streams.diagnostic(format_args!(
                        "{name}: redirection error: cannot duplicate fd: {reason}"
                    ));
                    self.runtime_diagnostic(streams, failure);
                }
            }
            return 1;
        }
        if let Some(restricted) = error
            .get_ref()
            .and_then(|error| error.downcast_ref::<RestrictedRedirectError>())
        {
            self.runtime_diagnostic(streams, restricted);
            return 1;
        }
        if UnboundParameter::is_array_length(error) {
            self.expansion_diagnostic(streams, error);
            self.discard_input = !self.expansion_in_pipeline;
            return 1;
        }
        if crate::shell_arithmetic::ArithmeticSyntaxError::is(error) {
            self.expansion_diagnostic(streams, error);
            self.discard_input = !self.expansion_in_pipeline;
            return 1;
        }
        if error
            .get_ref()
            .is_some_and(|error| error.is::<shell::BadArraySubstitution>())
        {
            self.runtime_diagnostic(streams, error);
            self.discard_input = true;
        } else if (error.to_string().ends_with(": bad substitution")
            || error.to_string().starts_with("no match: ")
            || error_text.ends_with(": substring expression < 0")
            || error_text.contains("not a valid identifier")
            || error_text.ends_with(": cannot assign in this way")
            || error_text.ends_with(": parameter not set")
            || error_text.ends_with(": parameter unset"))
            && (self.source_file.is_some()
                || self.mode == RunMode::Script
                || (self.mode == RunMode::Worker
                    && self
                        .worker_origin
                        .as_ref()
                        .is_some_and(|(_, _, script)| *script)))
        {
            self.runtime_diagnostic(streams, error);
        } else if UnboundParameter::is(error)
            && (self.source_file.is_some()
                || self.mode == RunMode::Script
                || (self.mode == RunMode::Worker
                    && self
                        .worker_origin
                        .as_ref()
                        .is_some_and(|(_, _, script)| *script)))
        {
            self.expansion_diagnostic(streams, error);
        } else {
            streams.error(format_args!("{error}"));
        }
        if self.state.posix && error_text.ends_with(": bad substitution") {
            self.abort_sequence = true;
        }
        if UnboundParameter::is(error) {
            self.fail_unbound()
        } else {
            1
        }
    }

    fn loop_should_stop(&mut self) -> bool {
        if self.shell_stopped() {
            return true;
        }
        self.consume_loop_jump()
    }

    fn consume_loop_jump(&mut self) -> bool {
        match self.loop_jump.take() {
            None => false,
            Some(mut jump) if jump.remaining > 1 => {
                jump.remaining -= 1;
                self.loop_jump = Some(jump);
                true
            }
            Some(jump) => !jump.resume,
        }
    }

    fn within_loop(&mut self, execute: impl FnOnce(&mut Self) -> i32) -> i32 {
        self.loop_depth += 1;
        let status = execute(self);
        self.loop_depth -= 1;
        status
    }

    fn snapshot(&mut self) -> io::Result<OsString> {
        self.state.subshell_depth = self.state.subshell_depth.saturating_add(1);
        let result = self.snapshot_at_current_depth();
        self.state.subshell_depth = self.state.subshell_depth.saturating_sub(1);
        result
    }

    fn snapshot_at_current_depth(&mut self) -> io::Result<OsString> {
        let Some(file) = self.state.snapshot()? else {
            return Ok(OsString::new());
        };
        let path = file.path().as_os_str().to_owned();
        self.snapshots.push(file);
        Ok(path)
    }

    fn group(slot: &mut Option<Group>, inherited_job: bool) -> io::Result<&Group> {
        if slot.is_none() {
            *slot = Some(if inherited_job {
                Group::new_inherited()?
            } else {
                Group::new()?
            });
        }
        Ok(slot.as_ref().unwrap())
    }

    fn spawn_shell(
        &mut self,
        executable: &Path,
        arguments: &[OsString],
        standard: [Option<&File>; 3],
        redirects: Option<&Streams>,
    ) -> io::Result<Process> {
        let inherited_job = self.inherited_job;
        let descriptors = Self::shell_descriptors(self.state, redirects);
        Self::group(&mut self.group, inherited_job)?.spawn_shell(
            executable,
            arguments,
            standard,
            &descriptors,
        )
    }

    fn spawn_pipeline_shell(
        &mut self,
        executable: &Path,
        arguments: &[OsString],
        standard: [Option<&File>; 3],
        redirects: Option<&Streams>,
    ) -> io::Result<Process> {
        let inherited_job = self.inherited_job;
        let descriptors = Self::shell_descriptors(self.state, redirects);
        Self::group(&mut self.group, inherited_job)?.spawn_shell(
            executable,
            arguments,
            standard,
            &descriptors,
        )
    }

    fn shell_descriptors<'streams>(
        state: &'streams ShellState,
        redirects: Option<&'streams Streams>,
    ) -> Vec<(u32, &'streams File)> {
        let mut descriptors: BTreeMap<_, _> = state
            .descriptors
            .iter()
            .map(|(fd, file)| (*fd, file))
            .collect();
        if let Some(streams) = redirects {
            for fd in &streams.closed_extra {
                descriptors.remove(fd);
            }
            descriptors.extend(streams.extra.iter().map(|(fd, file)| (*fd, file)));
        }
        descriptors.into_iter().collect()
    }

    fn start_background(&mut self, source: &str, inherited: Option<&Streams>) -> io::Result<()> {
        let executable = std::env::current_exe()?;
        let null_input = open_null_input()?;
        let group = if self.inherited_job {
            Group::new_inherited()?
        } else {
            Group::new()?
        };
        let snapshot = self
            .state
            .snapshot()?
            .map(|file| {
                file.keep()
                    .map(|(file, path)| {
                        drop(file);
                        path.into_os_string()
                    })
                    .map_err(|error| error.error)
            })
            .transpose()?
            .unwrap_or_default();
        let previous_status = self.status.to_string();
        let loop_depth = self.loop_depth.to_string();
        #[cfg(windows)]
        let foreground_input = if self.mode == RunMode::Interactive && inherited.is_none() {
            children::create_foreground_input()?
        } else {
            None
        };
        let input = foreground_input.as_ref().map_or_else(
            || {
                inherited
                    .and_then(|streams| streams.input.as_ref())
                    .unwrap_or(&null_input)
            },
            |input| input.child(),
        );
        let streams = [
            Some(input),
            inherited.and_then(|streams| streams.output.as_ref()),
            inherited.and_then(|streams| streams.errors.as_ref()),
        ];
        let descriptors = Self::shell_descriptors(self.state, inherited);
        let process = match group.spawn_shell(
            &executable,
            &[
                BACKGROUND_FLAG.into(),
                source.into(),
                snapshot.clone(),
                previous_status.into(),
                loop_depth.into(),
            ],
            streams,
            &descriptors,
        ) {
            Ok(process) => process,
            Err(error) => {
                if !snapshot.is_empty() {
                    let _ = std::fs::remove_file(&snapshot);
                }
                return Err(error);
            }
        };
        if let Err(error) = group.allow_remaining_processes() {
            if !snapshot.is_empty() {
                let _ = std::fs::remove_file(&snapshot);
            }
            return Err(error);
        }
        let pid = process.id();
        let id = crate::job_control::available_job_id(&self.state.background_jobs);
        let job_control = self.state.set_option_enabled("monitor");
        let activity = self.state.job_activity;
        self.state.job_activity = self.state.job_activity.wrapping_add(1);
        self.state.completed_jobs.remove(&pid);
        self.state.last_background_pid = Some(pid);
        self.state
            .background_jobs
            .push(crate::children::BackgroundJob {
                id,
                pid,
                command: source.to_owned(),
                process,
                group,
                job_control,
                monitor_generation: self.state.monitor_generation,
                activity,
                was_stopped: false,
                status: None,
                notified: false,
                suspension: None,
                stop_signal: None,
                hup_ignored: false,
                coprocess_marker: None,
                termination_signal: None,
                internal: false,
                #[cfg(windows)]
                foreground_input,
            });
        Ok(())
    }

    #[cfg(windows)]
    fn watch_background_child(&mut self) -> io::Result<()> {
        let pid = self
            .state
            .last_background_pid
            .ok_or_else(|| io::Error::other("background process is missing"))?;
        let job = self
            .state
            .background_jobs
            .iter()
            .find(|job| job.pid == pid)
            .ok_or_else(|| io::Error::other("background job is missing"))?;
        job.process.notify_on_exit()
    }

    #[cfg(windows)]
    fn start_process_substitution(
        &mut self,
        source: &str,
        inherited: &Streams,
        pipe: children::ProcessSubstitutionPipe,
    ) -> io::Result<()> {
        let previous_background_pid = self.state.last_background_pid;
        let connected = pipe.connection_state();
        let cancellation = pipe.connection_cancellation();
        self.start_background(source, Some(inherited))?;
        let pid = self.state.last_background_pid.ok_or_else(|| {
            io::Error::other("process substitution did not produce a background process")
        })?;
        let connection = std::thread::Builder::new()
            .name("wbash-process-substitution".to_owned())
            .spawn(move || pipe.connect());
        if let Err(error) = connection {
            if let Some(index) = self
                .state
                .background_jobs
                .iter()
                .position(|job| job.pid == pid)
            {
                let _ = self.state.background_jobs[index].terminate(1);
                self.state.background_jobs.remove(index);
            }
            self.state.last_background_pid = previous_background_pid;
            return Err(error);
        }
        let connection = connection.expect("process substitution connection thread result");
        if let Some(job) = self
            .state
            .background_jobs
            .iter_mut()
            .find(|job| job.pid == pid)
        {
            job.internal = true;
        }
        self.process_substitution_pids.push(ProcessSubstitutionJob {
            pid,
            connected,
            cancellation,
            connection: Some(connection),
        });
        Ok(())
    }

    fn wait_background(&mut self, pid: u32) -> io::Result<i32> {
        let index = self
            .state
            .background_jobs
            .iter()
            .position(|job| job.pid == pid)
            .ok_or_else(|| io::Error::other("background process disappeared"))?;
        let internal = self.state.background_jobs[index].internal;
        let status = loop {
            match self.state.background_jobs[index].try_wait()? {
                Some(status) => break status,
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        };
        self.state.completed_jobs.insert(pid, status);
        self.state.background_jobs.remove(index);
        if internal {
            self.record_child_completion();
        }
        Ok(status)
    }

    fn start_coprocess(&mut self, name: &str, source: &str, inherited: &Streams) -> io::Result<()> {
        if !crate::shell::valid_variable_name(name) {
            return Err(io::Error::other(format!(
                "`{name}': not a valid identifier"
            )));
        }
        let (child_input, parent_output) = io::pipe()?;
        let (parent_input, child_output) = io::pipe()?;
        let mut streams = inherited.try_clone()?;
        streams.input = Some(file_from_pipe(child_input));
        streams.output = Some(file_from_pipe(child_output));
        let parent_input = file_from_pipe(parent_input);
        let parent_output = file_from_pipe(parent_output);
        let mut available = (10..=63)
            .rev()
            .filter(|fd| streams.extra_file(*fd, self.state).is_none());
        let read_fd = available
            .next()
            .ok_or_else(|| io::Error::other("cannot allocate file descriptor"))?;
        let write_fd = available
            .next()
            .ok_or_else(|| io::Error::other("cannot allocate file descriptor"))?;
        drop(available);
        self.state.prepare_coprocess_variable(name);
        self.start_background(source, Some(&streams))?;
        let pid = self.state.last_background_pid.unwrap();
        let marker = match crate::children::mark_coprocess(pid) {
            Ok(marker) => marker,
            Err(error) => {
                if let Some(index) = self
                    .state
                    .background_jobs
                    .iter()
                    .position(|job| job.pid == pid)
                {
                    let _ = self.state.background_jobs[index].terminate(1);
                    self.state.background_jobs.remove(index);
                }
                return Err(error);
            }
        };
        if let Some(job) = self
            .state
            .background_jobs
            .iter_mut()
            .find(|job| job.pid == pid)
        {
            job.coprocess_marker = Some(marker);
            job.command = if name == "COPROC" {
                format!("coproc {source}")
            } else {
                format!("coproc {name} {source}")
            };
        }
        let assigned = self
            .state
            .assign_array(
                name,
                BTreeMap::from([(0, read_fd.to_string()), (1, write_fd.to_string())]),
            )
            .and_then(|()| self.state.assign(&format!("{name}_PID"), &pid.to_string()));
        if let Err(error) = assigned {
            self.state.descriptors.insert(read_fd, parent_input);
            self.state.descriptors.insert(write_fd, parent_output);
            self.state
                .coprocesses
                .insert(pid, (name.to_owned(), Some(read_fd), Some(write_fd), true));
            return Err(error);
        }
        self.state.descriptors.insert(read_fd, parent_input);
        self.state.descriptors.insert(write_fd, parent_output);
        self.state
            .coprocesses
            .insert(pid, (name.to_owned(), Some(read_fd), Some(write_fd), false));
        Ok(())
    }

    fn substitute(
        &mut self,
        source: &str,
        streams: &Streams,
        previous_status: i32,
    ) -> io::Result<(String, i32)> {
        let snapshot_count = self.snapshots.len();
        let result = self.substitute_inner(source, streams, previous_status);
        self.snapshots.truncate(snapshot_count);
        result
    }

    fn substitute_inner(
        &mut self,
        source: &str,
        streams: &Streams,
        previous_status: i32,
    ) -> io::Result<(String, i32)> {
        crate::shell::set_parser_options(self.state.posix, self.state.shopt_enabled("extquote"));
        match crate::shell::substitution_commands(
            source,
            &self.state.aliases,
            self.state.shopt_enabled("extglob"),
        ) {
            Ok(commands) if commands.is_empty() => return Ok((String::new(), 0)),
            Ok(_) => {}
            Err(error) => {
                if !matches!(
                    error,
                    shell::INCOMPLETE_COMPOUND_COMMAND | shell::MISSING_FOR_DO | "expected 'fi'"
                ) {
                    self.abort_sequence = true;
                }
                if error == shell::MISSING_FOR_DO {
                    return Err(io::Error::other(format!(
                        "command substitution syntax token:done:{}",
                        source.trim_end_matches(['\r', '\n', ' ', '\t'])
                    )));
                }
                if matches!(error, shell::INCOMPLETE_COMPOUND_COMMAND | "expected 'fi'") {
                    return Err(io::Error::other(format!(
                        "command substitution syntax:{}",
                        source.trim_end_matches(['\r', '\n', ' ', '\t'])
                    )));
                }
                return Err(io::Error::other(format!("command substitution: {error}")));
            }
        }
        let executable = std::env::current_exe()?;
        let snapshot = self.snapshot()?;
        let loop_depth = self.loop_depth.to_string();
        let first_line = self.line;
        let (mut reader, writer) = io::pipe()?;
        let writer = file_from_pipe(writer);
        let mut arguments = vec![
            SUBSTITUTION_FLAG.into(),
            source.into(),
            snapshot,
            previous_status.to_string().into(),
            loop_depth.into(),
            first_line.to_string().into(),
        ];
        if (self.source_file.is_some()
            || self.mode == RunMode::Script
            || self
                .worker_origin
                .as_ref()
                .is_some_and(|(_, _, script)| *script))
            && let Some((name, _)) = self.diagnostic_location()
        {
            arguments.push(name.into());
        }
        let mut child = self.spawn_shell(
            &executable,
            &arguments,
            [
                streams.input.as_ref(),
                Some(&writer),
                streams.errors.as_ref(),
            ],
            Some(streams),
        )?;
        drop(writer);
        let (send, capture) = mpsc::channel();
        std::thread::Builder::new().spawn(move || {
            let mut output = Vec::new();
            let result = reader.read_to_end(&mut output).map(|_| output);
            let _ = send.send(result);
        })?;
        let status = child
            .wait()?
            .ok_or_else(|| io::Error::from(io::ErrorKind::Interrupted))?;
        self.record_child_completion();
        let mut output = loop {
            match capture.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => break result?,
                Err(mpsc::RecvTimeoutError::Timeout) if children::interrupted() => {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("command substitution reader failed"));
                }
            }
        };
        let length = output.len();
        output.retain(|byte| *byte != 0);
        if output.len() != length {
            eprintln!("wbash: warning: command substitution: ignored null byte in input");
        }
        output.truncate(
            output
                .iter()
                .rposition(|&byte| byte != b'\n')
                .map_or(0, |position| position + 1),
        );
        Ok((shell_text::from_bytes(&output).into_owned(), status))
    }

    fn interrupt(&self) -> i32 {
        let signal = children::console_signal();
        if let Some(group) = &self.group
            && let Err(error) = group.terminate(128 + signal as u32)
        {
            eprintln!("wbash: cannot terminate child processes: {error}");
        }
        128 + signal
    }

    fn finish(&mut self, status: i32) -> i32 {
        let status = if children::interrupted() {
            self.interrupt()
        } else {
            status
        };
        #[cfg(not(windows))]
        for substitution in std::mem::take(&mut self.output_process_substitutions) {
            let path = substitution.path.clone();
            let mut streams = substitution.streams;
            let input = match OpenOptions::new().read(true).open(&path) {
                Ok(input) => input,
                Err(error) => {
                    eprintln!("wbash: cannot open process substitution: {error}");
                    let _ = std::fs::remove_file(path);
                    continue;
                }
            };
            streams.input = Some(input);
            if let Err(error) = self.start_background(&substitution.source, Some(&streams)) {
                eprintln!("wbash: cannot start process substitution: {error}");
                let _ = std::fs::remove_file(path);
                continue;
            }
            if let Some(pid) = self.state.last_background_pid {
                let _ = self.wait_background(pid);
            }
        }
        for job in std::mem::take(&mut self.process_substitution_pids) {
            #[cfg(windows)]
            let connected = {
                let deadline = std::time::Instant::now() + Duration::from_millis(100);
                while !job.connected.load(Ordering::Acquire) && std::time::Instant::now() < deadline
                {
                    if let Some(index) = self
                        .state
                        .background_jobs
                        .iter_mut()
                        .position(|background| background.pid == job.pid)
                    {
                        if job.connected.load(Ordering::Acquire)
                            || self.state.background_jobs[index]
                                .try_wait()
                                .ok()
                                .flatten()
                                .is_some()
                        {
                            break;
                        }
                    } else {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                job.connected.load(Ordering::Acquire)
            };
            #[cfg(windows)]
            if !connected {
                job.cancellation.cancel();
            }
            #[cfg(windows)]
            if let Some(index) = self
                .state
                .background_jobs
                .iter_mut()
                .position(|background| background.pid == job.pid)
                && !connected
            {
                match self.state.background_jobs[index].try_wait() {
                    Ok(None) => {
                        let _ = self.state.background_jobs[index].terminate(1);
                    }
                    Ok(Some(_)) => {}
                    Err(error) => {
                        eprintln!("wbash: cannot poll process substitution: {error}");
                    }
                }
            }
            if self
                .state
                .background_jobs
                .iter()
                .any(|background| background.pid == job.pid)
                && let Err(error) = self.wait_background(job.pid)
            {
                eprintln!("wbash: cannot wait for process substitution: {error}");
            }
            #[cfg(windows)]
            if let Some(connection) = job.connection {
                match connection.join() {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) if error.kind() == io::ErrorKind::Interrupted => {}
                    Ok(Err(error)) => {
                        eprintln!("wbash: cannot connect process substitution: {error}");
                    }
                    Err(_) => {
                        eprintln!("wbash: process substitution connection thread panicked");
                    }
                }
            }
        }
        if let Some(group) = &self.group
            && let Err(error) = group.allow_remaining_processes()
        {
            eprintln!("wbash: cannot release child processes: {error}");
        }
        #[cfg(not(windows))]
        for path in &self.process_substitution_paths {
            let _ = std::fs::remove_file(path);
        }
        status
    }
}

struct SessionExpansion<'a, 'state> {
    session: &'a mut Session<'state>,
    streams: &'a Streams,
}

impl ExpansionContext for SessionExpansion<'_, '_> {
    fn variable(&self, name: &str) -> Option<OsString> {
        if name == "LINENO" {
            return Some(OsString::from(self.session.line.to_string()));
        }
        if name == "BASH_COMMAND" {
            if let Some(command) = &self.session.state.debug_trap_command {
                return Some(command.into());
            }
            if let Some(command) = &self.session.state.err_trap_command {
                return Some(command.into());
            }
        }
        if name == "-" {
            let options = [
                ('a', "allexport"),
                ('e', "errexit"),
                ('f', "noglob"),
                ('h', "hashall"),
                ('m', "monitor"),
                ('u', "nounset"),
                ('x', "xtrace"),
                ('B', "braceexpand"),
                ('E', "errtrace"),
                ('P', "physical"),
            ];
            let flags: String = options
                .into_iter()
                .filter(|&(_, option)| self.session.state.set_option_enabled(option))
                .map(|(flag, _)| flag)
                .collect();
            return Some(flags.into());
        }
        self.session.state.variable(name)
    }

    fn nameref_target(&self, name: &str) -> Option<String> {
        self.session.state.nameref_target(name)
    }

    fn array_entries(&self, name: &str) -> Option<Vec<(usize, OsString)>> {
        self.session.state.array_entries(name)
    }

    fn array_has_value(&self, name: &str) -> bool {
        self.session.state.array_has_value(name)
    }

    fn array_values(&self, name: &str) -> Option<Vec<OsString>> {
        if let Some(entries) = self.session.state.associative_array_entries(name) {
            return Some(entries.map(|(_, value)| OsString::from(value)).collect());
        }
        self.array_entries(name)
            .map(|entries| entries.into_iter().map(|(_, value)| value).collect())
            .or_else(|| self.variable(name).map(|value| vec![value]))
    }

    fn array_keys(&self, name: &str) -> Vec<OsString> {
        if let Some(entries) = self.session.state.associative_array_entries(name) {
            return entries.map(|(key, _)| OsString::from(key)).collect();
        }
        if let Some(entries) = self.array_entries(name) {
            return entries
                .into_iter()
                .map(|(index, _)| OsString::from(index.to_string()))
                .collect();
        }
        self.variable(name)
            .map(|_| OsString::from("0"))
            .into_iter()
            .collect()
    }

    fn variable_names(&self, prefix: &str) -> Vec<String> {
        self.session.state.variable_names(prefix)
    }

    fn is_associative_array(&self, name: &str) -> bool {
        self.session.state.is_associative_array(name)
    }

    fn attribute_transform(&self, name: &str) -> Option<String> {
        let binding = self.session.state.declaration_binding(name)?;
        Some(
            binding
                .declaration_flags()
                .trim_start_matches('-')
                .to_owned(),
        )
    }

    fn declaration_transform(&self, name: &str) -> Option<String> {
        let binding = self.session.state.declaration_binding(name)?;
        if self.array_entries(name).is_some() || self.session.state.is_associative_array(name) {
            return None;
        }
        let value = self.session.state.variable(name)?;
        let flags = binding.declaration_flags();
        Some(if flags == "--" {
            format!(
                "{name}={}",
                crate::shell_state::quote_declaration_value(&value)
            )
        } else {
            let value = value
                .to_string_lossy()
                .replace('\\', "\\\\")
                .replace('\'', "'\\''");
            format!("declare {flags} {name}='{value}'")
        })
    }

    fn associative_array_element(&self, name: &str, key: &str) -> Option<OsString> {
        self.session.state.associative_array_element(name, key)
    }

    fn array_element(&self, name: &str, index: i64) -> Option<OsString> {
        let state = &self.session.state;
        if state.invalid_negative_array_subscript(name, index) {
            self.session.runtime_diagnostic_shared(
                self.streams,
                &format_args!("{name}: bad array subscript"),
            );
            return None;
        }
        if index == 0 && !state.is_indexed_array(name) {
            return state.variable(name);
        }
        state.array_element(name, index)
    }

    fn nounset(&self) -> bool {
        self.session.state.nounset
    }

    fn assign(&mut self, name: &str, value: &str) -> io::Result<()> {
        self.session.state.assign(name, value)
    }

    fn substitute(&mut self, source: &str, status: i32) -> io::Result<(String, i32)> {
        self.session.substitute(source, self.streams, status)
    }

    fn process_substitution(&mut self, source: &str, input: bool) -> io::Result<OsString> {
        #[cfg(windows)]
        {
            let pipe = children::ProcessSubstitutionPipe::new(input)?;
            let path = pipe.path().to_owned();
            let mut streams = if input {
                Streams::default()
            } else {
                self.streams.try_clone()?
            };
            if input {
                streams.output = Some(pipe.server_clone()?);
            } else {
                streams.input = Some(pipe.server_clone()?);
            }
            self.session
                .start_process_substitution(source, &streams, pipe)?;
            Ok(shell_text::from_native(&path))
        }

        #[cfg(not(windows))]
        {
            let temporary = NamedTempFile::new()?;
            let (_, path) = temporary.keep()?;
            if !input {
                self.session
                    .output_process_substitutions
                    .push(OutputProcessSubstitution {
                        source: source.to_owned(),
                        path: path.clone(),
                        streams: self.streams.try_clone()?,
                    });
                self.session.process_substitution_paths.push(path.clone());
                return Ok(shell_text::from_native(path.as_os_str()));
            }
            let streams = Streams {
                output: Some(OpenOptions::new().write(true).open(&path)?),
                ..Streams::default()
            };
            if let Err(error) = self.session.start_background(source, Some(&streams)) {
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
            if let Some(pid) = self.session.state.last_background_pid {
                self.session.wait_background(pid)?;
            }
            self.session.process_substitution_paths.push(path.clone());
            Ok(shell_text::from_native(path.as_os_str()))
        }
    }

    fn arithmetic(&mut self, expression: &str) -> io::Result<i64> {
        crate::shell_arithmetic::evaluate(expression, self.session.state)
    }

    fn fail_expansion(&mut self, message: String) -> io::Error {
        self.session.discard_input = true;
        io::Error::other(message)
    }

    fn posix(&self) -> bool {
        self.session.state.posix
    }

    fn pattern_locale(&self) -> glob::PatternLocale {
        self.session.pattern_locale()
    }

    fn pattern_case_insensitive(&self) -> bool {
        self.session.state.shopt_enabled("nocasematch")
    }

    fn pattern_matches(&self, pattern: &Word, text: &[u8]) -> bool {
        glob::matches_word_bytes(
            pattern,
            text,
            self.session.pattern_locale(),
            self.session.state.shopt_enabled("extglob"),
            self.session.state.shopt_enabled("globasciiranges"),
        )
    }

    fn pattern_matcher(&self, pattern: &Word) -> glob::PatternMatcher {
        glob::PatternMatcher::new(
            pattern,
            self.session.pattern_locale(),
            self.session.state.shopt_enabled("extglob"),
            self.session.state.shopt_enabled("nocasematch"),
            self.session.state.shopt_enabled("globasciiranges"),
        )
    }

    fn shell_pid(&self) -> u32 {
        self.session.state.shell_pid()
    }

    fn last_background_pid(&self) -> Option<u32> {
        self.session.state.last_background_pid
    }
}

fn run_pipeline(
    stages: Vec<Stage>,
    inverted: bool,
    session: &mut Session,
    inherited: Option<&Streams>,
) -> Option<i32> {
    let snapshot_count = session.snapshots.len();
    let result = run_pipeline_inner(stages, inverted, session, inherited);
    session.snapshots.truncate(snapshot_count);
    result
}

fn run_pipeline_inner(
    mut stages: Vec<Stage>,
    inverted: bool,
    session: &mut Session,
    inherited: Option<&Streams>,
) -> Option<i32> {
    if stages.is_empty() {
        session.state.update_pipeline_status([0]);
        return Some(0);
    }
    let base = if session.exec_redirected {
        session.exec_streams.try_clone()
    } else if let Some(inherited) = inherited {
        inherited.try_clone()
    } else {
        session.exec_streams.try_clone()
    };
    if stages.len() == 1 {
        let streams = match base {
            Ok(streams) => streams,
            Err(error) => {
                eprintln!("wbash: cannot duplicate command streams: {error}");
                session.state.update_pipeline_status([1]);
                return Some(session.handle_failure(1, None, inherited));
            }
        };
        let mut stage = stages.pop().unwrap();
        let command = stage.source.take();
        session.last_command = command.clone();
        session.function_failure_command = None;
        let test = matches!(
            stage.compound,
            Some(shell::CompoundCommand::Arithmetic(_) | shell::CompoundCommand::Conditional(_))
        );
        let records_status = test
            || matches!(
                stage.compound,
                None | Some(shell::CompoundCommand::Subshell { .. })
            );
        #[cfg(windows)]
        let saved_foreground = std::mem::replace(
            &mut session.foreground_command,
            (session.mode == RunMode::Interactive
                && inherited.is_none()
                && !session.exec_redirected
                && stage.compound.is_none()
                && stage.redirects.is_empty())
            .then(|| command.clone())
            .flatten(),
        );
        let result = start(stage, streams, false, session);
        let function_failure_command = session.function_failure_command.take();
        #[cfg(windows)]
        {
            session.foreground_command = saved_foreground;
        }
        let check_failure = !matches!(result, StageResult::CompoundStatus(_));
        let status = result.wait_with_chld_trap(session)?;
        if records_status {
            session.state.update_pipeline_status([if test && inverted {
                i32::from(status == 0)
            } else {
                status
            }]);
        }
        return Some(if check_failure {
            session.handle_failure(
                status,
                function_failure_command.as_deref().or(command.as_deref()),
                inherited,
            )
        } else {
            status
        });
    }
    let streams = match base.and_then(|base| pipe_streams(stages.len(), Some(&base))) {
        Ok(streams) => streams,
        Err(error) => {
            eprintln!("wbash: cannot create pipe: {error}");
            session.state.update_pipeline_status([1]);
            return Some(session.handle_failure(1, None, inherited));
        }
    };
    let pipefail = session.state.set_option_enabled("pipefail");
    let lastpipe =
        session.state.shopt_enabled("lastpipe") && !session.state.set_option_enabled("monitor");
    let command = stages.last().and_then(|stage| stage.source.clone());
    let mut results = Vec::with_capacity(stages.len());
    let mut stages = stages.into_iter().zip(streams);
    let last_stage = lastpipe.then(|| stages.next_back().unwrap());
    for (mut stage, streams) in stages {
        if children::interrupted() {
            return None;
        }
        let debug_command = stage.source.as_deref().map(str::trim).unwrap_or_default();
        if stage.compound.is_none()
            && !debug_command.is_empty()
            && session.run_debug_trap(debug_command, inherited)
        {
            return Some(session.status);
        }
        let source = stage.substitution_source.take().or_else(|| {
            let declaration = stage
                .words
                .first()
                .is_some_and(|word| is_variable_declaration(&word.text) || word.text == "readonly");
            stage.source.take_if(|_| {
                declaration
                    && stage.words[1..]
                        .iter()
                        .any(|word| declaration_assignment(&word.text).is_some())
            })
        });
        results.push(if let Some(source) = source {
            let mut streams = streams;
            if stage.pipe_stderr {
                streams.errors = match streams.output.as_ref().map(File::try_clone).transpose() {
                    Ok(errors) => errors,
                    Err(error) => {
                        eprintln!("wbash: cannot duplicate pipe stderr: {error}");
                        return Some(1);
                    }
                };
            }
            let previous_status = session.status.to_string();
            let loop_depth = session.loop_depth.to_string();
            let flag = if stage.compound.is_some() {
                STAGE_FLAG
            } else {
                EXPANSION_STAGE_FLAG
            };
            let nested_subshell = stage.compound.as_ref().is_some_and(|compound| {
                matches!(compound, shell::CompoundCommand::Subshell { .. })
            });
            match std::env::current_exe().and_then(|exe| {
                Ok((
                    exe,
                    if nested_subshell {
                        session.snapshot_at_current_depth()?
                    } else {
                        session.snapshot()?
                    },
                ))
            }) {
                Ok((executable, snapshot)) => spawn_pipeline_shell(
                    session,
                    &mut streams,
                    OsStr::new("pipeline stage"),
                    &executable,
                    &[
                        flag.into(),
                        source.into(),
                        snapshot,
                        previous_status.into(),
                        loop_depth.into(),
                    ],
                ),
                Err(error) => launch_failed(&mut streams, OsStr::new("pipeline stage"), error, 126),
            }
        } else {
            let mut streams = streams;
            if stage.pipe_stderr {
                streams.errors = match streams.output.as_ref().map(File::try_clone).transpose() {
                    Ok(errors) => errors,
                    Err(error) => {
                        eprintln!("wbash: cannot duplicate pipe stderr: {error}");
                        return Some(1);
                    }
                };
            }
            let was_in_pipeline = std::mem::replace(&mut session.expansion_in_pipeline, true);
            let result = start(stage, streams, true, session);
            session.expansion_in_pipeline = was_in_pipeline;
            result
        });
    }
    let last = if let Some((stage, streams)) = last_stage {
        if children::interrupted() {
            return None;
        }
        let debug_command = stage.source.as_deref().map(str::trim).unwrap_or_default();
        if stage.compound.is_none()
            && !debug_command.is_empty()
            && session.run_debug_trap(debug_command, inherited)
        {
            return Some(session.status);
        }
        let exec_redirected = std::mem::take(&mut session.exec_redirected);
        let saved_input = session.exec_streams.input.take();
        let result = start(stage, streams, false, session);
        session.exec_streams.input = saved_input;
        session.exec_redirected |= exec_redirected;
        Some(result)
    } else {
        None
    };
    let statuses = results
        .into_iter()
        .chain(last)
        .map(|result| result.wait_with_chld_trap(session))
        .collect::<Option<Vec<_>>>()?;
    let last_status = *statuses.last().unwrap();
    if session.exit_requested || session.return_requested {
        return Some(last_status);
    }
    let status = if pipefail {
        statuses
            .iter()
            .rev()
            .copied()
            .find(|status| *status != 0)
            .unwrap_or(0)
    } else {
        last_status
    };
    session.state.update_pipeline_status(statuses);
    Some(session.handle_failure(status, command.as_deref(), inherited))
}

fn pipe_streams(count: usize, inherited: Option<&Streams>) -> io::Result<Vec<Streams>> {
    let mut streams = Vec::with_capacity(count);
    let mut pipe_input = None;
    for index in 0..count {
        let mut stage = inherited
            .map(Streams::try_clone)
            .transpose()?
            .unwrap_or_default();
        if index != 0 {
            stage.input = pipe_input.take();
        }
        if index + 1 < count {
            let (reader, writer) = io::pipe()?;
            stage.output = Some(file_from_pipe(writer));
            pipe_input = Some(file_from_pipe(reader));
        }
        streams.push(stage);
    }

    Ok(streams)
}

#[cfg(windows)]
fn file_from_pipe(pipe: impl Into<std::os::windows::io::OwnedHandle>) -> File {
    File::from(pipe.into())
}

#[cfg(unix)]
fn file_from_pipe(pipe: impl Into<std::os::fd::OwnedFd>) -> File {
    File::from(pipe.into())
}

fn declaration_options(stage: &Stage) -> impl Iterator<Item = &Word> {
    let end = stage
        .array_assignments
        .first()
        .map_or(stage.words.len(), |(position, _)| *position);
    stage.words[..end].iter().skip(1).take_while(|word| {
        word.text.len() > 1 && word.text != "--" && word.text.starts_with(['-', '+'])
    })
}

fn declaration_attribute(stage: &Stage, attribute: u8) -> Option<bool> {
    let mut enabled = None;
    for word in declaration_options(stage) {
        let options_on = word.text.starts_with('-');
        for option in word.text.as_bytes().iter().skip(1) {
            if *option == attribute {
                enabled = Some(options_on);
            }
        }
    }
    enabled
}

fn is_variable_declaration(program: &str) -> bool {
    matches!(program, "declare" | "local" | "typeset")
}

fn declaration_assignment(operand: &str) -> Option<(&str, Option<&str>, &str, bool)> {
    if let Some((name, index, value, append)) = shell::indexed_assignment(operand) {
        return Some((name, Some(index), value, append));
    }
    shell::scalar_assignment(operand).map(|(name, value, append)| (name, None, value, append))
}

#[derive(Default)]
struct ArrayDeclaration {
    scope: Option<VariableScope>,
    associative: bool,
    integer: Option<bool>,
    case: CaseAttributes,
    export: bool,
}

impl ArrayDeclaration {
    fn scope(&self, state: &ShellState, name: &str) -> VariableScope {
        self.scope.unwrap_or_else(|| state.variable_scope(name))
    }

    fn assign(
        &self,
        assignment: shell::ArrayAssignment,
        session: &mut Session<'_>,
        streams: &Streams,
        substitution_status: &mut Option<i32>,
    ) -> io::Result<()> {
        let shell::ArrayAssignment {
            name,
            values,
            append,
        } = assignment;
        let scope = self.scope(session.state, &name);
        session
            .state
            .check_writable_at(scope, &name)
            .map_err(io::Error::other)?;
        if self.scope.is_some() {
            session
                .state
                .prepare_declaration(scope, &name)
                .map_err(io::Error::other)?;
            if let Some(enabled) = self.integer {
                session
                    .state
                    .set_integer_attribute(scope, &name, enabled)
                    .map_err(io::Error::other)?;
            }
            session.state.set_case_attributes(scope, &name, &self.case);
        }
        if self.associative || session.state.is_associative_array_at(scope, &name) {
            session.assign_associative_initializer(
                scope,
                &name,
                values,
                append,
                substitution_status,
                streams,
            )?;
        } else {
            session.assign_indexed_initializer(
                scope,
                &name,
                values,
                append,
                substitution_status,
                streams,
            )?;
        }
        if self.export {
            session.state.set_export_attribute(scope, &name, true);
        }
        Ok(())
    }
}

fn assign_parsed_array(
    declaration: &ArrayDeclaration,
    mut assignment: shell::ArrayAssignment,
    session: &mut Session<'_>,
    streams: &mut Streams,
    substitution_status: &mut Option<i32>,
    in_pipeline: bool,
) -> Result<(), StageResult> {
    if let Some((array_name, _)) = shell::array_parameter(&assignment.name) {
        if let Err(error) = session.state.check_writable(array_name) {
            session.runtime_diagnostic(streams, &error);
        } else {
            session.runtime_diagnostic(
                streams,
                &format_args!("{}: cannot assign list to array member", assignment.name),
            );
        }
        session.discard_input = !in_pipeline;
        return Err(StageResult::Status(1));
    }
    if let Some(target) = session.state.nameref_target(&assignment.name)
        && shell::array_parameter(&target).is_some()
    {
        session.runtime_diagnostic(streams, &format_args!("`{target}': not a valid identifier"));
        return Err(StageResult::Status(1));
    }
    if declaration.scope.is_none() && session.state.nameref_target(&assignment.name).is_some() {
        assignment.name = session.state.resolved_reference_name(&assignment.name);
    }
    match declaration.assign(assignment, session, streams, substitution_status) {
        Err(error) if is_readonly_error(&error) => {
            session.runtime_diagnostic(streams, &error);
            Err(StageResult::Status(1))
        }
        Err(error) => {
            let message = session
                .state
                .function_stack
                .last()
                .map_or_else(|| error.to_string(), |name| format!("{name}: {error}"));
            let line = session
                .state
                .function_stack
                .last()
                .is_some()
                .then(|| session.line.saturating_sub(1));
            if let Some(line) = line {
                session.runtime_diagnostic_at_line(streams, line, &message);
            } else {
                session.runtime_diagnostic(streams, &message);
            }
            Err(StageResult::Status(1))
        }
        Ok(()) => Ok(()),
    }
}

fn trace_word(value: &str) -> String {
    let contains_metacharacters = value.starts_with(['#', '~'])
        || value.contains([
            ' ', '\t', '\n', '\'', '"', '\\', '|', '&', ';', '(', ')', '<', '>', '!', '{', '}',
            '*', '[', '?', ']', '^', '$', '`',
        ])
        || value.contains("=~")
        || value.contains(":~")
        || value
            .chars()
            .any(|character| shell_text::escaped_byte(character).is_some());
    if contains_metacharacters || value.is_empty() {
        shell::quote_reusable(value)
    } else if value.contains(char::is_control) {
        crate::printf::ansi_c_quote(&shell_text::bytes(value))
    } else {
        value.to_owned()
    }
}

fn trace_assignment(
    session: &mut Session<'_>,
    streams: &Streams,
    name: &str,
    value: &str,
    append: bool,
) {
    let operator = if append { "+=" } else { "=" };
    if value.is_empty() {
        session.trace(streams, format_args!("{name}{operator}"));
    } else {
        session.trace(
            streams,
            format_args!("{name}{operator}{}", trace_word(value)),
        );
    }
}

fn start(
    mut stage: Stage,
    mut streams: Streams,
    in_pipeline: bool,
    session: &mut Session,
) -> StageResult {
    if session.state.set_option_enabled("noexec") {
        return StageResult::Status(0);
    }
    let mut substitution_status = None;
    let mut array_declaration = ArrayDeclaration::default();
    if !stage.array_assignments.is_empty() {
        let program = stage.words.first().map(|word| word.text.as_str());
        let declaration = program.is_some_and(is_variable_declaration);
        let export_command = program == Some("export");
        let declaration_command = stage.compound.is_none()
            && (declaration || program == Some("readonly") || export_command);
        if (!stage.words.is_empty() || stage.compound.is_some())
            && (!declaration_command || in_pipeline)
        {
            return expansion_failed(
                &mut streams,
                io::Error::other("array assignment cannot be combined with a command"),
                session,
            );
        }
        if program == Some("local") && !session.state.in_function() {
            session.runtime_diagnostic(
                &mut streams,
                &format_args!("local: can only be used in a function"),
            );
            return StageResult::Status(1);
        }
        array_declaration.scope = declaration.then(|| {
            session
                .state
                .declaration_scope(declaration_attribute(&stage, b'g') == Some(true))
        });
        array_declaration.associative =
            declaration_command && declaration_attribute(&stage, b'A') == Some(true);
        array_declaration.export = export_command;
        array_declaration.integer = array_declaration
            .scope
            .and_then(|_| declaration_attribute(&stage, b'i'));
        for options in declaration_options(&stage) {
            for flag in options.text[1..].bytes() {
                array_declaration
                    .case
                    .parse(flag, options.text.starts_with('-'));
            }
        }
        if !declaration_command {
            for (_, assignment) in stage.array_assignments {
                if let Err(result) = assign_parsed_array(
                    &array_declaration,
                    assignment,
                    session,
                    &mut streams,
                    &mut substitution_status,
                    in_pipeline,
                ) {
                    return result;
                }
            }
            if let Err(error) =
                streams.redirect_all(stage.redirects, session, &mut substitution_status)
            {
                let result = expansion_failed(&mut streams, error, session);
                streams.close_dynamic_descriptors(session.state);
                return result;
            }
            let result = StageResult::Status(substitution_status.unwrap_or(0));
            streams.close_dynamic_descriptors(session.state);
            return result;
        }
    }
    let prefix_count = stage
        .words
        .iter()
        .take_while(|word| word.is_assignment())
        .count();
    let source_command = stage.words.get(prefix_count).is_some_and(|word| {
        matches!(word.text.as_str(), "." | "source")
            && !session.state.functions.contains_key(&word.text)
    });
    if prefix_count > 0
        && prefix_count < stage.words.len()
        && !source_command
        && !session.state.set_option_enabled("keyword")
    {
        let assignment_words: Vec<_> = stage.words.drain(..prefix_count).collect();
        let mut assignments = Vec::with_capacity(assignment_words.len());
        let mut temporary = Vec::with_capacity(assignment_words.len());
        let mut substitution_status = None;
        for assignment in assignment_words {
            let word =
                match session.resolve_word(assignment, true, &mut substitution_status, &streams) {
                    Ok(word) => word,
                    Err(error) if is_readonly_error(&error) => {
                        for assignment in temporary.into_iter().rev() {
                            session.state.pop_temporary_assignment(assignment);
                        }
                        session.runtime_diagnostic(&mut streams, &error);
                        return StageResult::Status(1);
                    }
                    Err(error) => {
                        for assignment in temporary.into_iter().rev() {
                            session.state.pop_temporary_assignment(assignment);
                        }
                        return expansion_failed(&mut streams, error, session);
                    }
                };
            session.flush_nameref_diagnostics(&mut streams);
            let Some((name, value, append)) = shell::scalar_assignment(&word.text) else {
                continue;
            };
            if let Err(error) = session.state.check_writable(name) {
                for assignment in temporary.into_iter().rev() {
                    session.state.pop_temporary_assignment(assignment);
                }
                session.runtime_diagnostic(&mut streams, &error);
                return StageResult::Status(1);
            }
            match session
                .state
                .push_temporary_assignment(name.to_owned(), value.to_owned(), append)
            {
                Ok(assignment) => temporary.push(assignment),
                Err(error) => {
                    for assignment in temporary.into_iter().rev() {
                        session.state.pop_temporary_assignment(assignment);
                    }
                    return expansion_failed(&mut streams, error, session);
                }
            }
            assignments.push((name.to_owned(), value.to_owned(), append));
        }
        stage.prefix_assignments = assignments;
        for assignment in temporary.into_iter().rev() {
            session.state.pop_temporary_assignment(assignment);
        }
        return start(stage, streams, in_pipeline, session);
    }
    if in_pipeline
        && let Some(name) = stage
            .words
            .first()
            .map(|word| word.text.as_str())
            .filter(|name| session.state.functions.contains_key(*name))
        && let Some(source) = stage.source
    {
        let (executable, snapshot) =
            match std::env::current_exe().and_then(|exe| Ok((exe, session.snapshot()?))) {
                Ok(result) => result,
                Err(error) => return launch_failed(&mut streams, OsStr::new(name), error, 126),
            };
        return spawn_shell(
            session,
            &mut streams,
            OsStr::new(name),
            &executable,
            &[
                STAGE_FLAG.into(),
                source.into(),
                snapshot,
                session.status.to_string().into(),
                session.loop_depth.to_string().into(),
            ],
        );
    }
    if let Some(compound) = stage.compound {
        if !stage.words.is_empty() {
            return expansion_failed(
                &mut streams,
                io::Error::other("unexpected words or redirections after if compound command"),
                session,
            );
        }
        let mut substitution_status = None;
        for redirect in stage.redirects {
            if let Err(error) = streams.redirect(redirect, session, &mut substitution_status) {
                let result = expansion_failed(&mut streams, error, session);
                streams.close_dynamic_descriptors(session.state);
                return result;
            }
        }
        let check_errexit = matches!(
            compound,
            shell::CompoundCommand::Arithmetic(_)
                | shell::CompoundCommand::Conditional(_)
                | shell::CompoundCommand::Subshell { .. }
        );
        let scope = if matches!(
            compound,
            shell::CompoundCommand::Group(_)
                | shell::CompoundCommand::If(_)
                | shell::CompoundCommand::For(_)
                | shell::CompoundCommand::Select(_)
                | shell::CompoundCommand::ArithmeticFor(_)
                | shell::CompoundCommand::While(_)
                | shell::CompoundCommand::Case(_)
        ) {
            match RedirectScope::enter(session, &streams) {
                Ok(scope) => scope,
                Err(error) => return launch_failed(&mut streams, OsStr::new("redirect"), error, 1),
            }
        } else {
            None
        };
        let status = match compound {
            crate::shell::CompoundCommand::Subshell { body, first_line } => {
                let worker = std::env::current_exe()
                    .and_then(|executable| Ok((executable, session.snapshot()?)));
                match worker {
                    Ok((executable, snapshot)) => {
                        let mut operands = vec![
                            STAGE_FLAG.into(),
                            body.into(),
                            snapshot,
                            session.status.to_string().into(),
                            session.loop_depth.to_string().into(),
                        ];
                        if let Some((name, line)) = session.diagnostic_location() {
                            let first_line = line.saturating_sub(stage.line - first_line);
                            operands.extend([name.into(), first_line.to_string().into()]);
                            if session.source_file.is_some()
                                || session.mode == RunMode::Script
                                || session
                                    .worker_origin
                                    .as_ref()
                                    .is_some_and(|(_, _, script)| *script)
                            {
                                operands.push("script".into());
                            }
                        }
                        spawn_shell(
                            session,
                            &mut streams,
                            OsStr::new("subshell"),
                            &executable,
                            &operands,
                        )
                        .wait_with_chld_trap(session)
                        .unwrap_or(126)
                    }
                    Err(error) => launch_failed(&mut streams, OsStr::new("subshell"), error, 126)
                        .wait_with_chld_trap(session)
                        .unwrap_or(126),
                }
            }
            crate::shell::CompoundCommand::Arithmetic(expression) => {
                let value = crate::shell::arithmetic_word(&expression)
                    .and_then(|word| {
                        session.resolve_word(word, true, &mut substitution_status, &streams)
                    })
                    .and_then(|word| {
                        session.trace(&streams, format_args!("(( {} ))", word.text));
                        crate::shell_arithmetic::evaluate(&word.text, session.state)
                    });
                match value {
                    Ok(value) => i32::from(value == 0),
                    Err(error) if is_readonly_error(&error) => {
                        session.runtime_diagnostic(&mut streams, &error);
                        1
                    }
                    Err(error) if UnboundParameter::is(&error) => {
                        return expansion_failed(&mut streams, error, session);
                    }
                    Err(error) => {
                        let error = if crate::shell_arithmetic::ArithmeticSyntaxError::is(&error) {
                            crate::shell_arithmetic::ArithmeticSyntaxError::prefixed_error(
                                &error, "((: ",
                            )
                        } else {
                            error
                        };
                        session.expansion_diagnostic(&streams, &error);
                        1
                    }
                }
            }
            crate::shell::CompoundCommand::FunctionDefinition {
                name,
                body,
                redirects,
            } => {
                if session.state.posix && !shell::valid_variable_name(&name) {
                    session.runtime_diagnostic(
                        &mut streams,
                        &format_args!("`{name}': not a valid identifier"),
                    );
                    session.abort_sequence = true;
                    return StageResult::Status(2);
                }
                let first_line = if body.contains('\n') {
                    session.line.saturating_sub(body.lines().count()).max(1)
                } else {
                    session.line
                };
                let definition_source = session
                    .diagnostic_location()
                    .map(|(source, _)| shell_text::encode(&source.to_string_lossy()).into_owned());
                if session.state.define_function(
                    name.clone(),
                    body,
                    redirects,
                    first_line,
                    definition_source,
                ) {
                    0
                } else {
                    session.runtime_diagnostic(
                        &mut streams,
                        &format_args!("{name}: readonly function"),
                    );
                    1
                }
            }
            crate::shell::CompoundCommand::Coproc { name, source } => {
                match session.start_coprocess(&name, &source, &streams) {
                    Ok(()) => 0,
                    Err(error) => {
                        session.runtime_diagnostic(&mut streams, &error);
                        1
                    }
                }
            }
            crate::shell::CompoundCommand::Group(commands) => {
                run_sequence(commands, session, Some(&streams));
                session.status
            }
            crate::shell::CompoundCommand::Conditional(compound) => {
                run_conditional(compound, &mut streams, session)
            }
            crate::shell::CompoundCommand::If(compound) => run_if(compound, &streams, session),
            crate::shell::CompoundCommand::For(compound) => {
                session.within_loop(|session| run_for(compound, &mut streams, session))
            }
            crate::shell::CompoundCommand::Select(compound) => {
                session.within_loop(|session| run_select(compound, &mut streams, session))
            }
            crate::shell::CompoundCommand::ArithmeticFor(compound) => {
                session.within_loop(|session| run_arithmetic_for(compound, &mut streams, session))
            }
            crate::shell::CompoundCommand::While(compound) => {
                session.within_loop(|session| run_while(compound, &mut streams, session))
            }
            crate::shell::CompoundCommand::Case(compound) => {
                run_case(compound, &mut streams, session)
            }
        };
        if let Some(scope) = scope {
            scope.leave(session);
        }
        let result = if check_errexit {
            StageResult::Status(status)
        } else {
            StageResult::CompoundStatus(status)
        };
        streams.close_dynamic_descriptors(session.state);
        return result;
    }
    let source_prefix = if source_command {
        stage.words.drain(..prefix_count).collect()
    } else {
        Vec::new()
    };
    let assignment_only = !stage.words.is_empty() && stage.words.iter().all(Word::is_assignment);
    let keyword_assignments = session.state.set_option_enabled("keyword") && !assignment_only;
    let mut words: Vec<OsString> = Vec::new();
    let mut assignment_temporaries = Vec::new();
    let associative_declaration = declaration_attribute(&stage, b'A') == Some(true);
    let declaration_scope = session
        .state
        .declaration_scope(declaration_attribute(&stage, b'g') == Some(true));
    let export_with_arrays = !stage.array_assignments.is_empty()
        && stage
            .words
            .first()
            .is_some_and(|word| word.text == "export");
    let export_option_count = if export_with_arrays {
        stage
            .words
            .iter()
            .skip(1)
            .take_while(|word| {
                word.text.len() > 1 && word.text.starts_with(['-', '+']) && word.text != "--"
            })
            .count()
    } else {
        0
    };
    let mut arrays = stage.array_assignments.into_iter().peekable();
    for (position, word) in stage.words.into_iter().map(Some).chain([None]).enumerate() {
        while let Some((_, assignment)) = arrays.next_if(|(index, _)| *index == position) {
            let name = assignment.name.clone();
            if let Err(result) = assign_parsed_array(
                &array_declaration,
                assignment,
                session,
                &mut streams,
                &mut substitution_status,
                in_pipeline,
            ) {
                return result;
            }
            words.push(name.into());
        }
        let Some(word) = word else { break };
        if export_with_arrays && position > 0 && position <= export_option_count {
            continue;
        }
        let declaration = words
            .first()
            .and_then(|program| program.to_str())
            .is_some_and(is_variable_declaration);
        let assignment = assignment_only
            || words.first().is_some_and(|program| {
                matches!(program.to_str(), Some("export" | "alias" | "readonly"))
            }) && word.is_assignment()
            || declaration && word.is_assignment()
            || keyword_assignments && word.is_assignment();
        let word = match session.resolve_word(word, assignment, &mut substitution_status, &streams)
        {
            Ok(word) => word,
            Err(error) if is_readonly_error(&error) => {
                for assignment in assignment_temporaries.into_iter().rev() {
                    session.state.pop_temporary_assignment(assignment);
                }
                session.runtime_diagnostic(&mut streams, &error);
                if session.state.posix {
                    session.abort_sequence = true;
                }
                return StageResult::Status(1);
            }
            Err(error) => {
                for assignment in assignment_temporaries.into_iter().rev() {
                    session.state.pop_temporary_assignment(assignment);
                }
                return expansion_failed(&mut streams, error, session);
            }
        };
        session.flush_nameref_diagnostics(&mut streams);
        if keyword_assignments
            && !assignment
            && !word.text.is_empty()
            && !assignment_temporaries.is_empty()
        {
            for assignment in assignment_temporaries.drain(..).rev() {
                session.state.pop_temporary_assignment(assignment);
            }
        }
        if assignment {
            if declaration
                && let Some((name, key, value, append)) = shell::indexed_assignment(&word.text)
                && (associative_declaration
                    || session
                        .state
                        .is_associative_array_at(declaration_scope, name))
            {
                let key = match session.resolve_associative_key(
                    key,
                    &mut substitution_status,
                    &streams,
                ) {
                    Ok(key) => key,
                    Err(error) => return expansion_failed(&mut streams, error, session),
                };
                let key = key.replace('\'', "'\\''");
                let operator = if append { "+=" } else { "=" };
                words.push(format!("{name}['{key}']{operator}{value}").into());
            } else {
                if (assignment_only || keyword_assignments)
                    && let Some((name, value, append)) = shell::scalar_assignment(&word.text)
                {
                    match session.state.push_temporary_assignment(
                        name.to_owned(),
                        value.to_owned(),
                        append,
                    ) {
                        Ok(assignment) => assignment_temporaries.push(assignment),
                        Err(error) => {
                            for assignment in assignment_temporaries.into_iter().rev() {
                                session.state.pop_temporary_assignment(assignment);
                            }
                            return expansion_failed(&mut streams, error, session);
                        }
                    }
                    if assignment_only {
                        words.push(word.text.into());
                    } else {
                        stage
                            .prefix_assignments
                            .push((name.to_owned(), value.to_owned(), append));
                    }
                } else if keyword_assignments
                    && let Some((name, value, append)) = shell::scalar_assignment(&word.text)
                {
                    stage
                        .prefix_assignments
                        .push((name.to_owned(), value.to_owned(), append));
                } else {
                    words.push(word.text.into());
                }
            }
        } else {
            match session.expand_pathnames(word) {
                Ok(paths) => words.extend(paths),
                Err(error) => return expansion_failed(&mut streams, error, session),
            }
        }
    }
    for assignment in assignment_temporaries.into_iter().rev() {
        session.state.pop_temporary_assignment(assignment);
    }
    if session.state.set_option_enabled("xtrace") {
        if assignment_only {
            for word in &words {
                let word = word.to_string_lossy();
                if let Some((name, value, append)) = shell::scalar_assignment(&word) {
                    trace_assignment(session, &streams, name, value, append);
                } else if let Some((name, index, value, append)) = shell::indexed_assignment(&word)
                {
                    trace_assignment(
                        session,
                        &streams,
                        &format!("{name}[{index}]"),
                        value,
                        append,
                    );
                }
            }
        } else {
            for (name, value, append) in &stage.prefix_assignments {
                trace_assignment(session, &streams, name, value, *append);
            }
            if !words.is_empty() {
                let command = words
                    .iter()
                    .map(|word| trace_word(&word.to_string_lossy()))
                    .collect::<Vec<_>>()
                    .join(" ");
                session.trace(&streams, format_args!("{command}"));
            }
        }
    }
    for redirect in stage.redirects {
        let exec_redirect = words.first().is_some_and(|word| word == "exec");
        let previous_exec_context = session.exec_context;
        if exec_redirect {
            session.exec_context = true;
        }
        let result = streams.redirect(redirect, session, &mut substitution_status);
        session.exec_context = previous_exec_context;
        if let Err(error) = result {
            if session.state.posix
                && !in_pipeline
                && words
                    .first()
                    .and_then(|word| word.to_str())
                    .is_some_and(is_posix_special_builtin)
            {
                session.exit_requested = true;
            }
            let result = expansion_failed(&mut streams, error, session);
            streams.close_dynamic_descriptors(session.state);
            return result;
        }
    }
    if assignment_only {
        for word in words {
            if let Some((name, subscript, value, append)) =
                word.to_str().and_then(crate::shell::indexed_assignment)
            {
                if let Some(target) = session.state.nameref_target(name)
                    && shell::array_parameter(&target).is_some()
                {
                    session.runtime_diagnostic(
                        &mut streams,
                        &format_args!("`{target}': not a valid identifier"),
                    );
                    streams.close_dynamic_descriptors(session.state);
                    return StageResult::Status(1);
                }
                let result = if session.state.is_associative_array(name) {
                    let key = match session.resolve_associative_key(
                        subscript,
                        &mut substitution_status,
                        &streams,
                    ) {
                        Ok(key) => key,
                        Err(error) => {
                            let result = expansion_failed(&mut streams, error, session);
                            streams.close_dynamic_descriptors(session.state);
                            return result;
                        }
                    };
                    if key.is_empty() || matches!(key.as_str(), "@" | "*") {
                        Ok(false)
                    } else if in_pipeline {
                        session
                            .state
                            .check_writable(name)
                            .map(|()| true)
                            .map_err(io::Error::other)
                    } else {
                        session
                            .state
                            .assign_associative_element(name, &key, value, append)
                            .map(|()| true)
                    }
                } else if matches!(subscript, "" | "@" | "*") {
                    Ok(false)
                } else {
                    let index = match session.resolve_assignment_index(
                        subscript,
                        &mut substitution_status,
                        &streams,
                    ) {
                        Ok(index) => index,
                        Err(error) => {
                            let result = expansion_failed(&mut streams, error, session);
                            streams.close_dynamic_descriptors(session.state);
                            return result;
                        }
                    };
                    if in_pipeline {
                        session
                            .state
                            .check_writable(name)
                            .map(|()| true)
                            .map_err(io::Error::other)
                    } else {
                        session
                            .state
                            .update_array_element(name, index, value, append)
                    }
                };
                match result {
                    Ok(true) => {}
                    Ok(false) => {
                        session.runtime_diagnostic(
                            &mut streams,
                            &format_args!("{name}[{subscript}]: bad array subscript"),
                        );
                        session.discard_input = !in_pipeline;
                        streams.close_dynamic_descriptors(session.state);
                        return StageResult::Status(1);
                    }
                    Err(error) => {
                        session.runtime_diagnostic(&mut streams, &error);
                        if !in_pipeline {
                            session.discard_input = true;
                        }
                        streams.close_dynamic_descriptors(session.state);
                        return StageResult::Status(1);
                    }
                }
            } else if let Some((name, value, append)) =
                word.to_str().and_then(shell::scalar_assignment)
            {
                let previous = (name == "BASH_XTRACEFD").then(|| session.state.variable(name));
                let result = if in_pipeline {
                    session.state.check_writable(name).map_err(io::Error::other)
                } else {
                    session.update_variable(name, value, append, &mut substitution_status, &streams)
                };
                if let Err(error) = result {
                    session.runtime_diagnostic(&mut streams, &error);
                    let arithmetic_error =
                        crate::shell_arithmetic::ArithmeticSyntaxError::is(&error);
                    if !in_pipeline && !arithmetic_error {
                        session.discard_input = true;
                    }
                    session.abort_sequence |=
                        arithmetic_error && session.state.nameref_target(name).is_some();
                    if session.state.posix && is_readonly_error(&error) {
                        session.abort_sequence = true;
                    }
                    streams.close_dynamic_descriptors(session.state);
                    return StageResult::Status(1);
                }
                if let Some(previous) = previous
                    && let Some(message) =
                        session.update_xtrace_fd(previous, &streams.extra, &streams.closed_extra)
                {
                    streams.diagnostic(format_args!("{message}"));
                }
            }
        }
        session.flush_nameref_diagnostics(&mut streams);
        let result = StageResult::Status(substitution_status.unwrap_or(0));
        streams.close_dynamic_descriptors(session.state);
        return result;
    }
    let cleanup = DynamicDescriptorCleanup::new(
        session.state,
        std::mem::take(&mut streams.dynamic_descriptors),
    );
    let result = start_prepared(
        words,
        source_prefix,
        std::mem::take(&mut stage.prefix_assignments),
        streams,
        in_pipeline,
        substitution_status.unwrap_or(0),
        session,
    );
    drop(cleanup);
    result
}

fn start_prepared(
    words: Vec<OsString>,
    source_prefix: Vec<Word>,
    assignments: Vec<(String, String, bool)>,
    mut streams: Streams,
    in_pipeline: bool,
    empty_status: i32,
    session: &mut Session<'_>,
) -> StageResult {
    let Some((program, arguments)) = words.split_first() else {
        for (name, value, append) in assignments {
            let result = if in_pipeline {
                session
                    .state
                    .check_writable(&name)
                    .map_err(io::Error::other)
            } else {
                session.state.update_variable(&name, &value, append)
            };
            if let Err(error) = result {
                session.runtime_diagnostic(&mut streams, &error);
                session.abort_sequence |=
                    crate::shell_arithmetic::ArithmeticSyntaxError::is(&error)
                        && session.state.nameref_target(&name).is_some();
                return StageResult::Status(1);
            }
        }
        session.flush_nameref_diagnostics(&mut streams);
        return StageResult::Status(empty_status);
    };
    let last_argument = words.last().unwrap_or(program);
    session.state.set_last_argument(last_argument);
    if !program
        .to_str()
        .is_some_and(|name| session.state.functions.contains_key(name))
        && let Some(result) = shell_help(program, arguments, &mut streams, session.state)
    {
        return result;
    }
    let mut saved = Vec::with_capacity(assignments.len());
    let preserve_assignment_export = program.to_str().is_some_and(|name| match name {
        "declare" => declaration_persists_assignment(arguments),
        "readonly" | "export" => !arguments
            .iter()
            .any(|argument| matches!(argument.to_str(), Some("-p" | "--"))),
        _ => false,
    });
    let export_assignment_environment = program.to_str().is_some_and(is_variable_declaration)
        && (preserve_assignment_export || declaration_prints_assignment(arguments));
    let has_assignments = !assignments.is_empty();
    for (name, value, append) in assignments {
        match session.state.push_temporary_assignment(name, value, append) {
            Ok(assignment) => {
                if export_assignment_environment {
                    session.state.export_temporary_assignment(&assignment);
                }
                saved.push(assignment);
            }
            Err(error) => {
                for assignment in saved.into_iter().rev() {
                    session.state.pop_temporary_assignment(assignment);
                }
                return expansion_failed(&mut streams, error, session);
            }
        }
    }
    if program.to_str() == Some("command") {
        let restore_assignments =
            |state: &mut ShellState, assignments: Vec<TemporaryAssignment>| {
                for assignment in assignments.into_iter().rev() {
                    state.pop_temporary_assignment(assignment);
                }
            };
        let mut index = 0;
        let mut mode = None;
        let mut use_default_path = false;
        while let Some(argument) = arguments.get(index).and_then(|argument| argument.to_str()) {
            if argument == "--" {
                index += 1;
                break;
            }
            if argument.len() > 1 && argument.starts_with('-') {
                for flag in argument[1..].bytes() {
                    match flag {
                        b'p' => {
                            use_default_path = true;
                            if session.state.restricted {
                                session
                                    .runtime_diagnostic(&mut streams, &"command: -p: restricted");
                                restore_assignments(session.state, saved);
                                return StageResult::Status(1);
                            }
                        }
                        b'v' => mode = Some('v'),
                        b'V' => mode = Some('V'),
                        other => {
                            session.runtime_diagnostic(
                                &mut streams,
                                &format_args!("command: -{}: invalid option", char::from(other)),
                            );
                            streams.diagnostic(format_args!(
                                "command: usage: command [-pVv] command [arg ...]"
                            ));
                            restore_assignments(session.state, saved);
                            return StageResult::Status(2);
                        }
                    }
                }
                index += 1;
                continue;
            }
            break;
        }
        if let Some(mode) = mode {
            let names = &arguments[index..];
            if names.is_empty() {
                restore_assignments(session.state, saved);
                return StageResult::Status(1);
            }
            let default_path = use_default_path
                .then(|| {
                    session.state.push_temporary_assignment(
                        "PATH".to_owned(),
                        session.state.default_command_path(),
                        false,
                    )
                })
                .transpose();
            let default_path = match default_path {
                Ok(default_path) => default_path,
                Err(error) => {
                    let result = expansion_failed(&mut streams, error, session);
                    restore_assignments(session.state, saved);
                    return result;
                }
            };
            let status = if mode == 'V' {
                let mut type_arguments = vec![OsString::from("-a")];
                type_arguments.extend_from_slice(names);
                let mut hashed = session.state.commands.clone();
                let functions = session.state.functions.clone();
                let aliases = session.state.aliases.clone();
                let disabled_builtins = session.state.disabled_builtins.clone();
                let path_variable = session.state.variable("PATH");
                streams.utility(
                    move |_, _, output, errors| {
                        crate::type_builtin::execute_with_disabled_and_path(
                            &type_arguments,
                            &aliases,
                            &functions,
                            &mut hashed,
                            output,
                            errors,
                            None,
                            &disabled_builtins,
                            path_variable.as_deref(),
                        )
                    },
                    &[],
                )
            } else {
                let mut status = 0;
                let mut results = Vec::new();
                let functions = session.state.functions.clone();
                let mut hashed = session.state.commands.clone();
                let aliases = if session.state.shopt_enabled("expand_aliases") {
                    session.state.aliases.clone()
                } else {
                    Default::default()
                };
                for name in names {
                    let text = name.to_string_lossy();
                    if let Some(value) = aliases.get(text.as_ref()) {
                        results.push(Some(format!("alias {text}='{value}'")));
                        continue;
                    }
                    let mut kind = Vec::new();
                    let mut ignored = Vec::new();
                    let path_variable = session.state.variable("PATH");
                    let found = crate::type_builtin::execute_with_disabled_and_path(
                        &[OsString::from("-t"), name.clone()],
                        &aliases,
                        &functions,
                        &mut hashed,
                        &mut kind,
                        &mut ignored,
                        None,
                        &session.state.disabled_builtins,
                        path_variable.as_deref(),
                    ) == 0;
                    if !found {
                        status = 1;
                        continue;
                    }
                    let kind = String::from_utf8_lossy(&kind).trim().to_owned();
                    if kind == "file" {
                        let mut path = Vec::new();
                        let path_variable = session.state.variable("PATH");
                        let _ = crate::type_builtin::execute_with_disabled_and_path(
                            &[OsString::from("-p"), name.clone()],
                            &aliases,
                            &functions,
                            &mut hashed,
                            &mut path,
                            &mut ignored,
                            None,
                            &session.state.disabled_builtins,
                            path_variable.as_deref(),
                        );
                        let path = String::from_utf8_lossy(&path).trim().to_owned();
                        if path.is_empty() && !use_default_path {
                            status = 1;
                        } else if !path.is_empty() {
                            results.push(Some(path));
                        }
                    } else {
                        results.push(Some(text.into_owned()));
                    }
                }
                let _ = streams.utility(
                    |_, _, output, _| {
                        for result in results.into_iter().flatten() {
                            let _ = writeln!(output, "{result}");
                        }
                        0
                    },
                    &[],
                );
                status
            };
            if let Some(default_path) = default_path {
                session.state.pop_temporary_assignment(default_path);
            }
            restore_assignments(session.state, saved);
            return StageResult::Status(status);
        }
        let Some(inner) = arguments.get(index) else {
            restore_assignments(session.state, saved);
            return StageResult::Status(0);
        };
        if inner.is_empty() {
            restore_assignments(session.state, saved);
            return StageResult::Status(0);
        }
        let default_path = use_default_path
            .then(|| {
                session.state.push_temporary_assignment(
                    "PATH".to_owned(),
                    session.state.default_command_path(),
                    false,
                )
            })
            .transpose();
        let default_path = match default_path {
            Ok(default_path) => default_path,
            Err(error) => {
                let result = expansion_failed(&mut streams, error, session);
                restore_assignments(session.state, saved);
                return result;
            }
        };
        let result = execute_prepared(
            inner,
            &arguments[index + 1..],
            source_prefix,
            in_pipeline,
            streams,
            session,
        );
        if let Some(default_path) = default_path {
            session.state.pop_temporary_assignment(default_path);
        }
        restore_assignments(session.state, saved);
        return result;
    }
    let persistent = program.to_str().is_some_and(|name| {
        is_posix_special_builtin(name) && (name != "eval" || session.state.posix)
            || name == "declare" && declaration_persists_assignment(arguments)
            || matches!(name, "readonly" | "export")
            || has_assignments
                && session.state.posix
                && session
                    .state
                    .functions
                    .get(name)
                    .is_some_and(|function| function.body.contains("return"))
    });
    let result = execute_prepared(
        program,
        arguments,
        source_prefix,
        in_pipeline,
        streams,
        session,
    );
    let discard_declaration_assignments = program.to_str().is_some_and(is_variable_declaration)
        && !declaration_persists_assignment(arguments);
    if !persistent {
        for assignment in saved.into_iter().rev() {
            if discard_declaration_assignments
                || !session.state.temporary_assignment_is_exported(&assignment)
            {
                session.state.pop_temporary_assignment(assignment);
            }
        }
    }
    result
}

fn run_time(
    arguments: &[OsString],
    source_prefix: Vec<Word>,
    in_pipeline: bool,
    mut streams: Streams,
    session: &mut Session<'_>,
) -> StageResult {
    let mut index = 0;
    let mut posix = false;
    while let Some(argument) = arguments.get(index).and_then(|argument| argument.to_str()) {
        match argument {
            "-p" => posix = true,
            "--" => {
                index += 1;
                break;
            }
            _ if argument.starts_with('-') && argument != "-" => {
                streams.diagnostic(format_args!("time: {argument}: invalid option"));
                return StageResult::Status(2);
            }
            _ => break,
        }
        index += 1;
    }
    let Some((first, rest)) = arguments
        .get(index)
        .map(|argument| (argument, &arguments[index + 1..]))
    else {
        write_time_result(&mut streams, session, posix, 0.0);
        return StageResult::Status(0);
    };
    let negate = first == "!";
    let (mut inner, mut rest) = if negate {
        let Some((inner, rest)) = rest.split_first() else {
            write_time_result(&mut streams, session, posix, 0.0);
            return StageResult::Status(1);
        };
        (inner, rest)
    } else {
        (first, rest)
    };
    while inner == "time" {
        let mut nested_index = 0;
        while let Some(argument) = rest
            .get(nested_index)
            .and_then(|argument| argument.to_str())
        {
            if argument == "-p" {
                nested_index += 1;
            } else if argument == "--" {
                nested_index += 1;
                break;
            } else {
                break;
            }
        }
        let Some((next, next_rest)) = rest[nested_index..].split_first() else {
            write_time_result(&mut streams, session, posix, 0.0);
            return StageResult::Status(0);
        };
        inner = next;
        rest = next_rest;
    }
    let mut timing_streams = streams.try_clone().unwrap_or_default();
    let started = std::time::Instant::now();
    let status = execute_prepared(inner, rest, source_prefix, in_pipeline, streams, session)
        .wait_with_chld_trap(session)
        .unwrap_or(1);
    let elapsed = started.elapsed().as_secs_f64();
    let status = if negate {
        i32::from(status == 0)
    } else {
        status
    };
    write_time_result(&mut timing_streams, session, posix, elapsed);
    StageResult::Status(status)
}

fn write_time_result(streams: &mut Streams, session: &Session<'_>, posix: bool, elapsed: f64) {
    let format = if posix {
        "real %R\nuser %U\nsys %S\n".to_owned()
    } else {
        session
            .state
            .variable("TIMEFORMAT")
            .and_then(|value| value.into_string().ok())
            .unwrap_or_else(|| "\nreal %3lR\nuser %3lU\nsys %3lS\n".to_owned())
    };
    let mut output = String::new();
    let mut characters = format.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '%' {
            output.push(character);
            continue;
        }
        if characters.next_if_eq(&'%').is_some() {
            output.push('%');
            continue;
        }
        while characters
            .peek()
            .is_some_and(|character| character.is_ascii_digit())
        {
            characters.next();
        }
        let long_format = characters.next_if_eq(&'l').is_some();
        let precision = if characters.next_if_eq(&'.').is_some() {
            let mut digits = String::new();
            while characters
                .peek()
                .is_some_and(|character| character.is_ascii_digit())
            {
                digits.push(characters.next().unwrap());
            }
            digits.parse::<usize>().unwrap_or(2)
        } else {
            2
        };
        let Some(specification) = characters.next() else {
            break;
        };
        let value = match specification {
            'R' => elapsed,
            'U' | 'S' => 0.0,
            'P' => 0.0,
            _ => {
                output.push('%');
                output.push(specification);
                continue;
            }
        };
        if long_format {
            output.push_str(&format!("0m{value:.precision$}s"));
        } else {
            output.push_str(&format!("{value:.precision$}"));
        }
    }
    if !output.ends_with('\n') {
        output.push('\n');
    }
    streams.diagnostic_text(&output);
}

fn is_posix_special_builtin(name: &str) -> bool {
    matches!(
        name,
        ":" | "."
            | "source"
            | "break"
            | "continue"
            | "eval"
            | "exec"
            | "exit"
            | "export"
            | "readonly"
            | "return"
            | "set"
            | "shift"
            | "trap"
            | "unset"
            | "times"
    )
}

fn declaration_persists_assignment(arguments: &[OsString]) -> bool {
    let mut options = true;
    for argument in arguments {
        let Some(argument) = argument.to_str() else {
            continue;
        };
        if !options {
            break;
        }
        if argument == "--" {
            break;
        }
        if argument.starts_with('-') && argument.len() > 1 {
            if argument[1..].contains(['r', 'x']) {
                return true;
            }
            continue;
        }
        if argument.starts_with('+') && argument.len() > 1 {
            continue;
        }
        options = false;
    }
    false
}

fn declaration_prints_assignment(arguments: &[OsString]) -> bool {
    let mut options = true;
    for argument in arguments {
        let Some(argument) = argument.to_str() else {
            continue;
        };
        if !options {
            break;
        }
        if argument == "--" {
            break;
        }
        if argument.starts_with('-') && argument.len() > 1 {
            if argument[1..].contains('p') {
                return true;
            }
            continue;
        }
        options = false;
    }
    false
}

fn compound_declaration_operand(operand: &OsStr) -> Option<(&str, Option<&str>, &str, bool)> {
    operand
        .to_str()
        .and_then(declaration_assignment)
        .filter(|(_, _, value, _)| value.starts_with('(') && value.ends_with(')'))
}

fn run_array_declaration(
    program: &str,
    arguments: &[OsString],
    streams: &mut Streams,
    session: &mut Session<'_>,
) -> Option<StageResult> {
    let variable_declaration = is_variable_declaration(program);
    let export_command = program == "export";
    let (options, first_operand) = if variable_declaration || export_command {
        DeclarationOptions::parse(arguments).ok()?
    } else if program == "readonly" {
        let option = usize::from(arguments.first().is_some_and(|option| option == "--"));
        if arguments.get(option)? != "-a" {
            return None;
        }
        let mut options = DeclarationOptions::default();
        options.indexed = true;
        (options, option + 1)
    } else {
        return None;
    };
    if options.print
        || options.remove_indexed
        || options.remove_associative
        || program == "local" && !session.state.in_function()
    {
        return None;
    }
    let operands = &arguments[first_operand..];
    if !operands
        .iter()
        .any(|operand| compound_declaration_operand(operand).is_some())
    {
        return None;
    }
    let declaration = ArrayDeclaration {
        scope: variable_declaration.then(|| session.state.declaration_scope(options.global)),
        associative: options.associative,
        integer: options.integer,
        case: options.case,
        export: program == "export",
    };
    let mut single = if export_command {
        Vec::new()
    } else {
        arguments[..first_operand].to_vec()
    };
    if variable_declaration && single.last().is_none_or(|option| option != "--") {
        single.push("--".into());
    }
    let mut status = 0;
    for operand in operands {
        let mut builtin_operand = operand.clone();
        if let Some((name, subscript, value, append)) = compound_declaration_operand(operand) {
            let scope = declaration.scope(session.state, name);
            let associative = session.state.is_associative_array_at(scope, name);
            let existing = session.state.is_array_at(scope, name);
            let target = if options.indexed {
                !associative
            } else if options.associative {
                !existing || associative
            } else {
                subscript.is_none() && existing
            };
            if target {
                let values = if export_command && !options.indexed && !options.associative {
                    Ok(vec![shell::ArrayInitializerWord {
                        word: Word::literal(value),
                        source: value.to_owned(),
                    }])
                } else {
                    shell::array_initializer_words(
                        value,
                        &session.state.aliases,
                        session.state.shopt_enabled("extglob"),
                    )
                    .map_err(io::Error::other)
                    .map(|values| values.unwrap())
                };
                let result = values.and_then(|values| {
                    declaration.assign(
                        shell::ArrayAssignment {
                            name: name.to_owned(),
                            values,
                            append,
                        },
                        session,
                        streams,
                        &mut None,
                    )
                });
                match result {
                    Ok(()) => builtin_operand = name.into(),
                    Err(error) if is_readonly_error(&error) => {
                        session.runtime_diagnostic(streams, &format_args!("{program}: {error}"));
                        status = 1;
                        continue;
                    }
                    Err(error) => return Some(expansion_failed(streams, error, session)),
                }
            }
        }
        single.push(builtin_operand);
        let operand_streams = match streams.try_clone() {
            Ok(streams) => streams,
            Err(error) => return Some(expansion_failed(streams, error, session)),
        };
        status = status.max(operand_streams.session_builtin(program, &single, session));
        single.pop();
    }
    Some(StageResult::Status(status))
}

fn mapfile_usage(streams: &mut Streams, program: &str, option: Option<char>) {
    if let Some(option) = option {
        streams.diagnostic(format_args!("{program}: -{option}: invalid option"));
    }
    streams.diagnostic(format_args!(
        "usage: {program} [-d delim] [-n count] [-O origin] [-s count] [-t] [-u fd] [-C callback] [-c quantum] [array]"
    ));
}

fn mapfile_number(value: &OsStr) -> Option<i64> {
    value.to_string_lossy().trim().parse::<i64>().ok()
}

fn read_mapfile_line(reader: &mut dyn Read, delimiter: u8) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let mut byte = [0_u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => return Ok((!line.is_empty()).then_some(line)),
            Ok(_) => {
                if byte[0] == delimiter {
                    if delimiter != 0 {
                        line.push(byte[0]);
                    }
                    return Ok(Some(line));
                }
                line.push(byte[0]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn mapfile_callback(
    callback: &OsStr,
    index: usize,
    line: &[u8],
    streams: &mut Streams,
    session: &mut Session<'_>,
) {
    let Some(callback) = callback.to_str() else {
        return;
    };
    let line = shell_text::from_bytes(line);
    let mut quoted = String::with_capacity(line.len() + 2);
    quoted.push('\'');
    for character in line.chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    let source = format!("{callback} {index} {quoted}");
    crate::shell::set_parser_options(session.state.posix, session.state.shopt_enabled("extquote"));
    let commands = match crate::shell::eval_commands_with_extglob(
        &source,
        &session.state.aliases,
        session.state.shopt_enabled("extglob"),
    ) {
        Ok(commands) => commands,
        Err(error) => {
            streams.error(format_args!("{error}"));
            return;
        }
    };
    if !commands.is_empty() {
        run_sequence(commands, session, Some(&*streams));
    }
}

fn run_mapfile(
    program: &str,
    arguments: &[OsString],
    streams: &mut Streams,
    session: &mut Session<'_>,
) -> StageResult {
    let mut strip = false;
    let mut count = 0_usize;
    let mut origin = 0_usize;
    let mut skip = 0_usize;
    let mut callback: Option<OsString> = None;
    let mut quantum = 5000_usize;
    let mut delimiter = b'\n';
    let mut fd = 0_u32;
    let mut clear = true;
    let mut operand: Option<OsString> = None;
    let mut index = 0;
    while index < arguments.len() {
        let Some(argument) = arguments[index].to_str() else {
            operand = Some(arguments[index].clone());
            index += 1;
            continue;
        };
        if argument == "--" {
            index += 1;
            if let Some(value) = arguments.get(index) {
                operand = Some(value.clone());
            }
            index += 1;
            continue;
        }
        if argument.len() > 1 && argument.starts_with('-') {
            let options: Vec<char> = argument[1..].chars().collect();
            let mut position = 0;
            while position < options.len() {
                let option = options[position];
                position += 1;
                if option == 't' {
                    strip = true;
                    continue;
                }
                if !matches!(option, 'd' | 'u' | 'n' | 'O' | 's' | 'c' | 'C') {
                    mapfile_usage(streams, program, Some(option));
                    return StageResult::Status(2);
                }
                let value: OsString = if position < options.len() {
                    let text: String = options[position..].iter().collect();
                    position = options.len();
                    OsString::from(text)
                } else {
                    index += 1;
                    match arguments.get(index) {
                        Some(value) => value.clone(),
                        None => {
                            mapfile_usage(streams, program, Some(option));
                            return StageResult::Status(2);
                        }
                    }
                };
                match option {
                    'd' => delimiter = value.as_encoded_bytes().first().copied().unwrap_or(0),
                    'u' => {
                        let number = mapfile_number(&value)
                            .filter(|number| (0..=i64::from(u32::MAX)).contains(number));
                        let Some(number) = number else {
                            streams.diagnostic(format_args!(
                                "{program}: {}: invalid file descriptor specification",
                                value.to_string_lossy()
                            ));
                            return StageResult::Status(1);
                        };
                        fd = number as u32;
                    }
                    'n' | 'O' | 's' => {
                        let number = mapfile_number(&value).filter(|number| *number >= 0);
                        let Some(number) = number else {
                            let message = if option == 'O' {
                                "invalid array origin"
                            } else {
                                "invalid line count"
                            };
                            streams.diagnostic(format_args!(
                                "{program}: {}: {message}",
                                value.to_string_lossy()
                            ));
                            return StageResult::Status(1);
                        };
                        match option {
                            'n' => count = number as usize,
                            'O' => {
                                origin = number as usize;
                                clear = false;
                            }
                            _ => skip = number as usize,
                        }
                    }
                    'c' => {
                        let number = mapfile_number(&value).filter(|number| *number > 0);
                        let Some(number) = number else {
                            streams.diagnostic(format_args!(
                                "{program}: {}: invalid callback quantum",
                                value.to_string_lossy()
                            ));
                            return StageResult::Status(1);
                        };
                        quantum = number as usize;
                    }
                    _ => callback = Some(value),
                }
            }
            index += 1;
            continue;
        }
        operand = Some(arguments[index].clone());
        index += 1;
    }
    if fd != 0 && streams.extra_file(fd, session.state).is_none() {
        streams.diagnostic(format_args!(
            "{program}: {fd}: invalid file descriptor: Bad file descriptor"
        ));
        return StageResult::Status(1);
    }
    let raw_name = operand
        .as_ref()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "MAPFILE".to_owned());
    let name = session.state.resolved_reference_name(&raw_name);
    if name.is_empty() {
        streams.diagnostic(format_args!("{program}: empty array variable name"));
        return StageResult::Status(2);
    }
    if !crate::shell::valid_variable_name(&name) {
        session.runtime_diagnostic(
            streams,
            &format_args!("{program}: `{name}': not a valid identifier"),
        );
        return StageResult::Status(1);
    }
    let scope = session.state.variable_scope(&name);
    if session.state.is_associative_array_at(scope, &name) {
        streams.diagnostic(format_args!("{program}: {name}: not an indexed array"));
        return StageResult::Status(1);
    }
    if let Err(error) = session.state.check_writable(&name) {
        streams.diagnostic(format_args!("{program}: {error}"));
        return StageResult::Status(1);
    }
    if clear
        && let Err(error) = session
            .state
            .prepare_indexed_initializer(scope, &name, false, true)
    {
        streams.diagnostic(format_args!("{program}: {error}"));
        return StageResult::Status(1);
    }
    let input = if fd == 0 {
        streams.input.as_ref().map(File::try_clone).transpose()
    } else {
        streams
            .extra_file(fd, session.state)
            .map(File::try_clone)
            .transpose()
    };
    let mut input = match input {
        Ok(input) => input,
        Err(error) => {
            streams.diagnostic(format_args!("{program}: {error}"));
            return StageResult::Status(1);
        }
    };
    let mut stdin = io::stdin();
    let reader: &mut dyn Read = if let Some(file) = input.as_mut() {
        file
    } else if fd == 0 {
        &mut stdin
    } else {
        streams.diagnostic(format_args!(
            "{program}: {fd}: invalid file descriptor: Bad file descriptor"
        ));
        return StageResult::Status(1);
    };
    for _ in 0..skip {
        match read_mapfile_line(reader, delimiter) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(error) => {
                streams.diagnostic(format_args!("{program}: {error}"));
                return StageResult::Status(1);
            }
        }
    }
    let mut array_index = origin;
    let mut line_count = 1_usize;
    loop {
        let line = match read_mapfile_line(reader, delimiter) {
            Ok(line) => line,
            Err(error) => {
                streams.diagnostic(format_args!("{program}: {error}"));
                return StageResult::Status(1);
            }
        };
        let Some(mut line) = line else {
            break;
        };
        if strip && line.last().copied() == Some(delimiter) {
            line.pop();
        }
        if let Some(callback) = callback.as_deref()
            && line_count.is_multiple_of(quantum)
        {
            mapfile_callback(callback, array_index, &line, streams, session);
        }
        let value = shell_text::from_bytes(&line).into_owned();
        match session
            .state
            .assign_array_element(&name, array_index as i64, &value)
        {
            Ok(true) => {}
            Ok(false) => {
                streams.diagnostic(format_args!(
                    "{program}: {name}[{array_index}]: bad array subscript"
                ));
                return StageResult::Status(1);
            }
            Err(error) => {
                streams.diagnostic(format_args!("{program}: {error}"));
                return StageResult::Status(1);
            }
        }
        array_index += 1;
        line_count += 1;
        if count != 0 && line_count > count {
            break;
        }
    }
    StageResult::Status(0)
}

fn execute_prepared(
    program: &OsString,
    arguments: &[OsString],
    source_prefix: Vec<Word>,
    in_pipeline: bool,
    mut streams: Streams,
    session: &mut Session<'_>,
) -> StageResult {
    if program != "exit" {
        session.state.clear_checkjobs_exit_pending();
    }
    if !program
        .to_str()
        .is_some_and(|name| session.state.functions.contains_key(name))
        && let Some(result) = shell_help(program, arguments, &mut streams, session.state)
    {
        return result;
    }
    if program == "builtin" {
        let arguments = arguments
            .strip_prefix(&[OsString::from("--")])
            .unwrap_or(arguments);
        let Some((name, rest)) = arguments.split_first() else {
            return StageResult::Status(0);
        };
        let name_text = name.to_string_lossy();
        if !crate::type_builtin::is_builtin(&name_text)
            || !session.state.builtin_enabled(&name_text)
        {
            session.runtime_diagnostic(
                &mut streams,
                &format!("builtin: {name_text}: not a shell builtin"),
            );
            return StageResult::Status(1);
        }
        if let Some(result) = shell_help(name, rest, &mut streams, session.state) {
            return result;
        }
        return execute_prepared(name, rest, source_prefix, in_pipeline, streams, session);
    }
    if program == "time" {
        return run_time(arguments, source_prefix, in_pipeline, streams, session);
    }
    if program == "jobs"
        && !session.state.functions.contains_key("jobs")
        && let Ok(options) = crate::job_control::jobs_options(arguments)
        && options.execute
    {
        let mut operands = arguments[options.first_operand..].to_vec();
        for operand in &mut operands {
            if let Some(specification) = operand.to_str()
                && specification.starts_with('%')
            {
                match crate::job_control::resolve_job(&session.state.background_jobs, specification)
                {
                    Ok(index) => {
                        *operand = session.state.background_jobs[index].pid.to_string().into()
                    }
                    Err(crate::job_control::JobSpecError::Ambiguous) => {
                        streams
                            .diagnostic(format_args!("jobs: {specification}: ambiguous job spec"));
                    }
                    Err(crate::job_control::JobSpecError::NotFound) => {}
                }
            }
        }
        let Some((command, arguments)) = operands.split_first() else {
            return StageResult::Status(0);
        };
        return execute_prepared(
            command,
            arguments,
            source_prefix,
            in_pipeline,
            streams,
            session,
        );
    }
    if program == "exec" && session.state.restricted {
        session.runtime_diagnostic(&mut streams, &"exec: restricted");
        return StageResult::Status(126);
    }
    if program == "exec" {
        let mut index = 0;
        let mut login_name: Option<OsString> = None;
        let mut login_shell = false;
        let mut clear_environment = false;
        while let Some(argument) = arguments.get(index).and_then(|argument| argument.to_str()) {
            if argument == "--" {
                index += 1;
                break;
            }
            if !argument.starts_with('-') || argument == "-" {
                break;
            }
            let mut consumed = false;
            for flag in argument[1..].chars() {
                match flag {
                    'c' => clear_environment = true,
                    'l' => login_shell = true,
                    'a' => {
                        let Some(name) = arguments.get(index + 1) else {
                            streams
                                .diagnostic(format_args!("exec: -a: option requires an argument"));
                            return StageResult::Status(2);
                        };
                        login_name = Some(name.clone());
                        index += 1;
                        consumed = true;
                    }
                    _ => {
                        session.runtime_diagnostic(
                            &mut streams,
                            &format_args!("exec: -{flag}: invalid option"),
                        );
                        streams.diagnostic(format_args!(
                            "exec: usage: exec [-cl] [-a name] [command [arguments ...]] [redirection ...]"
                        ));
                        return StageResult::Status(2);
                    }
                }
                if consumed {
                    break;
                }
            }
            index += 1;
        }
        let Some((inner, rest)) = arguments.get(index).map(|inner| {
            let mut operands = Vec::new();
            let login_name = login_name.clone().or_else(|| {
                login_shell.then(|| {
                    let name = Path::new(inner).file_stem().unwrap_or(inner.as_os_str());
                    let mut prefixed = OsString::from("-");
                    prefixed.push(name);
                    prefixed
                })
            });
            if let Some(mut name) = login_name {
                if login_shell && !name.as_encoded_bytes().starts_with(b"-") {
                    let mut prefixed = OsString::from("-");
                    prefixed.push(name);
                    name = prefixed;
                }
                if is_wbash_executable(inner) {
                    if arguments.get(index + 1) == Some(&OsString::from("-c")) {
                        operands.extend_from_slice(&arguments[index + 1..]);
                        operands.push(name);
                    } else {
                        operands.push(ARGV0_FLAG.into());
                        operands.push(name);
                        operands.extend_from_slice(&arguments[index + 1..]);
                    }
                } else {
                    operands.push(name);
                    operands.extend_from_slice(&arguments[index + 1..]);
                }
                (inner, operands)
            } else {
                operands.extend_from_slice(&arguments[index + 1..]);
                (inner, operands)
            }
        }) else {
            let [input, output, errors] = streams.changed_standard;
            for (fd, changed) in streams.changed_standard.iter().enumerate() {
                if *changed {
                    session.exec_generations[fd] = session.exec_generations[fd].wrapping_add(1);
                }
            }
            if input {
                session.exec_streams.input = streams.input;
                session.exec_streams.closed_standard[0] = streams.closed_standard[0];
            }
            if output {
                session.exec_streams.output = streams.output;
                session.exec_streams.closed_standard[1] = streams.closed_standard[1];
            }
            if errors {
                session.exec_streams.errors = streams.errors;
                session.exec_streams.closed_standard[2] = streams.closed_standard[2];
            }
            if input || output || errors {
                session.exec_redirected = true;
            }
            for fd in streams.changed_extra {
                session.exec_streams.extra.remove(&fd);
                session.exec_streams.closed_extra.remove(&fd);
                if let Some(file) = streams.extra.remove(&fd) {
                    session.state.descriptors.insert(fd, file);
                } else if streams.closed_extra.contains(&fd) {
                    session.state.descriptors.remove(&fd);
                    session.state.mark_coprocess_descriptor_closed(fd);
                    if session.xtrace_fd == Some(fd) {
                        session.xtrace_fd = None;
                    }
                }
            }
            return StageResult::Status(0);
        };
        session.exit_requested = true;
        let previous_exec_context = session.exec_context;
        session.exec_context = true;
        let result = if !clear_environment {
            execute_prepared(inner, &rest, source_prefix, in_pipeline, streams, session)
        } else {
            let saved_environment = std::env::vars_os().collect::<Vec<_>>();
            for (name, _) in &saved_environment {
                unsafe { std::env::remove_var(name) };
            }
            let result =
                execute_prepared(inner, &rest, source_prefix, in_pipeline, streams, session);
            for (name, value) in saved_environment {
                unsafe { std::env::set_var(name, value) };
            }
            result
        };
        session.exec_context = previous_exec_context;
        let failed = matches!(
            result,
            StageResult::Status(status) | StageResult::CompoundStatus(status) if status != 0
        );
        if failed && session.state.shopt_enabled("execfail") {
            session.exit_requested = false;
        }
        return result;
    }
    if program == "eval" {
        if let Some(argument) = arguments.first().and_then(|argument| argument.to_str())
            && argument.starts_with('-')
            && argument != "--"
        {
            session.runtime_diagnostic(
                &mut streams,
                &format_args!("eval: {argument}: invalid option"),
            );
            streams.diagnostic(format_args!("eval: usage: eval [arg ...]"));
            return StageResult::Status(2);
        }
        let mut source = String::new();
        for (index, argument) in arguments.iter().enumerate() {
            let Some(argument) = argument.to_str() else {
                streams.error(format_args!(
                    "eval: argument {} is not valid Unicode",
                    index + 1
                ));
                return StageResult::Status(2);
            };
            if index > 0 {
                source.push(' ');
            }
            source.push_str(argument);
        }
        crate::shell::set_parser_options(
            session.state.posix,
            session.state.shopt_enabled("extquote"),
        );
        let commands = match crate::shell::eval_commands_with_extglob(
            &source,
            &session.state.aliases,
            session.state.shopt_enabled("extglob"),
        ) {
            Ok(commands) => commands,
            Err(error) => {
                let unexpected = match error {
                    crate::shell::INVALID_CASE => Some("esac"),
                    crate::shell::UNEXPECTED_RIGHT_PAREN => Some(")"),
                    _ => None,
                };
                if let Some(token) = unexpected
                    && let Some((name, line)) = session.diagnostic_location()
                {
                    let line = line + 1;
                    let location = format!(
                        "{}: eval: line {line}",
                        shell_text::to_native(name).to_string_lossy()
                    );
                    streams.diagnostic(format_args!(
                        "{location}: syntax error near unexpected token `{token}'"
                    ));
                    streams.diagnostic(format_args!("{location}: `{source}'"));
                    return StageResult::Status(2);
                }
                if error == crate::shell::INCOMPLETE_COMPOUND_COMMAND
                    || error == "unexpected end of file"
                {
                    if let Some((name, line)) =
                        session.diagnostic_location().filter(|(_, line)| *line > 0)
                    {
                        let native_name = shell_text::to_native(name);
                        let name = native_name.to_string_lossy();
                        streams.diagnostic(format_args!(
                            "{name}: eval: line {}: syntax error: unexpected end of file",
                            line + 2
                        ));
                    } else {
                        streams.error(format_args!("eval: syntax error: unexpected end of file"));
                    }
                } else {
                    streams.error(format_args!("eval: {error}"));
                }
                return StageResult::Status(2);
            }
        };
        if commands.is_empty() {
            session.status = 0;
        } else {
            let scope = match RedirectScope::enter(session, &streams) {
                Ok(scope) => scope,
                Err(error) => return launch_failed(&mut streams, OsStr::new("redirect"), error, 1),
            };
            session.state.xtrace_depth += 1;
            run_sequence(commands, session, Some(&streams));
            session.state.xtrace_depth -= 1;
            if let Some(scope) = scope {
                scope.leave(session);
            }
        }
        return StageResult::Status(session.status);
    }
    if program == "return" {
        if session.function_depth == 0 && session.source_depth == 0 {
            session.runtime_diagnostic(
                &mut streams,
                &"return: can only `return' from a function or sourced script",
            );
            return StageResult::Status(1);
        }
        let status = match arguments {
            [] => session.status,
            [value] => value
                .to_str()
                .and_then(|value| value.parse::<i32>().ok())
                .map_or_else(
                    || {
                        session.runtime_diagnostic(
                            &mut streams,
                            &format!(
                                "return: {}: numeric argument required",
                                arguments[0].to_string_lossy()
                            ),
                        );
                        2
                    },
                    |status| i32::from(status as u8),
                ),
            _ => {
                session.runtime_diagnostic(&mut streams, &"return: too many arguments");
                1
            }
        };
        session.return_requested = true;
        return StageResult::Status(status);
    }
    if let Some(name) = program
        .to_str()
        .filter(|name| session.state.functions.contains_key(*name))
    {
        let nesting_limit = session
            .state
            .variable("FUNCNEST")
            .and_then(|value| value.to_str()?.parse::<usize>().ok())
            .filter(|limit| *limit > 0)
            .unwrap_or(usize::MAX);
        if session.function_depth >= nesting_limit {
            session.runtime_diagnostic(
                &mut streams,
                &format_args!("{name}: maximum function nesting level exceeded ({nesting_limit})"),
            );
            return StageResult::Status(1);
        }
        let body = session.state.functions[name].source();
        let definition_line = session
            .state
            .function_lines
            .get(name)
            .copied()
            .unwrap_or(session.line);
        let traced_function = session.state.traced_functions.contains(name);
        crate::shell::set_parser_options(
            session.state.posix,
            session.state.shopt_enabled("extquote"),
        );
        let commands = match crate::shell::script_commands_with_extglob(
            &body,
            session.state.shopt_enabled("extglob"),
        ) {
            Ok(commands) => commands,
            Err(error) => {
                streams.error(format_args!("{name}: {error}"));
                return StageResult::Status(2);
            }
        };
        let previous_arguments =
            std::mem::replace(&mut session.state.invocation.arguments, arguments.to_vec());
        let suppressed_err_trap = session.state.suppressed_err_trap;
        if !session.state.set_option_enabled("errtrace") {
            session.state.suppressed_err_trap = Some(session.state.err_trap_generation);
        }
        let (call_source, call_line) = session
            .diagnostic_location()
            .map(|(source, line)| {
                (
                    shell_text::encode(&source.to_string_lossy()).into_owned(),
                    line.max(1),
                )
            })
            .unwrap_or_else(|| ("wbash".to_owned(), session.line.max(1)));
        let function_source = session
            .state
            .function_sources
            .get(name)
            .cloned()
            .unwrap_or_else(|| call_source.clone());
        session.state.enter_named_function(
            name,
            &function_source,
            &call_source,
            call_line,
            arguments,
        );
        session.function_depth += 1;
        session.return_requested = false;
        let positionals_set = session.positionals_set;
        let caller_line = session.line;
        let scope = match RedirectScope::enter(session, &streams) {
            Ok(scope) => scope,
            Err(error) => {
                session.state.leave_named_function();
                session.function_depth -= 1;
                session.state.suppressed_err_trap = suppressed_err_trap;
                session.state.invocation.arguments = previous_arguments;
                return launch_failed(&mut streams, OsStr::new("redirect"), error, 1);
            }
        };
        if traced_function || session.state.set_option_enabled("functrace") {
            let entry_line = if traced_function {
                definition_line.saturating_sub(2).max(1)
            } else {
                definition_line.saturating_sub(1).max(1)
            };
            session.line = entry_line;
            if session.run_debug_trap(name, Some(&streams)) {
                let status = session.status;
                session.return_requested = false;
                session.function_depth -= 1;
                session.state.leave_named_function();
                session.state.suppressed_err_trap = suppressed_err_trap;
                session.state.invocation.arguments = previous_arguments;
                session.positionals_set = positionals_set;
                session.line = caller_line;
                if let Some(scope) = scope {
                    scope.leave(session);
                }
                return StageResult::Status(status);
            }
            session.line = caller_line;
        }
        if commands.is_empty() {
            session.status = 0;
        } else {
            stacker::maybe_grow(256 * 1024, 8 * 1024 * 1024, || {
                let first_line = if traced_function {
                    definition_line.saturating_sub(1).max(1)
                } else {
                    definition_line
                };
                run_sequence_at(commands, session, Some(&streams), Some(first_line));
            });
        }
        let status = session.status;
        let last_command = session.last_command.clone();
        let return_line = definition_line.saturating_sub(1).max(1);
        session.line = return_line;
        if traced_function || session.state.set_option_enabled("functrace") {
            if session.return_requested && !session.return_propagated_from_source {
                session.status = 0;
            }
            session.run_return_trap(Some(&streams));
        }
        session.return_requested = false;
        session.return_propagated_from_source = false;
        session.function_depth -= 1;
        session.state.leave_named_function();
        session.state.suppressed_err_trap = suppressed_err_trap;
        session.state.invocation.arguments = previous_arguments;
        session.positionals_set = positionals_set;
        session.line = caller_line;
        if let Some(scope) = scope {
            scope.leave(session);
        }
        if status != 0 {
            session.function_failure_command = last_command;
        }
        return StageResult::Status(status);
    }
    if program == "compgen" && !in_pipeline {
        return StageResult::Status(run_compgen(arguments, streams, session));
    }
    if !in_pipeline && let Some(program @ ("mapfile" | "readarray")) = program.to_str() {
        return run_mapfile(program, arguments, &mut streams, session);
    }
    if program == "source" || program == "." {
        if session.state.restricted
            && let Some(path) = arguments.first()
            && path.to_string_lossy().contains(['/', '\\'])
        {
            let program = program.to_string_lossy();
            let path = path.to_string_lossy();
            session.runtime_diagnostic(&mut streams, &format!("{program}: {path}: restricted"));
            return StageResult::Status(1);
        }
        return start_source(
            program.to_str().unwrap_or("source"),
            in_pipeline,
            source_prefix,
            arguments,
            session,
            &mut streams,
        );
    }
    if program == "exit" {
        let previous_status = session.status;
        let interactive = session.mode == RunMode::Interactive && !in_pipeline;
        let location = session
            .diagnostic_location()
            .map(|(name, line)| (name.to_owned(), line));
        let status = streams.utility(
            |arguments, _, _, errors| {
                let location = location
                    .as_ref()
                    .map(|(name, line)| (name.as_os_str(), *line));
                let (status, exit) = crate::shell_builtins::exit(
                    arguments,
                    previous_status,
                    interactive,
                    errors,
                    location,
                );
                let deferred =
                    interactive && exit && session.state.defer_exit_for_jobs(errors, location);
                session.exit_requested = exit && !in_pipeline && !deferred;
                status
            },
            arguments,
        );
        return StageResult::Status(status);
    }
    if program == "logout" {
        if session.state.shopt_enabled("login_shell") {
            session.exit_requested = !in_pipeline;
            return StageResult::Status(session.status);
        }
        session.runtime_diagnostic(&mut streams, &"logout: not login shell: use `exit'");
        return StageResult::Status(1);
    }
    if let Some(name @ ("break" | "continue")) = program.to_str() {
        let invalid_argument = arguments
            .iter()
            .skip_while(|argument| *argument == "--")
            .enumerate()
            .any(|(index, argument)| {
                index > 0 || argument.to_string_lossy().parse::<i64>().is_err()
            });
        let location = if invalid_argument
            && matches!(session.mode, RunMode::Script | RunMode::Worker)
            && let Some(line) = session.loop_headers.last().copied()
        {
            session
                .diagnostic_location()
                .map(|(source, _)| (source.to_owned(), line))
        } else if matches!(session.mode, RunMode::Script | RunMode::Worker) {
            session
                .diagnostic_location()
                .filter(|(_, line)| *line > 0)
                .map(|(source, line)| (source.to_owned(), line))
        } else {
            None
        };
        let status = streams.utility(
            |arguments, _, _, errors| {
                let location = location
                    .as_ref()
                    .map(|(source, line)| (source.as_os_str(), *line));
                let (status, levels) = crate::shell_builtins::loop_control(
                    name,
                    arguments,
                    session.loop_depth,
                    errors,
                    location,
                );
                if !in_pipeline {
                    session.abort_sequence |= levels.is_none();
                    session.loop_jump =
                        levels
                            .filter(|levels| *levels != 0)
                            .map(|remaining| LoopJump {
                                remaining,
                                resume: name == "continue" && status == 0,
                            });
                }
                status
            },
            arguments,
        );
        return StageResult::Status(status);
    }
    if session.state.restricted && program.to_string_lossy().contains(['/', '\\']) {
        session.runtime_diagnostic(
            &mut streams,
            &format!(
                "{}: restricted: cannot specify `/' in command names",
                program.to_string_lossy()
            ),
        );
        return StageResult::Status(126);
    }
    if program.to_str().is_some_and(|name| name.starts_with('%'))
        && session.state.set_option_enabled("monitor")
        && !in_pipeline
    {
        return StageResult::Status(streams.session_builtin(
            "fg",
            std::slice::from_ref(program),
            session,
        ));
    }
    if let Some(name) = program.to_str().filter(|name| {
        session_builtin_required(name, arguments) && session.state.builtin_enabled(name)
    }) {
        if !in_pipeline {
            if let Some(result) = run_array_declaration(name, arguments, &mut streams, session) {
                return result;
            }
            let status = streams.session_builtin(name, arguments, session);
            if name == "fc"
                && status == 0
                && let Some(command) = session.state.fc_command.take()
            {
                crate::shell::set_parser_options(
                    session.state.posix,
                    session.state.shopt_enabled("extquote"),
                );
                match crate::shell::script_commands_with_extglob(
                    &crate::shell_text::encode(&command),
                    session.state.shopt_enabled("extglob"),
                ) {
                    Ok(commands) => {
                        run_sequence(commands, session, None);
                        return StageResult::Status(session.status);
                    }
                    Err(error) => {
                        eprintln!("fc: {error}");
                        return StageResult::Status(2);
                    }
                }
            }
            if status == 0
                && name == "set"
                && arguments.first().is_some_and(|argument| argument == "--")
            {
                session.positionals_set = true;
            }
            return StageResult::Status(status);
        }
        if name == "type"
            || name == "jobs"
            || name == "history"
                && arguments.iter().all(|argument| {
                    argument
                        .to_str()
                        .is_some_and(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
                })
        {
            return StageResult::Status(streams.session_builtin(name, arguments, session));
        }
        let (executable, snapshot) =
            match std::env::current_exe().and_then(|exe| Ok((exe, session.snapshot()?))) {
                Ok(result) => result,
                Err(error) => return launch_failed(&mut streams, program, error, 126),
            };
        let mut operands = Vec::with_capacity(arguments.len() + 3);
        operands.extend([SESSION_BUILTIN_FLAG.into(), program.clone(), snapshot]);
        operands.extend_from_slice(arguments);
        return spawn_shell(session, &mut streams, program, &executable, &operands);
    }
    if !in_pipeline
        && arguments.is_empty()
        && session.state.shopt_enabled("autocd")
        && crate::files::windows_path(shell_text::to_native(program).as_ref()).is_dir()
    {
        return StageResult::Status(streams.session_builtin(
            "cd",
            std::slice::from_ref(program),
            session,
        ));
    }
    let program = shell_text::to_native(program);
    let native_arguments: Vec<_> = arguments
        .iter()
        .map(|argument| shell_text::to_native(argument).into_owned())
        .collect();
    let program: &OsStr = program.as_ref();
    let arguments = native_arguments.as_slice();
    if let Some(name) = program.to_str()
        && grep::handles(name)
    {
        if in_pipeline || children::has_console() {
            return start_builtin(session, &mut streams, name, arguments);
        }
        return StageResult::Status(streams.grep(name, arguments));
    }
    if program.to_str() == Some("printf") && session.state.builtin_enabled("printf") {
        if in_pipeline || find_exec("printf", arguments) {
            return start_builtin(session, &mut streams, "printf", arguments);
        }
        let location = session
            .diagnostic_location()
            .map(|(name, line)| (name.to_os_string(), line));
        let printf_arguments = arguments.to_vec();
        return StageResult::Status(streams.utility(
            |_, input, output, errors| {
                let location = location
                    .as_ref()
                    .map(|(name, line)| (name.as_os_str(), *line));
                let mut assign = |name: &str, count: usize| {
                    let _ = session.state.assign(name, &count.to_string());
                };
                let status = crate::printf::printf_with_location_and_assignment(
                    &printf_arguments,
                    input,
                    output,
                    errors,
                    location,
                    &mut assign,
                );
                let _ = output.flush();
                status
            },
            &[],
        ));
    }
    if let Some(name) = program.to_str()
        && session.state.builtin_enabled(name)
        && let Some(utility) = builtin(name)
    {
        if name == "cat"
            && arguments.iter().any(|argument| {
                crate::shell_devices::descriptor(argument).is_some_and(|fd| fd >= 3)
            })
        {
            for fd in arguments
                .iter()
                .filter_map(|argument| crate::shell_devices::descriptor(argument.as_os_str()))
            {
                if fd < 3 || streams.closed_extra.contains(&fd) || streams.extra.contains_key(&fd) {
                    continue;
                }
                if let Some(file) = session.state.descriptors.get(&fd) {
                    match file.try_clone() {
                        Ok(file) => {
                            streams.extra.insert(fd, file);
                        }
                        Err(error) => {
                            streams
                                .error(format_args!("cannot duplicate descriptor {fd}: {error}"));
                            return StageResult::Status(1);
                        }
                    }
                }
            }
            return StageResult::Status(streams.with_io(|file, input, output, errors, extra| {
                let input = file.map_or(input, |file| file);
                crate::files::cat_with_descriptors(arguments, input, output, errors, extra)
            }));
        }
        if name == "echo" {
            let xpg_echo = session.state.shopt_enabled("xpg_echo");
            if let Some((location_name, location_line)) = session.diagnostic_location() {
                return StageResult::Status(streams.utility_with_location(
                    |args, _input, output, errors| {
                        crate::shell_builtins::echo_with_xpg(args, output, errors, xpg_echo)
                    },
                    arguments,
                    (location_name.to_owned(), location_line),
                ));
            }
            return StageResult::Status(streams.utility(
                |args, _input, output, errors| {
                    crate::shell_builtins::echo_with_xpg(args, output, errors, xpg_echo)
                },
                arguments,
            ));
        }
        if name == "echo"
            && let Some((location_name, location_line)) = session.diagnostic_location()
        {
            return StageResult::Status(streams.utility_with_location(
                utility,
                arguments,
                (location_name.to_owned(), location_line),
            ));
        }
        if in_pipeline
            || matches!(name, "stat" | "ssh" | "scp" | "watch" | "nohup" | "top")
            || find_exec(name, arguments)
            || children::has_console()
        {
            return start_builtin(session, &mut streams, name, arguments);
        }
        return StageResult::Status(streams.utility(utility, arguments));
    }
    if let Some(name) = program.to_str()
        && upstream::resolve(name).is_some()
    {
        return start_builtin(session, &mut streams, name, arguments);
    }
    let command_name = program.to_str().filter(|name| !name.contains(['/', '\\']));
    let cached = command_name.and_then(|name| session.state.cached_command(name));
    let cached = if session.state.shopt_enabled("checkhash")
        && cached.as_ref().is_some_and(|path| !path.is_file())
    {
        if let Some(name) = command_name {
            session.state.forget_cached_command(name);
        }
        None
    } else {
        cached
    };
    let executable = if let Some(executable) = cached {
        executable
    } else {
        let explicit_path = external::is_explicit_path(Path::new(program));
        let path_variable = session.state.variable("PATH").unwrap_or_default();
        match external::search_shell_with_path(program, false, Some(&path_variable)) {
            Ok(paths) => {
                let executable = paths.into_iter().next().unwrap();
                if let Some(name) = command_name {
                    session.state.remember_command(name, &executable);
                }
                executable
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::NotFound
                ) =>
            {
                if matches!(program.to_str(), Some("sh" | "bash"))
                    && let Ok(executable) = std::env::current_exe()
                {
                    let mut operands = arguments.to_vec();
                    if operands.first().is_some_and(|argument| argument == "-c") {
                        operands.insert(0, ARGV0_FLAG.into());
                        operands.insert(1, program.to_os_string());
                        operands.push(program.to_os_string());
                    }
                    return spawn_shell(session, &mut streams, program, &executable, &operands);
                }
                let script_path = match external::resolve_script_with_path(program, &path_variable)
                {
                    Ok(path) => path,
                    Err(_) => {
                        if error.kind() == io::ErrorKind::NotFound {
                            if explicit_path {
                                let message = format!(
                                    "{}: {}",
                                    program.to_string_lossy(),
                                    display_launch_error(&error)
                                );
                                session.runtime_diagnostic(&mut streams, &message);
                                return StageResult::Status(127);
                            }
                            return command_not_found(&mut streams, program, session);
                        }
                        return launch_failed(&mut streams, program, error, 126);
                    }
                };
                return spawn_script_command(
                    session,
                    &mut streams,
                    program,
                    script_path,
                    arguments,
                );
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::NotFound {
                    return command_not_found(&mut streams, program, session);
                }
                if error.kind() == io::ErrorKind::IsADirectory {
                    let message = format!("{}: Is a directory", program.to_string_lossy());
                    session.runtime_diagnostic(&mut streams, &message);
                    return StageResult::Status(126);
                }
                return launch_failed(&mut streams, program, error, 126);
            }
        }
    };
    if external::is_shell_script(&executable) {
        return spawn_script_command(session, &mut streams, program, executable, arguments);
    }
    if is_wbash_executable(&program.to_os_string()) {
        let mut operands = Vec::with_capacity(arguments.len() + 2);
        operands.extend([ARGV0_FLAG.into(), program.to_os_string()]);
        operands.extend_from_slice(arguments);
        return spawn(session, &mut streams, program, &executable, &operands, true);
    }
    spawn(session, &mut streams, program, &executable, arguments, true)
}

fn spawn_script_command(
    session: &mut Session<'_>,
    streams: &mut Streams,
    program: &OsStr,
    script_path: std::path::PathBuf,
    arguments: &[OsString],
) -> StageResult {
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => return launch_failed(streams, program, error, 126),
    };
    let mut operands = Vec::with_capacity(arguments.len() + 3);
    operands.push(SCRIPT_PATH_FLAG.into());
    operands.push(program.to_os_string());
    operands.push(script_path.into_os_string());
    operands.extend_from_slice(arguments);
    spawn_shell(session, streams, program, &executable, &operands)
}

fn is_wbash_executable(program: &OsString) -> bool {
    Path::new(program)
        .file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("wbash") || name.eq_ignore_ascii_case("wbash-test-driver")
        })
}

fn shell_help(
    program: &OsStr,
    arguments: &[OsString],
    streams: &mut Streams,
    state: &ShellState,
) -> Option<StageResult> {
    let name = program.to_str()?;
    if arguments != ["--help"]
        || !crate::shell_help::contains(name)
        || (crate::type_builtin::is_builtin(name) && !state.builtin_enabled(name))
    {
        return None;
    }
    let result = match streams.output.as_mut() {
        Some(output) => crate::shell_help::write(name, output),
        None => crate::shell_help::write(name, &mut io::stdout().lock()),
    };
    let status = match result {
        Ok(true) => 0,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => 0,
        _ => 1,
    };
    Some(StageResult::Status(status))
}

fn start_source(
    program: &str,
    in_pipeline: bool,
    assignments: Vec<Word>,
    arguments: &[OsString],
    session: &mut Session<'_>,
    streams: &mut Streams,
) -> StageResult {
    let mut saved = Vec::with_capacity(assignments.len());
    let mut substitution_status = None;
    let mut status = None;
    for assignment in assignments {
        let word = match session.resolve_word(assignment, true, &mut substitution_status, streams) {
            Ok(word) => word,
            Err(error) => {
                status = Some(expansion_failed(streams, error, session));
                break;
            }
        };
        let Some((name, value, append)) = shell::scalar_assignment(&word.text) else {
            continue;
        };
        if let Err(error) = session.state.check_writable(name) {
            session.runtime_diagnostic(streams, &error);
            continue;
        }
        match session
            .state
            .push_temporary_assignment(name.to_owned(), value.to_owned(), append)
        {
            Ok(assignment) => saved.push(assignment),
            Err(error) => {
                status = Some(expansion_failed(streams, error, session));
                break;
            }
        }
    }
    let result = status.unwrap_or_else(|| {
        if in_pipeline {
            spawn_source(program, arguments, session, streams)
        } else {
            StageResult::Status(run_source(program, arguments, session, streams))
        }
    });
    if !session.state.posix {
        for assignment in saved.into_iter().rev() {
            session.state.pop_temporary_assignment(assignment);
        }
    }
    result
}

fn spawn_source(
    program: &str,
    arguments: &[OsString],
    session: &mut Session<'_>,
    streams: &mut Streams,
) -> StageResult {
    let program = OsStr::new(program);
    let (executable, snapshot) = match std::env::current_exe()
        .and_then(|executable| Ok((executable, session.snapshot()?)))
    {
        Ok(worker) => worker,
        Err(error) => return launch_failed(streams, program, error, 126),
    };
    let mut operands = vec![
        SOURCE_FLAG.into(),
        snapshot,
        session.status.to_string().into(),
        session.loop_depth.to_string().into(),
        u8::from(session.state.shopt_enabled("expand_aliases"))
            .to_string()
            .into(),
    ];
    operands.extend_from_slice(arguments);
    spawn_shell(session, streams, program, &executable, &operands)
}

pub fn run_source_worker(
    arguments: &[OsString],
    status: i32,
    loop_depth: usize,
    expand_aliases: bool,
    state: &mut ShellState,
) -> i32 {
    if let Err(error) = children::attach_interrupt() {
        eprintln!("wbash: cannot handle interrupt: {error}");
        return 1;
    }
    let mut session = Session::new(status, state, RunMode::Worker, loop_depth);
    session.inherited_job = true;
    if expand_aliases {
        session.state.shopt.insert("expand_aliases".to_owned());
        session.state.disabled_shopt.remove("expand_aliases");
    } else {
        session.state.shopt.remove("expand_aliases");
        session
            .state
            .disabled_shopt
            .insert("expand_aliases".to_owned());
    }
    let mut streams = Streams {
        input: clone_input().ok(),
        output: clone_output().ok(),
        errors: clone_errors().ok(),
        ..Streams::default()
    };
    let status = run_source("source", arguments, &mut session, &mut streams);
    session.finish(status)
}

fn run_source(
    program: &str,
    arguments: &[OsString],
    session: &mut Session<'_>,
    streams: &mut Streams,
) -> i32 {
    let scope = match RedirectScope::enter(session, streams) {
        Ok(scope) => scope,
        Err(error) => {
            streams.error(format_args!("redirect: {error}"));
            return 1;
        }
    };
    let status = run_source_inner(program, arguments, session, streams);
    if let Some(scope) = scope {
        scope.leave(session);
    }
    status
}

fn run_source_inner(
    program: &str,
    arguments: &[OsString],
    session: &mut Session<'_>,
    streams: &mut Streams,
) -> i32 {
    let arguments = match arguments {
        [marker, more @ ..] if marker == "--" => more,
        [option, ..] if option != "-" && option.as_encoded_bytes().starts_with(b"-") => {
            session.runtime_diagnostic(
                streams,
                &format_args!("{program}: {}: invalid option", option.to_string_lossy()),
            );
            streams.diagnostic(format_args!(
                "{program}: usage: {program} filename [arguments]"
            ));
            return 2;
        }
        _ => arguments,
    };
    let Some(filename) = arguments.first() else {
        session.runtime_diagnostic(
            streams,
            &format_args!("{program}: filename argument required"),
        );
        streams.diagnostic(format_args!(
            "{program}: usage: {program} filename [arguments]"
        ));
        return 2;
    };
    let path = resolve_source_path(filename, session);
    let null_device = filename == OsStr::new("/dev/null")
        || filename.to_string_lossy().eq_ignore_ascii_case("NUL")
        || path.to_string_lossy().eq_ignore_ascii_case(r"\\.\NUL");
    let named_pipe = path
        .to_string_lossy()
        .get(..9)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\.\pipe\"));
    let source = if null_device {
        Ok(String::new())
    } else if matches!(filename.to_str(), Some("/dev/stdin" | "/dev/fd/0")) {
        let input = match streams.input.as_ref() {
            Some(input) => input.try_clone(),
            None => clone_input(),
        };
        input.and_then(|mut input| {
            let mut source = String::new();
            input.read_to_string(&mut source).map(|_| source)
        })
    } else if named_pipe {
        read_source_file(&path)
    } else {
        std::fs::metadata(&path).and_then(|metadata| {
            if metadata.is_dir() {
                Err(io::ErrorKind::IsADirectory.into())
            } else {
                read_source_file(&path)
            }
        })
    };
    let source = match source {
        Ok(source) => source,
        Err(error) => {
            let filename = shell_text::to_native(filename);
            let binary = error.kind() == io::ErrorKind::InvalidData;
            let message = if binary {
                "cannot execute binary file".to_owned()
            } else if error.kind() == io::ErrorKind::NotFound {
                "No such file or directory".to_owned()
            } else if error.kind() == io::ErrorKind::IsADirectory {
                "is a directory".to_owned()
            } else {
                error.to_string()
            };
            let include_program = program != "source" && filename == OsStr::new("/");
            let diagnostic = if include_program {
                format!("{program}: {}: {message}", filename.to_string_lossy())
            } else {
                format!("{}: {message}", filename.to_string_lossy())
            };
            if let Some((name, line)) = session.diagnostic_location() {
                streams.diagnostic(format_args!(
                    "{}: line {}: {diagnostic}",
                    shell_text::to_native(name).to_string_lossy(),
                    line.max(1),
                ));
            } else {
                streams.error(format_args!("{diagnostic}"));
            }
            if session.state.posix {
                session.abort_sequence = true;
            }
            return if binary { 126 } else { 1 };
        }
    };
    let (caller_source, caller_line) = session
        .source_file
        .as_ref()
        .map(|source| {
            (
                shell_text::encode(&source.to_string_lossy()).into_owned(),
                session.line.max(1),
            )
        })
        .or_else(|| {
            session.diagnostic_location().map(|(source, line)| {
                (
                    shell_text::encode(&source.to_string_lossy()).into_owned(),
                    line.max(1),
                )
            })
        })
        .unwrap_or_else(|| ("wbash".to_owned(), session.line.max(1)));
    let previous_arguments = if arguments.len() > 1 {
        Some(std::mem::replace(
            &mut session.state.invocation.arguments,
            arguments[1..].to_vec(),
        ))
    } else {
        None
    };
    session.positionals_set = false;
    let previous_return_requested = session.return_requested;
    let previous_return_propagated_from_source = session.return_propagated_from_source;
    let previous_line = session.line;
    let previous_source_file = session.source_file.replace(filename.clone());
    session.source_depth += 1;
    let source_name = shell_text::encode(&filename.to_string_lossy()).into_owned();
    session
        .state
        .enter_source_context(&source_name, &caller_source, caller_line);
    session.return_requested = false;
    run_script_inputs(
        &shell_text::encode(&source),
        session,
        streams,
        Some(filename),
    );
    let status = session.status;
    let source_returned_from_function = session.return_requested && session.function_depth > 0;
    session.line = caller_line;
    let previous_source_boundary_trap = session.state.source_boundary_trap;
    session.state.source_boundary_trap = true;
    if (session.function_depth == 0 || session.state.set_option_enabled("functrace"))
        && session.return_requested
    {
        session.status = 0;
    }
    if session.function_depth == 0 || session.state.set_option_enabled("functrace") {
        session.run_return_trap(Some(streams));
    }
    session.state.source_boundary_trap = previous_source_boundary_trap;
    session.status = status;
    session.line = previous_line;
    session.source_file = previous_source_file;
    session.return_requested = previous_return_requested;
    session.return_propagated_from_source = if session.function_depth > 0 {
        previous_return_propagated_from_source || source_returned_from_function
    } else {
        previous_return_propagated_from_source
    };
    session.source_depth -= 1;
    session.state.leave_source_context();
    if let Some(previous_arguments) = previous_arguments {
        if session.function_depth != 0 || !session.positionals_set {
            session.state.invocation.arguments = previous_arguments;
        }
        session.positionals_set = false;
    }
    status
}

pub(crate) fn read_source_file(path: &Path) -> io::Result<String> {
    let read = || {
        let mut bytes = std::fs::read(path)?;
        if bytes.iter().filter(|&&byte| byte == 0).count() > 256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "cannot execute binary file",
            ));
        }
        bytes.retain(|&byte| byte != 0);
        Ok(shell_text::from_bytes(&bytes).into_owned())
    };
    #[cfg(windows)]
    {
        for _ in 0..1000 {
            match read() {
                Err(error) if error.raw_os_error() == Some(231) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                result => return result,
            }
        }
    }
    read()
}

fn resolve_source_path(filename: &OsStr, session: &Session<'_>) -> std::path::PathBuf {
    let filename = shell_text::to_native(filename);
    let filename: &OsStr = filename.as_ref();
    let path = crate::files::windows_path(filename);
    let has_separator = filename
        .to_string_lossy()
        .chars()
        .any(|character| matches!(character, '/' | '\\'));
    if !has_separator
        && session.state.shopt_enabled("sourcepath")
        && let Some(search_path) = session.state.variable("PATH")
    {
        for directory in crate::files::split_path_list(&shell_text::to_native(&search_path)) {
            let candidate = directory.join(filename);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    path
}

fn expansion_failed(
    streams: &mut Streams,
    error: io::Error,
    session: &mut Session<'_>,
) -> StageResult {
    StageResult::Status(session.expansion_error(streams, &error))
}

fn start_builtin(
    session: &mut Session,
    streams: &mut Streams,
    program: &str,
    arguments: &[OsString],
) -> StageResult {
    let program = OsStr::new(program);
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => return launch_failed(streams, program, error, 126),
    };
    let mut operands = Vec::with_capacity(arguments.len() + 2);
    operands.extend([BUILTIN_FLAG.into(), program.into()]);
    operands.extend_from_slice(arguments);
    spawn(session, streams, program, &executable, &operands, false)
}

fn spawn(
    session: &mut Session,
    streams: &mut Streams,
    program: &OsStr,
    executable: &Path,
    arguments: &[OsString],
    report_chld: bool,
) -> StageResult {
    let shell_executable = executable
        .file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("wbash") || name.eq_ignore_ascii_case("wbash-test-driver")
        })
        || matches!(
            program.to_str(),
            Some("wbash" | "bash" | "wbash.exe" | "bash.exe")
        );
    #[cfg(windows)]
    if let Some(result) = spawn_foreground(
        session,
        streams,
        program,
        executable,
        arguments,
        shell_executable,
    ) {
        return result;
    }
    let stream_handles = [
        streams.input.as_ref(),
        streams.output.as_ref(),
        streams.errors.as_ref(),
    ];
    let child = if shell_executable {
        session.spawn_shell(executable, arguments, stream_handles, Some(streams))
    } else {
        Session::group(&mut session.group, session.inherited_job)
            .and_then(|group| group.spawn(executable, arguments, stream_handles))
    };
    match child {
        Ok(child) => StageResult::Child {
            process: child,
            report_chld,
        },
        Err(error) => launch_failed(streams, program, error, 126),
    }
}

fn spawn_shell(
    session: &mut Session,
    streams: &mut Streams,
    program: &OsStr,
    executable: &Path,
    arguments: &[OsString],
) -> StageResult {
    #[cfg(windows)]
    if let Some(result) = spawn_foreground(session, streams, program, executable, arguments, true) {
        return result;
    }
    let standard = [
        streams.input.as_ref(),
        streams.output.as_ref(),
        streams.errors.as_ref(),
    ];
    match session.spawn_shell(executable, arguments, standard, Some(streams)) {
        Ok(child) => StageResult::Child {
            process: child,
            report_chld: true,
        },
        Err(error) => launch_failed(streams, program, error, 126),
    }
}

#[cfg(windows)]
fn spawn_foreground(
    session: &mut Session<'_>,
    streams: &mut Streams,
    program: &OsStr,
    executable: &Path,
    arguments: &[OsString],
    shell_executable: bool,
) -> Option<StageResult> {
    let command = session.foreground_command.as_ref()?.clone();
    if streams.input.is_some()
        || session.exec_context
        || (shell_executable
            && arguments.first().is_some_and(|argument| {
                argument != ARGV0_FLAG && argument.to_string_lossy().starts_with("--wbash-")
            }))
    {
        return None;
    }
    let mut input = match children::create_foreground_input() {
        Ok(Some(input)) => input,
        Ok(None) => return None,
        Err(error) => return Some(launch_failed(streams, program, error, 126)),
    };
    let group = match if session.inherited_job {
        Group::new_inherited()
    } else {
        Group::new()
    } {
        Ok(group) => group,
        Err(error) => return Some(launch_failed(streams, program, error, 126)),
    };
    let handles = [
        Some(input.child()),
        streams.output.as_ref(),
        streams.errors.as_ref(),
    ];
    let process = if shell_executable {
        let descriptors = Session::shell_descriptors(session.state, Some(streams));
        group.spawn_shell(executable, arguments, handles, &descriptors)
    } else {
        group.spawn(executable, arguments, handles)
    };
    let process = match process {
        Ok(process) => process,
        Err(error) => return Some(launch_failed(streams, program, error, 126)),
    };
    if let Err(error) = input.activate() {
        let _ = group.terminate(1);
        return Some(launch_failed(streams, program, error, 126));
    }
    let pid = process.id();
    let id = crate::job_control::available_job_id(&session.state.background_jobs);
    let activity = session.state.job_activity;
    session.state.job_activity = activity.wrapping_add(1);
    Some(StageResult::Foreground(Box::new(
        crate::children::BackgroundJob {
            id,
            pid,
            command,
            process,
            group,
            job_control: session.state.set_option_enabled("monitor"),
            monitor_generation: session.state.monitor_generation,
            activity,
            was_stopped: false,
            status: None,
            notified: false,
            suspension: None,
            stop_signal: None,
            hup_ignored: false,
            coprocess_marker: None,
            termination_signal: None,
            internal: false,
            foreground_input: Some(input),
        },
    )))
}

fn spawn_pipeline_shell(
    session: &mut Session,
    streams: &mut Streams,
    program: &OsStr,
    executable: &Path,
    arguments: &[OsString],
) -> StageResult {
    let standard = [
        streams.input.as_ref(),
        streams.output.as_ref(),
        streams.errors.as_ref(),
    ];
    match session.spawn_pipeline_shell(executable, arguments, standard, Some(streams)) {
        Ok(child) => StageResult::Child {
            process: child,
            report_chld: true,
        },
        Err(error) => launch_failed(streams, program, error, 126),
    }
}

fn launch_failed(
    streams: &mut Streams,
    program: &OsStr,
    error: io::Error,
    status: i32,
) -> StageResult {
    streams.error(format_args!(
        "{}: {}",
        program.to_string_lossy(),
        display_launch_error(&error)
    ));
    StageResult::Status(status)
}

fn display_launch_error(error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        "No such file or directory".to_owned()
    } else if error.kind() == io::ErrorKind::PermissionDenied && error.raw_os_error() == Some(5) {
        "Permission denied".to_owned()
    } else if cfg!(windows) && error.raw_os_error() == Some(267) {
        "Not a directory".to_owned()
    } else {
        error.to_string()
    }
}

fn command_not_found(streams: &mut Streams, program: &OsStr, session: &Session<'_>) -> StageResult {
    let script_location = if session
        .worker_origin
        .as_ref()
        .is_some_and(|(_, _, script)| *script)
    {
        session.diagnostic_location()
    } else {
        None
    };
    let name = shell_text::to_native(
        script_location.map_or(session.state.invocation.name.as_os_str(), |(name, _)| name),
    );
    let line = script_location.map_or(session.line, |(_, line)| line.max(1));
    let name = name.to_string_lossy();
    let name = if name.is_empty() { "wbash" } else { &name };
    let program = shell::display_word(&shell_text::from_native(program).to_string_lossy());
    let path_is_empty = session
        .state
        .variable("PATH")
        .is_some_and(|path| path.is_empty());
    if session.exec_context && session.mode == RunMode::Interactive {
        streams.diagnostic(format_args!("{name}: exec: {}: not found", program));
    } else if session.exec_context {
        streams.diagnostic(format_args!(
            "{name}: line {}: exec: {}: not found",
            line, program
        ));
    } else if path_is_empty && session.mode == RunMode::Interactive {
        streams.diagnostic(format_args!(
            "{name}: {}: No such file or directory",
            program
        ));
    } else if path_is_empty {
        streams.diagnostic(format_args!(
            "{name}: line {}: {}: No such file or directory",
            line, program
        ));
    } else if session.mode == RunMode::Interactive {
        streams.diagnostic(format_args!("{name}: {}: command not found", program));
    } else {
        streams.diagnostic(format_args!(
            "{name}: line {}: {}: command not found",
            line, program
        ));
    }
    StageResult::Status(127)
}
