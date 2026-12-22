use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::slice;
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::SystemTime;

const WINDOWS_COMMAND_LINE_LIMIT: usize = 32767;

#[derive(Clone, Copy)]
enum FileKind {
    File,
    Directory,
    Link,
}

#[derive(Clone, Copy)]
enum PrintStyle {
    Line,
    Nul,
}

pub fn find(
    arguments: &[OsString],
    _input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut options = match parse_find_arguments(arguments) {
        Ok(options) => options,
        Err(message) => {
            let _ = writeln!(errors, "find: {message}");
            return 2;
        }
    };

    let roots = if options.roots.is_empty() {
        vec![OsString::from(".")]
    } else {
        std::mem::take(&mut options.roots)
    };
    let mut status = 0;
    let mut output = BufWriter::new(output);
    for root in roots {
        let path = crate::files::windows_path(&root);
        match visit(
            &path,
            fs::symlink_metadata(&path),
            0,
            &mut options,
            &mut output,
            errors,
            &mut status,
        ) {
            Ok(true) => break,
            Ok(false) => {}
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return status,
            Err(error) => {
                let _ = writeln!(errors, "find: {}: {error}", path.display());
                status = 1;
            }
        }
    }
    if let Err(error) = options
        .expression
        .flush_batches(&mut output, errors, &mut status)
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        let _ = writeln!(errors, "find: {error}");
        status = 1;
    }
    if let Err(error) = output.flush()
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        let _ = writeln!(errors, "find: {error}");
        status = 1;
    }
    status
}

struct FindOptions {
    roots: Vec<OsString>,
    max_depth: Option<usize>,
    min_depth: usize,
    expression: FindExpression,
    implicit_print: bool,
}

enum FindExpression {
    Test(FileTest),
    Constant(bool),
    Print(PrintStyle),
    Execute(Vec<OsString>),
    ExecuteBatch(Box<FindBatch>),
    Prune,
    Quit,
    Not(Box<Self>),
    And(Vec<Self>),
    Or(Vec<Self>),
    List(Vec<Self>),
}

struct FindEntry<'entry> {
    path: &'entry Path,
    metadata: &'entry fs::Metadata,
    directory: bool,
    prune: bool,
    quit: bool,
    output: &'entry mut dyn Write,
    errors: &'entry mut dyn Write,
    status: &'entry mut i32,
}

