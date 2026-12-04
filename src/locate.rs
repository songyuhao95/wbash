mod database;

use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;

use database::{Database, Pruning, join, path_text};

use crate::files::{display_path, windows_path};
use crate::{glob, regex_tools};

const LOCATE_HELP: &str = "Usage: locate [OPTION]... PATTERN...\n\
    -A, --all                 require all patterns to match\n\
    -b, --basename            search only the file name\n\
    -c, --count               print the number of matches\n\
    -d, --database DBPATH     search the specified databases\n\
    -e, --existing            check whether matches still exist\n\
    -i, --ignore-case         ignore case differences\n\
    -l, --limit, -n LIMIT     return at most LIMIT matches\n\
    -L, --follow              follow links with --existing (default)\n\
    -P, --nofollow           report dangling links with --existing\n\
    -q, --quiet              suppress database errors\n\
    -r, --regexp REGEXP       search with a basic regular expression\n\
        --regex               use extended regular expressions\n\
    -S, --statistics          display database statistics\n\
    -w, --wholename           match the complete path (default)\n\
    -0, --null                use a NUL output delimiter";

const UPDATE_HELP: &str = "Usage: updatedb [OPTION]...\n\
    -U, --database-root PATH  index PATH (default: working directory)\n\
    -o, --output FILE         write to FILE\n\
    -l, --require-visibility FLAG  check directory access when searching\n\
    -v, --verbose            print indexed entries\n\
    -n, --add-prunenames NAMES    exclude directory names\n\
    -e, --add-prunepaths PATHS    exclude absolute paths\n\
    -f, --add-prunefs FS          exclude file system types\n\
        --prunenames NAMES    set excluded directory names\n\
        --prunepaths PATHS    set excluded absolute paths\n\
        --prunefs FS          set excluded file system types\n\
        --debug-pruning       explain pruning decisions";

pub fn updatedb(
    arguments: &[OsString],
    _: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let result = (|| -> Result<(), String> {
        let options = parse_options(arguments, UPDATE_OPTIONS)?;
        let mut root = PathBuf::from(".");
        let mut destination = None;
        let mut visibility = true;
        let mut verbose = false;
        let mut pruning = Pruning::default();
        for (option, value) in options {
            match option {
                "help" => return writeln!(output, "{UPDATE_HELP}").map_err(io_message),
                "version" => return writeln!(output, "updatedb (wbash)").map_err(io_message),
                "database-root" => root = windows_path(value.as_ref()),
                "output" => destination = Some(windows_path(value.as_ref())),
                "require-visibility" => visibility = boolean(&value)?,
                "verbose" => verbose = true,
                "prune-bind-mounts" => {
                    boolean(&value)?;
                }
                "debug-pruning" => pruning.debug = true,
                "prunenames" | "add-prunenames" => set_values(&mut pruning.names, option, &value),
                "prunefs" | "add-prunefs" => set_values(&mut pruning.filesystems, option, &value),
                "prunepaths" | "add-prunepaths" => set_values(&mut pruning.paths, option, &value),
                _ => return Err(format!("unexpected operand '{value}'")),
            }
        }
        for path in &mut pruning.paths {
            *path = path_text(&windows_path(path.as_ref()));
        }
        let root = display_path(
            &fs::canonicalize(&root).map_err(|error| format!("{}: {error}", root.display()))?,
        );
        let destination = match destination {
            Some(path) => path,
            None => {
                let path = default_database()?;
                fs::create_dir_all(path.parent().unwrap()).map_err(io_message)?;
                path
            }
        };
        database::create(
            &root,
            &destination,
            visibility,
            &pruning,
            verbose.then_some(output),
            errors,
        )
        .map_err(|error| format!("{}: {error}", destination.display()))
    })();
    result.map_or_else(|error| diagnostic("updatedb", &error, errors), |()| 0)
}

fn set_values(list: &mut Vec<String>, option: &str, value: &str) {
    if !option.starts_with("add-") {
        list.clear();
    }
    list.extend(value.split_whitespace().map(str::to_owned));
}

