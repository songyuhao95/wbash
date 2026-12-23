use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::rc::Rc;

use jaq_all::jaq_core::{self as core, DataT, Lut, Vars, data::HasLut, native};
use jaq_all::jaq_std::input::{self, HasInputs, Inputs, RcIter};
use jaq_json::{Val, read, write as json_write};

const HELP: &str = "jq - query and transform JSON\n\nUsage: jq [OPTION]... FILTER [FILE]...\n       jq [OPTION]... -f FILTER_FILE [FILE]...\n\nRead JSON values from files or standard input and apply FILTER to each.\nUse - as a filename to read standard input.\n\n  -n, --null-input      run once with null as input\n  -R, --raw-input       read lines as strings\n  -s, --slurp           collect all input into one array\n  -r, --raw-output      print strings without JSON quotes\n  -j, --join-output     print raw strings without a trailing newline\n      --raw-output0     separate raw outputs with NUL\n  -c, --compact-output  print compact JSON\n  -S, --sort-keys       sort object keys in output\n  -a, --ascii-output    escape non-ASCII characters in JSON\n  -e, --exit-status     report the truth value of the last result\n  -f, --from-file FILE  read the filter from a file\n      --arg NAME VALUE      bind a string as $NAME\n      --argjson NAME JSON   bind a JSON value as $NAME\n      --rawfile NAME FILE   bind file contents as a string\n      --slurpfile NAME FILE bind all JSON values from a file\n      --args                remaining arguments become strings in $ARGS\n      --jsonargs            remaining arguments become JSON in $ARGS\n      --indent N            indent output by N spaces\n      --tab                 indent output with tabs\n      --unbuffered          flush after each result\n  -h, --help                show this help\n  -V, --version             show the wbash version\n\nExamples\n  jq -r '.name' file.json\n  jq -n --arg name Alice '{name: $name}'\n  jq -s 'map(.count) | add' data.json\n";

#[derive(Default)]
struct Options {
    null: bool,
    raw_input: bool,
    slurp: bool,
    raw_output: bool,
    join: bool,
    nul: bool,
    compact: bool,
    sort: bool,
    ascii: bool,
    exit_status: bool,
    indent: Option<String>,
    filter: Option<String>,
    files: Vec<PathBuf>,
    variables: Vec<(String, Val)>,
    positional: Vec<Val>,
}

enum Parsed {
    Run(Options),
    Help,
    Version,
}

fn read_file(path: &OsStr) -> Result<Vec<u8>, String> {
    std::fs::read(crate::files::windows_path(path))
        .map_err(|error| format!("{}: {error}", path.to_string_lossy()))
}