impl FindExpression {
    fn evaluate(&mut self, entry: &mut FindEntry<'_>) -> io::Result<bool> {
        match self {
            Self::Test(test) => match test.matches(entry.path, entry.metadata, entry.directory) {
                Ok(matched) => Ok(matched),
                Err(error) => {
                    let _ = writeln!(entry.errors, "find: {}: {error}", entry.path.display());
                    *entry.status = 1;
                    Ok(false)
                }
            },
            Self::Constant(value) => Ok(*value),
            Self::Print(style) => {
                print_path(entry.path, *style, entry.output)?;
                Ok(true)
            }
            Self::Execute(template) => {
                let path = entry.path.as_os_str();
                let program = substitute_find_path(&template[0], path);
                let arguments = template[1..]
                    .iter()
                    .map(|argument| substitute_find_path(argument, path))
                    .collect();
                entry.output.flush()?;
                Ok(match resolve_child_command(&program, arguments) {
                    Ok((executable, arguments)) => {
                        run_find_child(&program, &executable, &arguments, entry.errors)
                    }
                    Err(error) => {
                        find_exec_error(&program, error, entry.errors);
                        false
                    }
                })
            }
            Self::ExecuteBatch(batch) => {
                batch.queue(entry)?;
                Ok(true)
            }
            Self::Prune => {
                entry.prune = true;
                Ok(true)
            }
            Self::Quit => {
                entry.quit = true;
                Ok(true)
            }
            Self::Not(operand) => Ok(!operand.evaluate(entry)?),
            Self::And(operands) => {
                for operand in operands {
                    if !operand.evaluate(entry)? || entry.quit {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Self::Or(operands) => {
                for operand in operands {
                    if operand.evaluate(entry)? || entry.quit {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Self::List(operands) => {
                let mut matched = false;
                for operand in operands {
                    matched = operand.evaluate(entry)?;
                    if entry.quit {
                        break;
                    }
                }
                Ok(matched)
            }
        }
    }

    fn flush_batches(
        &mut self,
        output: &mut dyn Write,
        errors: &mut dyn Write,
        status: &mut i32,
    ) -> io::Result<()> {
        match self {
            Self::ExecuteBatch(batch) => batch.flush(output, errors, status)?,
            Self::Not(operand) => operand.flush_batches(output, errors, status)?,
            Self::And(operands) | Self::Or(operands) | Self::List(operands) => {
                for operand in operands {
                    operand.flush_batches(output, errors, status)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

struct FindBatch {
    program: OsString,
    prefix: Vec<OsString>,
    resolved: Option<io::Result<FindBatchArguments>>,
}

struct FindBatchArguments {
    executable: PathBuf,
    arguments: Vec<OsString>,
    prefix_count: usize,
    prefix_size: usize,
    size: usize,
}

impl FindBatch {
    fn queue(&mut self, entry: &mut FindEntry<'_>) -> io::Result<()> {
        let resolved = self.resolved.get_or_insert_with(|| {
            resolve_child_command(&self.program, std::mem::take(&mut self.prefix)).map(
                |(executable, arguments)| {
                    let prefix_count = arguments.len();
                    let prefix_size = child_command_budget(&executable, &arguments);
                    FindBatchArguments {
                        executable,
                        arguments,
                        prefix_count,
                        prefix_size,
                        size: prefix_size,
                    }
                },
            )
        });
        let Ok(batch) = resolved else {
            return Ok(());
        };
        let path = entry.path.as_os_str();
        let size = argument_budget(path);
        if batch.prefix_size.saturating_add(size) >= WINDOWS_COMMAND_LINE_LIMIT {
            find_exec_error(
                &self.program,
                "argument exceeds the Windows command line limit",
                entry.errors,
            );
            *entry.status = 1;
            return Ok(());
        }
        if batch.size + size >= WINDOWS_COMMAND_LINE_LIMIT {
            batch.run(&self.program, entry.output, entry.errors, entry.status)?;
        }
        batch.arguments.push(path.to_owned());
        batch.size += size;
        Ok(())
    }

    fn flush(
        &mut self,
        output: &mut dyn Write,
        errors: &mut dyn Write,
        status: &mut i32,
    ) -> io::Result<()> {
        match &mut self.resolved {
            Some(Ok(batch)) => batch.run(&self.program, output, errors, status)?,
            Some(Err(error)) => {
                output.flush()?;
                find_exec_error(&self.program, error, errors);
                *status = 1;
            }
            None => {}
        }
        Ok(())
    }
}

impl FindBatchArguments {
    fn run(
        &mut self,
        program: &OsStr,
        output: &mut dyn Write,
        errors: &mut dyn Write,
        status: &mut i32,
    ) -> io::Result<()> {
        if self.arguments.len() > self.prefix_count {
            output.flush()?;
            if !run_find_child(program, &self.executable, &self.arguments, errors) {
                *status = 1;
            }
            self.arguments.truncate(self.prefix_count);
            self.size = self.prefix_size;
        }
        Ok(())
    }
}

fn run_find_child(
    program: &OsStr,
    executable: &Path,
    arguments: &[OsString],
    errors: &mut dyn Write,
) -> bool {
    match Command::new(executable).args(arguments).status() {
        Ok(status) => status.success(),
        Err(error) => {
            find_exec_error(program, error, errors);
            false
        }
    }
}

fn find_exec_error(program: &OsStr, error: impl std::fmt::Display, errors: &mut dyn Write) {
    let _ = writeln!(errors, "find: '{}': {error}", program.to_string_lossy());
}

fn substitute_find_path(template: &OsStr, path: &OsStr) -> OsString {
    let bytes = template.as_encoded_bytes();
    let mut expanded = OsString::new();
    let mut start = 0;
    while let Some(offset) = bytes[start..].windows(2).position(|pair| pair == b"{}") {
        let end = start + offset;
        expanded.push(unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[start..end]) });
        expanded.push(path);
        start = end + 2;
    }
    expanded.push(unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[start..]) });
    expanded
}

enum FileTest {
    Kind(FileKind),
    Pattern {
        pattern: NamePattern,
        whole_path: bool,
        ignore_case: bool,
    },
    Size(NumberTest, u64),
    Age(NumberTest, u64, Time, SystemTime),
    Newer(SystemTime),
    Empty,
}

impl FileTest {
    fn matches(&self, path: &Path, metadata: &fs::Metadata, directory: bool) -> io::Result<bool> {
        Ok(match self {
            Self::Kind(FileKind::File) => metadata.is_file() && !is_reparse_point(metadata),
            Self::Kind(FileKind::Directory) => directory,
            Self::Kind(FileKind::Link) => is_reparse_point(metadata),
            Self::Pattern {
                pattern,
                whole_path,
                ignore_case,
            } => {
                let value = if *whole_path {
                    let value = path.to_string_lossy();
                    if cfg!(windows) && value.contains('\\') {
                        Cow::Owned(value.replace('\\', "/"))
                    } else {
                        value
                    }
                } else {
                    let Some(name) = path.components().next_back() else {
                        return Ok(false);
                    };
                    name.as_os_str().to_string_lossy()
                };
                if *ignore_case {
                    pattern.matches(&value.to_ascii_lowercase())
                } else {
                    pattern.matches(&value)
                }
            }
            Self::Size(test, unit) => test.matches(i128::from(metadata.len().div_ceil(*unit))),
            Self::Age(test, unit, time, now) => {
                let stamp = match time {
                    Time::Modified => metadata.modified()?,
                    Time::Accessed => metadata.accessed()?,
                };
                let elapsed = match now.duration_since(stamp) {
                    Ok(age) => i128::from(age.as_secs() / unit),
                    Err(error) => -i128::from(
                        error
                            .duration()
                            .as_nanos()
                            .div_ceil(u128::from(*unit) * 1_000_000_000)
                            as u64,
                    ),
                };
                test.matches(elapsed)
            }
            Self::Newer(reference) => metadata.modified()? > *reference,
            Self::Empty if directory => fs::read_dir(path)?.next().transpose()?.is_none(),
            Self::Empty => metadata.is_file() && metadata.len() == 0 && !is_reparse_point(metadata),
        })
    }
}

enum Time {
    Accessed,
    Modified,
}

struct NumberTest {
    value: u64,
    order: std::cmp::Ordering,
}

impl NumberTest {
    fn parse(text: &str) -> Result<Self, String> {
        use std::cmp::Ordering;
        let (number, order) = match text.as_bytes().first() {
            Some(b'+') => (&text[1..], Ordering::Greater),
            Some(b'-') => (&text[1..], Ordering::Less),
            _ => (text, Ordering::Equal),
        };
        if !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!("invalid numeric argument: {text}"));
        }
        let value = number
            .parse()
            .map_err(|_| format!("invalid numeric argument: {text}"))?;
        Ok(Self { value, order })
    }

    fn matches(&self, value: i128) -> bool {
        value.cmp(&i128::from(self.value)) == self.order
    }
}

fn parse_find_arguments(arguments: &[OsString]) -> Result<FindOptions, String> {
    let mut arguments = arguments.iter().peekable();
    if arguments.peek().is_some_and(|value| *value == "--") {
        arguments.next();
    }
    let mut roots = Vec::new();
    while let Some(root) = arguments.next_if(|value| {
        let text = value.to_string_lossy();
        (text == "-" || !text.starts_with('-')) && !matches!(text.as_ref(), "(" | ")" | "!" | ",")
    }) {
        roots.push(root.clone());
    }
    let mut parser = FindParser {
        arguments,
        max_depth: None,
        min_depth: 0,
        implicit_print: true,
        now: SystemTime::now(),
    };
    let expression = if parser.arguments.peek().is_some() {
        parser.list(0)?
    } else {
        FindExpression::Constant(true)
    };
    if let Some(argument) = parser.arguments.next() {
        return Err(format!(
            "unexpected argument '{}'",
            argument.to_string_lossy()
        ));
    }

    Ok(FindOptions {
        roots,
        max_depth: parser.max_depth,
        min_depth: parser.min_depth,
        expression,
        implicit_print: parser.implicit_print,
    })
}

struct FindParser<'arguments> {
    arguments: Peekable<slice::Iter<'arguments, OsString>>,
    max_depth: Option<usize>,
    min_depth: usize,
    implicit_print: bool,
    now: SystemTime,
}

impl<'arguments> FindParser<'arguments> {
    fn list(&mut self, depth: usize) -> Result<FindExpression, String> {
        let first = self.disjunction(depth)?;
        if !self.consume(&[","]) {
            return Ok(first);
        }
        let mut operands = vec![first];
        loop {
            operands.push(self.disjunction(depth)?);
            if !self.consume(&[","]) {
                return Ok(FindExpression::List(operands));
            }
        }
    }

    fn disjunction(&mut self, depth: usize) -> Result<FindExpression, String> {
        let first = self.conjunction(depth)?;
        if !self.consume(&["-o", "-or"]) {
            return Ok(first);
        }
        let mut operands = vec![first];
        loop {
            operands.push(self.conjunction(depth)?);
            if !self.consume(&["-o", "-or"]) {
                return Ok(FindExpression::Or(operands));
            }
        }
    }

    fn conjunction(&mut self, depth: usize) -> Result<FindExpression, String> {
        let mut first = self.term(depth)?;
        while self
            .arguments
            .peek()
            .is_some_and(|argument| !matches!(argument.to_str(), Some(")" | "," | "-o" | "-or")))
        {
            self.consume(&["-a", "-and"]);
            let operand = self.term(depth)?;
            match &mut first {
                FindExpression::And(operands) => operands.push(operand),
                _ => first = FindExpression::And(vec![first, operand]),
            }
        }
        Ok(first)
    }

    fn term(&mut self, depth: usize) -> Result<FindExpression, String> {
        let mut negate = false;
        while self.consume(&["!", "-not"]) {
            negate = !negate;
        }
        let expression = if self.consume(&["("]) {
            if depth == 128 {
                return Err("too many nested expression groups".into());
            }
            let expression = self.list(depth + 1)?;
            if !self.consume(&[")"]) {
                return Err("missing ')' in expression".into());
            }
            expression
        } else {
            self.primary()?
        };
        Ok(if negate {
            FindExpression::Not(Box::new(expression))
        } else {
            expression
        })
    }

    fn primary(&mut self) -> Result<FindExpression, String> {
        use FindExpression::{Constant, Print, Prune, Quit, Test};
        let argument = self.arguments.next().ok_or("missing expression operand")?;
        let option = argument.to_string_lossy();
        Ok(match option.as_ref() {
            "-maxdepth" | "-mindepth" => {
                let value = self.value(&option)?.to_string_lossy();
                let maximum = option == "-maxdepth";
                let depth = value.parse().map_err(|_| {
                    let limit = if maximum { "maximum" } else { "minimum" };
                    format!("invalid {limit} depth: {value}")
                })?;
                if maximum {
                    self.max_depth = Some(depth);
                } else {
                    self.min_depth = depth;
                }
                Constant(true)
            }
            "-type" => Test(FileTest::Kind(match self.value(&option)?.to_str() {
                Some("f") => FileKind::File,
                Some("d") => FileKind::Directory,
                Some("l") => FileKind::Link,
                _ => return Err("option -type requires f, d, or l".into()),
            })),
            "-name" | "-iname" | "-path" | "-wholename" | "-ipath" | "-iwholename" => {
                let whole_path = !matches!(option.as_ref(), "-name" | "-iname");
                let ignore_case = option.starts_with("-i");
                let value = self.value(&option)?.to_string_lossy();
                let mut value = if cfg!(windows) && whole_path && value.contains('\\') {
                    Cow::Owned(value.replace('\\', "/"))
                } else {
                    value
                };
                if ignore_case {
                    value.to_mut().make_ascii_lowercase();
                }
                let pattern = if cfg!(windows) && whole_path {
                    NamePattern::new(&value)
                } else {
                    NamePattern::compile(&value, true)
                };
                Test(FileTest::Pattern {
                    pattern,
                    whole_path,
                    ignore_case,
                })
            }
            "-empty" => Test(FileTest::Empty),
            "-size" => {
                let value = self.value(&option)?.to_string_lossy();
                let (number, unit) = match value.as_bytes().last() {
                    Some(b'b') => (&value[..value.len() - 1], 512),
                    Some(b'c') => (&value[..value.len() - 1], 1),
                    Some(b'w') => (&value[..value.len() - 1], 2),
                    Some(b'k') => (&value[..value.len() - 1], 1024),
                    Some(b'M') => (&value[..value.len() - 1], 1024 * 1024),
                    Some(b'G') => (&value[..value.len() - 1], 1024 * 1024 * 1024),
                    _ => (value.as_ref(), 512),
                };
                Test(FileTest::Size(NumberTest::parse(number)?, unit))
            }
            "-mtime" | "-mmin" | "-atime" | "-amin" => {
                let value = self.value(&option)?.to_string_lossy();
                let unit = if option.ends_with("min") { 60 } else { 86_400 };
                let time = if option.starts_with("-a") {
                    Time::Accessed
                } else {
                    Time::Modified
                };
                Test(FileTest::Age(
                    NumberTest::parse(&value)?,
                    unit,
                    time,
                    self.now,
                ))
            }
            "-newer" => {
                let path = crate::files::windows_path(self.value(&option)?);
                let timestamp = fs::metadata(&path)
                    .and_then(|metadata| metadata.modified())
                    .map_err(|error| format!("{}: {error}", path.display()))?;
                Test(FileTest::Newer(timestamp))
            }
            "-print" | "-print0" => {
                self.implicit_print = false;
                Print(if option == "-print0" {
                    PrintStyle::Nul
                } else {
                    PrintStyle::Line
                })
            }
            "-true" => Constant(true),
            "-false" => Constant(false),
            "-prune" => Prune,
            "-quit" => Quit,
            "-exec" => self.exec()?,
            other => return Err(format!("unexpected expression argument '{other}'")),
        })
    }

    fn exec(&mut self) -> Result<FindExpression, String> {
        let mut command = Vec::new();
        for argument in self.arguments.by_ref() {
            if argument == ";" {
                if command.is_empty() {
                    return Err("missing command for -exec".into());
                }
                self.implicit_print = false;
                return Ok(FindExpression::Execute(command));
            }
            if argument == "+" && command.last().is_some_and(|word| word == "{}") {
                command.pop();
                if command.is_empty() {
                    return Err("missing command for -exec".into());
                }
                if command.iter().any(|word: &OsString| {
                    word.as_encoded_bytes().windows(2).any(|pair| pair == b"{}")
                }) {
                    return Err("only one '{}' is allowed with -exec ... {} +".into());
                }
                let program = command.remove(0);
                self.implicit_print = false;
                return Ok(FindExpression::ExecuteBatch(Box::new(FindBatch {
                    program,
                    prefix: command,
                    resolved: None,
                })));
            }
            command.push(argument.clone());
        }
        Err("missing terminator for -exec".into())
    }

    fn value(&mut self, option: &str) -> Result<&'arguments OsString, String> {
        self.arguments
            .next()
            .ok_or_else(|| format!("option {option} requires an argument"))
    }

    fn consume(&mut self, tokens: &[&str]) -> bool {
        self.arguments
            .next_if(|argument| tokens.iter().any(|token| argument.as_os_str() == *token))
            .is_some()
    }
}

fn visit(
    path: &Path,
    metadata: io::Result<fs::Metadata>,
    depth: usize,
    options: &mut FindOptions,
    output: &mut dyn Write,
    errors: &mut dyn Write,
    status: &mut i32,
) -> io::Result<bool> {
    let metadata = match metadata {
        Ok(metadata) => metadata,
        Err(error) => {
            let _ = writeln!(errors, "find: {}: {error}", path.display());
            *status = 1;
            return Ok(false);
        }
    };
    let is_directory = is_directory(&metadata) && !is_reparse_point(&metadata);
    if depth >= options.min_depth {
        let mut entry = FindEntry {
            path,
            metadata: &metadata,
            directory: is_directory,
            prune: false,
            quit: false,
            output,
            errors,
            status,
        };
        let matched = options.expression.evaluate(&mut entry)?;
        if entry.quit {
            return Ok(true);
        }
        if matched && options.implicit_print {
            print_path(path, PrintStyle::Line, entry.output)?;
        }
        if entry.prune {
            return Ok(false);
        }
    }

    if !is_directory
        || options
            .max_depth
            .is_some_and(|max_depth| depth >= max_depth)
    {
        return Ok(false);
    }
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => {
            let _ = writeln!(errors, "find: {}: {error}", path.display());
            *status = 1;
            return Ok(false);
        }
    };
    for entry in entries {
        match entry {
            Ok(entry) => {
                if visit(
                    &entry.path(),
                    entry.metadata(),
                    depth + 1,
                    options,
                    output,
                    errors,
                    status,
                )? {
                    return Ok(true);
                }
            }
            Err(error) => {
                let _ = writeln!(errors, "find: {}: {error}", path.display());
                *status = 1;
            }
        }
    }
    Ok(false)
}

fn print_path(path: &Path, style: PrintStyle, output: &mut dyn Write) -> io::Result<()> {
    let path = path.to_string_lossy();
    output.write_all(path.as_bytes())?;
    match style {
        PrintStyle::Line => output.write_all(b"\n"),
        PrintStyle::Nul => output.write_all(b"\0"),
    }
}

fn is_directory(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x10 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_dir()
    }
}

pub(crate) fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub struct NamePattern(Pattern);

enum Pattern {
    Literal(String),
    Suffix(String),
    Wildcard(Vec<PatternAtom>),
    Never,
}

enum PatternAtom {
    Literal(char),
    One,
    Many,
    Class {
        ranges: Vec<(char, char)>,
        negated: bool,
    },
}

impl NamePattern {
    pub fn new(pattern: &str) -> Self {
        Self::compile(pattern, false)
    }

