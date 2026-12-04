use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use tempfile::NamedTempFile;

use crate::children::{self, Group, Process};
use crate::files::windows_path;
use crate::shell::{
    self, CaseCommand, CaseTerminator, Condition, ConditionalCommand, ConditionalToken,
    ExpansionContext, ForCommand, IfCommand, Pipeline, Redirect, RedirectFile, Stage,
    UnboundParameter, WhileCommand, Word,
};
use crate::shell_state::{ShellState, has_session_builtin, is_readonly_error};
use crate::{Utility, builtin, external, glob, grep, upstream};

pub const BUILTIN_FLAG: &str = "--wbash-run-builtin";
pub const SUBSTITUTION_FLAG: &str = "--wbash-command-substitution";
pub const STAGE_FLAG: &str = "--wbash-run-stage";
pub const EXPANSION_STAGE_FLAG: &str = "--wbash-run-expansion-stage";
pub const SESSION_BUILTIN_FLAG: &str = "--wbash-run-session-builtin";
pub const SOURCE_FLAG: &str = "--wbash-run-source";

#[derive(Default)]
struct Streams {
    input: Option<File>,
    output: Option<File>,
    errors: Option<File>,
}

impl Streams {
    fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            input: self.input.as_ref().map(File::try_clone).transpose()?,
            output: self.output.as_ref().map(File::try_clone).transpose()?,
            errors: self.errors.as_ref().map(File::try_clone).transpose()?,
        })
    }

    fn redirect(
        &mut self,
        redirect: Redirect,
        session: &mut Session,
        substitution_status: &mut Option<i32>,
    ) -> io::Result<()> {
        match redirect {
            Redirect::File(mode, words) => {
                let mut paths = Vec::new();
                for word in words {
                    let word = session.resolve_word(word, false, substitution_status, self)?;
                    paths.extend(session.expand_pathnames(word)?);
                }
                let [path] = paths.as_slice() else {
                    return Err(io::Error::other("ambiguous redirect"));
                };
                let file = open_redirect(mode, path).map_err(|error| {
                    io::Error::other(format!("{}: {error}", path.to_string_lossy()))
                })?;
                match mode {
                    RedirectFile::Input => self.input = Some(file),
                    RedirectFile::Output | RedirectFile::Append => self.output = Some(file),
                    RedirectFile::Error => self.errors = Some(file),
                }
            }
            Redirect::HereDocument(body, expand) => {
                let body = if expand {
                    let word = shell::arithmetic_word(&body)?;
                    session
                        .resolve_word(word, false, substitution_status, self)?
                        .text
                } else {
                    body
                };
                let mut file = tempfile::tempfile()?;
                file.write_all(body.as_bytes())?;
                file.seek(SeekFrom::Start(0))?;
                self.input = Some(file);
            }
            Redirect::HereString(word) => {
                let body = session.resolve_word(word, true, substitution_status, self)?;
                let mut file = tempfile::tempfile()?;
                file.write_all(body.text.as_bytes())?;
                file.write_all(b"\n")?;
                file.seek(SeekFrom::Start(0))?;
                self.input = Some(file);
            }
            Redirect::ErrorToOutput => {
                self.errors = Some(match &self.output {
                    Some(file) => file.try_clone()?,
                    None => clone_output()?,
                });
            }
            Redirect::OutputToError => {
                self.output = Some(match &self.errors {
                    Some(file) => file.try_clone()?,
                    None => clone_errors()?,
                });
            }
        }
        Ok(())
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

    fn utility(
        self,
        utility: impl FnOnce(&[OsString], &mut dyn Read, &mut dyn Write, &mut dyn Write) -> i32,
        arguments: &[OsString],
    ) -> i32 {
        self.with_io(|file, input, output, errors| {
            let input = file.map_or(input, |file| file);
            utility(arguments, input, output, errors)
        })
    }

    fn grep(self, program: &str, arguments: &[OsString]) -> i32 {
        self.with_io(|file, input, output, errors| {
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
        self,
        program: &str,
        arguments: &[OsString],
        session: &mut Session<'_>,
    ) -> i32 {
        self.with_io(|file, input, output, errors| {
            let input_is_terminal = program == "read"
                && file
                    .as_deref()
                    .map_or_else(|| io::stdin().is_terminal(), File::is_terminal);
            let input = file.map_or(input, |file| file);
            let mut builtin_errors = Vec::new();
            let result = if program == "readonly" {
                session.state.execute(
                    program,
                    arguments,
                    input,
                    input_is_terminal,
                    output,
                    &mut builtin_errors,
                )
            } else {
                session
                    .state
                    .execute(program, arguments, input, input_is_terminal, output, errors)
            };
            match result {
                Ok(status) => {
                    if program == "readonly" {
                        for diagnostic in builtin_errors.split_inclusive(|byte| *byte == b'\n') {
                            let message = diagnostic.strip_suffix(b"\n").unwrap_or(diagnostic);
                            let message = message.strip_suffix(b"\r").unwrap_or(message);
                            let message = String::from_utf8_lossy(message);
                            if message.contains("not a valid identifier") {
                                session.write_runtime_diagnostic(errors, &message);
                            } else if !diagnostic.is_empty() {
                                let _ = errors.write_all(diagnostic);
                            }
                        }
                    }
                    status
                }
                Err(error) => {
                    let _ = writeln!(errors, "wbash: {error}");
                    session.fail_unbound()
                }
            }
        })
    }

    fn with_io(
        self,
        utility: impl FnOnce(Option<&mut File>, &mut dyn Read, &mut dyn Write, &mut dyn Write) -> i32,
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
        let output = redirected_output
            .as_mut()
            .map_or(&mut output_lock as &mut dyn Write, |file| file);
        let errors = redirected_errors
            .as_mut()
            .map_or(&mut error_lock as &mut dyn Write, |file| file);
        utility(redirected_input.as_mut(), &mut input_lock, output, errors)
    }
}

fn open_redirect(mode: RedirectFile, path: &OsStr) -> io::Result<File> {
    #[cfg(windows)]
    if path == OsStr::new("/dev/null") {
        let mut options = OpenOptions::new();
        return match mode {
            RedirectFile::Input => options.read(true),
            RedirectFile::Output | RedirectFile::Append | RedirectFile::Error => {
                options.write(true)
            }
        }
        .open(r"\\.\NUL");
    }
    let path = windows_path(path);
    let mut options = OpenOptions::new();
    match mode {
        RedirectFile::Input => options.read(true),
        RedirectFile::Output | RedirectFile::Error => {
            options.write(true).create(true).truncate(true)
        }
        RedirectFile::Append => options.append(true).create(true),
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
    Streams::default().session_builtin(program, arguments, &mut session)
}

enum StageResult {
    Child(Process),
    Status(i32),
}

impl StageResult {
    fn wait(self) -> Option<i32> {
        match self {
            Self::Status(status) => Some(status),
            Self::Child(mut child) => match child.wait() {
                Ok(status) => status,
                Err(error) => {
                    eprintln!("wbash: cannot wait for child: {error}");
                    Some(1)
                }
            },
        }
    }
}

struct Session<'a> {
    group: Option<Group>,
    abort_sequence: bool,
    unbound_status: Option<i32>,
    discard_input: bool,
    exit_requested: bool,
    function_depth: usize,
    source_depth: usize,
    return_requested: bool,
    positionals_set: bool,
    loop_depth: usize,
    expansion_in_pipeline: bool,
    loop_jump: Option<LoopJump>,
    status: i32,
    line: usize,
    mode: RunMode,
    source_file: Option<OsString>,
    state: &'a mut ShellState,
    snapshots: Vec<NamedTempFile>,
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
    let mut session = Session::new(status, state, mode, loop_depth);
    run_sequence(commands, &mut session, None);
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
) -> i32 {
    if let Err(error) = children::attach_interrupt() {
        eprintln!("wbash: cannot handle interrupt: {error}");
        return 1;
    }
    let mut session = Session::new(status, state, mode, loop_depth);
    run_script_inputs(source, &mut session, &mut Streams::default(), None);
    session.finish(session.status)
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
        let parsed =
            shell::next_script_input(&mut input, aliases, session.state.shopt_enabled("extglob"))
                .unwrap();
        let unit = &unread[..unread.len() - input.len()];
        let inherited = source_file.is_some().then_some(&*streams);
        match parsed {
            Ok(commands) => {
                ran_command |= !commands.is_empty();
                run_sequence_at(commands, session, inherited, Some(first_line));
            }
            Err(error) => {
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
                            session.state.invocation.name.to_string_lossy().as_ref(),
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
                    session.status =
                        script_syntax_error(error, last_line, line, session, streams, source_file);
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
    let array_operator = shell::array_operator_token(error);
    let unexpected_token = match error {
        shell::UNEXPECTED_LEFT_PAREN => Some("("),
        shell::UNEXPECTED_RIGHT_PAREN => Some(")"),
        _ => array_operator,
    };
    if let Some(token) = unexpected_token {
        let location = if let Some(file) = source_file {
            format!("{}: line {line}", file.to_string_lossy())
        } else if session.mode.is_command_string() {
            format!("wbash: -c: line {}", line - 1)
        } else {
            format!(
                "{}: line {line}",
                session.state.invocation.name.to_string_lossy()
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
    streams.error(format_args!(
        "{}: {error}",
        session.state.invocation.name.to_string_lossy()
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

fn run_sequence_at(
    commands: Vec<Pipeline>,
    session: &mut Session<'_>,
    inherited: Option<&Streams>,
    first_line: Option<usize>,
) {
    let mut previous_input_end = false;
    for Pipeline {
        condition,
        stages,
        input_end,
        inverted,
        background,
        source,
    } in commands
    {
        if children::interrupted() {
            session.status = session.interrupt();
            return;
        }
        if let Some(first_line) = first_line {
            if previous_input_end {
                session.discard_input = false;
            }
            previous_input_end = input_end;
            if session.discard_input {
                continue;
            }
            session.line = first_line + stages.last().unwrap().line - 1;
        }
        if session.sequence_stopped() {
            return;
        }
        match condition {
            Condition::OnSuccess if session.status != 0 => continue,
            Condition::OnFailure if session.status == 0 => continue,
            _ => {}
        }
        let result = if background {
            match source
                .as_deref()
                .ok_or_else(|| io::Error::other("background command source is missing"))
                .and_then(|source| session.start_background(source, inherited))
            {
                Ok(()) => Some(0),
                Err(error) => {
                    eprintln!("wbash: cannot start background job: {error}");
                    Some(1)
                }
            }
        } else {
            run_pipeline(stages, session, inherited)
        };
        if let Some(result) = result {
            session.status = if let Some(status) = session.unbound_status {
                status
            } else if inverted {
                i32::from(result == 0)
            } else {
                result
            };
        } else {
            session.status = session.interrupt();
            return;
        }
    }
}

fn run_if(compound: IfCommand, streams: &Streams, session: &mut Session<'_>) -> i32 {
    for (condition, body) in compound.branches {
        run_sequence(condition, session, Some(streams));
        if session.sequence_stopped() || children::interrupted() {
            return session.status;
        }
        if session.status == 0 {
            run_sequence(body, session, Some(streams));
            return session.status;
        }
    }
    if let Some(fallback) = compound.fallback {
        run_sequence(fallback, session, Some(streams));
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
            .without_field_split_metadata();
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
            .without_field_split_metadata();
        let right_pattern = session
            .resolve_word(right.clone(), false, &mut substitution_status, streams)?
            .without_field_split_metadata();
        let operator = match &operands[1] {
            ConditionalToken::Word(word) => word.text.as_str(),
            ConditionalToken::Less => "<",
            ConditionalToken::Greater => ">",
            _ => return Err(io::Error::other("conditional expression expected")),
        };
        if matches!(operator, "=" | "==") {
            let matched = glob::matches_word(
                &right_pattern,
                &left.text,
                session.pattern_locale(),
                session.state.shopt_enabled("extglob"),
            );
            return Ok(matched ^ negate);
        }
        if operator == "!=" {
            let matched = glob::matches_word(
                &right_pattern,
                &left.text,
                session.pattern_locale(),
                session.state.shopt_enabled("extglob"),
            );
            return Ok(!matched ^ negate);
        }
        if operator == "=~" {
            let matched = fancy_regex::Regex::new(&right_pattern.text)
                .map_err(io::Error::other)?
                .is_match(&left.text)
                .map_err(io::Error::other)?;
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
                        .without_field_split_metadata()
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
        resolved
    };
    let matched =
        crate::shell_builtins::evaluate_conditional_test(&resolved).map_err(io::Error::other)?;
    Ok(matched ^ negate)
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
    let result = (|| -> io::Result<i32> {
        let subject = session.resolve_case_word(compound.subject, streams)?;
        let mut fall_through = false;
        let mut status = 0;
        for clause in compound.clauses {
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
                        )
                    } else {
                        glob::matches_word(
                            &pattern,
                            &subject.text,
                            session.pattern_locale(),
                            session.state.shopt_enabled("extglob"),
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
                run_sequence(clause.commands, session, Some(streams));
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
        Err(error) if UnboundParameter::is(&error) => session.expansion_error(streams, &error),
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
    for value in values {
        let Some(value) = value.to_str() else {
            streams.error(format_args!(
                "for: positional word for '{}' is not valid Unicode",
                compound.variable
            ));
            status = 1;
            break;
        };
        if let Err(error) = session.state.assign(&compound.variable, value) {
            session.runtime_diagnostic(streams, &error);
            return 1;
        }
        run_sequence(compound.body.clone(), session, Some(streams));
        status = session.status;
        if session.loop_should_stop() {
            break;
        }
    }
    status
}

fn run_while(compound: WhileCommand, streams: &mut Streams, session: &mut Session<'_>) -> i32 {
    let mut body_status = 0;
    loop {
        run_sequence(compound.condition.clone(), session, Some(streams));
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
    if !compound.initializer.is_empty()
        && let Err(status) = evaluate_arithmetic_for(&compound.initializer, streams, session)
    {
        return status;
    }
    let mut status = 0;
    loop {
        if !compound.condition.is_empty() {
            match evaluate_arithmetic_for(&compound.condition, streams, session) {
                Ok(0) => break,
                Ok(_) => {}
                Err(status) => return status,
            }
        }
        run_sequence(compound.body.clone(), session, Some(streams));
        status = session.status;
        if session.loop_should_stop() {
            return status;
        }
        if !compound.step.is_empty()
            && let Err(status) = evaluate_arithmetic_for(&compound.step, streams, session)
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
) -> Result<i64, i32> {
    let result = crate::shell::arithmetic_word(expression)
        .and_then(|word| session.resolve_word(word, true, &mut None, streams))
        .and_then(|word| crate::shell_arithmetic::evaluate(&word.text, session.state));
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
    fn new(status: i32, state: &'a mut ShellState, mode: RunMode, loop_depth: usize) -> Self {
        if mode == RunMode::Interactive
            && !state.shopt.contains("expand_aliases")
            && !state.disabled_shopt.contains("expand_aliases")
        {
            state.shopt.insert("expand_aliases".to_owned());
        }
        Self {
            group: None,
            abort_sequence: false,
            unbound_status: None,
            discard_input: false,
            exit_requested: false,
            function_depth: 0,
            source_depth: 0,
            return_requested: false,
            positionals_set: false,
            loop_depth,
            expansion_in_pipeline: false,
            loop_jump: None,
            status,
            line: 1,
            mode,
            source_file: None,
            state,
            snapshots: Vec::new(),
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

    fn runtime_diagnostic_shared(&self, streams: &Streams, message: &dyn std::fmt::Display) {
        streams.diagnostic_shared(format_args!("{}", self.runtime_diagnostic_message(message)));
    }

    fn write_runtime_diagnostic(&self, errors: &mut dyn Write, message: &dyn std::fmt::Display) {
        let _ = writeln!(errors, "{}", self.runtime_diagnostic_message(message));
    }

    fn runtime_diagnostic_message(&self, message: &dyn std::fmt::Display) -> String {
        let location = match (&self.source_file, self.mode) {
            (Some(file), _) => Some((file, self.line)),
            (None, RunMode::Script) => Some((&self.state.invocation.name, self.line)),
            (None, RunMode::CommandString) => Some((
                &self.state.invocation.name,
                self.line.saturating_sub(1).max(1),
            )),
            (None, RunMode::Interactive | RunMode::Worker) => None,
        };
        if let Some((name, line)) = location {
            let name = if name.is_empty() {
                OsStr::new("wbash")
            } else {
                name
            };
            format!("{}: line {line}: {message}", name.to_string_lossy())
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

    fn resolve_case_word(&mut self, word: Word, streams: &Streams) -> io::Result<Word> {
        self.resolve_word(word.without_field_splitting(), false, &mut None, streams)
    }

    fn expand_pathnames(&self, word: Word) -> io::Result<Vec<OsString>> {
        let locale = if word.wildcards.is_empty() {
            glob::PatternLocale::Native
        } else {
            self.pattern_locale()
        };
        glob::expand(
            word,
            glob::PathnameOptions {
                locale,
                case_insensitive: self.state.shopt_enabled("nocaseglob"),
                nullglob: self.state.shopt_enabled("nullglob"),
                dotglob: self.state.shopt_enabled("dotglob"),
                failglob: self.state.shopt_enabled("failglob"),
                extglob: self.state.shopt_enabled("extglob"),
                globstar: self.state.shopt_enabled("globstar"),
            },
        )
    }

    fn pattern_locale(&self) -> glob::PatternLocale {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .filter_map(|name| self.state.variable(name))
            .find(|value| !value.is_empty());
        match locale.as_deref().and_then(OsStr::to_str) {
            Some("C" | "POSIX") => glob::PatternLocale::C,
            Some("C.UTF-8" | "C.utf8" | "C.UTF8") => glob::PatternLocale::CUtf8,
            _ => glob::PatternLocale::Native,
        }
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

    fn sequence_stopped(&self) -> bool {
        self.abort_sequence
            || self.unbound_status.is_some()
            || self.discard_input
            || self.exit_requested
            || self.return_requested
            || self.loop_jump.is_some()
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
        if error
            .get_ref()
            .is_some_and(|error| error.is::<shell::BadArraySubstitution>())
        {
            self.runtime_diagnostic(streams, error);
            self.discard_input = true;
        } else {
            streams.error(format_args!("{error}"));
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
        let Some(file) = self.state.snapshot()? else {
            return Ok(OsString::new());
        };
        let path = file.path().as_os_str().to_owned();
        self.snapshots.push(file);
        Ok(path)
    }

    fn group(&mut self) -> io::Result<&Group> {
        if self.group.is_none() {
            self.group = Some(Group::new()?);
        }
        Ok(self.group.as_ref().unwrap())
    }

    fn start_background(&mut self, source: &str, inherited: Option<&Streams>) -> io::Result<()> {
        let executable = std::env::current_exe()?;
        let snapshot = self.snapshot()?;
        let null_input = open_null_input()?;
        let previous_status = self.status.to_string();
        let loop_depth = self.loop_depth.to_string();
        let input = inherited
            .and_then(|streams| streams.input.as_ref())
            .unwrap_or(&null_input);
        let streams = [
            Some(input),
            inherited.and_then(|streams| streams.output.as_ref()),
            inherited.and_then(|streams| streams.errors.as_ref()),
        ];
        let process = self.group()?.spawn(
            &executable,
            &[
                STAGE_FLAG.into(),
                source.into(),
                snapshot,
                previous_status.into(),
                loop_depth.into(),
            ],
            streams,
        )?;
        let pid = process.id();
        self.state.next_job_id += 1;
        self.state.last_background_pid = Some(pid);
        self.state
            .background_jobs
            .push(crate::children::BackgroundJob {
                id: self.state.next_job_id,
                pid,
                command: source.to_owned(),
                process,
                status: None,
            });
        Ok(())
    }

    fn substitute(
        &mut self,
        source: &str,
        streams: &Streams,
        previous_status: i32,
    ) -> io::Result<(String, i32)> {
        match crate::shell::substitution_commands(
            source,
            &self.state.aliases,
            self.state.shopt_enabled("extglob"),
        ) {
            Ok(commands) if commands.is_empty() => return Ok((String::new(), 0)),
            Ok(_) => {}
            Err(error) => {
                self.abort_sequence = true;
                return Err(io::Error::other(format!("command substitution: {error}")));
            }
        }
        let executable = std::env::current_exe()?;
        let snapshot = self.snapshot()?;
        let loop_depth = self.loop_depth.to_string();
        let (mut reader, writer) = io::pipe()?;
        let writer = file_from_pipe(writer);
        let mut child = self.group()?.spawn(
            &executable,
            &[
                SUBSTITUTION_FLAG.into(),
                source.into(),
                snapshot,
                previous_status.to_string().into(),
                loop_depth.into(),
            ],
            [
                streams.input.as_ref(),
                Some(&writer),
                streams.errors.as_ref(),
            ],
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
        Ok((
            String::from_utf8_lossy(&output)
                .trim_end_matches('\n')
                .to_owned(),
            status,
        ))
    }

    fn interrupt(&self) -> i32 {
        if let Some(group) = &self.group
            && let Err(error) = group.interrupt()
        {
            eprintln!("wbash: cannot terminate child processes: {error}");
        }
        130
    }

    fn finish(&self, status: i32) -> i32 {
        if children::interrupted() {
            return self.interrupt();
        }
        if let Some(group) = &self.group
            && let Err(error) = group.allow_remaining_processes()
        {
            eprintln!("wbash: cannot release child processes: {error}");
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
        self.session.state.variable(name)
    }

    fn array_entries(&self, name: &str) -> Option<Vec<(usize, OsString)>> {
        self.session.state.array_entries(name)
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
        if index == 0 && !state.arrays.contains_key(name) {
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

    fn arithmetic(&mut self, expression: &str) -> io::Result<i64> {
        let result = crate::shell_arithmetic::evaluate(expression, self.session.state);
        if result
            .as_ref()
            .is_err_and(|error| !UnboundParameter::is(error))
        {
            self.session.discard_input = true;
        }
        result
    }

    fn fail_expansion(&mut self, message: String) -> io::Error {
        self.session.discard_input = true;
        io::Error::other(message)
    }

    fn pattern_locale(&self) -> glob::PatternLocale {
        self.session.pattern_locale()
    }

    fn pattern_matches(&self, pattern: &Word, text: &[u8]) -> bool {
        glob::matches_word_bytes(
            pattern,
            text,
            self.session.pattern_locale(),
            self.session.state.shopt_enabled("extglob"),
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
    mut stages: Vec<Stage>,
    session: &mut Session,
    inherited: Option<&Streams>,
) -> Option<i32> {
    if stages.len() == 1 {
        let streams = match inherited.map_or_else(|| Ok(Streams::default()), Streams::try_clone) {
            Ok(streams) => streams,
            Err(error) => {
                eprintln!("wbash: cannot duplicate command streams: {error}");
                return Some(1);
            }
        };
        return start(stages.pop().unwrap(), streams, false, session).wait();
    }
    let streams = match pipe_streams(stages.len(), inherited) {
        Ok(streams) => streams,
        Err(error) => {
            eprintln!("wbash: cannot create pipe: {error}");
            return Some(1);
        }
    };
    let mut results = Vec::with_capacity(stages.len());
    for (stage, streams) in stages.into_iter().zip(streams).rev() {
        if children::interrupted() {
            return None;
        }
        results.push(if let Some(source) = stage.substitution_source {
            let mut streams = streams;
            let previous_status = session.status.to_string();
            let loop_depth = session.loop_depth.to_string();
            let flag = if stage.compound.is_some() {
                STAGE_FLAG
            } else {
                EXPANSION_STAGE_FLAG
            };
            match std::env::current_exe().and_then(|exe| Ok((exe, session.snapshot()?))) {
                Ok((executable, snapshot)) => spawn(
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
            let was_in_pipeline = std::mem::replace(&mut session.expansion_in_pipeline, true);
            let result = start(stage, streams, true, session);
            session.expansion_in_pipeline = was_in_pipeline;
            result
        });
    }
    let mut results = results.into_iter().rev();
    let last = results.next_back().unwrap();
    for result in results {
        result.wait()?;
    }
    last.wait()
}

fn pipe_streams(count: usize, inherited: Option<&Streams>) -> io::Result<Vec<Streams>> {
    let mut streams = Vec::with_capacity(count);
    let mut input = inherited
        .and_then(|streams| streams.input.as_ref())
        .map(File::try_clone)
        .transpose()?;
    for index in 0..count {
        let output = if index + 1 < count {
            let (reader, writer) = io::pipe()?;
            let output = Some(file_from_pipe(writer));
            streams.push(Streams {
                input: input.take(),
                output,
                errors: inherited
                    .and_then(|streams| streams.errors.as_ref())
                    .map(File::try_clone)
                    .transpose()?,
            });
            input = Some(file_from_pipe(reader));
            continue;
        } else {
            inherited
                .and_then(|streams| streams.output.as_ref())
                .map(File::try_clone)
                .transpose()?
        };
        streams.push(Streams {
            input: input.take(),
            output,
            errors: inherited
                .and_then(|streams| streams.errors.as_ref())
                .map(File::try_clone)
                .transpose()?,
        });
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

fn declaration_attribute(words: &[Word], attribute: u8) -> Option<bool> {
    let mut enabled = None;
    for word in words
        .iter()
        .skip(1)
        .take_while(|word| word.text.starts_with('-') || word.text.starts_with('+'))
    {
        let options_on = word.text.starts_with('-');
        for option in word.text.as_bytes().iter().skip(1) {
            if *option == attribute {
                enabled = Some(options_on);
            }
        }
    }
    enabled
}

fn prepare_declared_array_assignments(
    stage: &mut Stage,
    session: &mut Session<'_>,
) -> io::Result<()> {
    let Some(program) = stage.words.first().map(|word| word.text.clone()) else {
        return Ok(());
    };
    let integer = matches!(program.as_str(), "declare" | "typeset")
        && declaration_attribute(&stage.words, b'i') == Some(true);
    if integer {
        for (name, _) in &stage.array_assignments {
            session
                .state
                .set_integer_attribute(name, true)
                .map_err(io::Error::other)?;
        }
    }
    let indexed = match program.as_str() {
        "declare" | "typeset" => {
            declaration_attribute(&stage.words, b'a') == Some(true)
                && declaration_attribute(&stage.words, b'p') != Some(true)
        }
        "readonly" => declaration_attribute(&stage.words, b'a') == Some(true),
        _ => false,
    };
    if !indexed {
        return Ok(());
    }
    let first_operand = stage
        .words
        .iter()
        .skip(1)
        .take_while(|word| word.text.starts_with('-') || word.text.starts_with('+'))
        .count()
        + 1;
    for index in first_operand..stage.words.len() {
        let operand = &stage.words[index];
        if operand.has_expansions() {
            continue;
        }
        let Some((name, value)) = operand.text.split_once('=') else {
            continue;
        };
        let variable_name = if shell::valid_variable_name(name) {
            name
        } else if let Some((array_name, _)) = crate::shell_state::array_reference_operand(name) {
            array_name
        } else {
            continue;
        };
        let Some(values) = shell::array_initializer_words(
            value,
            &session.state.aliases,
            session.state.shopt_enabled("extglob"),
        )
        .map_err(io::Error::other)?
        else {
            continue;
        };
        if integer {
            session
                .state
                .set_integer_attribute(variable_name, true)
                .map_err(io::Error::other)?;
        }
        stage
            .array_assignments
            .push((variable_name.to_owned(), values));
        stage.words[index] = shell::Word::literal(variable_name);
    }
    Ok(())
}

fn start(
    mut stage: Stage,
    mut streams: Streams,
    in_pipeline: bool,
    session: &mut Session,
) -> StageResult {
    if let Err(error) = prepare_declared_array_assignments(&mut stage, session) {
        return expansion_failed(&mut streams, error, session);
    }
    if !stage.array_assignments.is_empty() {
        let declaration_command = stage.compound.is_none()
            && stage.words.first().is_some_and(|word| {
                matches!(word.text.as_str(), "declare" | "typeset" | "readonly")
            });
        if (!stage.words.is_empty() || stage.compound.is_some())
            && (!declaration_command || in_pipeline)
        {
            return expansion_failed(
                &mut streams,
                io::Error::other("array assignment cannot be combined with a command"),
                session,
            );
        }
        let mut substitution_status = None;
        let mut assignments = Vec::with_capacity(stage.array_assignments.len());
        for (name, values) in std::mem::take(&mut stage.array_assignments) {
            if let Some((array_name, _)) = shell::array_parameter(&name) {
                if let Err(error) = session.state.check_writable(array_name) {
                    session.runtime_diagnostic(&mut streams, &error);
                    session.discard_input = !in_pipeline;
                    return StageResult::Status(1);
                }
                session.runtime_diagnostic(
                    &mut streams,
                    &format_args!("{name}: cannot assign list to array member"),
                );
                session.discard_input = !in_pipeline;
                return StageResult::Status(1);
            }
            if let Err(error) = session.state.check_writable(&name) {
                session.runtime_diagnostic(&mut streams, &error);
                return StageResult::Status(1);
            }
            let mut elements = std::collections::BTreeMap::new();
            let mut next_index = 0_usize;
            for value in values {
                let explicit_index = value.wildcards.first() == Some(&0)
                    && shell::array_element_assignment(&value.text).is_some();
                let value = if explicit_index {
                    value.without_splitting_or_globbing()
                } else {
                    value
                };
                let word = match session.resolve_word(
                    value,
                    explicit_index,
                    &mut substitution_status,
                    &streams,
                ) {
                    Ok(word) => word,
                    Err(error) => return expansion_failed(&mut streams, error, session),
                };
                let paths = match session.expand_pathnames(word) {
                    Ok(paths) => paths,
                    Err(error) => return expansion_failed(&mut streams, error, session),
                };
                for path in paths {
                    let Some(value) = path.to_str() else {
                        return expansion_failed(
                            &mut streams,
                            io::Error::new(
                                io::ErrorKind::InvalidData,
                                "array element is not valid Unicode",
                            ),
                            session,
                        );
                    };
                    let (index, element) = if explicit_index
                        && let Some((index, element)) = shell::array_element_assignment(value)
                    {
                        if matches!(index, "" | "@" | "*") {
                            let message = if index.is_empty() {
                                "bad array subscript"
                            } else {
                                "cannot assign to non-numeric index"
                            };
                            session.runtime_diagnostic(
                                &mut streams,
                                &format_args!("{value}: {message}"),
                            );
                            continue;
                        }
                        let index = match session.resolve_assignment_index(
                            index,
                            &mut substitution_status,
                            &streams,
                        ) {
                            Ok(index) => index,
                            Err(error) => return expansion_failed(&mut streams, error, session),
                        };
                        let Some(index) = crate::shell_state::array_index(&elements, index) else {
                            session.runtime_diagnostic(
                                &mut streams,
                                &format_args!("{value}: bad array subscript"),
                            );
                            continue;
                        };
                        (index, element)
                    } else {
                        (next_index, value)
                    };
                    elements.insert(index, element.to_owned());
                    let Some(next) = index.checked_add(1) else {
                        return expansion_failed(
                            &mut streams,
                            io::Error::other("array index is too large"),
                            session,
                        );
                    };
                    next_index = next;
                }
            }
            assignments.push((name, elements));
        }
        for redirect in stage.redirects {
            if let Err(error) = streams.redirect(redirect, session, &mut substitution_status) {
                return expansion_failed(&mut streams, error, session);
            }
        }
        let assigned_names = assignments
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        for (name, elements) in assignments {
            if let Err(error) = session.state.assign_array(&name, elements) {
                session.runtime_diagnostic(&mut streams, &error);
                return StageResult::Status(1);
            }
        }
        if declaration_command {
            for name in assigned_names {
                if !stage.words.iter().any(|word| word.text == name) {
                    stage.words.push(shell::Word::literal(&name));
                }
            }
            stage.redirects = Vec::new();
            return start(stage, streams, in_pipeline, session);
        }
        return StageResult::Status(substitution_status.unwrap_or(0));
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
    if prefix_count > 0 && prefix_count < stage.words.len() && !source_command {
        let assignment_words: Vec<_> = stage.words.drain(..prefix_count).collect();
        let mut assignments = Vec::with_capacity(assignment_words.len());
        let mut substitution_status = None;
        for assignment in assignment_words {
            let word =
                match session.resolve_word(assignment, true, &mut substitution_status, &streams) {
                    Ok(word) => word,
                    Err(error) if is_readonly_error(&error) => {
                        session.runtime_diagnostic(&mut streams, &error);
                        return StageResult::Status(1);
                    }
                    Err(error) => return expansion_failed(&mut streams, error, session),
                };
            let Some((name, value)) = word.text.split_once('=') else {
                continue;
            };
            if let Err(error) = session.state.check_writable(name) {
                session.runtime_diagnostic(&mut streams, &error);
                return StageResult::Status(1);
            }
            assignments.push((name.to_owned(), value.to_owned()));
        }
        stage.prefix_assignments = assignments;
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
        return spawn(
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
                return expansion_failed(&mut streams, error, session);
            }
        }
        let status = match compound {
            crate::shell::CompoundCommand::Subshell(source) => {
                let worker = std::env::current_exe()
                    .and_then(|executable| Ok((executable, session.snapshot()?)));
                match worker {
                    Ok((executable, snapshot)) => spawn(
                        session,
                        &mut streams,
                        OsStr::new("subshell"),
                        &executable,
                        &[
                            STAGE_FLAG.into(),
                            source.into(),
                            snapshot,
                            session.status.to_string().into(),
                            session.loop_depth.to_string().into(),
                        ],
                    )
                    .wait()
                    .unwrap_or(126),
                    Err(error) => launch_failed(&mut streams, OsStr::new("subshell"), error, 126)
                        .wait()
                        .unwrap_or(126),
                }
            }
            crate::shell::CompoundCommand::Arithmetic(expression) => {
                let value = crate::shell::arithmetic_word(&expression)
                    .and_then(|word| {
                        session.resolve_word(word, true, &mut substitution_status, &streams)
                    })
                    .and_then(|word| crate::shell_arithmetic::evaluate(&word.text, session.state));
                match value {
                    Ok(value) => i32::from(value == 0),
                    Err(error) if is_readonly_error(&error) => {
                        session.runtime_diagnostic(&mut streams, &error);
                        1
                    }
                    Err(error) => return expansion_failed(&mut streams, error, session),
                }
            }
            crate::shell::CompoundCommand::FunctionDefinition { name, body } => {
                session.state.functions.insert(name, body);
                0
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
        return StageResult::Status(status);
    }
    let source_prefix = if source_command {
        stage.words.drain(..prefix_count).collect()
    } else {
        Vec::new()
    };
    let assignment_only = !stage.words.is_empty() && stage.words.iter().all(Word::is_assignment);
    let mut words: Vec<OsString> = Vec::new();
    let mut substitution_status = None;
    for word in stage.words {
        let declaration = words
            .first()
            .is_some_and(|program| matches!(program.to_str(), Some("declare" | "typeset")));
        let assignment = assignment_only
            || words.first().is_some_and(|program| {
                matches!(
                    program.to_str(),
                    Some("export" | "alias" | "readonly" | "declare" | "typeset")
                )
            }) && word.is_assignment()
            || declaration && word.is_assignment();
        let word = match session.resolve_word(word, assignment, &mut substitution_status, &streams)
        {
            Ok(word) => word,
            Err(error) if is_readonly_error(&error) => {
                session.runtime_diagnostic(&mut streams, &error);
                return StageResult::Status(1);
            }
            Err(error) => return expansion_failed(&mut streams, error, session),
        };
        if assignment {
            words.push(word.text.into());
        } else {
            match session.expand_pathnames(word) {
                Ok(paths) => words.extend(paths),
                Err(error) => return expansion_failed(&mut streams, error, session),
            }
        }
    }
    for redirect in stage.redirects {
        if let Err(error) = streams.redirect(redirect, session, &mut substitution_status) {
            return expansion_failed(&mut streams, error, session);
        }
    }
    if assignment_only {
        for word in words {
            if let Some((name, subscript, value)) =
                word.to_str().and_then(crate::shell::indexed_assignment)
            {
                if matches!(subscript, "" | "@" | "*") {
                    session.runtime_diagnostic(
                        &mut streams,
                        &format_args!("{name}[{subscript}]: bad array subscript"),
                    );
                    session.discard_input = !in_pipeline;
                    return StageResult::Status(1);
                }
                let index = match session.resolve_assignment_index(
                    subscript,
                    &mut substitution_status,
                    &streams,
                ) {
                    Ok(index) => index,
                    Err(error) => return expansion_failed(&mut streams, error, session),
                };
                let result = if in_pipeline {
                    session
                        .state
                        .check_writable(name)
                        .map(|()| true)
                        .map_err(io::Error::other)
                } else {
                    session.state.assign_array_element(name, index, value)
                };
                match result {
                    Ok(true) => {}
                    Ok(false) => {
                        session.runtime_diagnostic(
                            &mut streams,
                            &format_args!("{name}[{subscript}]: bad array subscript"),
                        );
                        session.discard_input = !in_pipeline;
                        return StageResult::Status(1);
                    }
                    Err(error) => {
                        session.runtime_diagnostic(&mut streams, &error);
                        if !in_pipeline {
                            session.discard_input = true;
                        }
                        return StageResult::Status(1);
                    }
                }
            } else if let Some((name, value)) = word.to_str().and_then(|word| word.split_once('='))
            {
                let result = if in_pipeline {
                    session.state.check_writable(name).map_err(io::Error::other)
                } else {
                    session.state.assign(name, value)
                };
                if let Err(error) = result {
                    session.runtime_diagnostic(&mut streams, &error);
                    if !in_pipeline {
                        session.discard_input = true;
                    }
                    return StageResult::Status(1);
                }
            }
        }
        return StageResult::Status(substitution_status.unwrap_or(0));
    }
    start_prepared(
        words,
        source_prefix,
        std::mem::take(&mut stage.prefix_assignments),
        streams,
        in_pipeline,
        substitution_status.unwrap_or(0),
        session,
    )
}

fn start_prepared(
    words: Vec<OsString>,
    source_prefix: Vec<Word>,
    assignments: Vec<(String, String)>,
    streams: Streams,
    in_pipeline: bool,
    empty_status: i32,
    session: &mut Session<'_>,
) -> StageResult {
    let Some((program, arguments)) = words.split_first() else {
        return StageResult::Status(empty_status);
    };
    let mut saved = Vec::with_capacity(assignments.len());
    for (name, value) in assignments {
        saved.push((
            name.clone(),
            session.state.variables.insert(name.clone(), value.clone()),
            std::env::var_os(&name),
        ));
        unsafe { std::env::set_var(&name, value) };
    }
    let result = execute_prepared(
        program,
        arguments,
        source_prefix,
        in_pipeline,
        streams,
        session,
    );
    for (name, variable, exported) in saved.into_iter().rev() {
        if let Some(value) = variable {
            session.state.variables.insert(name.clone(), value);
        } else {
            session.state.variables.remove(&name);
        }
        unsafe {
            if let Some(value) = exported {
                std::env::set_var(&name, value);
            } else {
                std::env::remove_var(&name);
            }
        }
    }
    result
}

fn execute_prepared(
    program: &OsString,
    arguments: &[OsString],
    source_prefix: Vec<Word>,
    in_pipeline: bool,
    mut streams: Streams,
    session: &mut Session<'_>,
) -> StageResult {
    if program == "eval" {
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
        let commands = match crate::shell::eval_commands_with_extglob(
            &source,
            &session.state.aliases,
            session.state.shopt_enabled("extglob"),
        ) {
            Ok(commands) => commands,
            Err(error) => {
                streams.error(format_args!("eval: {error}"));
                return StageResult::Status(2);
            }
        };
        if commands.is_empty() {
            session.status = 0;
        } else {
            run_sequence(commands, session, Some(&streams));
        }
        return StageResult::Status(session.status);
    }
    if program == "return" {
        if session.function_depth == 0 && session.source_depth == 0 {
            streams.error(format_args!(
                "return: can only `return' from a function or sourced script"
            ));
            return StageResult::Status(1);
        }
        let status = match arguments {
            [] => session.status,
            [value] => value
                .to_str()
                .and_then(|value| value.parse::<i32>().ok())
                .map_or_else(
                    || {
                        streams.error(format_args!(
                            "return: {}: numeric argument required",
                            arguments[0].to_string_lossy()
                        ));
                        2
                    },
                    |status| i32::from(status as u8),
                ),
            _ => {
                streams.error(format_args!("return: too many arguments"));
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
        let body = session.state.functions[name].clone();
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
        session.function_depth += 1;
        session.return_requested = false;
        let positionals_set = session.positionals_set;
        if commands.is_empty() {
            session.status = 0;
        } else {
            run_sequence(commands, session, Some(&streams));
        }
        let status = session.status;
        session.return_requested = false;
        session.function_depth -= 1;
        session.state.invocation.arguments = previous_arguments;
        session.positionals_set = positionals_set;
        return StageResult::Status(status);
    }
    if program == "source" || program == "." {
        return start_source(in_pipeline, source_prefix, arguments, session, &mut streams);
    }
    if program == "exit" {
        let previous_status = session.status;
        let interactive = session.mode == RunMode::Interactive && !in_pipeline;
        let status = streams.utility(
            |arguments, _, _, errors| {
                let (status, exit) =
                    crate::shell_builtins::exit(arguments, previous_status, interactive, errors);
                session.exit_requested = exit && !in_pipeline;
                status
            },
            arguments,
        );
        return StageResult::Status(status);
    }
    if let Some(name @ ("break" | "continue")) = program.to_str() {
        let status = streams.utility(
            |arguments, _, _, errors| {
                let (status, levels) = crate::shell_builtins::loop_control(
                    name,
                    arguments,
                    session.loop_depth,
                    errors,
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
    if let Some(name) = program.to_str().filter(|name| has_session_builtin(name)) {
        if !in_pipeline {
            let status = streams.session_builtin(name, arguments, session);
            if status == 0
                && name == "set"
                && arguments.first().is_some_and(|argument| argument == "--")
            {
                session.positionals_set = true;
            }
            return StageResult::Status(status);
        }
        let (executable, snapshot) =
            match std::env::current_exe().and_then(|exe| Ok((exe, session.snapshot()?))) {
                Ok(result) => result,
                Err(error) => return launch_failed(&mut streams, program, error, 126),
            };
        let mut operands = Vec::with_capacity(arguments.len() + 3);
        operands.extend([SESSION_BUILTIN_FLAG.into(), program.clone(), snapshot]);
        operands.extend_from_slice(arguments);
        return spawn(session, &mut streams, program, &executable, &operands);
    }
    if let Some(name) = program.to_str()
        && grep::handles(name)
    {
        if in_pipeline || children::has_console() {
            return start_builtin(session, &mut streams, name, arguments);
        }
        return StageResult::Status(streams.grep(name, arguments));
    }
    if let Some(name) = program.to_str()
        && let Some(utility) = builtin(name)
    {
        if in_pipeline || name == "stat" || find_exec(name, arguments) || children::has_console() {
            return start_builtin(session, &mut streams, name, arguments);
        }
        return StageResult::Status(streams.utility(utility, arguments));
    }
    if let Some(name) = program.to_str()
        && upstream::resolve(name).is_some()
    {
        return start_builtin(session, &mut streams, name, arguments);
    }
    let executable = match external::resolve(program) {
        Ok(executable) => executable,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::NotFound
            ) =>
        {
            let script = match external::resolve_script(program) {
                Ok(script) => script,
                Err(_) => {
                    if error.kind() == io::ErrorKind::NotFound {
                        return command_not_found(&mut streams, program, session);
                    }
                    return launch_failed(&mut streams, program, error, 126);
                }
            };
            let executable = match std::env::current_exe() {
                Ok(executable) => executable,
                Err(error) => return launch_failed(&mut streams, program, error, 126),
            };
            let mut operands = Vec::with_capacity(arguments.len() + 1);
            operands.push(script.into_os_string());
            operands.extend_from_slice(arguments);
            return spawn(session, &mut streams, program, &executable, &operands);
        }
        Err(error) => {
            if error.kind() == io::ErrorKind::NotFound {
                return command_not_found(&mut streams, program, session);
            }
            return launch_failed(&mut streams, program, error, 126);
        }
    };
    spawn(session, &mut streams, program, &executable, arguments)
}

fn start_source(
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
        let (name, value) = word.text.split_once('=').unwrap();
        if let Err(error) = session.state.check_writable(name) {
            session.runtime_diagnostic(streams, &error);
            continue;
        }
        saved.push((
            name.to_owned(),
            session
                .state
                .variables
                .insert(name.to_owned(), value.to_owned()),
            std::env::var_os(name),
        ));
        unsafe { std::env::set_var(name, value) };
    }
    let result = status.unwrap_or_else(|| {
        if in_pipeline {
            spawn_source(arguments, session, streams)
        } else {
            StageResult::Status(run_source(arguments, session, streams))
        }
    });
    for (name, variable, exported) in saved.into_iter().rev() {
        if let Some(value) = variable {
            session.state.variables.insert(name.clone(), value);
        } else {
            session.state.variables.remove(&name);
        }
        unsafe {
            if let Some(value) = exported {
                std::env::set_var(&name, value);
            } else {
                std::env::remove_var(&name);
            }
        }
    }
    result
}

fn spawn_source(
    arguments: &[OsString],
    session: &mut Session<'_>,
    streams: &mut Streams,
) -> StageResult {
    let program = OsStr::new("source");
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
    spawn(session, streams, program, &executable, &operands)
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
    let status = run_source(arguments, &mut session, &mut Streams::default());
    session.finish(status)
}

fn run_source(arguments: &[OsString], session: &mut Session<'_>, streams: &mut Streams) -> i32 {
    let arguments = match arguments {
        [marker, more @ ..] if marker == "--" => more,
        [option, ..] if option != "-" && option.as_encoded_bytes().starts_with(b"-") => {
            streams.error(format_args!(
                "source: {}: invalid option",
                option.to_string_lossy()
            ));
            return 2;
        }
        _ => arguments,
    };
    let Some(filename) = arguments.first() else {
        streams.error(format_args!("source: filename argument required"));
        return 2;
    };
    let path = resolve_source_path(filename, session);
    let source = match std::fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) => {
            streams.error(format_args!(
                "source: {}: {error}",
                filename.to_string_lossy()
            ));
            return 1;
        }
    };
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
    let previous_line = session.line;
    let previous_source_file = session.source_file.replace(filename.clone());
    session.source_depth += 1;
    session.return_requested = false;
    run_script_inputs(&source, session, streams, Some(filename));
    let status = session.status;
    session.line = previous_line;
    session.source_file = previous_source_file;
    session.return_requested = previous_return_requested;
    session.source_depth -= 1;
    if let Some(previous_arguments) = previous_arguments {
        if session.function_depth != 0 || !session.positionals_set {
            session.state.invocation.arguments = previous_arguments;
        }
        session.positionals_set = false;
    }
    status
}

fn resolve_source_path(filename: &OsStr, session: &Session<'_>) -> std::path::PathBuf {
    let path = Path::new(filename);
    let has_separator = filename
        .to_string_lossy()
        .chars()
        .any(|character| matches!(character, '/' | '\\'));
    if !has_separator
        && session.state.shopt_enabled("sourcepath")
        && let Some(search_path) = session.state.variable("PATH")
    {
        for directory in std::env::split_paths(&search_path) {
            let candidate = directory.join(filename);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    path.to_owned()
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
    spawn(session, streams, program, &executable, &operands)
}

fn spawn(
    session: &mut Session,
    streams: &mut Streams,
    program: &OsStr,
    executable: &Path,
    arguments: &[OsString],
) -> StageResult {
    let stream_handles = [
        streams.input.as_ref(),
        streams.output.as_ref(),
        streams.errors.as_ref(),
    ];
    match session
        .group()
        .and_then(|group| group.spawn(executable, arguments, stream_handles))
    {
        Ok(child) => StageResult::Child(child),
        Err(error) => launch_failed(streams, program, error, 126),
    }
}

fn launch_failed(
    streams: &mut Streams,
    program: &OsStr,
    error: io::Error,
    status: i32,
) -> StageResult {
    streams.error(format_args!("{}: {error}", program.to_string_lossy()));
    StageResult::Status(status)
}

fn command_not_found(streams: &mut Streams, program: &OsStr, session: &Session<'_>) -> StageResult {
    let name = session.state.invocation.name.to_string_lossy();
    let name = if name.is_empty() { "wbash" } else { &name };
    if session.mode == RunMode::Interactive {
        streams.diagnostic(format_args!(
            "{name}: {}: command not found",
            program.to_string_lossy()
        ));
    } else {
        streams.diagnostic(format_args!(
            "{name}: line {}: {}: command not found",
            session.line,
            program.to_string_lossy()
        ));
    }
    StageResult::Status(127)
}