fn parse(arguments: &[OsString]) -> Result<Parsed, String> {
    let mut options = Options::default();
    let mut index = 0;
    let mut parse_options = true;
    let mut positional = None;
    while index < arguments.len() {
        let argument = &arguments[index];
        index += 1;
        let text = argument.to_str();
        if let Some(strings) = positional {
            let value = if strings {
                Val::utf8_str(argument.to_string_lossy().into_owned())
            } else {
                read::parse_single(argument.to_string_lossy().as_bytes())
                    .map_err(|error| format!("invalid JSON argument: {error}"))?
            };
            options.positional.push(value);
            continue;
        }
        if parse_options {
            match text {
                Some("--help" | "-h") => return Ok(Parsed::Help),
                Some("--version" | "-V") => return Ok(Parsed::Version),
                Some("--") => {
                    parse_options = false;
                    continue;
                }
                Some("--args" | "--jsonargs") => {
                    positional = Some(text == Some("--args"));
                    continue;
                }
                Some("--null-input") => options.null = true,
                Some("--raw-input") => options.raw_input = true,
                Some("--slurp") => options.slurp = true,
                Some("--raw-output") => options.raw_output = true,
                Some("--join-output") => {
                    options.raw_output = true;
                    options.join = true;
                }
                Some("--raw-output0") => {
                    options.raw_output = true;
                    options.nul = true;
                }
                Some("--compact-output") => options.compact = true,
                Some("--sort-keys") => options.sort = true,
                Some("--ascii-output") => options.ascii = true,
                Some("--exit-status") => options.exit_status = true,
                Some("--unbuffered") => (),
                Some("--tab") => options.indent = Some("\t".into()),
                Some("--indent") => {
                    let value = arguments.get(index).ok_or("--indent requires a number")?;
                    index += 1;
                    let count = value
                        .to_str()
                        .and_then(|value| value.parse::<usize>().ok())
                        .filter(|count| *count <= 8)
                        .ok_or("indent must be between 0 and 8")?;
                    options.indent = Some(" ".repeat(count));
                }
                Some("-f" | "--from-file") => {
                    let path = arguments.get(index).ok_or("-f requires a filter file")?;
                    index += 1;
                    let bytes = read_file(path)?;
                    options.filter =
                        Some(String::from_utf8(bytes).map_err(|_| "filter is not UTF-8")?);
                }
                Some("--arg" | "--argjson" | "--rawfile" | "--slurpfile") => {
                    let name = arguments
                        .get(index)
                        .and_then(|value| value.to_str())
                        .ok_or("missing variable name")?;
                    let value = arguments.get(index + 1).ok_or("missing variable value")?;
                    index += 2;
                    let value = match text {
                        Some("--arg") => Val::utf8_str(value.to_string_lossy().into_owned()),
                        Some("--argjson") => read::parse_single(value.to_string_lossy().as_bytes())
                            .map_err(|error| format!("invalid JSON for {name}: {error}"))?,
                        Some("--rawfile") => Val::utf8_str(read_file(value)?),
                        _ => read::parse_many(&read_file(value)?)
                            .collect::<Result<Val, _>>()
                            .map_err(|error| error.to_string())?,
                    };
                    options.variables.push((name.to_owned(), value));
                }
                Some(flag) if flag.starts_with('-') && flag != "-" && !flag.starts_with("--") => {
                    for flag in flag[1..].chars() {
                        match flag {
                            'n' => options.null = true,
                            'R' => options.raw_input = true,
                            's' => options.slurp = true,
                            'r' => options.raw_output = true,
                            'j' => {
                                options.raw_output = true;
                                options.join = true;
                            }
                            'c' => options.compact = true,
                            'S' => options.sort = true,
                            'a' => options.ascii = true,
                            'e' => options.exit_status = true,
                            _ => return Err(format!("unknown option -{flag}")),
                        }
                    }
                }
                Some(flag) if flag.starts_with("--") => {
                    return Err(format!("unknown option {flag}"));
                }
                _ => {
                    if options.filter.is_none() {
                        options.filter = Some(text.ok_or("filter is not UTF-8")?.to_owned());
                    } else {
                        options.files.push(PathBuf::from(argument));
                    }
                }
            }
            if matches!(text, Some(flag) if flag.starts_with('-') && flag != "-") {
                continue;
            }
        } else if options.filter.is_none() {
            options.filter = Some(text.ok_or("filter is not UTF-8")?.to_owned());
        } else {
            options.files.push(PathBuf::from(argument));
        }
    }
    if options.filter.is_none() {
        return Err("missing filter".into());
    }
    Ok(Parsed::Run(options))
}

struct SharedInput<'a>(Rc<RefCell<&'a mut dyn Read>>);

impl Read for SharedInput<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.borrow_mut().read(buffer)
    }
}

struct Sources<'a> {
    files: std::vec::IntoIter<PathBuf>,
    stdin: Rc<RefCell<&'a mut dyn Read>>,
    current: Option<Box<dyn Iterator<Item = Result<Val, String>> + 'a>>,
    filename: &'a RefCell<Val>,
    raw: bool,
    slurp: bool,
}