    pub(crate) fn compile(pattern: &str, escapes: bool) -> Self {
        let has_syntax =
            |text: &str| text.contains(['*', '?', '[']) || escapes && text.contains('\\');
        let pattern = if !has_syntax(pattern) {
            Pattern::Literal(pattern.to_owned())
        } else if let Some(suffix) = pattern.strip_prefix('*')
            && !has_syntax(suffix)
        {
            Pattern::Suffix(suffix.to_owned())
        } else {
            compile_wildcard(pattern, escapes).map_or(Pattern::Never, Pattern::Wildcard)
        };
        Self(pattern)
    }

    pub fn matches(&self, value: &str) -> bool {
        match &self.0 {
            Pattern::Literal(pattern) => value == pattern,
            Pattern::Suffix(suffix) => value.ends_with(suffix),
            Pattern::Wildcard(pattern) => wildcard_match(pattern, value),
            Pattern::Never => false,
        }
    }
}

fn compile_wildcard(pattern: &str, escapes: bool) -> Option<Vec<PatternAtom>> {
    let mut characters = pattern.chars();
    let mut tokens = Vec::new();
    while let Some(character) = characters.next() {
        if escapes && character == '\\' {
            tokens.push((characters.next()?, true));
        } else {
            tokens.push((character, false));
        }
    }

    let mut atoms = Vec::new();
    let mut remaining = tokens.as_slice();
    while let Some((&token, rest)) = remaining.split_first() {
        remaining = rest;
        let atom = match token {
            ('*', false) => PatternAtom::Many,
            ('?', false) => PatternAtom::One,
            ('[', false) => match compile_pattern_class(rest) {
                Some((class, tail)) => {
                    remaining = tail;
                    class
                }
                None => PatternAtom::Literal('['),
            },
            (character, _) => PatternAtom::Literal(character),
        };
        atoms.push(atom);
    }
    Some(atoms)
}

fn compile_pattern_class(tokens: &[(char, bool)]) -> Option<(PatternAtom, &[(char, bool)])> {
    let (negated, tokens) = match tokens {
        [('!' | '^', false), rest @ ..] => (true, rest),
        _ => (false, tokens),
    };
    let close = tokens
        .iter()
        .skip(1)
        .position(|token| *token == (']', false))?
        + 1;
    let mut body = &tokens[..close];
    let mut ranges = Vec::new();
    while let Some((&(first, _), rest)) = body.split_first() {
        if let [('-', false), (last, _), tail @ ..] = rest {
            ranges.push((first, *last));
            body = tail;
        } else {
            ranges.push((first, first));
            body = rest;
        }
    }
    Some((PatternAtom::Class { ranges, negated }, &tokens[close + 1..]))
}

fn wildcard_match(pattern: &[PatternAtom], value: &str) -> bool {
    let value: Vec<_> = value.chars().collect();
    let mut matched = vec![false; value.len() + 1];
    matched[0] = true;
    for atom in pattern {
        match atom {
            PatternAtom::Many => {
                for value_index in 1..=value.len() {
                    matched[value_index] |= matched[value_index - 1];
                }
            }
            PatternAtom::One => {
                for value_index in (1..=value.len()).rev() {
                    matched[value_index] = matched[value_index - 1];
                }
                matched[0] = false;
            }
            PatternAtom::Class { ranges, negated } => {
                for value_index in (1..=value.len()).rev() {
                    let character = value[value_index - 1];
                    matched[value_index] = matched[value_index - 1]
                        && (ranges
                            .iter()
                            .any(|&(first, last)| first <= character && character <= last)
                            != *negated);
                }
                matched[0] = false;
            }
            PatternAtom::Literal(literal) => {
                for value_index in (1..=value.len()).rev() {
                    matched[value_index] =
                        matched[value_index - 1] && value[value_index - 1] == *literal;
                }
                matched[0] = false;
            }
        }
    }
    matched[value.len()]
}

pub fn xargs(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let options = match parse_xargs_arguments(arguments) {
        Ok(options) => options,
        Err(message) => {
            let _ = writeln!(errors, "xargs: {message}");
            return 2;
        }
    };
    let command = options.command.unwrap_or_else(|| OsString::from("echo"));
    let mut input = BufReader::new(input);
    if let Some(replace) = options.replace.as_ref() {
        let (executable, prefix) =
            match resolve_child_command(&command, options.command_args.clone()) {
                Ok(resolved) => resolved,
                Err(error) => {
                    let _ = writeln!(errors, "xargs: {}: {error}", command.to_string_lossy());
                    return if error.kind() == io::ErrorKind::NotFound {
                        127
                    } else {
                        126
                    };
                }
            };
        let argument_start = if prefix
            .first()
            .is_some_and(|argument| argument == crate::pipeline::BUILTIN_FLAG)
            && prefix.get(1).is_some_and(|argument| argument == &command)
        {
            2
        } else {
            0
        };
        let mut status = 0;
        loop {
            let mut line = Vec::new();
            let delimiter = options.delimiter.unwrap_or(b'\n');
            match input.read_until(delimiter, &mut line) {
                Ok(0) => return status,
                Ok(_) => {}
                Err(error) => {
                    let _ = writeln!(errors, "xargs: {error}");
                    return 1;
                }
            }
            if line.last() == Some(&delimiter) {
                line.pop();
            }
            if matches!(options.delimiter, None | Some(b'\n')) && line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() {
                continue;
            }
            if options
                .eof_str
                .as_ref()
                .is_some_and(|eof| eof.to_string_lossy().as_bytes() == line.as_slice())
            {
                return status;
            }
            let Ok(line) = String::from_utf8(line) else {
                let _ = writeln!(errors, "xargs: argument is not valid UTF-8");
                return 1;
            };
            let mut arguments = prefix[..argument_start].to_vec();
            arguments.extend(prefix[argument_start..].iter().map(|argument| {
                OsString::from(argument.to_string_lossy().replace(replace, &line))
            }));
            if options.verbose {
                let mut shown = command.to_string_lossy().into_owned();
                for argument in &arguments[argument_start..] {
                    shown.push(' ');
                    shown.push_str(&argument.to_string_lossy());
                }
                let _ = writeln!(errors, "{shown}");
            }
            let child_status = match run_xargs_child(&executable, &arguments, output, errors) {
                Ok(status) => status,
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return status,
                Err(error) => {
                    let _ = writeln!(errors, "xargs: {}: {error}", command.to_string_lossy());
                    return 126;
                }
            };
            if child_status == 255 {
                let _ = writeln!(
                    errors,
                    "xargs: {} exited with status 255",
                    command.to_string_lossy()
                );
                return 124;
            }
            if child_status != 0 {
                status = 123;
            }
        }
    }
    if let Some(max_lines) = options.max_lines {
        let (executable, prefix) =
            match resolve_child_command(&command, options.command_args.clone()) {
                Ok(resolved) => resolved,
                Err(error) => {
                    let _ = writeln!(errors, "xargs: {}: {error}", command.to_string_lossy());
                    return if error.kind() == io::ErrorKind::NotFound {
                        127
                    } else {
                        126
                    };
                }
            };
        let argument_start = if prefix
            .first()
            .is_some_and(|argument| argument == crate::pipeline::BUILTIN_FLAG)
            && prefix.get(1).is_some_and(|argument| argument == &command)
        {
            2
        } else {
            0
        };
        let mut status = 0;
        let mut group = Vec::new();
        let mut group_lines = 0usize;
        let mut ran = false;
        loop {
            let mut raw_line = Vec::new();
            match input.read_until(b'\n', &mut raw_line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) => {
                    let _ = writeln!(errors, "xargs: {error}");
                    return 1;
                }
            }
            if raw_line.last() == Some(&b'\n') {
                raw_line.pop();
            }
            if raw_line.last() == Some(&b'\r') {
                raw_line.pop();
            }
            if options
                .eof_str
                .as_ref()
                .is_some_and(|eof| eof.to_string_lossy().as_bytes() == raw_line.as_slice())
            {
                break;
            }
            if raw_line.iter().all(|byte| byte.is_ascii_whitespace()) {
                continue;
            }
            let mut cursor = std::io::Cursor::new(&raw_line);
            loop {
                match read_argument(&mut cursor, None) {
                    Ok(Some(argument)) => group.push(argument),
                    Ok(None) => break,
                    Err(error) => {
                        let _ = writeln!(errors, "xargs: {error}");
                        return 1;
                    }
                }
            }
            let trailing = raw_line
                .iter()
                .rev()
                .take_while(|byte| matches!(byte, b' ' | b'\t'))
                .count();
            let before = raw_line.len().saturating_sub(trailing);
            let backslashes = raw_line[..before]
                .iter()
                .rev()
                .take_while(|byte| **byte == b'\\')
                .count();
            let continuation = trailing > 0 && backslashes % 2 == 0;
            if continuation {
                continue;
            }
            group_lines += 1;
            if group_lines < max_lines {
                continue;
            }
            let mut arguments = prefix.clone();
            arguments.append(&mut group);
            ran = true;
            if options.verbose {
                let mut shown = command.to_string_lossy().into_owned();
                for argument in &arguments[argument_start..] {
                    shown.push(' ');
                    shown.push_str(&argument.to_string_lossy());
                }
                let _ = writeln!(errors, "{shown}");
            }
            match run_xargs_child(&executable, &arguments, output, errors) {
                Ok(0) => {}
                Ok(255) => {
                    let _ = writeln!(
                        errors,
                        "xargs: {} exited with status 255",
                        command.to_string_lossy()
                    );
                    return 124;
                }
                Ok(child_status) if child_status < 0 => {
                    let _ = writeln!(
                        errors,
                        "xargs: {} terminated ({child_status})",
                        command.to_string_lossy()
                    );
                    return 125;
                }
                Ok(_) => status = 123,
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return status,
                Err(error) => {
                    let _ = writeln!(errors, "xargs: {}: {error}", command.to_string_lossy());
                    return 126;
                }
            }
            group_lines = 0;
        }
        if !group.is_empty() {
            let mut arguments = prefix.clone();
            arguments.extend(group);
            if options.verbose {
                let mut shown = command.to_string_lossy().into_owned();
                for argument in &arguments[argument_start..] {
                    shown.push(' ');
                    shown.push_str(&argument.to_string_lossy());
                }
                let _ = writeln!(errors, "{shown}");
            }
            match run_xargs_child(&executable, &arguments, output, errors) {
                Ok(0) => {}
                Ok(255) => return 124,
                Ok(child_status) if child_status < 0 => return 125,
                Ok(_) => status = 123,
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return status,
                Err(error) => {
                    let _ = writeln!(errors, "xargs: {}: {error}", command.to_string_lossy());
                    return 126;
                }
            }
        } else if !ran && !options.no_run_if_empty {
            let _ = run_xargs_child(&executable, &prefix, output, errors);
        }
        return status;
    }
    let first = match read_argument(&mut input, options.delimiter) {
        Ok(None) if options.no_run_if_empty => return 0,
        Ok(Some(argument)) if options.eof_str.as_ref() == Some(&argument) => {
            if options.no_run_if_empty {
                return 0;
            }
            None
        }
        Ok(argument) => argument,
        Err(error) => {
            let _ = writeln!(errors, "xargs: {error}");
            return 1;
        }
    };
    let (executable, prefix) = match resolve_child_command(&command, options.command_args) {
        Ok(resolved) => resolved,
        Err(error) => {
            let _ = writeln!(errors, "xargs: {}: {error}", command.to_string_lossy());
            return if error.kind() == io::ErrorKind::NotFound {
                127
            } else {
                126
            };
        }
    };
    let argument_start = if prefix
        .first()
        .is_some_and(|argument| argument == crate::pipeline::BUILTIN_FLAG)
        && prefix.get(1).is_some_and(|argument| argument == &command)
    {
        2
    } else {
        0
    };
    let fixed_size = child_command_budget(&executable, &prefix);
    let size_limit = options.max_chars.unwrap_or(WINDOWS_COMMAND_LINE_LIMIT);
    if fixed_size >= size_limit {
        let _ = writeln!(
            errors,
            "xargs: cannot fit single argument within argument list size limit"
        );
        return 1;
    }
    let mut pending = first;
    let mut status = 0;
    loop {
        let mut arguments = prefix.clone();
        let mut size = fixed_size;
        let maximum = options.max_args.unwrap_or(usize::MAX);
        let mut reached_maximum = false;
        while let Some(argument) = pending.take() {
            let next_size = argument_budget(&argument);
            if fixed_size + next_size >= size_limit {
                let _ = writeln!(
                    errors,
                    "xargs: cannot fit single argument within argument list size limit"
                );
                return 1;
            }
            if size + next_size >= size_limit {
                if options.exit_if_size_exceeded {
                    let _ = writeln!(
                        errors,
                        "xargs: argument list too long (maximum {size_limit})"
                    );
                    return 1;
                }
                pending = Some(argument);
                break;
            }
            size += next_size;
            arguments.push(argument);
            if arguments.len() - prefix.len() == maximum {
                reached_maximum = true;
                break;
            }
            pending = match read_argument(&mut input, options.delimiter) {
                Ok(Some(argument)) if options.eof_str.as_ref() == Some(&argument) => None,
                Ok(argument) => argument,
                Err(error) => {
                    let _ = writeln!(errors, "xargs: {error}");
                    return 1;
                }
            };
        }
        if options.verbose {
            let mut shown = command.to_string_lossy().into_owned();
            for argument in &arguments[argument_start..] {
                shown.push(' ');
                shown.push_str(&argument.to_string_lossy());
            }
            let _ = writeln!(errors, "{shown}");
        }
        match run_xargs_child(&executable, &arguments, output, errors) {
            Ok(0) => {}
            Ok(255) => {
                let _ = writeln!(
                    errors,
                    "xargs: {} exited with status 255",
                    command.to_string_lossy()
                );
                return 124;
            }
            Ok(child_status) if child_status < 0 => {
                let _ = writeln!(
                    errors,
                    "xargs: {} terminated ({child_status})",
                    command.to_string_lossy()
                );
                return 125;
            }
            Ok(_) => status = 123,
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return status,
            Err(error) => {
                let _ = writeln!(errors, "xargs: {}: {error}", command.to_string_lossy());
                return 126;
            }
        }
        if reached_maximum {
            pending = match read_argument(&mut input, options.delimiter) {
                Ok(Some(argument)) if options.eof_str.as_ref() == Some(&argument) => None,
                Ok(argument) => argument,
                Err(error) => {
                    let _ = writeln!(errors, "xargs: {error}");
                    return 1;
                }
            };
        }
        if pending.is_none() {
            return status;
        }
    }
}