fn boolean(value: &str) -> Result<bool, String> {
    match value {
        "0" | "no" => Ok(false),
        "1" | "yes" => Ok(true),
        _ => Err(format!("invalid boolean '{value}'")),
    }
}

fn default_database() -> Result<PathBuf, String> {
    env::var_os("LOCALAPPDATA")
        .filter(|path| !path.is_empty())
        .or_else(|| env::var_os("HOME").filter(|path| !path.is_empty()))
        .map(|path| PathBuf::from(path).join("wbash").join("mlocate.db"))
        .ok_or_else(|| "set LOCALAPPDATA or specify the database path".to_owned())
}

#[derive(Default)]
struct Query {
    all: bool,
    basename: bool,
    count: bool,
    existing: bool,
    nofollow: bool,
    insensitive: bool,
    limit: Option<u64>,
    null: bool,
    quiet: bool,
    statistics: bool,
    patterns: Vec<Pattern>,
}

enum Pattern {
    Literal(String),
    Glob(String),
    Regex(fancy_regex::Regex),
}

impl Query {
    fn matches(&self, path: &str) -> Result<bool, fancy_regex::Error> {
        let name = if self.basename {
            path.trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(path)
        } else {
            path
        };
        let comparison = if self.insensitive {
            std::borrow::Cow::Owned(name.to_ascii_lowercase())
        } else {
            std::borrow::Cow::Borrowed(name)
        };
        for pattern in &self.patterns {
            let matches = match pattern {
                Pattern::Literal(pattern) => comparison.contains(pattern),
                Pattern::Glob(pattern) => glob::matches_pattern(pattern, &comparison),
                Pattern::Regex(pattern) => pattern.is_match(name.as_bytes())?,
            };
            if matches != self.all {
                return Ok(matches);
            }
        }
        Ok(self.all)
    }
}

pub fn locate(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    match run_locate(arguments, input, output, errors) {
        Ok(found) => i32::from(!found),
        Err(error) => diagnostic("locate", &error, errors),
    }
}