impl<'a> Iterator for Sources<'a> {
    type Item = Result<Val, String>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(current) = &mut self.current {
                if let Some(value) = current.next() {
                    return Some(value);
                }
                self.current = None;
            }
            let path = self.files.next()?;
            let name = if path == std::path::Path::new("-") {
                "<stdin>".to_owned()
            } else {
                path.to_string_lossy().into_owned()
            };
            self.filename.replace(Val::utf8_str(name.clone()));
            let reader: Box<dyn BufRead + 'a> = if path == std::path::Path::new("-") {
                Box::new(BufReader::new(SharedInput(self.stdin.clone())))
            } else {
                match std::fs::File::open(crate::files::windows_path(path.as_os_str())) {
                    Ok(file) => Box::new(BufReader::new(file)),
                    Err(error) => return Some(Err(format!("{name}: {error}"))),
                }
            };
            if self.raw && self.slurp {
                let mut bytes = Vec::new();
                return Some(
                    reader
                        .take(u64::MAX)
                        .read_to_end(&mut bytes)
                        .map(|_| Val::utf8_str(bytes))
                        .map_err(|error| error.to_string()),
                );
            }
            self.current = Some(if self.raw {
                let mut reader = reader;
                Box::new(std::iter::from_fn(move || {
                    let mut bytes = Vec::new();
                    match reader.read_until(b'\n', &mut bytes) {
                        Ok(0) => None,
                        Ok(_) => {
                            if bytes.last() == Some(&b'\n') {
                                bytes.pop();
                            }
                            Some(Ok(Val::utf8_str(bytes)))
                        }
                        Err(error) => Some(Err(error.to_string())),
                    }
                }))
            } else {
                Box::new(
                    read::read_many(reader).map(|value| value.map_err(|error| error.to_string())),
                )
            });
        }
    }
}

struct QueryKind;

struct QueryData<'a> {
    lut: &'a Lut<QueryKind>,
    inputs: Inputs<'a, Val>,
    filename: &'a RefCell<Val>,
}

impl DataT for QueryKind {
    type V<'a> = Val;
    type Data<'a> = &'a QueryData<'a>;
}

impl<'a> HasLut<'a, QueryKind> for &'a QueryData<'a> {
    fn lut(&self) -> &'a Lut<QueryKind> {
        self.lut
    }
}

impl<'a> HasInputs<'a, Val> for &'a QueryData<'a> {
    fn inputs(&self) -> Inputs<'a, Val> {
        self.inputs
    }
}

fn functions() -> impl Iterator<Item = native::Fun<QueryKind>> {
    let inputs = input::funs::<QueryKind>()
        .into_vec()
        .into_iter()
        .map(native::run::<QueryKind>);
    let filename = native::run::<QueryKind>(("input_filename", native::v(0), |context| {
        Box::new(std::iter::once(Ok(context
            .0
            .data()
            .filename
            .borrow()
            .clone())))
    }));
    core::funs::<QueryKind>()
        .chain(jaq_all::jaq_std::funs::<QueryKind>())
        .chain(jaq_json::funs::<QueryKind>())
        .chain(inputs)
        .chain([filename])
}

fn write_result(output: &mut dyn Write, value: &Val, options: &Options) -> io::Result<()> {
    if options.raw_output
        && let Val::TStr(bytes) = value
    {
        if options.nul && bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "raw output contains NUL",
            ));
        }
        output.write_all(bytes)?;
        if !options.join {
            output.write_all(if options.nul { b"\0" } else { b"\n" })?;
        }
        return output.flush();
    }
    let pp = json_write::Pp {
        indent: if options.compact {
            None
        } else {
            Some(options.indent.clone().unwrap_or_else(|| "  ".into()))
        },
        sort_keys: options.sort,
        sep_space: !options.compact,
        ..Default::default()
    };
    if options.ascii {
        let mut buffer = Vec::new();
        json_write::write(&mut buffer, &pp, 0, value)?;
        let text = String::from_utf8_lossy(&buffer);
        for character in text.chars() {
            if character.is_ascii() {
                write!(output, "{character}")?;
            } else {
                for unit in character.encode_utf16(&mut [0; 2]) {
                    write!(output, "\\u{unit:04x}")?;
                }
            }
        }
    } else {
        json_write::write(output, &pp, 0, value)?;
    }
    if !options.join {
        output.write_all(if options.nul { b"\0" } else { b"\n" })?;
    }
    output.flush()
}