struct XargsOptions {
    delimiter: Option<u8>,
    no_run_if_empty: bool,
    max_args: Option<usize>,
    replace: Option<String>,
    verbose: bool,
    eof_str: Option<OsString>,
    max_lines: Option<usize>,
    max_chars: Option<usize>,
    exit_if_size_exceeded: bool,
    command: Option<OsString>,
    command_args: Vec<OsString>,
}

fn parse_xargs_arguments(arguments: &[OsString]) -> Result<XargsOptions, String> {
    let mut options = XargsOptions {
        delimiter: None,
        no_run_if_empty: false,
        max_args: None,
        replace: None,
        verbose: false,
        eof_str: None,
        max_lines: None,
        max_chars: None,
        exit_if_size_exceeded: false,
        command: None,
        command_args: Vec::new(),
    };
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        if argument == "--" {
            index += 1;
            break;
        } else if argument == "-0" || argument == "--null" {
            options.delimiter = Some(0);
        } else if argument == "-d" || argument == "--delimiter" {
            index += 1;
            let value = arguments
                .get(index)
                .ok_or_else(|| "option -d requires an argument".to_string())?;
            options.delimiter = Some(parse_xargs_delimiter(&value.to_string_lossy())?);
        } else if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("--delimiter="))
        {
            options.delimiter = Some(parse_xargs_delimiter(value)?);
        } else if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("-d"))
            .filter(|value| !value.is_empty())
        {
            options.delimiter = Some(parse_xargs_delimiter(value)?);
        } else if argument == "-r" || argument == "--no-run-if-empty" {
            options.no_run_if_empty = true;
        } else if argument == "-t" || argument == "--verbose" {
            options.verbose = true;
        } else if argument == "-x" || argument == "--exit" {
            options.exit_if_size_exceeded = true;
        } else if argument == "-s" || argument == "--max-chars" {
            index += 1;
            let value = arguments
                .get(index)
                .ok_or_else(|| "option -s requires a number".to_string())?;
            let text = value.to_string_lossy();
            let count = text
                .parse::<usize>()
                .ok()
                .filter(|count| *count > 0)
                .ok_or_else(|| format!("invalid max-chars value: {text}"))?;
            options.max_chars = Some(count);
        } else if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("--max-chars="))
        {
            let count = value
                .parse::<usize>()
                .ok()
                .filter(|count| *count > 0)
                .ok_or_else(|| format!("invalid max-chars value: {value}"))?;
            options.max_chars = Some(count);
        } else if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("-s"))
            .filter(|value| !value.is_empty())
        {
            let count = value
                .parse::<usize>()
                .ok()
                .filter(|count| *count > 0)
                .ok_or_else(|| format!("invalid max-chars value: {value}"))?;
            options.max_chars = Some(count);
        } else if argument == "-E" || argument == "--eof" {
            index += 1;
            let value = arguments
                .get(index)
                .ok_or_else(|| "option -E requires an argument".to_string())?;
            options.eof_str = Some(value.clone());
        } else if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("--eof="))
        {
            options.eof_str = Some(OsString::from(value));
        } else if argument == "-L" || argument == "--max-lines" {
            index += 1;
            let value = arguments
                .get(index)
                .ok_or_else(|| "option -L requires a number".to_string())?;
            let text = value.to_string_lossy();
            let count = text
                .parse::<usize>()
                .ok()
                .filter(|count| *count > 0)
                .ok_or_else(|| format!("invalid line count: {text}"))?;
            options.max_lines = Some(count);
        } else if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("--max-lines="))
        {
            let count = value
                .parse::<usize>()
                .ok()
                .filter(|count| *count > 0)
                .ok_or_else(|| format!("invalid line count: {value}"))?;
            options.max_lines = Some(count);
        } else if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("-L"))
            .filter(|value| !value.is_empty())
        {
            let count = value
                .parse::<usize>()
                .ok()
                .filter(|count| *count > 0)
                .ok_or_else(|| format!("invalid line count: {value}"))?;
            options.max_lines = Some(count);
        } else if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("-E"))
            .filter(|value| !value.is_empty())
        {
            options.eof_str = Some(OsString::from(value));
        } else if argument == "-I" || argument == "-i" || argument == "--replace" {
            index += 1;
            let value = arguments
                .get(index)
                .ok_or_else(|| "option -I requires an argument".to_string())?;
            let value = value.to_string_lossy().into_owned();
            if value.is_empty() {
                return Err("replacement string may not be empty".to_string());
            }
            options.replace = Some(value);
        } else if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("-I"))
            .filter(|value| !value.is_empty())
        {
            options.replace = Some(value.to_owned());
        } else if let Some(value) = argument
            .to_str()
            .and_then(|argument| argument.strip_prefix("--replace="))
        {
            if value.is_empty() {
                return Err("replacement string may not be empty".to_string());
            }
            options.replace = Some(value.to_owned());
        } else if argument == "-n"
            || argument
                .to_str()
                .is_some_and(|value| value.starts_with("-n") && value.len() > 2)
            || argument
                .to_str()
                .is_some_and(|value| value.starts_with("--max-args="))
        {
            let value_text = if argument == "-n" {
                index += 1;
                arguments
                    .get(index)
                    .ok_or_else(|| "option -n requires a number".to_string())?
                    .to_string_lossy()
                    .into_owned()
            } else {
                let text = argument.to_string_lossy();
                text.strip_prefix("--max-args=")
                    .or_else(|| text.strip_prefix("-n"))
                    .unwrap_or(&text)
                    .to_owned()
            };
            let count = value_text
                .parse::<usize>()
                .ok()
                .filter(|count| *count > 0)
                .ok_or_else(|| format!("invalid argument count: {value_text}"))?;
            options.max_args = Some(count);
        } else if argument
            .to_str()
            .is_some_and(|value| value.starts_with('-'))
        {
            return Err(format!("unsupported option {}", argument.to_string_lossy()));
        } else {
            options.command = Some(argument.clone());
            index += 1;
            break;
        }
        index += 1;
    }
    if let Some(command) = options.command.as_ref() {
        options
            .command_args
            .extend(arguments[index - 1..].iter().cloned());
        if options.command_args.first() == Some(command) {
            options.command_args.remove(0);
        }
    } else if index < arguments.len() {
        options.command = Some(arguments[index].clone());
        options
            .command_args
            .extend(arguments[index + 1..].iter().cloned());
    }
    Ok(options)
}