fn run_locate(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> Result<bool, String> {
    let mut query = Query::default();
    let mut databases = Vec::new();
    let mut operands = Vec::new();
    let mut expressions = Vec::new();
    let mut extended = false;
    for (option, value) in parse_options(arguments, LOCATE_OPTIONS)? {
        match option {
            "help" => {
                return writeln!(output, "{LOCATE_HELP}")
                    .map(|()| true)
                    .map_err(io_message);
            }
            "version" => {
                return writeln!(output, "locate (wbash)")
                    .map(|()| true)
                    .map_err(io_message);
            }
            "all" => query.all = true,
            "basename" => query.basename = true,
            "wholename" => query.basename = false,
            "count" => query.count = true,
            "database" => databases.extend(split_databases(&value)),
            "existing" => query.existing = true,
            "nofollow" => query.nofollow = true,
            "follow" => query.nofollow = false,
            "ignore-case" => query.insensitive = true,
            "limit" => {
                query.limit = Some(
                    value
                        .parse()
                        .map_err(|_| format!("invalid limit '{value}'"))?,
                )
            }
            "null" => query.null = true,
            "quiet" => query.quiet = true,
            "statistics" => query.statistics = true,
            "regexp" => expressions.push(value),
            "regex" => extended = true,
            "mmap" | "stdio" => {}
            _ => operands.push(value),
        }
    }
    if !expressions.is_empty() && !operands.is_empty() {
        return Err("non-option arguments are not allowed with --regexp".to_owned());
    }
    if !query.statistics && expressions.is_empty() && operands.is_empty() {
        return Err("no pattern to search for specified".to_owned());
    }
    query.patterns = if extended || !expressions.is_empty() {
        let patterns = if expressions.is_empty() {
            operands
        } else {
            expressions
        };
        patterns
            .into_iter()
            .map(|pattern| {
                regex_tools::compile_pattern(&pattern, extended, query.insensitive)
                    .map(Pattern::Regex)
                    .map_err(|error| format!("{pattern}: {error}"))
            })
            .collect::<Result<_, _>>()?
    } else {
        operands
            .into_iter()
            .map(|pattern| compile_glob(pattern, query.insensitive))
            .collect()
    };
    if databases.is_empty() {
        databases.push(String::new());
    }
    if let Ok(value) = env::var("LOCATE_PATH")
        && !value.is_empty()
    {
        databases.extend(split_databases(&value));
    }
    let mut count = 0;
    let mut used_stdin = false;
    for database in databases {
        if !query.statistics && query.limit == Some(count) {
            break;
        }
        let (label, result) = if database == "-" {
            if used_stdin {
                continue;
            }
            used_stdin = true;
            (
                database,
                scan(BufReader::new(&mut *input), "-", &query, &mut count, output),
            )
        } else {
            let path = if database.is_empty() {
                default_database()
            } else {
                Ok(windows_path(database.as_ref()))
            };
            match path {
                Ok(path) => {
                    let label = path.display().to_string();
                    let result = File::open(&path).and_then(|file| {
                        scan(BufReader::new(file), &label, &query, &mut count, output)
                    });
                    (label, result)
                }
                Err(error) => ("default database".to_owned(), Err(io::Error::other(error))),
            }
        };
        if let Err(error) = result
            && !query.quiet
        {
            writeln!(errors, "locate: {label}: {error}").map_err(io_message)?;
        }
    }
    if query.count && !query.statistics {
        writeln!(output, "{count}").map_err(io_message)?;
    }
    Ok(query.limit == Some(0) || query.statistics || count != 0)
}

fn compile_glob(mut pattern: String, insensitive: bool) -> Pattern {
    if cfg!(windows)
        && (matches!(pattern.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
            || pattern.starts_with(r"\\"))
    {
        pattern = pattern.replace('\\', "/");
    }
    if insensitive {
        pattern.make_ascii_lowercase();
    }
    if pattern.contains(['*', '?', '[', '\\']) {
        Pattern::Glob(pattern)
    } else {
        Pattern::Literal(pattern)
    }
}

fn split_databases(value: &str) -> impl Iterator<Item = String> + '_ {
    value
        .split(if cfg!(windows) { ';' } else { ':' })
        .map(str::to_owned)
}

fn scan(
    input: impl BufRead,
    label: &str,
    query: &Query,
    count: &mut u64,
    output: &mut dyn Write,
) -> io::Result<()> {
    let mut database = Database::open(input)?;
    let delimiter = if query.null { b"\0" } else { b"\n" };
    let mut visit = |path: &str, visible: bool| -> io::Result<bool> {
        if !visible || !query.matches(path).map_err(io::Error::other)? {
            return Ok(false);
        }
        let native = windows_path(path.as_ref());
        if query.existing {
            let exists = if query.nofollow {
                fs::symlink_metadata(&native)
            } else {
                fs::metadata(&native)
            };
            if exists.is_err() {
                return Ok(false);
            }
        }
        if !query.count {
            write!(output, "{}", native.display())?;
            output.write_all(delimiter)?;
        }
        *count += 1;
        Ok(query.limit == Some(*count))
    };
    let mut directories = 0;
    let mut files = 1;
    let mut bytes = database.root.len() as u64;
    if !query.statistics
        && visit(
            &database.root,
            !database.visibility || readable(&database.root),
        )?
    {
        return Ok(());
    }
    while let Some(directory) = database.directory()? {
        directories += 1;
        let visible = query.statistics || !database.visibility || readable(&directory);
        while let Some(name) = database.entry()? {
            let path = join(&directory, &name);
            if query.statistics {
                files += 1;
                bytes += path.len() as u64;
            } else if visit(&path, visible)? {
                return Ok(());
            }
        }
    }
    if query.statistics {
        writeln!(
            output,
            "Database {label}:\n\t{directories} directories\n\t{files} files\n\t{bytes} bytes in file names\n\t{} bytes used to store database",
            database.bytes_read
        )?;
    }
    Ok(())
}

fn readable(path: &str) -> bool {
    fs::read_dir(windows_path(path.as_ref())).is_ok()
}

fn diagnostic(program: &str, error: &str, errors: &mut dyn Write) -> i32 {
    let _ = writeln!(errors, "{program}: {error}");
    1
}

fn io_message(error: io::Error) -> String {
    error.to_string()
}

type OptionSpec = (&'static str, char, bool);

const UPDATE_OPTIONS: &[OptionSpec] = &[
    ("help", 'h', false),
    ("version", 'V', false),
    ("database-root", 'U', true),
    ("output", 'o', true),
    ("require-visibility", 'l', true),
    ("verbose", 'v', false),
    ("prune-bind-mounts", '\0', true),
    ("debug-pruning", '\0', false),
    ("prunenames", '\0', true),
    ("add-prunenames", 'n', true),
    ("prunefs", '\0', true),
    ("add-prunefs", 'f', true),
    ("prunepaths", '\0', true),
    ("add-prunepaths", 'e', true),
];

const LOCATE_OPTIONS: &[OptionSpec] = &[
    ("help", 'h', false),
    ("version", 'V', false),
    ("all", 'A', false),
    ("basename", 'b', false),
    ("count", 'c', false),
    ("database", 'd', true),
    ("existing", 'e', false),
    ("follow", 'L', false),
    ("nofollow", 'P', false),
    ("nofollow", 'H', false),
    ("ignore-case", 'i', false),
    ("limit", 'l', true),
    ("limit", 'n', true),
    ("mmap", 'm', false),
    ("stdio", 's', false),
    ("null", '0', false),
    ("statistics", 'S', false),
    ("quiet", 'q', false),
    ("regexp", 'r', true),
    ("regex", '\0', false),
    ("wholename", 'w', false),
];

fn parse_options(
    arguments: &[OsString],
    specs: &[OptionSpec],
) -> Result<Vec<(&'static str, String)>, String> {
    let mut parsed = Vec::new();
    let mut arguments = arguments.iter();
    let mut options = true;
    while let Some(argument) = arguments.next() {
        let text = argument.to_str().ok_or("argument is not UTF-8")?;
        if options && text == "--" {
            options = false;
            continue;
        }
        if !options || !text.starts_with('-') || text == "-" {
            parsed.push(("", text.to_owned()));
            continue;
        }
        if let Some(long) = text.strip_prefix("--") {
            let (name, value) = long
                .split_once('=')
                .map_or((long, None), |(name, value)| (name, Some(value)));
            let &(name, _, required) = specs
                .iter()
                .find(|(option, _, _)| *option == name)
                .ok_or_else(|| format!("unrecognized option '--{name}'"))?;
            let value = if required {
                operand(&mut arguments, value, name)?
            } else if value.is_some() {
                return Err(format!("option '--{name}' does not take an argument"));
            } else {
                String::new()
            };
            parsed.push((name, value));
            continue;
        }
        let mut flags = text[1..].chars();
        while let Some(flag) = flags.next() {
            let &(name, _, required) = specs
                .iter()
                .find(|(_, short, _)| *short == flag)
                .ok_or_else(|| format!("invalid option '-{flag}'"))?;
            if required {
                let remainder = flags.as_str();
                parsed.push((
                    name,
                    operand(
                        &mut arguments,
                        (!remainder.is_empty()).then_some(remainder),
                        name,
                    )?,
                ));
                break;
            }
            parsed.push((name, String::new()));
        }
    }
    Ok(parsed)
}

fn operand<'a>(
    arguments: &mut impl Iterator<Item = &'a OsString>,
    value: Option<&str>,
    name: &str,
) -> Result<String, String> {
    if let Some(value) = value {
        return Ok(value.to_owned());
    }
    arguments
        .next()
        .ok_or_else(|| format!("option '--{name}' requires an argument"))?
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| "argument is not UTF-8".to_owned())
}