pub fn jq(
    arguments: &[OsString],
    input: &mut dyn Read,
    output: &mut dyn Write,
    errors: &mut dyn Write,
) -> i32 {
    let mut options = match parse(arguments) {
        Ok(Parsed::Help) => return i32::from(output.write_all(HELP.as_bytes()).is_err()),
        Ok(Parsed::Version) => {
            return i32::from(
                writeln!(output, "jq (wbash) {}", env!("CARGO_PKG_VERSION")).is_err(),
            );
        }
        Ok(Parsed::Run(options)) => options,
        Err(error) => {
            let _ = writeln!(errors, "jq: {error}; try 'jq --help'");
            return 2;
        }
    };
    let named = options
        .variables
        .iter()
        .map(|(name, value)| (Val::utf8_str(name.clone()), value.clone()))
        .collect();
    let args = Val::obj(
        [
            (Val::utf8_str("named"), Val::obj(named)),
            (
                Val::utf8_str("positional"),
                options.positional.iter().cloned().collect(),
            ),
        ]
        .into_iter()
        .collect(),
    );
    options.variables.push(("ARGS".into(), args));
    let environment = std::env::vars_os()
        .map(|(name, value)| {
            (
                Val::utf8_str(name.to_string_lossy().into_owned()),
                Val::utf8_str(value.to_string_lossy().into_owned()),
            )
        })
        .collect();
    options
        .variables
        .push(("ENV".into(), Val::obj(environment)));
    let names: Vec<_> = options
        .variables
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    let filter = match jaq_all::compile_with::<QueryKind>(
        options.filter.as_deref().unwrap(),
        jaq_all::defs(),
        functions(),
        &names,
    ) {
        Ok(filter) => filter,
        Err(reports) => {
            for report in &reports {
                let _ = writeln!(
                    errors,
                    "jq: {}",
                    jaq_all::load::FileReportsDisp::new(report)
                );
            }
            return 3;
        }
    };
    let filename = RefCell::new(Val::utf8_str("<stdin>"));
    if options.files.is_empty() {
        options.files.push(PathBuf::from("-"));
    }
    let sources = Sources {
        files: options.files.clone().into_iter(),
        stdin: Rc::new(RefCell::new(input)),
        current: None,
        filename: &filename,
        raw: options.raw_input,
        slurp: options.slurp,
    };
    let raw = options.raw_input;
    let inputs: Box<dyn Iterator<Item = Result<Val, String>> + '_> = if options.slurp {
        let mut sources = Some(sources);
        Box::new(std::iter::from_fn(move || {
            let values = sources.take()?.collect::<Result<Vec<_>, _>>();
            Some(values.map(|values| {
                if raw {
                    let mut bytes = Vec::new();
                    for value in values {
                        if let Val::TStr(text) = value {
                            bytes.extend_from_slice(&text);
                        }
                    }
                    Val::utf8_str(bytes)
                } else {
                    values.into_iter().collect()
                }
            }))
        }))
    } else {
        Box::new(sources)
    };
    let inputs = RcIter::new(inputs);
    let data = QueryData {
        lut: &filter.lut,
        inputs: &inputs,
        filename: &filename,
    };
    let context = core::Ctx::<QueryKind>::new(
        &data,
        Vars::new(options.variables.iter().map(|(_, value)| value.clone())),
    );
    let mut last = None;
    let mut run = |value| -> Result<(), (i32, String)> {
        for result in filter.id.run((context.clone(), value)) {
            let value = result.map_err(|error| match error.get_err() {
                Ok(error) => (5, error.to_string()),
                Err(error) => (error.get_halt().unwrap_or(5), String::new()),
            })?;
            last = Some(!matches!(value, Val::Null | Val::Bool(false)));
            write_result(output, &value, &options).map_err(|error| (5, error.to_string()))?;
        }
        Ok(())
    };
    let result = if options.null {
        run(Val::Null)
    } else {
        (&inputs).try_for_each(|value| run(value.map_err(|error| (4, error))?))
    };
    if let Err((status, message)) = result {
        if !message.is_empty() {
            let _ = writeln!(errors, "jq: {message}");
        }
        return status;
    }
    if options.exit_status {
        match last {
            Some(true) => 0,
            Some(false) => 1,
            None => 4,
        }
    } else {
        0
    }
}