fn parse_xargs_delimiter(value: &str) -> Result<u8, String> {
    if value.is_empty() {
        return Err("delimiter must be one character".to_owned());
    }
    let escaped = match value {
        "\\n" => Some(b'\n'),
        "\\t" => Some(b'\t'),
        "\\r" => Some(b'\r'),
        "\\0" => Some(0),
        "\\\\" => Some(b'\\'),
        _ => None,
    };
    if let Some(byte) = escaped {
        return Ok(byte);
    }
    if let Some(hex) = value.strip_prefix("\\x")
        && hex.len() == 2
        && let Ok(byte) = u8::from_str_radix(hex, 16)
    {
        return Ok(byte);
    }
    let mut bytes = value.bytes();
    let Some(byte) = bytes.next() else {
        return Err("delimiter must be one character".to_owned());
    };
    if bytes.next().is_some() {
        return Err("delimiter must be one character".to_owned());
    }
    Ok(byte)
}

fn read_argument(input: &mut impl BufRead, delimiter: Option<u8>) -> io::Result<Option<OsString>> {
    let mut value = Vec::new();
    if let Some(delimiter) = delimiter {
        if input.read_until(delimiter, &mut value)? == 0 {
            return Ok(None);
        }
        if value.last() == Some(&delimiter) {
            value.pop();
        }
    } else {
        let mut quote = None;
        let mut escaped = false;
        let mut started = false;
        for byte in input.bytes() {
            let byte = byte?;
            if escaped {
                value.push(byte);
                escaped = false;
            } else if let Some(delimiter) = quote {
                if byte == delimiter {
                    quote = None;
                } else if byte == b'\n' {
                    break;
                } else {
                    value.push(byte);
                }
            } else if byte.is_ascii_whitespace() {
                if started {
                    break;
                }
            } else {
                started = true;
                match byte {
                    b'\'' | b'"' => quote = Some(byte),
                    b'\\' => escaped = true,
                    _ => value.push(byte),
                }
            }
        }
        if quote.is_some() || escaped {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unterminated quote or escape",
            ));
        }
        if !started {
            return Ok(None);
        }
    }
    String::from_utf8(value)
        .map(|value| Some(value.into()))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "argument is not valid UTF-8"))
}

fn argument_budget(argument: &std::ffi::OsStr) -> usize {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        const BACKSLASH: u16 = b'\\' as u16;
        const QUOTE: u16 = b'"' as u16;
        let mut length = 3;
        let mut backslashes = 0;
        for unit in argument.encode_wide() {
            length += 1;
            match unit {
                BACKSLASH => backslashes += 1,
                QUOTE => {
                    length += backslashes + 1;
                    backslashes = 0;
                }
                _ => backslashes = 0,
            }
        }
        length + backslashes
    }
    #[cfg(not(windows))]
    {
        argument.len().saturating_mul(2).saturating_add(3)
    }
}

enum ChildStream {
    Output(Vec<u8>),
    Errors(Vec<u8>),
    Done,
}

fn forward_pipe<R: Read + Send + 'static>(
    mut reader: R,
    stream: bool,
    sender: SyncSender<ChildStream>,
) {
    let mut buffer = [0; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(length) => {
                let chunk = buffer[..length].to_vec();
                let message = if stream {
                    ChildStream::Output(chunk)
                } else {
                    ChildStream::Errors(chunk)
                };
                if sender.send(message).is_err() {
                    return;
                }
            }
        }
    }
    let _ = sender.send(ChildStream::Done);
}

fn child_command_budget(executable: &Path, prefix: &[OsString]) -> usize {
    argument_budget(executable.as_os_str())
        + prefix
            .iter()
            .map(|argument| argument_budget(argument))
            .sum::<usize>()
}

fn resolve_child_command(
    program: &OsStr,
    mut arguments: Vec<OsString>,
) -> io::Result<(PathBuf, Vec<OsString>)> {
    if program.to_str().is_some_and(crate::has_utility) {
        arguments.splice(0..0, [crate::pipeline::BUILTIN_FLAG.into(), program.into()]);
        return Ok((std::env::current_exe()?, arguments));
    }
    Ok((crate::external::resolve(program)?, arguments))
}

fn run_xargs_child(
    executable: &Path,
    arguments: &[OsString],
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> io::Result<i32> {
    let mut child = Command::new(executable)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (sender, receiver) = mpsc::sync_channel(8);
    let output_sender = sender.clone();
    let stdout_thread = thread::spawn(move || forward_pipe(stdout, true, output_sender));
    let stderr_thread = thread::spawn(move || forward_pipe(stderr, false, sender));
    let mut finished_streams = 0;
    let forwarded = (|| {
        while finished_streams < 2 {
            match receiver.recv() {
                Ok(ChildStream::Output(bytes)) => output.write_all(&bytes)?,
                Ok(ChildStream::Errors(bytes)) => errors.write_all(&bytes)?,
                Ok(ChildStream::Done) => finished_streams += 1,
                Err(_) => break,
            }
        }
        Ok::<_, io::Error>(())
    })();
    drop(receiver);
    if forwarded.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?.code().unwrap_or(1);
    stdout_thread
        .join()
        .map_err(|_| io::Error::other("stdout reader thread panicked"))?;
    stderr_thread
        .join()
        .map_err(|_| io::Error::other("stderr reader thread panicked"))?;
    forwarded?;
    Ok(status)
}
